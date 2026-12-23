//! Startup steps `WarmSessionEpochs` (`app/main.py:_warm_session_epochs`) and
//! `BackfillIdentities` (`app/main.py:_backfill_identities`, `_record_unrecorded_copies`,
//! `_record_proven_proxied_copy`, `_digest_proves`).

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_catalog::Catalog;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use shake::{ExtendableOutput, Shake256, Update, XofReader};

use crate::ServerJobs;

const IDENTITY_DIGEST_LABEL: &[u8] = b"cashpilot-identity-digest-v1";

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Port of `app/catalog.py:identity_keys`.
fn catalog_identity_keys(catalog: &Catalog) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for svc in catalog.services() {
        let Some(env_list) = svc
            .data()
            .get("docker")
            .and_then(|d| d.get("env"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        let mut keys = Vec::new();
        for var in env_list {
            let Some(k) = var.get("key").and_then(Value::as_str) else {
                continue;
            };
            let per_device = var
                .get("per_device")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let default_has_host = var
                .get("default")
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains("{hostname}"));
            if per_device || default_has_host {
                keys.push(k.to_owned());
            }
        }
        keys.sort();
        keys.dedup();
        if !keys.is_empty() {
            out.insert(svc.slug().to_owned(), keys);
        }
    }
    out
}

/// Port of `app/catalog.py:identity_digest` (first 16 hex chars of HMAC-SHA256).
pub fn identity_digest(
    id_keys: &[String],
    env: &BTreeMap<String, String>,
    key: &str,
) -> Option<String> {
    if key.is_empty() || id_keys.is_empty() {
        return None;
    }
    let mut sorted = id_keys.to_vec();
    sorted.sort();
    let mut pairs: Vec<[&str; 2]> = Vec::with_capacity(sorted.len());
    let mut any_non_empty = false;
    for k in &sorted {
        let v = env.get(k).map(|s| s.trim()).unwrap_or("");
        if !v.is_empty() {
            any_non_empty = true;
        }
        pairs.push([k.as_str(), v]);
    }
    if !any_non_empty {
        return None;
    }
    // Python `json.dumps(pairs)` uses `", "` separators.
    let mut json_buf = String::from("[");
    for (i, [k, v]) in pairs.iter().enumerate() {
        if i > 0 {
            json_buf.push_str(", ");
        }
        json_buf.push('[');
        json_buf.push_str(&serde_json::to_string(k).ok()?);
        json_buf.push_str(", ");
        json_buf.push_str(&serde_json::to_string(v).ok()?);
        json_buf.push(']');
    }
    json_buf.push(']');
    let subkey = hmac_sha256(key.as_bytes(), IDENTITY_DIGEST_LABEL);
    let mac = hmac_sha256(&subkey, json_buf.as_bytes());
    Some(hex_lower(&mac)[..16].to_owned())
}

fn digest_proves(
    id_keys: &[String],
    env: &BTreeMap<String, String>,
    digest: &str,
    keys: &[String],
) -> bool {
    if digest.is_empty() || keys.is_empty() {
        return false;
    }
    keys.iter().any(|k| {
        identity_digest(id_keys, env, k)
            .is_some_and(|computed| constant_time_eq(computed.as_bytes(), digest.as_bytes()))
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn derive_device_id(device_id: &str, seed: &str, pattern: Option<&str>) -> Option<String> {
    if device_id.is_empty() {
        return None;
    }
    let lower_hex = device_id
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let upper_hex = device_id
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b));
    if !lower_hex && !upper_hex {
        return None;
    }
    let len = device_id.len();
    let mut hasher = Shake256::default();
    hasher.update(format!("{device_id}-{seed}").as_bytes());
    let mut reader = hasher.finalize_xof();
    let mut buf = vec![0u8; len.div_ceil(2)];
    reader.read(&mut buf);
    let mut hex = hex_lower(&buf);
    hex.truncate(len);
    let is_upper = device_id.bytes().any(|b| b.is_ascii_alphabetic()) && upper_hex;
    let derived = if is_upper {
        hex.to_ascii_uppercase()
    } else {
        hex
    };
    if let Some(pat) = pattern {
        let re = regex::Regex::new(&format!("^(?:{pat})$")).ok()?;
        if !re.is_match(&derived) {
            return None;
        }
    }
    Some(derived)
}

fn derive_copy_env(
    base_env: &BTreeMap<String, String>,
    docker_conf: &Value,
    seed: &str,
) -> Option<BTreeMap<String, String>> {
    let env_defs = docker_conf
        .get("env")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut named = BTreeSet::new();
    let mut renamed: Vec<(String, String)> = Vec::new();
    for var in env_defs {
        let Some(k) = var.get("key").and_then(Value::as_str) else {
            continue;
        };
        if var
            .get("default")
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains("{hostname}"))
        {
            named.insert(k.to_owned());
        }
    }
    let mut env: BTreeMap<String, String> = base_env
        .iter()
        .map(|(k, v)| {
            if named.contains(k) && !v.is_empty() {
                (k.clone(), format!("{v}-{seed}"))
            } else {
                (k.clone(), v.clone())
            }
        })
        .collect();
    for var in env_defs {
        if !var
            .get("per_device")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let Some(k) = var.get("key").and_then(Value::as_str) else {
            continue;
        };
        let old_id = env.get(k).cloned().unwrap_or_default();
        let required = var
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if required && old_id.is_empty() {
            return None;
        }
        if !old_id.is_empty() {
            let new_id =
                derive_device_id(&old_id, seed, var.get("pattern").and_then(Value::as_str))?;
            renamed.push((old_id, new_id));
        }
    }
    if !renamed.is_empty() {
        for val in env.values_mut() {
            for (old_id, new_id) in &renamed {
                *val = val.replace(old_id, new_id);
            }
        }
    }
    Some(env)
}

