//! Device identity ledger reconciliation on worker heartbeats.
//!
//! Port of `app/main.py:_settle_pending_identities` (`:7287`),
//! `_reconcile_running_identities` (`:7360`), `_reconcile_proxied_identities` (`:7447`),
//! `_retire_dropped_copies` (`:7517`), and their heartbeat call (`:15383-15400`).
//!
//! Shares all digest proof, copy-env derivation, and completeness helpers with
//! `cashpilot_server_jobs::identity_proof` (also used by `startup_sync`).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex},
};

use cashpilot_server_jobs::identity_proof::{
    IDENTITY_VALUE_MAX, PENDING_COPY_PREFIX, PENDING_IDENTITY_SECONDS, catalog_identity_keys,
    copy_number_from_container, derive_copy_env, digest_proves, extract_copy_digests_from_slice,
    heartbeat_complete, ledger_containers, listed_copies, pending_copy_number, route_of,
    spec_copies, spec_copy_number, spec_env_map,
};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use sha2::{Digest, Sha256};

type RecordFingerprint = [u8; 32];
type CheckedKey = (String, i64, String, String, RecordFingerprint);

#[derive(Default)]
struct Cache {
    /// `(slug, copy, container_id, digest, record_fingerprint)` already verified per worker.
    checked: HashMap<i64, HashSet<CheckedKey>>,
    /// `(slug, copy)` listed with a digest on the last complete heartbeat (`_IDENTITIES_LISTED`).
    listed: HashMap<i64, HashSet<(String, i64)>>,
    /// `(slug, proxy_id, container_id, digest, record_fingerprint)` already verified per worker.
    proxied_checked: HashMap<i64, HashSet<CheckedKey>>,
}

