//! Password step-up approval verification and proxy-start approval HMACs,
//! ported from `app/step_up.py` and `app/worker_api.py:_sign_proxy_start`.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use cashpilot_server_auth::ct_eq_secret;
use ring::hmac;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const APPROVAL_HEADER: &str = "X-CashPilot-Step-Up";
pub const ACTION_CUSTOM_IMAGE: &str = "deploy-custom-image";
pub const ACTION_RESTORE: &str = "restore-backup";
pub const ACTION_LEAVE_ROUTE: &str = "leave-route";
pub const ACTION_DELETE_CRITICAL: &str = "delete-critical-volumes";
pub const ACTION_REVEAL_WALLET_SEED: &str = "reveal-wallet-seed";

pub const APPROVAL_TTL_SECONDS: i64 = 300;
const MAX_TTL_SECONDS: i64 = 900;
const KEY_LABEL: &[u8] = b"cashpilot-step-up-v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepUpError(pub String);

impl std::fmt::Display for StepUpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StepUpError {}

pub struct NonceReplayStore {
    used: Mutex<HashMap<String, i64>>,
}

impl Default for NonceReplayStore {
    fn default() -> Self {
        Self {
            used: Mutex::new(HashMap::new()),
        }
    }
}

fn derive_key(worker_key: &str) -> hmac::Key {
    let outer = hmac::Key::new(hmac::HMAC_SHA256, worker_key.as_bytes());
    let derived = hmac::sign(&outer, KEY_LABEL);
    hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref())
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn reveal_target(slug: &str, worker_client_id: &str) -> String {
    format!("{slug}|{worker_client_id}")
}

/// `step_up.deploy_target`: `slug|image|sha256` of sorted compact JSON `{command, env, volumes}`.
pub fn deploy_target(
    slug: &str,
    image: &str,
    command: Option<&str>,
    env: &BTreeMap<String, String>,
    volumes: &BTreeMap<String, BTreeMap<String, String>>,
) -> String {
    let cmd_val = match command.filter(|c| !c.is_empty()) {
        Some(c) => Value::String(c.to_owned()),
        None => Value::Null,
    };
    let mut env_map = serde_json::Map::new();
    for (k, v) in env {
        env_map.insert(k.clone(), Value::String(v.clone()));
    }
    let mut vol_map = serde_json::Map::new();
    for (src, mount) in volumes {
        let mut inner = serde_json::Map::new();
        for (k, v) in mount {
            inner.insert(k.clone(), Value::String(v.clone()));
        }
        vol_map.insert(src.clone(), Value::Object(inner));
    }
    let mut body = serde_json::Map::new();
    body.insert("command".into(), cmd_val);
    body.insert("env".into(), Value::Object(env_map));
    body.insert("volumes".into(), Value::Object(vol_map));
    // Python json.dumps(..., ensure_ascii=True) escapes non-ASCII UTF-16 units.
    use std::fmt::Write as _;
    let mut encoded = String::new();
    for unit in Value::Object(body).to_string().encode_utf16() {
        if unit <= 126 {
            encoded.push(unit as u8 as char);
        } else {
            let _ = write!(&mut encoded, "\\u{unit:04x}");
        }
    }
    let digest = hex::encode(Sha256::digest(encoded.as_bytes()));
    format!("{slug}|{image}|{digest}")
}

pub fn restore_target(slug: &str, worker_client_id: &str, bundle_sha256: &str) -> String {
    format!("{slug}|{worker_client_id}|{bundle_sha256}")
}

pub fn delete_target(slug: &str, worker_client_id: &str, critical_set: Option<&str>) -> String {
    match critical_set {
        None => format!("{slug}|{worker_client_id}"),
        Some(set) => {
            let digest = hex::encode(Sha256::digest(set.as_bytes()));
            format!("{slug}|{worker_client_id}|{digest}")
        }
    }
}

/// Sign an approval token matching `app/step_up.py:sign` byte-for-byte.
pub fn sign(
    worker_key: &str,
    action: &str,
    target: &str,
    ttl: i64,
    now: Option<i64>,
    nonce: &str,
) -> Result<String, StepUpError> {
    if worker_key.is_empty() {
        return Err(StepUpError(
            "No per-worker key to sign the approval with".to_owned(),
        ));
    }
    let issued = now.unwrap_or_else(now_unix);
    let exp = issued + ttl;
    // Matches Python json.dumps(payload, separators=(",", ":"), sort_keys=True)
    let mut map = serde_json::Map::new();
    map.insert("a".into(), Value::String(action.to_owned()));
    map.insert("exp".into(), Value::Number(exp.into()));
    map.insert("n".into(), Value::String(nonce.to_owned()));
    map.insert("t".into(), Value::String(target.to_owned()));
    let json_bytes = serde_json::to_vec(&Value::Object(map))
        .map_err(|_| StepUpError("Failed to encode approval payload.".to_owned()))?;
    let body = URL_SAFE_NO_PAD.encode(json_bytes);
    let key = derive_key(worker_key);
    let mac = hex::encode(hmac::sign(&key, body.as_bytes()).as_ref());
    Ok(format!("{body}.{mac}"))
}

