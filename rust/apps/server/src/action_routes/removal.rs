//! Bookkeeping shared by confirmed removals and final worker refusals.
use super::deployment::{rows, text};
use super::*;
use rusqlite::{OptionalExtension, Transaction, params};
use std::collections::HashSet;

fn decode(store: &ServerStore, encrypted: &str) -> Option<Value> {
    let plain = store.fernet().decrypt_value(encrypted).ok()?;
    serde_json::from_str(&plain).ok()
}

pub(super) fn forget_unkept(
    tx: &Transaction<'_>,
    store: &ServerStore,
    wid: i64,
    slug: &str,
) -> rusqlite::Result<()> {
    let encrypted = tx
        .query_row(
            "SELECT spec_encrypted FROM deployment_specs WHERE slug=? AND worker_id=?",
            params![slug, wid],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let Some(route) = encrypted
        .and_then(|s| decode(store, &s))
        .as_ref()
        .and_then(route_of_spec)
    else {
        return Ok(());
    };
    let kept=tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM proxied_copies WHERE worker_id=? AND slug=? AND (proxy_id=? OR removing_since IS NOT NULL))",
        params![wid,slug,route],|r|r.get::<_,bool>(0))?;
    if kept {
        return Ok(());
    }
    forget_deployment(store, tx, wid, slug)
}

