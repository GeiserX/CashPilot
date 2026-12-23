//! Keyed container identity digests (`app/catalog.py:identity_keys`,
//! `app/catalog.py:identity_digest`, `app/orchestrator.py:_identity_entry`,
//! `app/orchestrator.py:copy_identity_digests`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ring::hmac;
use serde_json::Value;

use crate::{guards, lifecycle, state::WorkerState};

const IDENTITY_DIGEST_LABEL: &[u8] = b"cashpilot-identity-digest-v1";
const IDENTITY_CACHE_LIMIT: usize = 1024;

/// The env keys whose values name this device to the provider, with their labels
/// (`app/catalog.py:1409-1429`). Secret keys are always excluded even if declared twice.
pub fn identity_keys(svc: &Value) -> BTreeMap<String, String> {
    let Some(env) = svc
        .get("docker")
        .and_then(|d| d.get("env"))
        .and_then(Value::as_array)
    else {
        return BTreeMap::new();
    };
    let secret: BTreeSet<&str> = env
        .iter()
        .filter_map(Value::as_object)
        .filter(|var| var.get("secret").and_then(Value::as_bool) == Some(true))
        .filter_map(|var| var.get("key").and_then(Value::as_str))
        .collect();
    let mut keys = BTreeMap::new();
    for var in env.iter().filter_map(Value::as_object) {
        let Some(key) = var
            .get("key")
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
        else {
            continue;
        };
        if secret.contains(key) {
            continue;
        }
        let per_device = var.get("per_device").and_then(Value::as_bool) == Some(true);
        let identifier = var.get("identifier").and_then(Value::as_bool) == Some(true);
        if per_device || identifier {
            let label = var
                .get("label")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(key);
            keys.insert(key.to_owned(), label.to_owned());
        }
    }
    keys
}

/// Format `pairs` identically to Python's `json.dumps(pairs)` (default separators `", "` and
/// `ensure_ascii=True`), so the HMAC input matches 3.x byte-for-byte.
fn py_json_dumps_pairs(pairs: &[(String, String)]) -> String {
    let mut out = String::from("[");
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push('[');
        push_py_json_str(&mut out, k);
        out.push_str(", ");
        push_py_json_str(&mut out, v);
        out.push(']');
    }
    out.push(']');
    out
}

fn push_py_json_str(out: &mut String, s: &str) {
    use std::fmt::Write;
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\x7f' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if c.is_ascii() => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}

/// A 16-hex-char keyed HMAC-SHA256 digest of the device IDs in `env` (`app/catalog.py:1437-1457`).
/// Returns `None` without a key, when the service has no identity keys, or when all values are empty.
pub fn identity_digest(svc: &Value, env: &HashMap<String, String>, key: &str) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    let keys = identity_keys(svc);
    if keys.is_empty() {
        return None;
    }
    let pairs: Vec<(String, String)> = keys
        .keys()
        .map(|name| {
            let val = env.get(name).map(|v| v.trim()).unwrap_or("");
            (name.clone(), val.to_owned())
        })
        .collect();
    if !pairs.iter().any(|(_, v)| !v.is_empty()) {
        return None;
    }
    let outer = hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes());
    let subkey_tag = hmac::sign(&outer, IDENTITY_DIGEST_LABEL);
    let inner = hmac::Key::new(hmac::HMAC_SHA256, subkey_tag.as_ref());
    let payload = py_json_dumps_pairs(&pairs);
    let digest_tag = hmac::sign(&inner, payload.as_bytes());
    let full = hex::encode(digest_tag.as_ref());
    Some(full[..16].to_owned())
}