fn spec_copy_number(spec: &Value) -> i64 {
    let raw = &spec["instance"];
    raw.as_i64()
        .or_else(|| raw.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        .filter(|&n| n >= 1)
        .unwrap_or(1)
}

fn spec_copies(spec: &Value) -> BTreeSet<i64> {
    let own = spec_copy_number(spec);
    if own > 1 {
        return BTreeSet::from([own]);
    }
    let count = spec["instances"]
        .as_i64()
        .or_else(|| {
            spec["instances"]
                .as_str()
                .and_then(|s| s.trim().parse::<i64>().ok())
        })
        .unwrap_or(1)
        .clamp(1, 32);
    (1..=count).collect()
}

fn spec_env_map(spec: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(obj) = spec.get("env").and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                out.insert(k.clone(), s.to_owned());
            }
        }
    }
    out
}

fn copy_number_from_container(entry: &Value) -> Option<i64> {
    if let Some(n) = entry["instance"].as_i64().or_else(|| {
        entry["instance"]
            .as_str()
            .and_then(|s| s.trim().parse().ok())
    }) && n >= 1
    {
        return Some(n);
    }
    let name = entry["name"].as_str().unwrap_or_default();
    if let Some((_, tail)) = name.rsplit_once('-')
        && let Ok(n) = tail.parse::<i64>()
        && n >= 2
    {
        return Some(n);
    }
    Some(1)
}

fn extract_copy_digests(containers_raw: &str, slug: &str) -> BTreeMap<i64, String> {
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(containers_raw) else {
        return BTreeMap::new();
    };
    let mut digests: BTreeMap<i64, String> = BTreeMap::new();
    let mut twice: BTreeSet<i64> = BTreeSet::new();
    for entry in &entries {
        if entry["slug"].as_str() != Some(slug) {
            continue;
        }
        let Some(n) = copy_number_from_container(entry) else {
            continue;
        };
        let digest = entry["identity_digest"].as_str().filter(|s| !s.is_empty());
        match digest {
            None => {
                twice.insert(n);
            }
            Some(d) => {
                if let Some(prev) = digests.get(&n)
                    && prev != d
                {
                    twice.insert(n);
                } else {
                    digests.insert(n, d.to_owned());
                }
            }
        }
    }
    digests.retain(|n, _| !twice.contains(n));
    digests
}

fn extract_proxied_digests(system_info_raw: &str, slug: &str) -> BTreeMap<i64, String> {
    let Ok(Value::Object(info)) = serde_json::from_str::<Value>(system_info_raw) else {
        return BTreeMap::new();
    };
    let mut digests = BTreeMap::new();
    if let Some(entries) = info.get("proxied").and_then(Value::as_array) {
        for entry in entries {
            if entry["slug"].as_str() == Some(slug)
                && let Some(pid) = entry["proxy_id"].as_i64()
                && let Some(d) = entry["identity_digest"].as_str().filter(|s| !s.is_empty())
            {
                digests.insert(pid, d.to_owned());
            }
        }
    }
    digests
}

fn runs_container(containers_raw: &str, slug: &str, recorded_id: &str) -> bool {
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(containers_raw) else {
        return false;
    };
    entries.iter().any(|e| {
        if e["slug"].as_str() != Some(slug) {
            return false;
        }
        let cid = e["id"]
            .as_str()
            .or_else(|| e["container_id"].as_str())
            .unwrap_or_default();
        !cid.is_empty()
            && (cid == recorded_id || cid.starts_with(recorded_id) || recorded_id.starts_with(cid))
    })
}