/// Port of `app/database.py:_forget_deployment` (`database.py:3605-3630`, `4313`, `4386`).
pub(super) fn forget_deployment(
    store: &ServerStore,
    tx: &Transaction<'_>,
    wid: i64,
    slug: &str,
) -> rusqlite::Result<()> {
    crate::deployment_forget::retire_identities(store, tx, slug, Some(wid))?;
    tx.execute(
        "DELETE FROM deployment_specs WHERE slug=? AND worker_id=?",
        params![slug, wid],
    )?;
    if !crate::deployment_forget::deployed_on_another_worker(tx, slug, wid)? {
        tx.execute("DELETE FROM deployments WHERE slug=?", [slug])?;
        tx.execute(
            "INSERT OR REPLACE INTO config(key,value,updated_at) VALUES(?,datetime('now'),datetime('now'))",
            [format!("_removed_deployment:{slug}")],
        )?;
    } else {
        let raw = tx
            .query_row("SELECT containers FROM workers WHERE id=?", [wid], |r| {
                r.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten();
        let list = raw
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        for row in rows(&list).iter().filter(|c| c["slug"] == slug) {
            let prefix = text(&row["container_id"]);
            if prefix.len() >= 12 {
                tx.execute(
                    "UPDATE deployments SET container_id='' WHERE slug=? AND instr(container_id,?)=1",
                    params![slug, prefix],
                )?;
            }
        }
    }
    Ok(())
}

pub(super) fn device_id(original: &str, pid: i64) -> Option<String> {
    use shake::{ExtendableOutput, Shake256, Update, XofReader};
    let lower = original.bytes().any(|b| b.is_ascii_lowercase());
    let upper = original.bytes().any(|b| b.is_ascii_uppercase());
    if original.is_empty() || lower && upper || !original.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut hasher = Shake256::default();
    hasher.update(format!("{original}-p{pid}").as_bytes());
    let mut bytes = vec![0u8; original.len().div_ceil(2)];
    hasher.finalize_xof().read(&mut bytes);
    let mut name = if upper {
        hex::encode_upper(bytes)
    } else {
        hex::encode(bytes)
    };
    name.truncate(original.len());
    Some(name)
}

// A derived device may also be a surviving original or another copy's device.
pub(super) fn drop_links(
    tx: &Transaction<'_>,
    store: &ServerStore,
    pid: i64,
    slug: &str,
) -> rusqlite::Result<()> {
    let Some(key) = load_catalog()
        .get(slug)
        .and_then(|s| s.data()["device_link"]["id_env"].as_str())
    else {
        return Ok(());
    };
    let mut stmt=tx.prepare("SELECT spec_encrypted FROM deployment_specs WHERE slug=? AND worker_id IN (SELECT id FROM workers)")?;
    let mut originals = HashSet::new();
    for enc in stmt.query_map([slug], |r| r.get::<_, Option<String>>(0))? {
        if let Some(spec) = enc?.and_then(|s| decode(store, &s)) {
            let original = text(&spec["env"][key]).trim();
            if !original.is_empty() {
                originals.insert(original.to_owned());
            }
        }
    }
    let mut candidates: HashSet<_> = originals
        .iter()
        .filter_map(|s| device_id(s, pid))
        .filter(|s| !originals.contains(s))
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let mut copies = tx.prepare(
        "SELECT DISTINCT proxy_id FROM proxied_copies WHERE slug=? AND removing_since IS NULL",
    )?;
    for other in copies.query_map([slug], |r| r.get::<_, i64>(0))? {
        let other = other?;
        for value in originals.iter().filter_map(|s| device_id(s, other)) {
            candidates.remove(&value);
        }
    }
    for value in candidates {
        tx.execute(
            "DELETE FROM pending_device_links WHERE slug=? AND device_id=?",
            params![slug, value],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn matches_3x_removal_fixture() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/deploy_parity/removal.json");
        let raw = std::fs::read_to_string(&path).expect("removal.json fixture");
        let cases: Vec<Value> = serde_json::from_str(&raw).expect("valid json");
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let dir = tempfile::tempdir().unwrap();
            let (store, _) = ServerStore::open(
                dir.path().join("test.db"),
                cashpilot_store_server::OpenOptions {
                    allow_ephemeral_key: true,
                    ..Default::default()
                },
            )
            .unwrap();
            let enc = store
                .fernet()
                .encrypt_value(r#"{"image":"x","env":{}}"#)
                .unwrap();
            store.with_connection(|c| {
                for w in case["workers"].as_array().unwrap() {
                    c.execute(
                        "INSERT INTO workers(id,name,url,client_id,containers,system_info) VALUES(?1,?2,'http://127.0.0.1:1',?3,?4,?5)",
                        params![
                            w["id"].as_i64().unwrap(),
                            w["name"].as_str().unwrap(),
                            format!("c{}", w["id"].as_i64().unwrap()),
                            w["containers"].to_string(),
                            w["system_info"].to_string(),
                        ],
                    )
                    .unwrap();
                }
                c.execute(
                    "INSERT INTO deployments(slug,container_id,spec_encrypted,status) VALUES('honeygain','aaaaaaaaaaaa',?,'running')",
                    [&enc],
                )
                .unwrap();
                for sw in case["specs"].as_array().unwrap() {
                    c.execute(
                        "INSERT INTO deployment_specs(slug,worker_id,spec_encrypted) VALUES('honeygain',?,?)",
                        params![sw.as_i64().unwrap(), &enc],
                    )
                    .unwrap();
                }
            });
            let remove_wid = case["remove_worker_id"].as_i64().unwrap();
            store
                .with_connection_mut(|c| -> rusqlite::Result<()> {
                    let tx =
                        c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    forget_deployment(&store, &tx, remove_wid, "honeygain")?;
                    tx.commit()
                })
                .unwrap();
            let (fleet_kept, specs_left, tomb) = store.with_connection(|c| {
                let f: i64 = c
                    .query_row("SELECT count(*) FROM deployments WHERE slug='honeygain'", [], |r| r.get(0))
                    .unwrap();
                let mut st = c
                    .prepare("SELECT worker_id FROM deployment_specs WHERE slug='honeygain' ORDER BY worker_id")
                    .unwrap();
                let s: Vec<i64> = st.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
                let t: i64 = c
                    .query_row("SELECT count(*) FROM config WHERE key='_removed_deployment:honeygain'", [], |r| r.get(0))
                    .unwrap();
                (f == 1, s, t == 1)
            });
            assert_eq!(
                fleet_kept,
                case["expected"]["fleet_row_kept"].as_bool().unwrap(),
                "case {name} fleet_row_kept"
            );
            let exp_specs: Vec<i64> = case["expected"]["remaining_spec_workers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_i64().unwrap())
                .collect();
            assert_eq!(specs_left, exp_specs, "case {name} remaining_spec_workers");
            assert_eq!(
                tomb,
                case["expected"]["tombstone_written"].as_bool().unwrap(),
                "case {name} tombstone_written"
            );
        }
    }

    #[test]
    fn removal_keeps_shared_row_when_other_box_report_has_nan() {
        for (label, other_containers, other_info) in [
            (
                "other box docker_available false with NaN",
                "[]",
                r#"{"docker_available":false,"cpu_temp":NaN}"#,
            ),
            (
                "other box lists service alongside NaN",
                r#"[{"slug":"honeygain","status":"running","cpu":NaN}]"#,
                r#"{"docker_available":true}"#,
            ),
        ] {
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
                .with_connection_mut(|c| -> rusqlite::Result<()> {
                    c.execute(
                        "INSERT INTO workers(id,name,client_id,url,status,containers,system_info) \
                         VALUES (1,'box-a','cid-a','http://10.0.0.1:8080','online','[]','{\"docker_available\":true}')",
                        [],
                    )?;
                    c.execute(
                        "INSERT INTO workers(id,name,client_id,url,status,containers,system_info) \
                         VALUES (2,'box-b','cid-b','http://10.0.0.2:8080','offline',?1,?2)",
                        params![other_containers, other_info],
                    )?;
                    c.execute(
                        "INSERT INTO deployments(slug,container_id,status,deployed_at) \
                         VALUES ('honeygain','','running','2026-01-01 00:00:00')",
                        [],
                    )?;
                    c.execute(
                        "INSERT INTO deployment_specs(slug,worker_id,spec_encrypted,deployed_at) \
                         VALUES ('honeygain',1,'','2026-01-01 00:00:00')",
                        [],
                    )?;
                    let tx =
                        c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    forget_deployment(&store, &tx, 1, "honeygain")?;
                    tx.commit()
                })
                .unwrap();
            let (fleet_rows, removed_rows): (i64, i64) = store.with_connection(|c| {
                let f = c
                    .query_row(
                        "SELECT count(*) FROM deployments WHERE slug='honeygain'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                let t = c
                    .query_row(
                        "SELECT count(*) FROM config WHERE key='_removed_deployment:honeygain'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                (f, t)
            });
            assert_eq!(fleet_rows, 1, "{label}: shared row must be kept");
            assert_eq!(removed_rows, 0, "{label}: tombstone must not be written");
        }
    }
}