fn spec_fingerprint(raw: Option<&(String, Option<String>)>) -> RecordFingerprint {
    let Some((spec_enc, prior_enc)) = raw else {
        return [0u8; 32];
    };
    let mut h = Sha256::new();
    h.update((spec_enc.len() as u64).to_le_bytes());
    h.update(spec_enc.as_bytes());
    if let Some(p) = prior_enc {
        h.update([1u8]);
        h.update((p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
    } else {
        h.update([0u8]);
    }
    h.finalize().into()
}

/// Process-wide in-memory cache and per-worker serializer for heartbeat identity reconciliation.
#[derive(Clone, Default)]
pub struct Reconciler {
    cache: Arc<Mutex<Cache>>,
    worker_locks: Arc<Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>>,
}

impl Reconciler {
    pub fn new() -> Self {
        Self::default()
    }

    fn worker_lock(&self, worker_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.worker_locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(worker_id)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// Forget cached checked copies for `(worker_id, slug)` after a record change
    /// (`app/main.py:_forget_checked_copies`).
    pub fn forget_checked_copies(&self, worker_id: i64, slug: &str) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(set) = cache.checked.get_mut(&worker_id) {
            set.retain(|k| k.0 != slug);
        }
        if let Some(set) = cache.proxied_checked.get_mut(&worker_id) {
            set.retain(|k| k.0 != slug);
        }
    }

    /// Run all four identity reconciliation steps for one accepted heartbeat
    /// (`app/main.py:15383-15400`). Never rejects a heartbeat and logs no private data.
    pub async fn reconcile_heartbeat(
        &self,
        store: &ServerStore,
        fleet_key: Option<&str>,
        worker_id: i64,
        containers: &[Value],
        info: &Value,
        now: DateTime<Utc>,
    ) {
        let lock = self.worker_lock(worker_id);
        let _guard = lock.lock().await;

        let complete = heartbeat_complete(containers, info);
        let deadline = info
            .get("features")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("deploy_deadline")));
        let ledger = ledger_containers(containers, info);

        // Collect all slugs with digests across running and proxied entries so we read
        // deployment records by primary key `(slug, worker_id)` at most once per heartbeat.
        let mut needed_slugs: BTreeSet<String> = BTreeSet::new();
        for entry in &ledger {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            if let Some(slug) = obj.get("slug").and_then(Value::as_str)
                && copy_number_from_container(entry).is_some_and(|n| n >= 1)
                && obj
                    .get("identity_digest")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            {
                needed_slugs.insert(slug.to_owned());
            }
        }
        if let Some(entries) = info.get("proxied").and_then(Value::as_array) {
            for e in entries {
                let Some(obj) = e.as_object() else {
                    continue;
                };
                if obj.get("routed") != Some(&Value::Bool(true))
                    && let Some(slug) = obj.get("slug").and_then(Value::as_str)
                    && obj.get("proxy_id").and_then(Value::as_i64).is_some()
                    && obj
                        .get("identity_digest")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                {
                    needed_slugs.insert(slug.to_owned());
                }
            }
        }

        let raw_specs = if needed_slugs.is_empty() {
            Ok(HashMap::new())
        } else {
            load_worker_specs_batch(store, worker_id, &needed_slugs)
        };
        let (specs_loaded, raw_specs) = match raw_specs {
            Ok(map) => (true, map),
            Err(_) => (false, HashMap::new()),
        };

        if let Err(err) = self.reconcile_running_identities(
            store,
            fleet_key,
            worker_id,
            &ledger,
            complete,
            deadline,
            specs_loaded,
            &raw_specs,
            now,
        ) {
            eprintln!("Could not check the device ids of worker {worker_id}: {err}");
        }
        if let Err(err) = self
            .reconcile_proxied_identities(
                store,
                fleet_key,
                worker_id,
                info,
                specs_loaded,
                &raw_specs,
                now,
            )
            .await
        {
            eprintln!("Could not check the proxied device ids of worker {worker_id}: {err}");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn reconcile_running_identities(
        &self,
        store: &ServerStore,
        fleet_key: Option<&str>,
        worker_id: i64,
        containers: &[Value],
        complete: bool,
        deadline: bool,
        specs_loaded: bool,
        raw_specs: &HashMap<String, (String, Option<String>)>,
        now: DateTime<Utc>,
    ) -> Result<(), &'static str> {
        self.settle_pending_identities(
            store, fleet_key, worker_id, containers, complete, deadline, now,
        );

        let mut listed: HashSet<CheckedKey> = HashSet::new();
        let mut present: HashSet<(String, i64)> = HashSet::new();
        for entry in containers {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let Some(slug) = obj.get("slug").and_then(Value::as_str) else {
                continue;
            };
            let Some(n) = copy_number_from_container(entry).filter(|&n| n >= 1) else {
                continue;
            };
            present.insert((slug.to_owned(), n));
            if let Some(digest) = obj
                .get("identity_digest")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let cid = obj
                    .get("container_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let fp = spec_fingerprint(raw_specs.get(slug));
                listed.insert((slug.to_owned(), n, cid, digest.to_owned(), fp));
            }
        }

        let copies: HashSet<(String, i64)> = listed
            .iter()
            .map(|(s, n, _, _, _)| (s.clone(), *n))
            .collect();

        // Read initial active extra copies outside the shared cache mutex.
        let need_initial_extra = complete
            && !self
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .listed
                .contains_key(&worker_id);
        let initial_extra = if need_initial_extra {
            Some(active_extra_copies(store, worker_id))
        } else {
            None
        };

        let (unchecked, gone) = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            let checked = cache.checked.entry(worker_id).or_default();
            checked.retain(|k| listed.contains(k));
            let unchecked: Vec<CheckedKey> = listed.difference(checked).cloned().collect();

            let previous = if !complete {
                if let Some(prev) = cache.listed.get_mut(&worker_id) {
                    prev.extend(copies.iter().cloned());
                }
                HashSet::new()
            } else if let Some(prev) = cache.listed.get(&worker_id).cloned() {
                cache.listed.insert(worker_id, copies);
                prev
            } else if let Some(Ok(extra)) = initial_extra {
                cache.listed.insert(worker_id, copies);
                extra
            } else {
                // Failed first read: do not store `copies` so a dropped copy is retried next beat.
                HashSet::new()
            };
            let gone: HashSet<(String, i64)> = previous.difference(&present).cloned().collect();
            (unchecked, gone)
        };

        let mut gone_slugs: BTreeSet<String> = BTreeSet::new();
        for (slug, n) in &gone {
            if *n > 1 {
                gone_slugs.insert(slug.clone());
            }
        }
        for slug in gone_slugs {
            let dropped: BTreeSet<i64> = gone
                .iter()
                .filter(|(s, n)| s == &slug && *n > 1)
                .map(|(_, n)| *n)
                .collect();
            if !retire_dropped_copies(store, &slug, worker_id, &dropped, now) {
                let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                let entry = cache.listed.entry(worker_id).or_default();
                for n in dropped {
                    entry.insert((slug.clone(), n));
                }
            }
        }

        let mut fresh: BTreeMap<String, Vec<CheckedKey>> = BTreeMap::new();
        for key in unchecked {
            fresh.entry(key.0.clone()).or_default().push(key);
        }

        let catalog = crate::live_routes::load_catalog();
        let id_keys_map = catalog_identity_keys(catalog);

        for (slug, keys) in fresh {
            let copy_digests = extract_copy_digests_from_slice(containers, &slug);
            let digests: BTreeMap<i64, String> = copy_digests
                .into_iter()
                .filter(|(n, _)| keys.iter().any(|k| k.1 == *n))
                .collect();
            let keys: Vec<CheckedKey> = keys
                .into_iter()
                .filter(|k| digests.contains_key(&k.1))
                .collect();
            if digests.is_empty() {
                continue;
            }
            let Some(id_keys) = id_keys_map.get(&slug) else {
                let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                cache.checked.entry(worker_id).or_default().extend(keys);
                continue;
            };
            let Some(svc) = catalog.get(&slug) else {
                let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                cache.checked.entry(worker_id).or_default().extend(keys);
                continue;
            };
            let digest_keys = identity_digest_keys(store, worker_id, fleet_key);
            let Ok((have, stale)) =
                standing_rows(store, &slug, worker_id, id_keys, &digests, &digest_keys)
            else {
                continue;
            };
            if digests.keys().all(|n| have.contains(&n.to_string())) {
                let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                cache.checked.entry(worker_id).or_default().extend(keys);
                continue;
            }
            if !specs_loaded {
                continue;
            }
            let (spec_opt, prior_opt) = decode_raw_specs(store, raw_specs.get(&slug));
            if let Some(spec) = spec_opt {
                let docker_conf = svc.data().get("docker").unwrap_or(&Value::Null);
                let ok = record_unrecorded_copies(
                    store,
                    &slug,
                    worker_id,
                    id_keys,
                    docker_conf,
                    &spec,
                    prior_opt.as_ref(),
                    &digests,
                    &have,
                    &stale,
                    &digest_keys,
                    now,
                );
                if !ok {
                    continue;
                }
            }
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.checked.entry(worker_id).or_default().extend(keys);
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn settle_pending_identities(
        &self,
        store: &ServerStore,
        fleet_key: Option<&str>,
        worker_id: i64,
        containers: &[Value],
        complete: bool,
        deadline: bool,
        now: DateTime<Utc>,
    ) {
        let Ok(pending) = load_pending_identities(store, worker_id, now) else {
            eprintln!("Could not read unconfirmed device ids on worker {worker_id}");
            return;
        };
        if pending.is_empty() {
            return;
        }
        let catalog = crate::live_routes::load_catalog();
        let id_keys_map = catalog_identity_keys(catalog);
        let keys = identity_digest_keys(store, worker_id, fleet_key);

        for entry in pending {
            let Some(id_keys) = id_keys_map.get(&entry.slug) else {
                continue;
            };
            let digests = extract_copy_digests_from_slice(containers, &entry.slug);
            let digest = digests.get(&entry.copy).map(String::as_str).unwrap_or("");
            let runs = digest_proves(id_keys, &entry.env, digest, &keys);
            let over = deadline && entry.age_secs >= PENDING_IDENTITY_SECONDS as f64;
            let mut expired = complete && over;
            if expired && !runs && listed_copies(containers, &entry.slug).contains(&entry.copy) {
                // Listed: retired only when the digest proves the ids the copy's active row records.
                let active =
                    active_identity_values(store, &entry.slug, worker_id).unwrap_or_default();
                expired = active
                    .get(&entry.copy.to_string())
                    .is_some_and(|active_env| digest_proves(id_keys, active_env, digest, &keys));
            }
            if runs || expired {
                if settle_one_pending_tx(
                    store,
                    &entry.slug,
                    worker_id,
                    &entry.instance,
                    entry.copy,
                    id_keys,
                    &entry.env,
                    runs,
                    over,
                    now,
                )
                .is_ok()
                {
                    self.forget_checked_copies(worker_id, &entry.slug);
                } else {
                    eprintln!("Could not settle unconfirmed device ids on worker {worker_id}");
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn reconcile_proxied_identities(
        &self,
        store: &ServerStore,
        fleet_key: Option<&str>,
        worker_id: i64,
        info: &Value,
        specs_loaded: bool,
        raw_specs: &HashMap<String, (String, Option<String>)>,
        now: DateTime<Utc>,
    ) -> Result<(), &'static str> {
        let mut listed: HashSet<CheckedKey> = HashSet::new();
        if let Some(entries) = info.get("proxied").and_then(Value::as_array) {
            for e in entries {
                let Some(obj) = e.as_object() else {
                    continue;
                };
                if obj.get("routed") == Some(&Value::Bool(true)) {
                    continue;
                }
                let Some(slug) = obj.get("slug").and_then(Value::as_str) else {
                    continue;
                };
                let Some(proxy_id) = obj.get("proxy_id").and_then(Value::as_i64) else {
                    continue;
                };
                let Some(digest) = obj
                    .get("identity_digest")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let cid = obj
                    .get("container_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let fp = spec_fingerprint(raw_specs.get(slug));
                listed.insert((slug.to_owned(), proxy_id, cid, digest.to_owned(), fp));
            }
        }

        if listed.is_empty() {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(checked) = cache.proxied_checked.get_mut(&worker_id) {
                checked.clear();
            }
            return Ok(());
        }
        if !specs_loaded {
            return Err("db_read");
        }

        let mut unchecked: Vec<CheckedKey> = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            let checked = cache.proxied_checked.entry(worker_id).or_default();
            checked.retain(|k| listed.contains(k));
            listed.difference(checked).cloned().collect()
        };
        if unchecked.is_empty() {
            return Ok(());
        }
        unchecked.sort();

        let recorded: HashSet<(i64, String)> = store
            .with_connection(|conn| -> rusqlite::Result<HashSet<(i64, String)>> {
                let mut stmt =
                    conn.prepare("SELECT proxy_id, slug FROM proxied_copies WHERE worker_id = ?1")?;
                let rows = stmt
                    .query_map([worker_id], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<HashSet<_>>>()?;
                Ok(rows)
            })
            .map_err(|_| "db_read")?;

        let catalog = crate::live_routes::load_catalog();
        let id_keys_map = catalog_identity_keys(catalog);
        let mut digest_keys: Option<Vec<String>> = None;

        for key in unchecked {
            let (slug, proxy_id, _, digest) = (&key.0, key.1, &key.2, &key.3);
            if !recorded.contains(&(proxy_id, slug.clone())) {
                continue;
            }
            let copy_mutex =
                cashpilot_server_jobs::fleet_state::proxied_copy_lock(proxy_id, worker_id, slug);
            let Ok(_copy_guard) = copy_mutex.try_lock_owned() else {
                continue;
            };

            let copy_row: Option<bool> = store
                .with_connection(|conn| {
                    conn.query_row(
                        "SELECT COALESCE(rename_pending, 0) FROM proxied_copies \
                         WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
                        params![proxy_id, worker_id, slug],
                        |r| Ok(r.get::<_, i64>(0)? != 0),
                    )
                    .optional()
                })
                .ok()
                .flatten();

            let inst = format!("p{proxy_id}");
            let already_active = active_identity_copies(store, slug, worker_id)
                .map(|s| s.contains(&inst))
                .unwrap_or(false);
            let Some(rename_pending) = copy_row else {
                let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                cache
                    .proxied_checked
                    .entry(worker_id)
                    .or_default()
                    .insert(key);
                continue;
            };
            if already_active {
                let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                cache
                    .proxied_checked
                    .entry(worker_id)
                    .or_default()
                    .insert(key);
                continue;
            }

            let (spec_opt, _) = decode_raw_specs(store, raw_specs.get(slug));
            let keys = digest_keys
                .get_or_insert_with(|| identity_digest_keys(store, worker_id, fleet_key));
            let ok = match (spec_opt, catalog.get(slug), id_keys_map.get(slug)) {
                (Some(spec), Some(svc), Some(id_keys))
                    if !rename_pending && route_of(&spec) != Some(proxy_id) =>
                {
                    let docker_conf = svc.data().get("docker").unwrap_or(&Value::Null);
                    let base_env = spec_env_map(&spec);
                    if let Some(env) = derive_copy_env(&base_env, docker_conf, &inst)
                        && digest_proves(id_keys, &env, digest, keys)
                    {
                        let mut values = BTreeMap::new();
                        values.insert(inst, env);
                        record_identities_tx(
                            store,
                            slug,
                            worker_id,
                            id_keys,
                            &values,
                            Some(&spec),
                            now,
                        )
                        .unwrap_or(false)
                    } else {
                        true
                    }
                }
                _ => true,
            };
            if ok {
                let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                cache
                    .proxied_checked
                    .entry(worker_id)
                    .or_default()
                    .insert(key);
            }
        }
        Ok(())
    }
}

struct PendingEntry {
    slug: String,
    instance: String,
    copy: i64,
    env: BTreeMap<String, String>,
    age_secs: f64,
}

fn sqlite_stamp(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%d %H:%M:%S").to_string()
}

fn parse_sqlite_ts(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|d| d.with_timezone(&Utc))
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|d| d.and_utc())
        })
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|d| d.and_utc())
        })
}

