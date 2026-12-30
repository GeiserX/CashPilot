//! Puts what a worker just confirmed into the report the server holds for it.
//!
//! Every page reads that report, and the worker sends a new one once a minute. So a page
//! that reads right after a Stop or a deploy would show the old state until then. Only a
//! confirmed answer is written here; the next report replaces the whole of it.
use super::*;
use rusqlite::{OptionalExtension, TransactionBehavior, params};

/// The copy an action named: a container of the worker, or the one behind a proxy.
#[derive(Clone, Copy)]
pub(crate) enum Which {
    Direct(i64),
    Proxied(i64),
}

/// What Docker measured or recorded for the state before the action.
const OF_OLD_STATE: &[&str] = &["finished_at", "exit_code"];
/// What a worker read from the container a redeploy replaced.
const OF_OLD_CONTAINER: &[&str] = &[
    "recorded_container",
    "identity_digest",
    "recovery_skipped",
    "recovery_skipped_wire",
];
const MEASURED: &[&str] = &["cpu_percent", "memory_mb", "net_rx_bytes", "net_tx_bytes"];

impl Which {
    fn is(self, row: &Value, slug: &str) -> bool {
        match self {
            // A container started outside CashPilot shares the slug, never the command.
            Which::Direct(n) => {
                row["slug"] == slug
                    && row["deployed_by"] != "external"
                    && row["instance"].as_i64().unwrap_or(1).max(1) == n
            }
            Which::Proxied(pid) => {
                row["proxy_id"] == pid
                    && row
                        .as_object()
                        .is_some_and(|r| crate::placement::container_slug(r) == slug)
            }
        }
    }
}

fn set_state(row: &mut Value, copy: Which, status: &str) {
    let Some(row) = row.as_object_mut() else {
        return;
    };
    row.insert("status".into(), json!(status));
    for key in OF_OLD_STATE {
        row.remove(*key);
    }
    for key in MEASURED {
        if let Some(value) = row.get_mut(*key) {
            *value = Value::Null;
        }
    }
    match copy {
        // The worker refuses to start a copy its guard holds, so a started one is not held.
        Which::Direct(_) if status == "running" => {
            row.remove("held");
            row.remove("held_reason");
        }
        // The next report says when it ended. Until then, the end is this Stop.
        Which::Direct(_) => {
            let now = chrono::Utc::now().to_rfc3339();
            row.insert("finished_at".into(), json!(now));
        }
        // Behind a proxy, `held` is the worker's own mark of a Stop.
        Which::Proxied(_) => {
            row.insert("held".into(), json!(status == "exited"));
        }
    }
}