fn route_of(spec: &Value) -> Option<i64> {
    spec.get("route")
        .and_then(|r| r.get("proxy_id"))
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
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
    Ok(epochs)
}

fn record_copy_identities_tx(
    jobs: &ServerJobs,
    slug: &str,
    worker_id: i64,
    instance: &str,
    id_keys: &[String],
    env: &BTreeMap<String, String>,
) -> usize {
    let mut rows_to_insert: Vec<(String, String)> = Vec::new();
    for key in id_keys {
        let Some(val) = env.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Ok(enc) = jobs.store.fernet().encrypt_value(val) else {
            return 0;
        };
        rows_to_insert.push((key.clone(), enc));
    }
    if rows_to_insert.is_empty() {
        return 0;
    }
    jobs.store
        .with_connection_mut(|conn| -> rusqlite::Result<usize> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut inserted = 0usize;
            for (key, enc) in &rows_to_insert {
                let changed = tx.execute(
                    "INSERT OR IGNORE INTO device_identities
                     (slug, worker_id, instance, kind, key, value_encrypted, status, created_at)
                     VALUES (?1, ?2, ?3, 'env', ?4, ?5, 'active', datetime('now'))",
                    params![slug, worker_id, instance, key, enc],
                )?;
                inserted += changed;
            }
            tx.commit()?;
            Ok(inserted)
        })
        .unwrap_or(0)
}

struct WorkerRow {
    containers: String,
    system_info: String,
    api_key_enc: Option<String>,
}

struct ProxiedCopyRow {
    proxy_id: i64,
    worker_id: i64,
    slug: String,
    rename_pending: bool,
}