fn load_pending_identities(
    store: &ServerStore,
    worker_id: i64,
    now: DateTime<Utc>,
) -> rusqlite::Result<Vec<PendingEntry>> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT slug, instance, name, value_encrypted, last_seen \
             FROM device_identities \
             WHERE worker_id = ?1 AND kind = 'env' AND status = 'active' AND instance LIKE ?2",
        )?;
        let pattern = format!("{PENDING_COPY_PREFIX}%");
        let mut found: BTreeMap<(String, String), PendingEntry> = BTreeMap::new();
        let mut rows = stmt.query(params![worker_id, pattern])?;
        while let Some(r) = rows.next()? {
            let slug: String = r.get(0)?;
            let instance: String = r.get(1)?;
            let Some(copy) = pending_copy_number(&instance) else {
                continue;
            };
            let name: String = r.get(2)?;
            let enc: String = r.get(3)?;
            let last_seen: String = r.get(4)?;
            let plain = store.fernet().decrypt_value(&enc).unwrap_or_default();
            let age = parse_sqlite_ts(&last_seen)
                .map(|dt| (now - dt).num_milliseconds() as f64 / 1000.0)
                .unwrap_or(0.0);
            let entry = found
                .entry((slug.clone(), instance.clone()))
                .or_insert_with(|| PendingEntry {
                    slug,
                    instance,
                    copy,
                    env: BTreeMap::new(),
                    age_secs: 0.0,
                });
            entry.env.insert(name, plain);
            if age > entry.age_secs {
                entry.age_secs = age;
            }
        }
        Ok(found.into_values().collect())
    })
}

