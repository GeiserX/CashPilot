//! Shared device-identity digest proof, copy-env derivation, and heartbeat completeness helpers.
//!
//! Used by both startup backfill (`jobs::startup_sync`) and heartbeat reconciliation
//! (`apps/server/src/identity_reconcile.rs`) so the proof logic is never duplicated.

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_catalog::Catalog;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use shake::{ExtendableOutput, Shake256, Update, XofReader};

pub const IDENTITY_DIGEST_LABEL: &[u8] = b"cashpilot-identity-digest-v1";
pub const IDENTITY_VALUE_MAX: usize = 256;
pub const PENDING_COPY_PREFIX: &str = "u";
pub const PENDING_IDENTITY_SECONDS: i64 = 6 * 3600;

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

/// Shared catalog identity keys (`cashpilot_catalog::Catalog::all_identity_keys`).
pub fn catalog_identity_keys(catalog: &Catalog) -> BTreeMap<String, Vec<String>> {
    catalog.all_identity_keys()
}

/// Escape a JSON string matching Python `json.dumps(s, ensure_ascii=True)`.
fn json_escape_ascii(s: &str) -> Option<String> {
    let raw = serde_json::to_string(s).ok()?;
    if raw.is_ascii() {
        return Some(raw);
    }
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            let mut units = [0u16; 2];
            for u in ch.encode_utf16(&mut units) {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{u:04x}");
            }
        }
    }
    Some(out)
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
    // Python `json.dumps(pairs)` uses `", "` separators and `ensure_ascii=True`.
    let mut json_buf = String::from("[");
    for (i, [k, v]) in pairs.iter().enumerate() {
        if i > 0 {
            json_buf.push_str(", ");
        }
        json_buf.push('[');
        json_buf.push_str(&json_escape_ascii(k)?);
        json_buf.push_str(", ");
        json_buf.push_str(&json_escape_ascii(v)?);
        json_buf.push(']');
    }
    json_buf.push(']');
    let subkey = hmac_sha256(key.as_bytes(), IDENTITY_DIGEST_LABEL);
    let mac = hmac_sha256(&subkey, json_buf.as_bytes());
    Some(hex_lower(&mac)[..16].to_owned())
}