/// Startup step `BackfillIdentities` (`app/main.py:_backfill_identities`).
///
/// Best-effort at boot:
/// 1. Filters to existing workers (`worker_id IN (SELECT id FROM workers)`).
/// 2. Includes legacy fleet-wide `deployments` rows matched to the worker running `container_id`.
/// 3. Records each record's own copy (trusted), plus extra copies (`2..=instances`) and
///    proxied copies (`p{proxy_id}`) proven by the worker's heartbeat `identity_digest`.
/// 4. Writes all keys of a copy in one `BEGIN IMMEDIATE` transaction (never partial rows).
pub fn backfill_identities(jobs: &ServerJobs) -> usize {
    let id_keys_map = catalog_identity_keys(&jobs.catalog);
    if id_keys_map.is_empty() {
        return 0;
    }

    let loaded = jobs.store.with_connection(|conn| -> rusqlite::Result<_> {
        let mut w_stmt = conn.prepare(
            "SELECT id, COALESCE(containers, '[]'), COALESCE(system_info, '{}'), api_key_enc
             FROM workers",
        )?;
        let mut workers: BTreeMap<i64, WorkerRow> = BTreeMap::new();
        for row in w_stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                WorkerRow {
                    containers: r.get(1)?,
                    system_info: r.get(2)?,
                    api_key_enc: r.get(3)?,
                },
            ))
        })? {
            let (id, w) = row?;
            workers.insert(id, w);
        }

        let mut specs: BTreeMap<(String, i64), Value> = BTreeMap::new();
        let mut s_stmt = conn.prepare(
            "SELECT slug, worker_id, spec_encrypted
             FROM deployment_specs
             WHERE worker_id IN (SELECT id FROM workers)",
        )?;
        for row in s_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (slug, wid, spec_enc) = row?;
            if let Ok(plain) = jobs.store.fernet().decrypt_value(&spec_enc)
                && let Ok(val) = serde_json::from_str::<Value>(&plain)
                && val.is_object()
            {
                specs.insert((slug, wid), val);
            }
        }

        // Legacy fleet-wide `deployments` rows for boxes whose heartbeat lists `container_id`.
        let mut d_stmt = conn.prepare("SELECT slug, container_id, spec_encrypted FROM deployments")?;
        for row in d_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (slug, cid, spec_enc) = row?;
            if cid.is_empty() || spec_enc.is_empty() {
                continue;
            }
            for (&wid, w) in &workers {
                if !specs.contains_key(&(slug.clone(), wid))
                    && runs_container(&w.containers, &slug, &cid)
                    && let Ok(plain) = jobs.store.fernet().decrypt_value(&spec_enc)
                    && let Ok(val) = serde_json::from_str::<Value>(&plain)
                    && val.is_object()
                {
                    specs.insert((slug.clone(), wid), val);
                    break;
                }
            }
        }

        let mut active: BTreeMap<(String, i64), BTreeSet<String>> = BTreeMap::new();
        let mut a_stmt = conn.prepare(
            "SELECT slug, worker_id, instance
             FROM device_identities
             WHERE kind = 'env' AND status = 'active'",
        )?;
        for row in a_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (slug, wid, inst) = row?;
            active.entry((slug, wid)).or_default().insert(inst);
        }

        let mut proxied = Vec::new();
        let has_proxied: i64 = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'proxied_copies')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if has_proxied == 1 {
            let mut p_stmt = conn.prepare(
                "SELECT proxy_id, worker_id, slug, COALESCE(rename_pending, 0) FROM proxied_copies",
            )?;
            for row in p_stmt.query_map([], |r| {
                Ok(ProxiedCopyRow {
                    proxy_id: r.get(0)?,
                    worker_id: r.get(1)?,
                    slug: r.get(2)?,
                    rename_pending: r.get::<_, i64>(3)? != 0,
                })
            })? {
                proxied.push(row?);
            }
        }

        let fleet_key: Option<String> = conn
            .query_row(
                "SELECT value FROM config WHERE key = 'fleet_api_key'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|raw| jobs.store.fernet().decrypt_value(&raw).ok())
            .filter(|s| !s.is_empty());

        Ok((workers, specs, active, proxied, fleet_key))
    });

    let Ok((workers, specs, active, proxied, fleet_key)) = loaded else {
        return 0;
    };

    let mut inserted_total = 0usize;
    for ((slug, wid), spec) in specs {
        let Some(id_keys) = id_keys_map.get(&slug) else {
            continue;
        };
        let Some(svc) = jobs.catalog.get(&slug) else {
            continue;
        };
        let docker_conf = svc.data().get("docker").unwrap_or(&Value::Null);
        let base_env = spec_env_map(&spec);
        let have = active.get(&(slug.clone(), wid));
        let worker = workers.get(&wid);

        let mut digest_keys: Vec<String> = Vec::new();
        if let Some(w) = worker
            && let Some(enc) = w.api_key_enc.as_deref()
            && let Ok(k) = jobs.store.fernet().decrypt_value(enc)
            && !k.is_empty()
        {
            digest_keys.push(k);
        }
        if let Some(fk) = fleet_key.as_ref()
            && !digest_keys.contains(fk)
        {
            digest_keys.push(fk.clone());
        }
        if let Some(fk) = jobs.settings.fleet_api_key.as_deref()
            && !fk.is_empty()
            && !digest_keys.iter().any(|k| k == fk)
        {
            digest_keys.push(fk.to_owned());
        }

        let own = spec_copy_number(&spec);
        let described = spec_copies(&spec);
        let copy_digests = worker
            .map(|w| extract_copy_digests(&w.containers, &slug))
            .unwrap_or_default();

        for n in described {
            let inst_str = n.to_string();
            if have.is_some_and(|h| h.contains(&inst_str)) {
                continue;
            }
            let copy_env = if n == own {
                base_env.clone()
            } else {
                let Some(derived) = derive_copy_env(&base_env, docker_conf, &inst_str) else {
                    continue;
                };
                derived
            };
            let proven = n == own
                || copy_digests
                    .get(&n)
                    .is_some_and(|d| digest_proves(id_keys, &copy_env, d, &digest_keys));
            if proven {
                inserted_total +=
                    record_copy_identities_tx(jobs, &slug, wid, &inst_str, id_keys, &copy_env);
            }
        }

        let proxied_digests = worker
            .map(|w| extract_proxied_digests(&w.system_info, &slug))
            .unwrap_or_default();
        let routed_pid = route_of(&spec);
        for copy in &proxied {
            if copy.slug != slug || copy.worker_id != wid || copy.rename_pending {
                continue;
            }
            if routed_pid == Some(copy.proxy_id) {
                continue;
            }
            let inst_str = format!("p{}", copy.proxy_id);
            if have.is_some_and(|h| h.contains(&inst_str)) {
                continue;
            }
            let Some(reported) = proxied_digests.get(&copy.proxy_id) else {
                continue;
            };
            let Some(copy_env) = derive_copy_env(&base_env, docker_conf, &inst_str) else {
                continue;
            };
            if digest_proves(id_keys, &copy_env, reported, &digest_keys) {
                inserted_total +=
                    record_copy_identities_tx(jobs, &slug, wid, &inst_str, id_keys, &copy_env);
            }
        }
    }
    inserted_total
}