/// Verify an approval token matching `app/step_up.py:check`.
pub fn check(
    store: &NonceReplayStore,
    worker_key: Option<&str>,
    token: Option<&str>,
    action: &str,
    target: &str,
    now: Option<i64>,
) -> Result<(), StepUpError> {
    let Some(wk) = worker_key.filter(|k| !k.is_empty()) else {
        return Err(StepUpError(
            "This worker is still on the shared fleet key, so it cannot check a password confirmation. Let it finish enrolling (one heartbeat), then try again."
                .to_owned(),
        ));
    };
    let Some(raw) = token.filter(|t| !t.is_empty()) else {
        return Err(StepUpError(
            "The password confirmation is missing or malformed".to_owned(),
        ));
    };
    let Some((body, mac)) = raw.split_once('.') else {
        return Err(StepUpError(
            "The password confirmation is missing or malformed".to_owned(),
        ));
    };
    if mac.contains('.') {
        return Err(StepUpError(
            "The password confirmation is missing or malformed".to_owned(),
        ));
    }
    let key = derive_key(wk);
    let expected = hex::encode(hmac::sign(&key, body.as_bytes()).as_ref());
    if !ct_eq_secret(mac, &expected) {
        return Err(StepUpError(
            "The password confirmation was not signed by this worker's UI".to_owned(),
        ));
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(body)
        .map_err(|_| StepUpError("The password confirmation is malformed".to_owned()))?;
    let payload: Value = serde_json::from_slice(&decoded)
        .map_err(|_| StepUpError("The password confirmation is malformed".to_owned()))?;
    let Some(obj) = payload.as_object() else {
        return Err(StepUpError(
            "The password confirmation is malformed".to_owned(),
        ));
    };
    let current = now.unwrap_or_else(now_unix);
    let Some(exp) = obj.get("exp").and_then(Value::as_i64) else {
        return Err(StepUpError(
            "The password confirmation has expired; confirm again".to_owned(),
        ));
    };
    if exp <= current {
        return Err(StepUpError(
            "The password confirmation has expired; confirm again".to_owned(),
        ));
    }
    if exp - current > MAX_TTL_SECONDS {
        return Err(StepUpError(
            "The password confirmation claims too long a life".to_owned(),
        ));
    }
    let a = obj.get("a").and_then(Value::as_str);
    let t = obj.get("t").and_then(Value::as_str);
    if a != Some(action) || t != Some(target) {
        return Err(StepUpError(
            "The password confirmation was given for another action".to_owned(),
        ));
    }
    let Some(nonce) = obj
        .get("n")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(StepUpError(
            "The password confirmation is malformed".to_owned(),
        ));
    };
    let mut used = store.used.lock().unwrap_or_else(|e| e.into_inner());
    used.retain(|_, until| *until > current);
    if used.contains_key(nonce) {
        return Err(StepUpError(
            "The password confirmation was already used; confirm again".to_owned(),
        ));
    }
    used.insert(nonce.to_owned(), exp);
    Ok(())
}

/// Sign proxy-start group approval matching `app/worker_api.py:_sign_proxy_start`.
pub fn sign_proxy_start(
    key: &[u8; 32],
    slug: &str,
    proxy_id: i64,
    targets: &BTreeMap<String, String>,
) -> String {
    let mut map = serde_json::Map::new();
    for (k, v) in targets {
        map.insert(k.clone(), Value::String(v.clone()));
    }
    // Python json.dumps([slug, proxy_id, targets], sort_keys=True) uses ", " and ": "
    let payload = format!(
        "[{}, {}, {}]",
        serde_json::to_string(slug).unwrap_or_default(),
        proxy_id,
        format_py_dict(&map)
    );
    let hmac_key = hmac::Key::new(hmac::HMAC_SHA256, key);
    hex::encode(hmac::sign(&hmac_key, payload.as_bytes()).as_ref())
}

fn format_py_dict(map: &serde_json::Map<String, Value>) -> String {
    let mut out = String::from("{");
    for (i, (k, v)) in map.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&serde_json::to_string(k).unwrap_or_default());
        out.push_str(": ");
        out.push_str(&serde_json::to_string(v).unwrap_or_default());
    }
    out.push('}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn checked(key: Option<&str>, token: &str) -> Result<(), String> {
        let store = NonceReplayStore::default();
        check(
            &store,
            key,
            Some(token),
            ACTION_RESTORE,
            "storj|box",
            Some(NOW),
        )
        .map_err(|e| e.0)
    }

    fn signed(ttl: i64) -> String {
        sign(
            "own",
            ACTION_RESTORE,
            "storj|box",
            ttl,
            Some(NOW),
            &uuid::Uuid::new_v4().to_string(),
        )
        .unwrap()
    }

    #[test]
    fn an_approval_counts_only_while_it_is_fresh_and_as_it_was_signed() {
        assert_eq!(checked(Some("own"), &signed(APPROVAL_TTL_SECONDS)), Ok(()));
        assert_eq!(checked(Some("own"), &signed(MAX_TTL_SECONDS)), Ok(()));

        // The same signature under other contents.
        let good = signed(300);
        let (body, mac) = good.split_once('.').unwrap();
        let text = String::from_utf8(URL_SAFE_NO_PAD.decode(body).unwrap()).unwrap();
        let other = URL_SAFE_NO_PAD.encode(text.replace("storj|box", "storj|xob"));
        assert_ne!(other, body);

        for (n, (key, token, says)) in [
            (Some("own"), signed(0), "has expired"),
            (Some("own"), signed(-1), "has expired"),
            (Some("own"), signed(MAX_TTL_SECONDS + 1), "too long a life"),
            (
                Some("own"),
                format!("{other}.{mac}"),
                "not signed by this worker's UI",
            ),
            (
                Some("other"),
                good.clone(),
                "not signed by this worker's UI",
            ),
            (Some("own"), body.to_owned(), "missing or malformed"),
            (None, good.clone(), "still on the shared fleet key"),
            (Some(""), good.clone(), "still on the shared fleet key"),
        ]
        .into_iter()
        .enumerate()
        {
            let refused = checked(key, &token).unwrap_err();
            assert!(refused.contains(says), "case {n}: {refused}");
        }
    }
}
