//! Startup steps `WarmSessionEpochs` (`app/main.py:_warm_session_epochs`) and
//! `BackfillIdentities` (`app/main.py:_backfill_identities`).

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_catalog::Catalog;
use rusqlite::params;
use serde_json::Value;

use crate::ServerJobs;

/// Extract catalog identity env keys (`per_device: true` or `identifier: true`, excluding `secret: true`).
pub fn catalog_identity_keys(catalog: &Catalog) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for svc in catalog.services() {
        let Some(env) = svc
            .data()
            .get("docker")
            .and_then(|d| d.get("env"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        let mut keys = Vec::new();
        for var in env.iter().filter_map(Value::as_object) {
            if var.get("secret") == Some(&Value::Bool(true)) {
                continue;
            }
            if (var.get("per_device") == Some(&Value::Bool(true))
                || var.get("identifier") == Some(&Value::Bool(true)))
                && let Some(k) = var
                    .get("key")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                && !keys.iter().any(|existing: &String| existing == k)
            {
                keys.push(k.to_owned());
            }
        }
        if !keys.is_empty() {
            out.insert(svc.slug().to_owned(), keys);
        }
    }
    out
}

/// Startup step `WarmSessionEpochs` (`app/main.py:_warm_session_epochs`).
///
/// Merges `users.password_changed_at` and `session_revocations.revoked_before`, taking
/// `max(password_changed_at, revoked_before)` per user, so password changes and
/// delete/demote revocations survive restarts.
pub fn warm_session_epochs(jobs: &ServerJobs) -> Result<BTreeMap<i64, f64>, String> {
    let epochs = jobs
        .store
        .with_connection(|conn| -> rusqlite::Result<BTreeMap<i64, f64>> {
            let mut map: BTreeMap<i64, f64> = BTreeMap::new();
            let mut u_stmt = conn.prepare(
                "SELECT id, password_changed_at FROM users WHERE password_changed_at IS NOT NULL",
            )?;
            let u_rows = u_stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))?;
            for row in u_rows {
                let (uid, changed) = row?;
                if changed > 0.0 {
                    map.insert(uid, changed);
                }
            }
            let has_revocations: i64 = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_revocations')",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if has_revocations == 1 {
                let mut r_stmt = conn.prepare(
                    "SELECT user_id, revoked_before FROM session_revocations WHERE revoked_before IS NOT NULL",
                )?;
                let r_rows =
                    r_stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))?;
                for row in r_rows {
                    let (uid, revoked) = row?;
                    if revoked > 0.0 {
                        map.entry(uid)
                            .and_modify(|cur| {
                                if revoked > *cur {
                                    *cur = revoked;
                                }
                            })
                            .or_insert(revoked);
                    }
                }
            }
            Ok(map)
        })
        .map_err(|e| e.to_string())?;

    if let Ok(mut g) = jobs.session_epochs.lock() {
        *g = epochs.clone();
    }
    if let Some(sink) = jobs.session_epoch_sink.get() {
        for (&uid, &ts) in &epochs {
            sink(uid, ts);
        }
    }
    Ok(epochs)
}

/// Startup step `BackfillIdentities` (`app/main.py:_backfill_identities`).
///
/// Best-effort at boot: for each `deployment_specs` record whose own copy has no active
/// `device_identities` row yet, inserts active ledger rows for the service's catalog
/// identity keys. Idempotent: existing active rows are never overwritten.
pub fn backfill_identities(jobs: &ServerJobs) -> usize {
    let id_keys = catalog_identity_keys(&jobs.catalog);
    if id_keys.is_empty() {
        return 0;
    }

    let specs: Vec<(String, i64, String)> = match jobs.store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT slug, worker_id, spec_encrypted FROM deployment_specs WHERE worker_id IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    }) {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!("Could not read deployment_specs for identity backfill: {err}");
            return 0;
        }
    };

    let active_instances: BTreeSet<(String, i64, String)> = match jobs.store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT slug, worker_id, instance FROM device_identities WHERE status = 'active' AND worker_id IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>()
    }) {
        Ok(set) => set,
        Err(err) => {
            eprintln!("Could not read active device_identities for backfill: {err}");
            return 0;
        }
    };

    let mut inserted = 0usize;
    for (slug, worker_id, enc) in specs {
        let Some(keys) = id_keys.get(&slug) else {
            continue;
        };
        let Ok(plain) = jobs.store.fernet().decrypt_value(&enc) else {
            continue;
        };
        let Ok(spec) = serde_json::from_str::<Value>(&plain) else {
            continue;
        };
        let Some(env) = spec.get("env").and_then(Value::as_object) else {
            continue;
        };
        let instance = spec
            .get("instance")
            .and_then(Value::as_i64)
            .filter(|&n| n >= 1)
            .unwrap_or(1)
            .to_string();
        if active_instances.contains(&(slug.clone(), worker_id, instance.clone())) {
            continue;
        }
        for key in keys {
            let Some(val) = env
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Ok(ct) = jobs.store.fernet().encrypt_value(val) else {
                continue;
            };
            let ok = jobs
                .store
                .with_connection(|conn| {
                    conn.execute(
                        "INSERT INTO device_identities
                         (slug, worker_id, instance, kind, name, value_encrypted, source, status)
                         VALUES (?1, ?2, ?3, 'env', ?4, ?5, 'deploy', 'active')",
                        params![slug, worker_id, instance, key, ct],
                    )
                })
                .is_ok();
            if ok {
                inserted += 1;
            }
        }
    }
    inserted
}
