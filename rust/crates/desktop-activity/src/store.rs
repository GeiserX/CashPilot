//! SQLite persistence for Activity samples, raw destinations, hourly dimensions, and alerts.
//!
//! Ported line-for-line from Go `internal/store/activity.go:21-523`.

use cashpilot_store_desktop::Store;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// How long a remote address is kept in `activity_dest_raw` (`internal/store/activity.go:78`).
pub const ACTIVITY_RAW_SECONDS: i64 = 86_400;

/// How long samples, hourly totals and alerts are kept (`internal/store/activity.go:80`, 35 days).
pub const ACTIVITY_RETENTION_SECS: i64 = 35 * 24 * 3600;

/// One destination to store, with its network and country (`internal/store/activity.go:89-92`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityDest {
    pub dir: String,
    pub proto: String,
    pub ip: String,
    pub port: i32,
    pub class: String,
    pub asn: String,
    pub cc: String,
    pub seen: i32,
}

/// One stored row of `activity_samples` (`internal/store/activity.go:95-115`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivitySample {
    pub container: String,
    pub window_end: i64,
    pub status: String,
    pub reason: String,
    pub members: Vec<String>,
    pub network_mode: String,
    pub opens: Option<i64>,
    pub passive_opens: Option<i64>,
    pub attempt_fails: Option<i64>,
    pub resets: Option<i64>,
    pub udp_in: Option<i64>,
    pub udp_out: Option<i64>,
    pub est_max: Option<i64>,
    pub syn_sent_max: Option<i64>,
    pub udp_bound: Option<i64>,
    pub listen_ports: Vec<i32>,
    pub remotes_total: Option<i64>,
    pub truncated: bool,
    #[serde(skip)]
    pub dests: Vec<ActivityDest>,
}

/// One point of a container's series (`internal/store/activity.go:322-328`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityPoint {
    #[serde(skip)]
    pub container: String,
    pub t: i64,
    pub opens: Option<i64>,
    pub attempt_fails: Option<i64>,
    pub est_max: Option<i64>,
}

/// Sightings of one value of one dimension over a period (`internal/store/activity.go:364-369`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityDim {
    pub container: String,
    pub dim: String,
    pub value: String,
    pub sightings: i64,
}

/// One raw destination still inside the one-day window (`internal/store/activity.go:397-407`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRawRow {
    pub window_end: i64,
    pub dir: String,
    pub proto: String,
    pub ip: String,
    pub port: i32,
    pub class: String,
    pub asn: String,
    pub cc: String,
    pub seen: i32,
}

/// One raised activity alert (`internal/store/activity.go:455-460`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityAlert {
    pub kind: String,
    pub subject: String,
    pub message: String,
    pub created_at: i64,
}

/// Hour bucket for a window ending at `window_end` (`internal/store/activity.go:117`).
pub fn activity_hour(window_end: i64) -> i64 {
    (window_end - 1) / 3600 * 3600
}

fn set_secure_delete(conn: &Connection, on: bool) -> cashpilot_store_desktop::Result<()> {
    let sql = if on {
        "PRAGMA secure_delete=ON"
    } else {
        "PRAGMA secure_delete=OFF"
    };
    conn.execute_batch(sql)?;
    Ok(())
}

/// Fold the WAL back into the main database file (`internal/store/activity.go:285-291`).
/// Returns `true` when SQLite reports a reader kept the checkpoint busy.
fn wal_checkpoint_truncate(conn: &Connection) -> cashpilot_store_desktop::Result<bool> {
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    Ok(busy != 0)
}