/// Compute `identity_digest` for a single container (`app/orchestrator.py:_identity_entry`).
/// Keyed with `state.active_key()` (never `enroll_token`). Caches inspected env values per
/// container ID up to 1024 entries.
pub async fn container_identity_digest(
    state: &WorkerState,
    container_id: &str,
    slug: &str,
) -> Option<String> {
    if container_id.is_empty() {
        return None;
    }
    let svc = guards::service_data(state, slug)?;
    let key = state.active_key()?;
    let cached = {
        let map = state
            .identity_values
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.get(container_id).cloned()
    };
    let values = match cached {
        Some(v) => v,
        None => {
            let names = identity_keys(svc);
            if names.is_empty() {
                return None;
            }
            let inspected = state.docker.inspect_container(container_id).await.ok()?;
            let env_list = inspected
                .pointer("/Config/Env")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut env_map = HashMap::new();
            for entry in env_list {
                if let Some(s) = entry.as_str()
                    && let Some((k, v)) = s.split_once('=')
                {
                    env_map.insert(k.to_owned(), v.to_owned());
                }
            }
            let filtered: HashMap<String, String> = names
                .keys()
                .map(|name| {
                    let val = env_map.get(name).cloned().unwrap_or_default();
                    (name.clone(), val)
                })
                .collect();
            let mut map = state
                .identity_values
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if map.len() > IDENTITY_CACHE_LIMIT {
                map.clear();
            }
            map.insert(container_id.to_owned(), filtered.clone());
            filtered
        }
    };
    identity_digest(svc, &values, key.expose())
}

/// The digest of every copy of `slug` on this worker, by copy number, before a removal
/// (`app/orchestrator.py:copy_identity_digests`).
pub async fn copy_identity_digests(state: &WorkerState, slug: &str) -> BTreeMap<String, String> {
    let mut digests = BTreeMap::new();
    let Ok(instances) = lifecycle::service_instances(state, slug).await else {
        return digests;
    };
    for container in instances {
        let cid = guards::id_of(&container);
        if let Some(digest) = container_identity_digest(state, cid, slug).await {
            let inst = guards::instance_of(&container);
            digests.insert(inst.to_string(), digest);
        }
    }
    digests
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn identity_keys_excludes_secrets_and_reads_per_device_and_identifier() {
        let svc = json!({
            "docker": {
                "env": [
                    {"key": "DEVICE_NAME", "identifier": true, "label": "Device Name"},
                    {"key": "NODE_UUID", "per_device": true},
                    {"key": "API_TOKEN", "per_device": true, "secret": true},
                    {"key": "NORMAL_VAR"}
                ]
            }
        });
        let keys = identity_keys(&svc);
        assert_eq!(keys.len(), 2);
        assert_eq!(
            keys.get("DEVICE_NAME").map(String::as_str),
            Some("Device Name")
        );
        assert_eq!(keys.get("NODE_UUID").map(String::as_str), Some("NODE_UUID"));
        assert!(!keys.contains_key("API_TOKEN"));
    }

    #[test]
    fn identity_digest_matches_python_3x_hmac_byte_for_byte() {
        // Verified against Python 3.x:
        // subkey = hmac.new(b"k", b"cashpilot-identity-digest-v1", hashlib.sha256).digest()
        // hmac.new(subkey, json.dumps([["A", "1"], ["B", "two"]]).encode(), hashlib.sha256).hexdigest()[:16]
        let svc = json!({
            "docker": {
                "env": [
                    {"key": "B", "identifier": true},
                    {"key": "A", "per_device": true}
                ]
            }
        });
        let mut env = HashMap::new();
        env.insert("A".to_owned(), " 1 ".to_owned());
        env.insert("B".to_owned(), "two".to_owned());
        let digest = identity_digest(&svc, &env, "k").unwrap();
        assert_eq!(digest, "6687949fa55047fb");
        assert_eq!(
            py_json_dumps_pairs(&[
                ("A".to_owned(), "1".to_owned()),
                ("B".to_owned(), "two".to_owned())
            ]),
            r#"[["A", "1"], ["B", "two"]]"#
        );
        // DEL (0x7f) is escaped as \u007f, matching Python json.dumps.
        assert_eq!(
            py_json_dumps_pairs(&[("K".to_owned(), "\x7f".to_owned())]),
            r#"[["K", "\u007f"]]"#
        );
        // Empty values or empty key return None.
        assert!(identity_digest(&svc, &env, "").is_none());
        assert!(identity_digest(&svc, &HashMap::new(), "k").is_none());
    }
}
