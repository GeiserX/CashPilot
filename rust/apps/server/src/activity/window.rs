//! app/activity_ui.py:sanitise and database.record_activity. Acknowledging a
//! round releases the worker's copy, so persist its samples in one transaction.
use super::*;
use rusqlite::{TransactionBehavior, params};
use std::{collections::BTreeSet, net::IpAddr};

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn number(v: &Value) -> Option<i64> {
    v.as_i64().filter(|n| (0..=1 << 62).contains(n))
}
fn port(v: &Value) -> Option<u16> {
    v.as_u64().and_then(|n| n.try_into().ok())
}

struct Destination<'a> {
    dir: &'static str,
    proto: &'a str,
    ip: IpAddr,
    port: u16,
    class: &'a str,
    seen: i64,
    syn_sent: i64,
}

fn syn_sent_count(states: &Value) -> i64 {
    states
        .as_object()
        .and_then(|m| m.get("syn_sent"))
        .and_then(|v| v.as_i64().filter(|n| (0..=10_000).contains(n)))
        .unwrap_or(0)
}

fn destination<'a>(dir: &'static str, v: &'a Value) -> Option<Destination<'a>> {
    let (proto, ip, p, class, seen, syn_sent) = match (dir, list(v)) {
        ("out", [proto, ip, p, class, seen, states]) => {
            (proto.as_str()?, ip, p, class, seen, syn_sent_count(states))
        }
        ("in", [ip, p, class, seen]) => ("tcp", ip, p, class, seen, 0),
        _ => return None,
    };
    let class = class.as_str()?;
    let seen = number(seen)?;
    if !matches!(proto, "tcp" | "udp")
        || !(1..=10).contains(&seen)
        || !matches!(
            class,
            "infra"
                | "metadata"
                | "docker_host"
                | "peer"
                | "docker_peer"
                | "lan"
                | "tailnet"
                | "link_local"
                | "multicast"
                | "public"
        )
    {
        return None;
    }
    Some(Destination {
        dir,
        proto,
        ip: ip.as_str()?.parse::<IpAddr>().ok()?.to_canonical(),
        port: port(p)?,
        class,
        seen,
        syn_sent,
    })
}

fn geo(db: Option<&Connection>, ip: IpAddr) -> Option<(String, String)> {
    let key = hex::encode(
        match ip {
            IpAddr::V4(addr) => addr.to_ipv6_mapped(),
            IpAddr::V6(addr) => addr,
        }
        .octets(),
    );
    db?.query_row(
        "SELECT end,asn,cc,name FROM ranges WHERE start<=? ORDER BY start DESC LIMIT 1",
        [&key],
        |r| {
            let end: String = r.get(0)?;
            let label = format!("AS{} {}", r.get::<_, i64>(1)?, r.get::<_, String>(3)?);
            Ok((key <= end).then(|| {
                (
                    label.trim().chars().take(80).collect(),
                    r.get::<_, String>(2).unwrap_or_default(),
                )
            }))
        },
    )
    .ok()
    .flatten()
}