/// Store one window of activity samples, raw destinations, and hourly dimension rollups,
/// and purge raw destinations older than `ACTIVITY_RAW_SECONDS` (`internal/store/activity.go:141-215`).
///
/// `wanted` is evaluated inside the write lock: when it returns `false`, nothing is stored.
pub fn record_activity<F>(
    store: &mut Store,
    window_end: i64,
    samples: &[ActivitySample],
    now_unix: i64,
    mut wanted: Option<F>,
) -> cashpilot_store_desktop::Result<usize>
where
    F: FnMut() -> bool,
{
    let hour = activity_hour(window_end);
    set_secure_delete(store.connection(), true)?;
    let res = store.write(|tx| {
        if let Some(ref mut check) = wanted
            && !check()
        {
            return Ok(0usize);
        }
        let mut written = 0usize;
        for sm in samples {
            let members = serde_json::to_string(&sm.members).unwrap_or_else(|_| "[]".to_owned());
            let ports = serde_json::to_string(&sm.listen_ports).unwrap_or_else(|_| "[]".to_owned());
            let affected = tx.execute(
                "INSERT OR IGNORE INTO activity_samples (container, window_end, status, reason, members, \
                 network_mode, opens, passive_opens, attempt_fails, resets, udp_in, udp_out, est_max, \
                 syn_sent_max, udp_bound, listen_ports, remotes_total, truncated) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                params![
                    sm.container,
                    window_end,
                    sm.status,
                    sm.reason,
                    members,
                    sm.network_mode,
                    sm.opens,
                    sm.passive_opens,
                    sm.attempt_fails,
                    sm.resets,
                    sm.udp_in,
                    sm.udp_out,
                    sm.est_max,
                    sm.syn_sent_max,
                    sm.udp_bound,
                    ports,
                    sm.remotes_total,
                    if sm.truncated { 1 } else { 0 },
                ],
            )?;
            if affected == 0 {
                continue;
            }
            written += 1;

            let mut dims: HashMap<(String, String), i64> = HashMap::new();
            let mut order: Vec<(String, String)> = Vec::new();
            let mut add = |dim: &str, val: String, n: i32| {
                let key = (dim.to_owned(), val);
                if !dims.contains_key(&key) {
                    order.push(key.clone());
                }
                *dims.entry(key).or_insert(0) += i64::from(n);
            };

            for d in &sm.dests {
                let (asn, cc) = if d.class == "public" {
                    (d.asn.as_str(), d.cc.as_str())
                } else {
                    ("", "")
                };
                tx.execute(
                    "INSERT INTO activity_dest_raw (container, window_end, dir, proto, ip, port, class, asn, cc, seen) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        sm.container,
                        window_end,
                        d.dir,
                        d.proto,
                        d.ip,
                        d.port,
                        d.class,
                        asn,
                        cc,
                        d.seen,
                    ],
                )?;
                add("dir", d.dir.clone(), d.seen);
                add("class", d.class.clone(), d.seen);
                if d.dir == "out" {
                    add("port", format!("{}/{}", d.proto, d.port), d.seen);
                    add("oclass", d.class.clone(), d.seen);
                }
                if !asn.is_empty() {
                    add("asn", asn.to_owned(), d.seen);
                }
                if !cc.is_empty() {
                    add("cc", cc.to_owned(), d.seen);
                }
            }

            for k in order {
                let count = dims[&k];
                tx.execute(
                    "INSERT INTO activity_hourly (container, hour, dim, value, sightings) \
                     VALUES (?1, ?2, ?3, ?4, ?5) \
                     ON CONFLICT(container, hour, dim, value) DO UPDATE SET sightings = sightings + excluded.sightings",
                    params![sm.container, hour, k.0, k.1, count],
                )?;
            }
        }
        tx.execute(
            "DELETE FROM activity_dest_raw WHERE window_end < ?1",
            params![now_unix - ACTIVITY_RAW_SECONDS],
        )?;
        Ok(written)
    });
    let _ = set_secure_delete(store.connection(), false);
    res
}

/// Delete raw destinations older than a day and every other Activity row older than
/// `ACTIVITY_RETENTION_SECS`, then checkpoint the WAL (`internal/store/activity.go:221-251`).
pub fn purge_activity(store: &mut Store, now_unix: i64) -> cashpilot_store_desktop::Result<bool> {
    let cutoff = now_unix.saturating_sub(ACTIVITY_RETENTION_SECS);
    let raw_cutoff = now_unix.saturating_sub(ACTIVITY_RAW_SECONDS);
    set_secure_delete(store.connection(), true)?;
    let write_res = store.write(|tx| {
        tx.execute(
            "DELETE FROM activity_dest_raw WHERE window_end < ?1",
            params![raw_cutoff],
        )?;
        tx.execute(
            "DELETE FROM activity_samples WHERE window_end < ?1",
            params![cutoff],
        )?;
        tx.execute(
            "DELETE FROM activity_hourly WHERE hour < ?1",
            params![cutoff],
        )?;
        tx.execute(
            "DELETE FROM activity_alerts WHERE created_at < ?1",
            params![cutoff],
        )?;
        Ok(())
    });
    let busy_res = match write_res {
        Ok(()) => wal_checkpoint_truncate(store.connection()),
        Err(err) => Err(err),
    };
    let _ = set_secure_delete(store.connection(), false);
    busy_res
}

