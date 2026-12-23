//! Synthetic presence flags only for the first two entries.
use serde_json::{Value, json};

fn resolve_source(env: &Value, key: &str, set_via_env: bool) -> String {
    if let Some(explicit) = env
        .get("sources")
        .and_then(|s| s.get(key))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return explicit.to_owned();
    }
    if set_via_env {
        "env".to_owned()
    } else {
        "default".to_owned()
    }
}

pub fn info(env: &Value) -> Value {
    let fleet = env["CASHPILOT_API_KEY"] == true;
    let fleet_source = resolve_source(env, "CASHPILOT_API_KEY", fleet);
    let secret_env = env["CASHPILOT_SECRET_KEY"] == true;
    let secret_source = resolve_source(env, "CASHPILOT_SECRET_KEY", secret_env);
    let mut result = vec![
        json!({"key":"CASHPILOT_API_KEY","label":"Fleet API Key","secret":true,
            "read_only":fleet || fleet_source != "default","source":fleet_source,
            "description":"Bearer token for worker-to-UI authentication",
            "set_via_env":fleet,"is_set":fleet}),
        json!({"key":"CASHPILOT_SECRET_KEY","label":"Session Secret Key","secret":true,
            "read_only":true,"source":secret_source,
            "description":"Secret for JWT session tokens — change from default for security",
            "set_via_env":secret_env,"is_set":true}),
    ];
    for (key, label, default, desc) in [
        (
            "CASHPILOT_HOSTNAME_PREFIX",
            "Hostname Prefix",
            "cashpilot",
            "Containers named {prefix}-{service}",
        ),
        (
            "CASHPILOT_COLLECT_INTERVAL",
            "Collect Interval (min)",
            "60",
            "Minutes between automatic earnings collection",
        ),
        (
            "CASHPILOT_DATA_DIR",
            "Data Directory",
            "/data",
            "Directory containing the SQLite database",
        ),
        (
            "TZ",
            "System Timezone",
            "",
            "Container timezone in IANA format (e.g. Europe/Madrid)",
        ),
    ] {
        let raw = env[key].as_str().filter(|s| !s.is_empty());
        let set_via_env = raw.is_some();
        let source = resolve_source(env, key, set_via_env);
        let read_only = key == "CASHPILOT_DATA_DIR" || set_via_env || source != "default";
        result.push(
            json!({"key":key,"label":label,"secret":false,"read_only":read_only,"source":source,
            "description":desc,"set_via_env":set_via_env,"value":raw.unwrap_or(default)}),
        );
    }
    Value::Array(result)
}

/// Localized labels for the two dashboard API key entries in `GET /api/env-info`
/// (3.x `app/main.py:14999-15014`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvLabels {
    pub admin_key: String,
    pub admin_key_desc: String,
    pub readonly_key: String,
    pub readonly_key_desc: String,
}

impl Default for EnvLabels {
    fn default() -> Self {
        Self {
            admin_key: "Admin API Key".to_owned(),
            admin_key_desc: "Bearer token for API access without a session. Grants owner rights"
                .to_owned(),
            readonly_key: "Read-only API Key".to_owned(),
            readonly_key_desc: "Bearer token for reporting only, on a few read-only endpoints"
                .to_owned(),
        }
    }
}

/// Trim Unicode whitespace plus ASCII file/group/record/unit separators
/// (`U+001C..=U+001F`), matching Python `str.strip()`.
pub fn trim_py_whitespace(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// Production `GET /api/env-info` payload matching 3.x `app/main.py:14991-15067`.
pub fn live_info(lookup: impl Fn(&str) -> Option<String>, labels: &EnvLabels) -> Value {
    let env_defs: [(&str, &str, bool, bool, &str, &str); 8] = [
        (
            "CASHPILOT_API_KEY",
            "Fleet API Key",
            true,
            false,
            "",
            "Bearer token for worker-to-UI authentication",
        ),
        (
            "CASHPILOT_ADMIN_API_KEY",
            labels.admin_key.as_str(),
            true,
            true,
            "",
            labels.admin_key_desc.as_str(),
        ),
        (
            "CASHPILOT_READONLY_API_KEY",
            labels.readonly_key.as_str(),
            true,
            true,
            "",
            labels.readonly_key_desc.as_str(),
        ),
        (
            "CASHPILOT_SECRET_KEY",
            "Session Secret Key",
            true,
            false,
            "changeme-generate-a-random-secret",
            "Secret for JWT session tokens — change from default for security",
        ),
        (
            "CASHPILOT_HOSTNAME_PREFIX",
            "Hostname Prefix",
            false,
            false,
            "cashpilot",
            "Containers named {prefix}-{service}",
        ),
        (
            "CASHPILOT_COLLECT_INTERVAL",
            "Collect Interval (min)",
            false,
            false,
            "60",
            "Minutes between automatic earnings collection",
        ),
        (
            "CASHPILOT_DATA_DIR",
            "Data Directory",
            false,
            true,
            "/data",
            "Directory containing the SQLite database",
        ),
        (
            "TZ",
            "System Timezone",
            false,
            false,
            "",
            "Container timezone in IANA format (e.g. Europe/Madrid)",
        ),
    ];

    let mut result = Vec::with_capacity(env_defs.len());
    for (key, label, secret, read_only, default, desc) in env_defs {
        // `app/main.py:15046`: CASHPILOT_API_KEY goes through `fleet_key.env_key()`,
        // so whitespace-only values read as unset.
        let raw = lookup(key).unwrap_or_default();
        let raw = if key == "CASHPILOT_API_KEY" {
            if trim_py_whitespace(&raw).is_empty() {
                String::new()
            } else {
                raw
            }
        } else {
            raw
        };
        let set_via_env = !raw.is_empty();
        let entry = if key == "CASHPILOT_SECRET_KEY" {
            json!({
                "key": key,
                "label": label,
                "secret": secret,
                "read_only": true,
                "description": desc,
                "set_via_env": set_via_env,
                "is_set": true,
            })
        } else if secret {
            json!({
                "key": key,
                "label": label,
                "secret": secret,
                "read_only": read_only,
                "description": desc,
                "set_via_env": set_via_env,
                "is_set": set_via_env,
            })
        } else {
            let value = if raw.is_empty() {
                default
            } else {
                raw.as_str()
            };
            json!({
                "key": key,
                "label": label,
                "secret": secret,
                "read_only": read_only,
                "description": desc,
                "set_via_env": set_via_env,
                "value": value,
            })
        };
        result.push(entry);
    }
    Value::Array(result)
}