fn write_sample(
    db: &Connection,
    geo_db: Option<&Connection>,
    wid: i64,
    end: i64,
    s: &Value,
    budget: &mut usize,
) -> rusqlite::Result<(bool, Option<super::alerts::SampleSummary>)> {
    let name = clip(&s["container"], 128);
    if name.is_empty() {
        return Ok((false, None));
    }
    let status = s["status"]
        .as_str()
        .filter(|v| {
            matches!(
                *v,
                "ok" | "host_network"
                    | "no_network"
                    | "sandboxed"
                    | "probe_failed"
                    | "skipped_budget"
            )
        })
        .unwrap_or("probe_failed");
    let members: Vec<_> = list(&s["members"])
        .iter()
        .take(16)
        .filter(|m| crate::placement::truthy(Some(m)))
        .map(|m| clip(m, 128))
        .collect();
    let ports: BTreeSet<_> = list(&s["listen_ports"])
        .iter()
        .take(20)
        .filter_map(port)
        .collect();
    let mut dest: Vec<_> = [("out", 40), ("in", 20)]
        .into_iter()
        .flat_map(|(dir, limit)| {
            list(&s[dir])
                .iter()
                .take(limit)
                .filter_map(move |v| destination(dir, v))
        })
        .collect();
    let truncated = crate::placement::truthy(s.get("truncated")) || dest.len() > *budget;
    dest.truncate(*budget);
    *budget -= dest.len();
    let n = |k: &str| number(&s[k]);
    let inserted=db.execute("INSERT OR IGNORE INTO activity_samples
        (worker_id,container,window_end,status,reason,members,network_mode,opens,passive_opens,attempt_fails,
        resets,udp_in,udp_out,est_max,syn_sent_max,udp_bound,listen_ports,remotes_total,truncated)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![wid,name,end,status,clip(&s["reason"],32),json!(members).to_string(),clip(&s["network_mode"],160),
        n("opens"),n("passive_opens"),n("attempt_fails"),n("resets"),n("udp_in"),n("udp_out"),n("est_max"),
        n("syn_sent_max"),n("udp_bound"),json!(ports).to_string(),n("remotes_total"),truncated])?;
    if inserted == 0 {
        return Ok((false, None));
    }
    let out_summary: Vec<super::alerts::OutboundDest> = dest
        .iter()
        .filter(|d| d.dir == "out")
        .map(|d| super::alerts::OutboundDest {
            proto: d.proto.to_owned(),
            port: d.port,
            class: d.class.to_owned(),
            syn_sent: d.syn_sent,
        })
        .collect();
    let summary = super::alerts::SampleSummary {
        container: name.clone(),
        out: out_summary,
    };
    let mut dims = BTreeMap::<(&str, String), i64>::new();
    for d in dest {
        let (asn, cc) = if d.class == "public" {
            geo(geo_db, d.ip).unwrap_or_default()
        } else {
            Default::default()
        };
        db.execute("INSERT INTO activity_dest_raw(worker_id,container,window_end,dir,proto,ip,port,class,asn,cc,seen)
                 VALUES(?,?,?,?,?,?,?,?,?,?,?)",params![wid,name,end,d.dir,d.proto,d.ip.to_string(),d.port,d.class,asn,cc,d.seen])?;
        let mut add =
            |key: &'static str, value: String| *dims.entry((key, value)).or_default() += d.seen;
        add("dir", d.dir.into());
        add("class", d.class.into());
        if d.dir == "out" {
            add("port", format!("{}/{}", d.proto, d.port));
            add("oclass", d.class.into());
        }
        if !asn.is_empty() {
            add("asn", asn)
        }
        if !cc.is_empty() {
            add("cc", cc)
        }
    }
    for ((dim, value), count) in dims {
        db.execute("INSERT INTO activity_hourly(worker_id,container,hour,dim,value,sightings) VALUES(?,?,?,?,?,?)
          ON CONFLICT(worker_id,container,hour,dim,value) DO UPDATE SET sightings=sightings+excluded.sightings",
          params![wid,name,(end-1).div_euclid(3600)*3600,dim,value,count])?;
    }
    Ok((true, Some(summary)))
}

pub(super) fn enabled(db: &Connection, wid: i64, cid: &str) -> rusqlite::Result<bool> {
    for key in [
        format!("worker_{cid}_activity"),
        format!("worker_{wid}_activity"),
    ] {
        let value = db
            .query_row("SELECT value FROM config WHERE key=?", [key], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        if let Some(v) = value.filter(|s| !s.trim().is_empty()) {
            return Ok(matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes" | "on"
            ));
        }
    }
    Ok(false)
}

pub(super) fn record(
    store: &ServerStore,
    wid: i64,
    cid: &str,
    now: i64,
    end: i64,
    samples: &Value,
    current: impl Fn() -> bool,
) -> rusqlite::Result<Vec<super::alerts::SampleSummary>> {
    let geo_db = store.db_path().and_then(|path| {
        Connection::open_with_flags(
            path.with_file_name("ipgeo.sqlite"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
    });
    store.with_connection_mut(|db| {
        db.pragma_update(None, "secure_delete", "ON")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM workers WHERE id=?)",
            [wid],
            |r| r.get::<_, bool>(0),
        )? || !enabled(&tx, wid, cid)?
            || !current()
        {
            return Ok(Vec::new());
        }
        let mut budget = 400;
        let mut written = 0usize;
        let mut summaries = Vec::new();
        for sample in list(samples).iter().take(64).filter(|s| s.is_object()) {
            let (ins, summary) = write_sample(&tx, geo_db.as_ref(), wid, end, sample, &mut budget)?;
            if ins {
                written += 1;
            }
            if let Some(summary) = summary {
                summaries.push(summary);
            }
        }
        tx.execute(
            "DELETE FROM activity_dest_raw WHERE window_end<?",
            [now - 86400],
        )?;
        tx.commit()?;
        Ok(if written > 0 { summaries } else { Vec::new() })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_sample_returns_no_summary_even_when_sibling_inserted() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO workers (id, client_id, name) VALUES (1, 'cid-1', 'box-1')",
                    [],
                )
            })
            .unwrap();
        store.set_config("worker_cid-1_activity", "true").unwrap();

        let window_end = 1_700_000_300_i64;
        let sample_a = json!({
            "container": "earner-a",
            "status": "ok",
            "out": [["tcp", "203.0.113.10", 25, "public", 1, {"est": 1}]],
        });
        let sample_b = json!({
            "container": "earner-b",
            "status": "ok",
            "out": [["tcp", "203.0.113.11", 443, "public", 1, {"est": 1}]],
        });

        let first = record(
            &store,
            1,
            "cid-1",
            window_end,
            window_end,
            &json!([sample_a]),
            || true,
        )
        .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].container, "earner-a");

        // Re-sending earner-a alongside a new earner-b for the same window must only return earner-b.
        let second = record(
            &store,
            1,
            "cid-1",
            window_end,
            window_end,
            &json!([sample_a, sample_b]),
            || true,
        )
        .unwrap();
        let names: Vec<&str> = second.iter().map(|s| s.container.as_str()).collect();
        assert_eq!(
            names,
            vec!["earner-b"],
            "duplicate sample must not produce a summary when a sibling sample is inserted"
        );
    }
}