/// Delete `activity_dest_raw`, or when `all` is true every Activity table, then checkpoint
/// the WAL (`internal/store/activity.go:256-281`).
pub fn delete_activity(store: &mut Store, all: bool) -> cashpilot_store_desktop::Result<bool> {
    set_secure_delete(store.connection(), true)?;
    let write_res = store.write(|tx| {
        tx.execute("DELETE FROM activity_dest_raw", [])?;
        if all {
            tx.execute("DELETE FROM activity_samples", [])?;
            tx.execute("DELETE FROM activity_hourly", [])?;
            tx.execute("DELETE FROM activity_alerts", [])?;
        }
        Ok(())
    });
    let busy_res = match write_res {
        Ok(()) => wal_checkpoint_truncate(store.connection()),
        Err(err) => Err(err),
    };
    let _ = set_secure_delete(store.connection(), false);
    busy_res
}

/// Newest sample of every container seen since `since` (`internal/store/activity.go:294-319`).
pub fn activity_latest(
    store: &Store,
    since: i64,
) -> cashpilot_store_desktop::Result<Vec<ActivitySample>> {
    let mut stmt = store.connection().prepare(
        "SELECT s.container, s.window_end, s.status, s.reason, s.members, s.network_mode, \
         s.opens, s.passive_opens, s.attempt_fails, s.resets, s.udp_in, s.udp_out, s.est_max, \
         s.syn_sent_max, s.udp_bound, s.listen_ports, s.remotes_total, s.truncated \
         FROM activity_samples s \
         JOIN (SELECT container, MAX(window_end) AS last FROM activity_samples WHERE window_end >= ?1 GROUP BY container) t \
         ON s.container = t.container AND s.window_end = t.last ORDER BY s.container",
    )?;
    let mut rows = stmt.query(params![since])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let members_json: String = row.get(4)?;
        let ports_json: String = row.get(15)?;
        let trunc: i64 = row.get(17)?;
        out.push(ActivitySample {
            container: row.get(0)?,
            window_end: row.get(1)?,
            status: row.get(2)?,
            reason: row.get(3)?,
            members: serde_json::from_str(&members_json).unwrap_or_default(),
            network_mode: row.get(5)?,
            opens: row.get(6)?,
            passive_opens: row.get(7)?,
            attempt_fails: row.get(8)?,
            resets: row.get(9)?,
            udp_in: row.get(10)?,
            udp_out: row.get(11)?,
            est_max: row.get(12)?,
            syn_sent_max: row.get(13)?,
            udp_bound: row.get(14)?,
            listen_ports: serde_json::from_str(&ports_json).unwrap_or_default(),
            remotes_total: row.get(16)?,
            truncated: trunc != 0,
            dests: Vec::new(),
        });
    }
    Ok(out)
}