fn identity_digest_keys(
    store: &ServerStore,
    worker_id: i64,
    fleet_key: Option<&str>,
) -> Vec<String> {
    let mut keys = Vec::new();
    let own: Option<String> = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT api_key_enc FROM workers WHERE id = ?1",
                [worker_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
        })
        .ok()
        .flatten()
        .flatten()
        .filter(|s| !s.is_empty())
        .and_then(|enc| store.fernet().decrypt_value(&enc).ok())
        .filter(|s| !s.is_empty());
    if let Some(k) = own {
        keys.push(k);
    }
    if let Some(fk) = fleet_key.filter(|s| !s.is_empty())
        && !keys.iter().any(|k| k == fk)
    {
        keys.push(fk.to_owned());
    }
    keys
}

fn active_identity_values(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
) -> rusqlite::Result<BTreeMap<String, BTreeMap<String, String>>> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT instance, name, value_encrypted FROM device_identities \
             WHERE slug = ?1 AND worker_id = ?2 AND kind = 'env' AND status = 'active'",
        )?;
        let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let mut rows = stmt.query(params![slug, worker_id])?;
        while let Some(r) = rows.next()? {
            let inst: String = r.get(0)?;
            let name: String = r.get(1)?;
            let enc: String = r.get(2)?;
            let plain = store.fernet().decrypt_value(&enc).unwrap_or_default();
            out.entry(inst).or_default().insert(name, plain);
        }
        Ok(out)
    })
}

fn active_identity_copies(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
) -> rusqlite::Result<BTreeSet<String>> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT instance FROM device_identities \
             WHERE slug = ?1 AND worker_id = ?2 AND kind = 'env' AND status = 'active'",
        )?;
        stmt.query_map(params![slug, worker_id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()
    })
}

fn active_extra_copies(
    store: &ServerStore,
    worker_id: i64,
) -> rusqlite::Result<HashSet<(String, i64)>> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT slug, instance FROM device_identities \
             WHERE worker_id = ?1 AND kind = 'env' AND status = 'active'",
        )?;
        let mut out = HashSet::new();
        let mut rows = stmt.query([worker_id])?;
        while let Some(r) = rows.next()? {
            let slug: String = r.get(0)?;
            let inst: String = r.get(1)?;
            if inst.bytes().all(|b| b.is_ascii_digit())
                && let Ok(n) = inst.parse::<i64>()
                && n > 1
            {
                out.insert((slug, n));
            }
        }
        Ok(out)
    })
}

