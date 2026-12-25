//! 3.x oracle replay tests for heartbeat device-identity reconciliation.
//!
//! Runs 40 randomized scenarios (857 heartbeats) from `fg0.json.gz`, where
//! deployment records change without calling `forget_checked_copies`, proving
//! the record-fingerprint cache key in `identity_reconcile.rs`.

use std::{fs::File, io::Read, sync::Arc};

use cashpilot_server::identity_reconcile::Reconciler;
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::Utc;
use flate2::read::GzDecoder;
use serde_json::{Value, json};

fn open_store() -> (tempfile::TempDir, Arc<ServerStore>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        },
    )
    .expect("open store");
    (dir, Arc::new(store))
}

fn dump_identities(store: &ServerStore) -> Value {
    let mut rows: Vec<Vec<String>> = store.with_connection(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT slug, instance, name, value_encrypted, status \
                 FROM device_identities WHERE worker_id = 1",
            )
            .unwrap();
        stmt.query_map([], |r| {
            let enc: String = r.get(3)?;
            let plain = store.fernet().decrypt_value(&enc).unwrap_or_default();
            Ok(vec![r.get(0)?, r.get(1)?, r.get(2)?, plain, r.get(4)?])
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    });
    rows.sort();
    json!(rows)
}

async fn run_replay(name: &str) {
    let path = format!(
        "{}/tests/fixtures/heartbeat_replay/{name}.json.gz",
        env!("CARGO_MANIFEST_DIR")
    );
    let file = File::open(&path).expect("open replay fixture");
    let mut decoder = GzDecoder::new(file);
    let mut raw = String::new();
    decoder
        .read_to_string(&mut raw)
        .expect("decompress fixture");
    let scenarios: Vec<Vec<Value>> = serde_json::from_str(&raw).expect("parse replay fixture");

    let mut bad = 0usize;
    for (si, ops) in scenarios.iter().enumerate() {
        let (_dir, store) = open_store();
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO workers(id, client_id, name) VALUES(1, 'cid', 'box')",
                    [],
                )
            })
            .unwrap();
        let mut rec = Reconciler::new();
        let ex = |q: &str, p: &[&dyn rusqlite::ToSql]| {
            store.with_connection(|c| c.execute(q, p)).unwrap();
        };
        let enc = |v: &str| store.fernet().encrypt_value(v).unwrap();
        for (oi, op) in ops.iter().enumerate() {
            let slug = op["slug"].as_str().unwrap_or("");
            match op["op"].as_str().unwrap() {
                "age" => {
                    let delta = format!("-{} seconds", op["secs"]);
                    ex(
                        "UPDATE device_identities \
                         SET first_seen = datetime(first_seen, ?1), \
                             last_seen = datetime(last_seen, ?1), \
                             retired_at = datetime(retired_at, ?1)",
                        &[&delta],
                    );
                    ex(
                        "UPDATE deployment_specs SET deployed_at = datetime(deployed_at, ?1)",
                        &[&delta],
                    );
                }
                "spec" => {
                    let prior = (!op["prior"].is_null()).then(|| enc(&op["prior"].to_string()));
                    ex(
                        "INSERT OR REPLACE INTO deployment_specs \
                         (slug, worker_id, spec_encrypted, prior_spec_encrypted) \
                         VALUES (?1, 1, ?2, ?3)",
                        &[&slug, &enc(&op["spec"].to_string()), &prior],
                    );
                }
                "nospec" => ex("DELETE FROM deployment_specs WHERE slug = ?1", &[&slug]),
                "clear" => ex(
                    "DELETE FROM device_identities \
                     WHERE slug = ?1 AND instance = ?2 AND status = 'active'",
                    &[&slug, &op["instance"].as_str().unwrap()],
                ),
                "row" => {
                    let inst = op["instance"].as_str().unwrap();
                    ex(
                        "UPDATE device_identities SET status = 'retired' \
                         WHERE slug = ?1 AND instance = ?2 AND status = 'active'",
                        &[&slug, &inst],
                    );
                    for (k, v) in op["env"].as_object().unwrap() {
                        ex(
                            "INSERT INTO device_identities \
                             (slug, worker_id, instance, name, value_encrypted) \
                             VALUES (?1, 1, ?2, ?3, ?4)",
                            &[&slug, &inst, k, &enc(v.as_str().unwrap())],
                        );
                    }
                }
                "copy" => {
                    let pid = op["proxy_id"].as_i64().unwrap();
                    ex(
                        "DELETE FROM proxied_copies WHERE slug = ?1 AND proxy_id = ?2",
                        &[&slug, &pid],
                    );
                    if op["present"] == true {
                        ex(
                            "INSERT INTO proxied_copies \
                             (proxy_id, worker_id, slug, rename_pending) \
                             VALUES (?1, 1, ?2, ?3)",
                            &[&pid, &slug, &op["rename"].as_i64().unwrap()],
                        );
                    }
                }
                "restart" => rec = Reconciler::new(),
                "hb" => {
                    rec.reconcile_heartbeat(
                        &store,
                        Some("fixture-fleet-key"),
                        1,
                        op["containers"].as_array().unwrap(),
                        &op["info"],
                        Utc::now(),
                    )
                    .await;
                    let got = dump_identities(&store);
                    if got != op["expect"] {
                        bad += 1;
                        if bad <= 3 {
                            eprintln!(
                                "DIFF {name} scenario {si} op {oi}\n  got:    {got}\n  expect: {}",
                                op["expect"]
                            );
                        }
                        break;
                    }
                }
                other => panic!("unexpected replay op: {other}"),
            }
        }
    }
    assert_eq!(bad, 0, "replay {name} had {bad} mismatched scenarios");
}

#[tokio::test]
async fn identity_replay_fg0_matches_3x_oracle_without_forget_hook() {
    run_replay("fg0").await;
}