/// Port of `app/main.py:_digest_proves`.
pub fn digest_proves(
    id_keys: &[String],
    env: &BTreeMap<String, String>,
    digest: &str,
    keys: &[String],
) -> bool {
    if digest.is_empty() || keys.is_empty() || env.is_empty() {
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

/// Derive a copy's environment (for extra copy `"2"`, `"3"`, ... or proxied copy `"p{proxy_id}"`).
pub fn derive_copy_env(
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

pub fn spec_copy_number(spec: &Value) -> i64 {
    let raw = &spec["instance"];
    raw.as_i64()
        .or_else(|| raw.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        .filter(|&n| n >= 1)
        .unwrap_or(1)
}

pub fn spec_copies(spec: &Value) -> BTreeSet<i64> {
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

pub fn spec_env_map(spec: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Some(obj) = spec.get("env").and_then(Value::as_object) {
        for (k, v) in obj {
            match v {
                Value::String(s) => {
                    out.insert(k.clone(), s.clone());
                }
                Value::Number(n) => {
                    out.insert(k.clone(), n.to_string());
                }
                Value::Bool(b) => {
                    out.insert(k.clone(), if *b { "True" } else { "False" }.to_owned());
                }
                _ => {}
            }
        }
    }
    out
}

/// Port of `app/main.py:_copy_number`: returns `1` when `instance` is absent/empty/0,
/// `None` when `instance` is unreadable or a non-integer float.
pub fn copy_number_from_container(entry: &Value) -> Option<i64> {
    match entry.get("instance") {
        None | Some(Value::Null) => Some(1),
        Some(Value::Bool(_)) => Some(1),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                Some(if i == 0 { 1 } else { i })
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f.fract() == 0.0 {
                    let i = f as i64;
                    Some(if i == 0 { 1 } else { i })
                } else {
                    None
                }
            } else {
                None
            }
        }
        Some(Value::String(s)) => {
            if s.is_empty() {
                Some(1)
            } else {
                s.trim().parse::<i64>().ok()
            }
        }
        Some(_) => None,
    }
}

/// Port of `app/main.py:_copy_digests` over parsed container JSON entries.
pub fn extract_copy_digests_from_slice(entries: &[Value], slug: &str) -> BTreeMap<i64, String> {
    let mut digests: BTreeMap<i64, String> = BTreeMap::new();
    let mut twice: BTreeSet<i64> = BTreeSet::new();
    for entry in entries {
        if !entry.is_object() || entry["slug"].as_str() != Some(slug) {
            continue;
        }
        let Some(n) = copy_number_from_container(entry).filter(|&n| n >= 1) else {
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

pub fn extract_copy_digests(containers_raw: &str, slug: &str) -> BTreeMap<i64, String> {
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(containers_raw) else {
        return BTreeMap::new();
    };
    extract_copy_digests_from_slice(&entries, slug)
}

pub fn extract_proxied_digests(system_info_raw: &str, slug: &str) -> BTreeMap<i64, String> {
    let Value::Object(info) = cashpilot_store_server::parse_json_object_lossy(system_info_raw)
    else {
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

/// Port of `app/main.py:_listed_copies`.
pub fn listed_copies(entries: &[Value], slug: &str) -> BTreeSet<i64> {
    entries
        .iter()
        .filter(|entry| entry.is_object() && entry["slug"].as_str() == Some(slug))
        .filter_map(|entry| copy_number_from_container(entry).filter(|&n| n >= 1))
        .collect()
}

/// Port of `app/database.py:pending_copy_number` (`u<n>` or `u<n>.<k>`).
pub fn pending_copy_number(instance: &str) -> Option<i64> {
    let rest = instance.strip_prefix(PENDING_COPY_PREFIX)?;
    let n = rest.split('.').next()?;
    if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
        n.parse::<i64>().ok()
    } else {
        None
    }
}

pub fn route_of(spec: &Value) -> Option<i64> {
    spec.get("route")
        .and_then(|r| r.get("proxy_id"))
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
}

/// Port of `app/main.py:_ledger_containers`: appends routed proxied copies (excluding `missing`)
/// as copy 1 entries with their `container_id` and `identity_digest`.
pub fn ledger_containers(containers: &[Value], info: &Value) -> Vec<Value> {
    let mut out = containers.to_vec();
    if let Some(entries) = info.get("proxied").and_then(Value::as_array) {
        for entry in entries {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            if obj.get("routed") != Some(&Value::Bool(true)) {
                continue;
            }
            let Some(slug) = obj.get("slug").and_then(Value::as_str) else {
                continue;
            };
            if obj.get("status").and_then(Value::as_str) == Some("missing") {
                continue;
            }
            out.push(json!({
                "slug": slug,
                "instance": 1,
                "container_id": obj.get("container_id").and_then(Value::as_str).unwrap_or(""),
                "identity_digest": obj.get("identity_digest").cloned().unwrap_or(Value::Null),
            }));
        }
    }
    out
}

/// Port of `app/placement.py:heartbeat_partial` + `app/main.py:15385-15391`.
///
/// Returns `true` ONLY when the heartbeat is a complete inventory of containers,
/// proxied copies, and routes (and Docker is reachable). An incomplete report
/// must never remove or release any device identity record.
pub fn heartbeat_complete(containers: &[Value], info: &Value) -> bool {
    let Some(obj) = info.as_object() else {
        return false;
    };
    if obj.get("docker_available") == Some(&Value::Bool(false)) {
        return false;
    }
    let partial = obj.get("containers_listed") == Some(&Value::Bool(false))
        || obj.get("proxied_listed") == Some(&Value::Bool(false))
        || matches!(obj.get("proxied"), Some(Value::Null))
        || obj.get("routes_read") == Some(&Value::Bool(false));
    if partial {
        return false;
    }
    match obj.get("containers_listed") {
        Some(Value::Bool(true)) => true,
        None | Some(Value::Null) => !containers.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_number_treats_string_zero_as_zero_and_blank_as_unreadable() {
        assert_eq!(copy_number_from_container(&json!({})), Some(1));
        assert_eq!(
            copy_number_from_container(&json!({"instance": ""})),
            Some(1)
        );
        assert_eq!(copy_number_from_container(&json!({"instance": 0})), Some(1));
        assert_eq!(
            copy_number_from_container(&json!({"instance": "0"})),
            Some(0)
        );
        assert_eq!(
            copy_number_from_container(&json!({"instance": "   "})),
            None
        );
        assert_eq!(
            copy_number_from_container(&json!({"instance": "2"})),
            Some(2)
        );
        assert_eq!(copy_number_from_container(&json!({"instance": 1.5})), None);
    }
}