fn standing_rows(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    id_keys: &[String],
    digests: &BTreeMap<i64, String>,
    keys: &[String],
) -> rusqlite::Result<(BTreeSet<String>, BTreeSet<i64>)> {
    let active = active_identity_values(store, slug, worker_id)?;
    let mut stale: BTreeSet<i64> = BTreeSet::new();
    for (&n, digest) in digests {
        if let Some(env) = active.get(&n.to_string())
            && !digest_proves(id_keys, env, digest, keys)
        {
            stale.insert(n);
        }
    }
    let have: BTreeSet<String> = active
        .keys()
        .filter(|i| {
            !(i.bytes().all(|b| b.is_ascii_digit())
                && i.parse::<i64>().ok().is_some_and(|n| stale.contains(&n)))
        })
        .cloned()
        .collect();
    Ok((have, stale))
}

fn runs_container(containers_json: Option<&str>, slug: &str, recorded_id: &str) -> bool {
    if recorded_id.is_empty() {
        return false;
    }
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(containers_json.unwrap_or("[]"))
    else {
        return false;
    };
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if obj.get("slug").and_then(Value::as_str) != Some(slug) {
            continue;
        }
        let short_id = obj
            .get("container_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        if short_id.len() >= 12 && recorded_id.starts_with(short_id) {
            return true;
        }
    }
    false
}

fn load_worker_spec_raw_conn(
    conn: &Connection,
    slug: &str,
    worker_id: i64,
) -> rusqlite::Result<Option<(String, Option<String>)>> {
    if let Some(row) = conn
        .query_row(
            "SELECT spec_encrypted, prior_spec_encrypted FROM deployment_specs \
             WHERE slug = ?1 AND worker_id = ?2",
            params![slug, worker_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
    {
        return Ok(Some(row));
    }
    // Legacy fleet-wide fallback (`app/database.py:_worker_deployment_spec`).
    let legacy: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT container_id, spec_encrypted FROM deployments WHERE slug = ?1",
            [slug],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((Some(recorded_id), Some(spec_enc))) = legacy else {
        return Ok(None);
    };
    if recorded_id.is_empty() || spec_enc.is_empty() {
        return Ok(None);
    }
    let containers_json: Option<String> = conn
        .query_row(
            "SELECT containers FROM workers WHERE id = ?1",
            [worker_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if runs_container(containers_json.as_deref(), slug, &recorded_id) {
        Ok(Some((spec_enc, None)))
    } else {
        Ok(None)
    }
}

fn load_worker_specs_batch(
    store: &ServerStore,
    worker_id: i64,
    needed_slugs: &BTreeSet<String>,
) -> rusqlite::Result<HashMap<String, (String, Option<String>)>> {
    store.with_connection(|conn| {
        let mut out: HashMap<String, (String, Option<String>)> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT spec_encrypted, prior_spec_encrypted FROM deployment_specs \
                 WHERE slug = ?1 AND worker_id = ?2",
            )?;
            for slug in needed_slugs {
                if let Some(row) = stmt
                    .query_row(params![slug, worker_id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                    })
                    .optional()?
                {
                    out.insert(slug.clone(), row);
                }
            }
        }
        let missing: Vec<&String> = needed_slugs
            .iter()
            .filter(|s| !out.contains_key(*s))
            .collect();
        if !missing.is_empty() {
            let containers_json: Option<String> = conn
                .query_row(
                    "SELECT containers FROM workers WHERE id = ?1",
                    [worker_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            if let Some(ref cjson) = containers_json {
                let mut stmt = conn.prepare(
                    "SELECT container_id, spec_encrypted FROM deployments WHERE slug = ?1",
                )?;
                for slug in missing {
                    let legacy: Option<(Option<String>, Option<String>)> = stmt
                        .query_row([slug], |r| Ok((r.get(0)?, r.get(1)?)))
                        .optional()?;
                    if let Some((Some(recorded_id), Some(spec_enc))) = legacy
                        && !recorded_id.is_empty()
                        && !spec_enc.is_empty()
                        && runs_container(Some(cjson.as_str()), slug, &recorded_id)
                    {
                        out.insert(slug.clone(), (spec_enc, None));
                    }
                }
            }
        }
        Ok(out)
    })
}

fn decode_raw_specs(
    store: &ServerStore,
    raw: Option<&(String, Option<String>)>,
) -> (Option<Value>, Option<Value>) {
    let Some((spec_enc, prior_enc)) = raw else {
        return (None, None);
    };
    let spec = store
        .fernet()
        .decrypt_value(spec_enc)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object);
    let prior = prior_enc
        .as_deref()
        .filter(|s| !s.is_empty())
        .and_then(|enc| store.fernet().decrypt_value(enc).ok())
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object);
    (spec, prior)
}

fn load_specs(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
) -> rusqlite::Result<(Option<Value>, Option<Value>)> {
    store.with_connection(|conn| {
        let row = load_worker_spec_raw_conn(conn, slug, worker_id)?;
        Ok(decode_raw_specs(store, row.as_ref()))
    })
}

fn deploy_record_matches(
    conn: &Connection,
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    expected: &Value,
) -> rusqlite::Result<bool> {
    let Some((enc, _)) = load_worker_spec_raw_conn(conn, slug, worker_id)? else {
        return Ok(false);
    };
    Ok(store
        .fernet()
        .decrypt_value(&enc)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .is_some_and(|current| &current == expected))
}

fn record_identities_locked(
    tx: &Connection,
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    id_keys: &[String],
    values: &BTreeMap<String, BTreeMap<String, String>>,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    let stamp = sqlite_stamp(now);
    for (instance, env) in values {
        for key in id_keys {
            let wanted = env
                .get(key)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty() && s.chars().count() <= IDENTITY_VALUE_MAX);

            let existing: Vec<(i64, String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, value_encrypted, status FROM device_identities \
                     WHERE slug = ?1 AND worker_id = ?2 AND instance = ?3 \
                       AND kind = 'env' AND name = ?4 \
                     ORDER BY status, id DESC",
                )?;
                stmt.query_map(params![slug, worker_id, instance, key], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
            };

            let mut kept = false;
            for (row_id, enc, status) in existing {
                let plain = store.fernet().decrypt_value(&enc).ok();
                if let Some(w) = wanted
                    && plain.as_deref() == Some(w)
                    && !kept
                {
                    tx.execute(
                        "UPDATE device_identities SET status = 'active', last_seen = ?1, retired_at = NULL \
                         WHERE id = ?2",
                        params![stamp, row_id],
                    )?;
                    kept = true;
                } else if status == "active" {
                    tx.execute(
                        "UPDATE device_identities SET status = 'retired', retired_at = ?1 WHERE id = ?2",
                        params![stamp, row_id],
                    )?;
                }
            }

            if let Some(w) = wanted
                && !kept
            {
                let enc = store
                    .fernet()
                    .encrypt_value(w)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                tx.execute(
                    "INSERT INTO device_identities \
                     (slug, worker_id, instance, kind, name, value_encrypted, source, status, first_seen, last_seen) \
                     VALUES (?1, ?2, ?3, 'env', ?4, ?5, 'deploy', 'active', ?6, ?6)",
                    params![slug, worker_id, instance, key, enc, stamp],
                )?;
            }
        }
    }
    retire_if_worker_gone(tx, slug, worker_id, now)
}

fn retire_if_worker_gone(
    tx: &Connection,
    slug: &str,
    worker_id: i64,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    let exists: Option<i64> = tx
        .query_row("SELECT 1 FROM workers WHERE id = ?1", [worker_id], |r| {
            r.get(0)
        })
        .optional()?;
    if exists.is_none() {
        let stamp = sqlite_stamp(now);
        tx.execute(
            "UPDATE device_identities SET status = 'retired', retired_at = ?1 \
             WHERE slug = ?2 AND worker_id = ?3 AND status = 'active'",
            params![stamp, slug, worker_id],
        )?;
    }
    Ok(())
}

fn record_identities_tx(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    id_keys: &[String],
    values: &BTreeMap<String, BTreeMap<String, String>>,
    if_record: Option<&Value>,
    now: DateTime<Utc>,
) -> rusqlite::Result<bool> {
    if id_keys.is_empty() {
        return Ok(true);
    }
    store.with_connection_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let applied = match if_record {
            None => true,
            Some(expected) => deploy_record_matches(&tx, store, slug, worker_id, expected)?,
        };
        if applied {
            record_identities_locked(&tx, store, slug, worker_id, id_keys, values, now)?;
        }
        tx.commit()?;
        Ok(applied)
    })
}

