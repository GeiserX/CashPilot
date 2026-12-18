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