/// Edit the stored list `copy` belongs to. A list the worker never sent stays unsent:
/// other code reads its absence as "this worker cannot say".
fn edit(store: &ServerStore, worker_id: i64, copy: Which, change: impl FnOnce(&mut Vec<Value>)) {
    let saved = store.with_connection_mut(|conn| -> rusqlite::Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let column = match copy {
            Which::Direct(_) => "containers",
            Which::Proxied(_) => "system_info",
        };
        let raw: Option<Option<String>> = tx
            .query_row(
                &format!("SELECT {column} FROM workers WHERE id = ?1"),
                [worker_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(mut report) = raw
            .flatten()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        else {
            return Ok(());
        };
        let list = match copy {
            Which::Direct(_) => report.as_array_mut(),
            Which::Proxied(_) => report.get_mut("proxied").and_then(Value::as_array_mut),
        };
        let Some(list) = list else {
            return Ok(());
        };
        change(list);
        tx.execute(
            &format!("UPDATE workers SET {column} = ?1 WHERE id = ?2"),
            params![report.to_string(), worker_id],
        )?;
        tx.commit()
    });
    if let Err(err) = saved {
        eprintln!("Could not note a confirmed action on worker {worker_id}: {err}");
    }
}

/// The worker confirmed a start, stop or restart of this copy.
pub(crate) fn confirmed(
    store: &ServerStore,
    worker_id: i64,
    slug: &str,
    copy: Which,
    command: &str,
) {
    let status = if command == "stop" {
        "exited"
    } else {
        "running"
    };
    edit(store, worker_id, copy, |rows| {
        for row in rows.iter_mut().filter(|row| copy.is(row, slug)) {
            // Docker's stop leaves a container that never ran as it was.
            if status == "exited" && row["status"] == "created" {
                continue;
            }
            set_state(row, copy, status);
        }
    });
}

/// The worker confirmed a deploy: it answers only once the new container started.
/// A direct copy keeps nothing the old container reported (its image, its settings).
pub(super) fn deployed(
    store: &ServerStore,
    worker_id: i64,
    slug: &str,
    copy: Which,
    image: &str,
    answer: &Value,
) {
    let id: String = text(&answer["container_id"]).chars().take(12).collect();
    edit(store, worker_id, copy, |rows| match copy {
        Which::Direct(n) => {
            rows.retain(|row| !copy.is(row, slug));
            let suffix = if n > 1 {
                format!("-{n}")
            } else {
                String::new()
            };
            rows.push(json!({
                "slug": slug, "name": format!("cashpilot-{slug}{suffix}"), "status": "running",
                "image": image, "container_id": id, "instance": n, "deployed_by": "worker",
                "cpu_percent": null, "memory_mb": null,
            }));
        }
        Which::Proxied(pid) => {
            if !rows.iter().any(|row| copy.is(row, slug)) {
                rows.push(json!({
                    "slug": slug, "name": format!("cashpilot-{slug}-p{pid}"), "proxy_id": pid,
                    "routed": true, "held": false,
                }));
            }
            for row in rows.iter_mut().filter(|row| copy.is(row, slug)) {
                set_state(row, copy, "running");
                row["image"] = json!(image);
                row["container_id"] = json!(id);
                for key in OF_OLD_CONTAINER {
                    row.as_object_mut().map(|row| row.remove(*key));
                }
            }
        }
    });
}

/// The worker confirmed that this copy is gone.
pub(super) fn removed(store: &ServerStore, worker_id: i64, slug: &str, copy: Which) {
    edit(store, worker_id, copy, |rows| {
        rows.retain(|row| !copy.is(row, slug));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(containers: Value, info: Value) -> (tempfile::TempDir, ServerStore) {
        let dir = tempfile::tempdir().unwrap();
        let options = cashpilot_store_server::OpenOptions::default();
        let (store, _) = ServerStore::open(dir.path(), options).unwrap();
        store.with_connection(|c| {
            c.execute(
                "INSERT INTO workers (id, client_id, name, containers, system_info) VALUES (1, 'nas', 'nas', ?1, ?2)",
                params![containers.to_string(), info.to_string()],
            )
            .unwrap()
        });
        (dir, store)
    }

    fn read(store: &ServerStore) -> (Value, Value) {
        let w = load_worker(store, 1).unwrap();
        (
            serde_json::from_str(&w.containers_raw).unwrap(),
            w.system_info["proxied"].clone(),
        )
    }

    #[test]
    fn a_copy_behind_a_proxy_changes_alone_and_carries_the_stop_mark() {
        let copy = |pid: i64| json!({"slug":"earnfm","proxy_id":pid,"routed":pid == 3,"status":"running","held":false,"exit_ip":"203.0.113.9"});
        let direct = json!([{"slug":"earnfm","status":"running"}]);
        let (_dir, store) = store(direct.clone(), json!({"proxied":[copy(3), copy(4)]}));
        confirmed(&store, 1, "earnfm", Which::Proxied(3), "stop");
        let (containers, proxied) = read(&store);
        assert_eq!(containers, direct);
        assert_eq!(proxied[0]["status"], "exited");
        assert_eq!(proxied[0]["held"], true);
        assert_eq!(proxied[0]["exit_ip"], "203.0.113.9");
        assert_eq!(proxied[1], copy(4));
        confirmed(&store, 1, "earnfm", Which::Proxied(3), "start");
        assert_eq!(read(&store).1[0], copy(3));

        let answer = json!({"container_id":"0123456789abcdef"});
        store.with_connection(|c| {
            let mut old = copy(3);
            for key in OF_OLD_CONTAINER {
                old[*key] = json!("old");
            }
            let info = json!({"proxied":[old, copy(4)]}).to_string();
            c.execute("UPDATE workers SET system_info = ?1", [info])
                .unwrap()
        });
        deployed(&store, 1, "earnfm", Which::Proxied(3), "e/c:2", &answer);
        let again = &read(&store).1[0];
        assert_eq!(again["image"], "e/c:2");
        assert_eq!(again["exit_ip"], "203.0.113.9");
        for key in OF_OLD_CONTAINER {
            assert!(again.get(key).is_none(), "{key}");
        }

        deployed(&store, 1, "repocket", Which::Proxied(3), "r/c:1", &answer);
        let added = &read(&store).1[2];
        assert_eq!(added["routed"], true);
        assert_eq!(added["status"], "running");
        assert_eq!(added["container_id"], "0123456789ab");
    }

    #[test]
    fn a_redeploy_drops_what_the_old_container_reported() {
        let old = json!([
            {"slug":"earnfm","status":"exited","instance":1,"deployed_by":"worker","held":"no fence",
             "finished_at":"2026-01-01T00:00:00Z","exit_code":1,"shape":{"image":"old"},"image":"old"},
            {"slug":"earnfm","status":"exited","instance":2,"deployed_by":"worker"},
            {"slug":"honeygain","status":"running"}
        ]);
        let (_dir, store) = store(old.clone(), json!({}));
        let answer = json!({"container_id":"abc"});
        deployed(&store, 1, "earnfm", Which::Direct(1), "new:2", &answer);
        let rows = read(&store).0;
        assert_eq!(rows.as_array().unwrap().len(), 3);
        assert_eq!((&rows[0], &rows[1]), (&old[1], &old[2]));
        assert_eq!(rows[2]["image"], "new:2");
        assert_eq!(rows[2]["status"], "running");
        for key in ["held", "finished_at", "exit_code", "shape"] {
            assert!(rows[2].get(key).is_none(), "{key}");
        }
        removed(&store, 1, "earnfm", Which::Direct(2));
        assert_eq!(read(&store).0.as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_stop_leaves_a_container_that_never_ran_as_created() {
        let created = json!([{"slug":"earnfm","status":"created"}]);
        let (_dir, store) = store(created.clone(), json!({}));
        confirmed(&store, 1, "earnfm", Which::Direct(1), "stop");
        assert_eq!(read(&store).0, created);
    }

    #[test]
    fn a_list_the_worker_never_sent_is_not_made_up() {
        let (_dir, store) = store(json!([]), json!({}));
        let answer = json!({"container_id":"abc"});
        deployed(&store, 1, "earnfm", Which::Proxied(3), "i:1", &answer);
        assert_eq!(read(&store).1, Value::Null);
    }
}