#[allow(clippy::too_many_arguments)]
fn settle_one_pending_tx(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    instance: &str,
    copy: i64,
    id_keys: &[String],
    env: &BTreeMap<String, String>,
    runs: bool,
    over: bool,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    let cutoff = sqlite_stamp(now - ChronoDuration::seconds(PENDING_IDENTITY_SECONDS));
    store.with_connection_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active_rows: Vec<(i64, String, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, instance, name, value_encrypted FROM device_identities \
                 WHERE slug = ?1 AND worker_id = ?2 AND kind = 'env' AND status = 'active'",
            )?;
            stmt.query_map(params![slug, worker_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };

        let mut held: BTreeMap<String, String> = BTreeMap::new();
        let mut hold_ids: Vec<i64> = Vec::new();
        let mut copy_row: BTreeMap<String, String> = BTreeMap::new();
        let copy_str = copy.to_string();
        for (id, inst, name, enc) in active_rows {
            let plain = store.fernet().decrypt_value(&enc).unwrap_or_default();
            if inst == instance {
                hold_ids.push(id);
                held.insert(name, plain);
            } else if inst == copy_str {
                copy_row.insert(name, plain);
            }
        }

        let has_record = load_worker_spec_raw_conn(&tx, slug, worker_id)?
            .is_some_and(|raw| decode_raw_specs(store, Some(&raw)).0.is_some());
        let record_after_hold = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2 \
                 AND deployed_at > (SELECT MIN(first_seen) FROM device_identities \
                 WHERE slug = ?1 AND worker_id = ?2 AND instance = ?3 AND kind = 'env' AND status = 'active'))",
                params![slug, worker_id, instance],
                |r| r.get::<_, bool>(0),
            )?;
        let pending_aged = tx
            .query_row(
                "SELECT COUNT(*) FROM device_identities \
                 WHERE slug = ?1 AND worker_id = ?2 AND instance = ?3 \
                   AND kind = 'env' AND status = 'active' AND last_seen > ?4",
                params![slug, worker_id, instance, cutoff],
                |r| r.get::<_, i64>(0),
            )?
            == 0;

        let promote = runs && has_record && (copy_row == held || !record_after_hold);
        if !id_keys.is_empty() && !held.is_empty() && &held == env && (runs || pending_aged) {
            let mut values: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
            if promote {
                values.insert(copy_str, env.clone());
            } else if runs {
                values.insert(instance.to_owned(), env.clone());
            } else {
                values.insert(instance.to_owned(), BTreeMap::new());
            }
            record_identities_locked(&tx, store, slug, worker_id, id_keys, &values, now)?;
            if promote && over && pending_aged {
                for id in hold_ids {
                    tx.execute("DELETE FROM device_identities WHERE id = ?1", [id])?;
                }
            }
        }
        tx.commit()
    })
}