/// Series points per window or summed per hour in SQL (`internal/store/activity.go:332-361`).
pub fn activity_series(
    store: &Store,
    since: i64,
    hourly: bool,
    container: &str,
) -> cashpilot_store_desktop::Result<Vec<ActivityPoint>> {
    let mut sql = if hourly {
        String::from(
            "SELECT container, (window_end - 1) / 3600 * 3600 AS t, SUM(opens), SUM(attempt_fails), MAX(est_max) \
             FROM activity_samples WHERE window_end >= ?1",
        )
    } else {
        String::from(
            "SELECT container, window_end, opens, attempt_fails, est_max \
             FROM activity_samples WHERE window_end >= ?1",
        )
    };
    if !container.is_empty() {
        sql.push_str(" AND container = ?2");
    }
    if hourly {
        sql.push_str(" GROUP BY container, t");
    }
    sql.push_str(" ORDER BY 1, 2");

    let mut stmt = store.connection().prepare(&sql)?;
    let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ActivityPoint> {
        Ok(ActivityPoint {
            container: row.get(0)?,
            t: row.get(1)?,
            opens: row.get(2)?,
            attempt_fails: row.get(3)?,
            est_max: row.get(4)?,
        })
    };
    let rows = if container.is_empty() {
        stmt.query_map(params![since], map_row)?
    } else {
        stmt.query_map(params![since, container], map_row)?
    };
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Sum sightings per container, dimension and value since `since_hour`
/// (`internal/store/activity.go:372-394`).
pub fn activity_dims(
    store: &Store,
    since_hour: i64,
    container: &str,
) -> cashpilot_store_desktop::Result<Vec<ActivityDim>> {
    let mut sql = String::from(
        "SELECT container, dim, value, SUM(sightings) FROM activity_hourly WHERE hour >= ?1",
    );
    if !container.is_empty() {
        sql.push_str(" AND container = ?2");
    }
    sql.push_str(" GROUP BY container, dim, value");

    let mut stmt = store.connection().prepare(&sql)?;
    let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<ActivityDim> {
        Ok(ActivityDim {
            container: row.get(0)?,
            dim: row.get(1)?,
            value: row.get(2)?,
            sightings: row.get(3)?,
        })
    };
    let rows = if container.is_empty() {
        stmt.query_map(params![since_hour], map_row)?
    } else {
        stmt.query_map(params![since_hour, container], map_row)?
    };
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Newest raw destinations of one container within the 24-hour window, capped at 2000
/// (`internal/store/activity.go:410-426`).
pub fn activity_raw(
    store: &Store,
    container: &str,
    now_unix: i64,
) -> cashpilot_store_desktop::Result<Vec<ActivityRawRow>> {
    let mut stmt = store.connection().prepare(
        "SELECT window_end, dir, proto, ip, port, class, asn, cc, seen FROM activity_dest_raw \
         WHERE container = ?1 AND window_end >= ?2 ORDER BY window_end DESC, seen DESC LIMIT 2000",
    )?;
    let rows = stmt.query_map(params![container, now_unix - ACTIVITY_RAW_SECONDS], |row| {
        Ok(ActivityRawRow {
            window_end: row.get(0)?,
            dir: row.get(1)?,
            proto: row.get(2)?,
            ip: row.get(3)?,
            port: row.get(4)?,
            class: row.get(5)?,
            asn: row.get(6)?,
            cc: row.get(7)?,
            seen: row.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Connections opened per container and hour since `since_hour`; `None` when most
/// windows of the hour had no count (`internal/store/activity.go:430-452`).
pub fn activity_opens_hourly(
    store: &Store,
    since_hour: i64,
) -> cashpilot_store_desktop::Result<BTreeMap<String, BTreeMap<i64, Option<i64>>>> {
    let mut stmt = store.connection().prepare(
        "SELECT container, (window_end - 1) / 3600 * 3600 AS hour, \
         CASE WHEN COUNT(opens) * 2 >= COUNT(*) THEN SUM(opens) END \
         FROM activity_samples WHERE window_end > ?1 \
         GROUP BY container, hour",
    )?;
    let mut rows = stmt.query(params![since_hour])?;
    let mut out: BTreeMap<String, BTreeMap<i64, Option<i64>>> = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let container: String = row.get(0)?;
        let hour: i64 = row.get(1)?;
        let value: Option<i64> = row.get(2)?;
        out.entry(container).or_default().insert(hour, value);
    }
    Ok(out)
}

/// Store an alert unless the same kind and subject was raised within `cooldown_secs`
/// (`internal/store/activity.go:464-484`).
pub fn raise_activity_alert(
    store: &mut Store,
    alert: &ActivityAlert,
    cooldown_secs: i64,
) -> cashpilot_store_desktop::Result<bool> {
    store.write(|tx| {
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM activity_alerts WHERE kind = ?1 AND subject = ?2 AND created_at > ?3",
            params![alert.kind, alert.subject, alert.created_at - cooldown_secs],
            |row| row.get(0),
        )?;
        if count > 0 {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO activity_alerts (kind, subject, message, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![alert.kind, alert.subject, alert.message, alert.created_at],
        )?;
        Ok(true)
    })
}

/// Alerts raised since `since`, newest first, capped at 200 (`internal/store/activity.go:487-502`).
pub fn activity_alerts(
    store: &Store,
    since: i64,
) -> cashpilot_store_desktop::Result<Vec<ActivityAlert>> {
    let mut stmt = store.connection().prepare(
        "SELECT kind, subject, message, created_at FROM activity_alerts \
         WHERE created_at >= ?1 ORDER BY created_at DESC LIMIT 200",
    )?;
    let rows = stmt.query_map(params![since], |row| {
        Ok(ActivityAlert {
            kind: row.get(0)?,
            subject: row.get(1)?,
            message: row.get(2)?,
            created_at: row.get(3)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}