fn retire_dropped_copies(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    gone: &BTreeSet<i64>,
    now: DateTime<Utc>,
) -> bool {
    let Ok((spec_opt, _)) = load_specs(store, slug, worker_id) else {
        return false;
    };
    let Some(spec) = spec_opt else {
        return true;
    };
    let described = spec_copies(&spec);
    let drop_nums: Vec<i64> = gone
        .iter()
        .copied()
        .filter(|&n| n > 1 && !described.contains(&n))
        .collect();
    if drop_nums.is_empty() {
        return true;
    }
    let Ok(have) = active_identity_copies(store, slug, worker_id) else {
        return false;
    };
    let to_retire: Vec<i64> = drop_nums
        .into_iter()
        .filter(|n| have.contains(&n.to_string()))
        .collect();
    if to_retire.is_empty() {
        return true;
    }
    let catalog = crate::live_routes::load_catalog();
    let Some(id_keys) = catalog_identity_keys(catalog).remove(slug) else {
        return true;
    };
    let mut values: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for n in to_retire {
        values.insert(n.to_string(), BTreeMap::new());
    }
    record_identities_tx(store, slug, worker_id, &id_keys, &values, Some(&spec), now)
        .unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
fn record_unrecorded_copies(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    id_keys: &[String],
    docker_conf: &Value,
    spec: &Value,
    prior: Option<&Value>,
    digests: &BTreeMap<i64, String>,
    have: &BTreeSet<String>,
    current_only: &BTreeSet<i64>,
    keys: &[String],
    now: DateTime<Utc>,
) -> bool {
    let base_env = spec_env_map(spec);
    let own = spec_copy_number(spec);
    let prior_env = prior.map(spec_env_map);

    let mut values: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (&n, digest) in digests {
        let inst = n.to_string();
        if have.contains(&inst) || !(1..=32).contains(&n) {
            continue;
        }
        let cur_ok = if own > 1 && n != own {
            None
        } else if n == own {
            Some(base_env.clone())
        } else {
            derive_copy_env(&base_env, docker_conf, &inst)
        };
        if let Some(env) = cur_ok
            && digest_proves(id_keys, &env, digest, keys)
        {
            values.insert(inst, env);
            continue;
        }
        if current_only.contains(&n) {
            continue;
        }
        if let Some(p_spec) = prior
            && let Some(p_base) = prior_env.as_ref()
        {
            let p_own = spec_copy_number(p_spec);
            let p_env = if p_own > 1 && n != p_own {
                None
            } else if n == p_own {
                Some(p_base.clone())
            } else {
                derive_copy_env(p_base, docker_conf, &inst)
            };
            if let Some(env) = p_env
                && digest_proves(id_keys, &env, digest, keys)
            {
                values.insert(inst, env);
            }
        }
    }
    if values.is_empty() {
        return true;
    }
    record_identities_tx(store, slug, worker_id, id_keys, &values, Some(spec), now).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_store_server::OpenOptions;

    fn test_store() -> (tempfile::TempDir, ServerStore) {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        (dir, store)
    }

    #[test]
    fn record_identities_tx_skips_write_when_record_changed_and_retires_for_deleted_worker() {
        let (_dir, store) = test_store();
        let old_spec = serde_json::json!({"env": {"UUID": "1111111111111111111111111111111111111111111111111111111111111111"}, "instances": 1});
        let new_spec = serde_json::json!({"env": {"UUID": "2222222222222222222222222222222222222222222222222222222222222222"}, "instances": 2});
        let new_enc = store.fernet().encrypt_value(&new_spec.to_string()).unwrap();

        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO workers (id, client_id, name) VALUES (1, 'cid-1', 'box-1')",
                    [],
                )?;
                c.execute(
                    "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('proxyrack', 1, ?1)",
                    [&new_enc],
                )
            })
            .unwrap();

        let id_keys = vec!["UUID".to_owned()];
        let mut values = BTreeMap::new();
        values.insert(
            "1".to_owned(),
            BTreeMap::from([(
                "UUID".to_owned(),
                "1111111111111111111111111111111111111111111111111111111111111111".to_owned(),
            )]),
        );

        // Stale deploy record mismatches the current DB record -> returns false and writes nothing.
        let applied = record_identities_tx(
            &store,
            "proxyrack",
            1,
            &id_keys,
            &values,
            Some(&old_spec),
            Utc::now(),
        )
        .unwrap();
        assert!(!applied, "stale record must not apply identity write");
        let active_count: i64 = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM device_identities WHERE worker_id = 1 AND status = 'active'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(active_count, 0);

        // Worker removed in the meantime -> write leaves 0 active rows for that worker.
        store
            .with_connection(|c| c.execute("DELETE FROM workers WHERE id = 1", []))
            .unwrap();
        let applied =
            record_identities_tx(&store, "proxyrack", 1, &id_keys, &values, None, Utc::now())
                .unwrap();
        assert!(applied);
        let active_after_delete: i64 = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM device_identities WHERE worker_id = 1 AND status = 'active'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(
            active_after_delete, 0,
            "deleted worker must retain 0 active identity rows"
        );
    }

    #[test]
    fn settle_one_pending_tx_keeps_unaged_hold_when_not_running() {
        let (_dir, store) = test_store();
        let now = Utc::now();
        let fresh_ts = sqlite_stamp(now);
        let uuid = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
        let enc_uuid = store.fernet().encrypt_value(uuid).unwrap();

        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO workers (id, client_id, name) VALUES (1, 'cid-1', 'box-1')",
                    [],
                )?;
                c.execute(
                    "INSERT INTO device_identities \
                     (slug, worker_id, instance, kind, name, value_encrypted, source, status, first_seen, last_seen) \
                     VALUES ('proxyrack', 1, '1', 'env', 'UUID', ?1, 'deploy', 'active', ?2, ?2), \
                            ('proxyrack', 1, 'u1', 'env', 'UUID', ?1, 'deploy', 'active', ?2, ?2)",
                    params![enc_uuid, fresh_ts],
                )
            })
            .unwrap();

        let id_keys = vec!["UUID".to_owned()];
        let env = BTreeMap::from([("UUID".to_owned(), uuid.to_owned())]);

        // Hold's last_seen is fresh (pending_aged=false) -> must not retire before deadline.
        settle_one_pending_tx(
            &store,
            "proxyrack",
            1,
            "u1",
            1,
            &id_keys,
            &env,
            false,
            true,
            now,
        )
        .unwrap();

        let u1_active: i64 = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM device_identities \
                     WHERE worker_id = 1 AND instance = 'u1' AND status = 'active'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(
            u1_active, 1,
            "fresh hold must not be retired before PENDING_IDENTITY_SECONDS"
        );
    }

    #[tokio::test]
    async fn failed_initial_extra_copies_read_does_not_cache_listed_copies() {
        let (_dir, store) = test_store();
        store
            .with_connection(|c| c.execute("DROP TABLE device_identities", []))
            .unwrap();
        let reconciler = Reconciler::new();
        reconciler
            .reconcile_heartbeat(
                &store,
                Some("fixture-fleet-key"),
                1,
                &[],
                &serde_json::json!({"os": "linux", "containers_listed": true}),
                Utc::now(),
            )
            .await;
        assert!(
            !reconciler.cache.lock().unwrap().listed.contains_key(&1),
            "failed initial active_extra_copies read must not store a listed snapshot"
        );
    }

    #[tokio::test]
    async fn changing_prior_record_invalidates_checked_copy_cache() {
        let (_dir, store) = test_store();
        let catalog = crate::live_routes::load_catalog();
        let id_keys = catalog.all_identity_keys().remove("proxyrack").unwrap();
        let docker_conf = catalog.get("proxyrack").unwrap().data()["docker"].clone();

        let cur_uuid = "1111111111111111111111111111111111111111111111111111111111111111";
        let prior_uuid = "2222222222222222222222222222222222222222222222222222222222222222";
        let cur_spec =
            serde_json::json!({"env": {"UUID": cur_uuid, "DEVICE_NAME": "box"}, "instances": 1});
        let prior_spec =
            serde_json::json!({"env": {"UUID": prior_uuid, "DEVICE_NAME": "box"}, "instances": 2});
        let cur_enc = store.fernet().encrypt_value(&cur_spec.to_string()).unwrap();
        let prior_enc = store
            .fernet()
            .encrypt_value(&prior_spec.to_string())
            .unwrap();

        let prior_base = BTreeMap::from([
            ("UUID".to_owned(), prior_uuid.to_owned()),
            ("DEVICE_NAME".to_owned(), "box".to_owned()),
        ]);
        let prior_copy2 = derive_copy_env(&prior_base, &docker_conf, "2").unwrap();
        let dig2 = cashpilot_server_jobs::identity_proof::identity_digest(
            &id_keys,
            &prior_copy2,
            "fixture-fleet-key",
        )
        .unwrap();

        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO workers (id, client_id, name) VALUES (1, 'cid-prior', 'box')",
                    [],
                )?;
                c.execute(
                    "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, prior_spec_encrypted) \
                     VALUES ('proxyrack', 1, ?1, NULL)",
                    [&cur_enc],
                )
            })
            .unwrap();

        let reconciler = Reconciler::new();
        let containers = vec![serde_json::json!({
            "slug": "proxyrack",
            "instance": 2,
            "container_id": "cont-prior-2",
            "status": "running",
            "identity_digest": dig2,
        })];
        let info = serde_json::json!({"os": "linux", "containers_listed": true});

        // Beat 1: prior_spec is NULL so copy 2 is unproven and cached as checked.
        reconciler
            .reconcile_heartbeat(
                &store,
                Some("fixture-fleet-key"),
                1,
                &containers,
                &info,
                Utc::now(),
            )
            .await;
        let active_before: i64 = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM device_identities WHERE worker_id = 1 AND instance = '2' AND status = 'active'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(active_before, 0);

        // Update only prior_spec_encrypted (keeping spec_encrypted unchanged).
        store
            .with_connection(|c| {
                c.execute(
                    "UPDATE deployment_specs SET prior_spec_encrypted = ?1 WHERE slug = 'proxyrack' AND worker_id = 1",
                    [&prior_enc],
                )
            })
            .unwrap();

        // Beat 2: fingerprint includes prior_spec_encrypted, so copy 2 is re-checked and recorded.
        reconciler
            .reconcile_heartbeat(
                &store,
                Some("fixture-fleet-key"),
                1,
                &containers,
                &info,
                Utc::now(),
            )
            .await;
        let active_after: i64 = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM device_identities WHERE worker_id = 1 AND instance = '2' AND status = 'active'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert!(
            active_after > 0,
            "updating prior_spec_encrypted must invalidate the checked-copy cache"
        );
    }
}
