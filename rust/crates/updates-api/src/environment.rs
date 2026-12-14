//! Synthetic presence flags only for the first two entries.
use serde_json::{Value, json};

pub fn info(env: &Value) -> Value {
    let fleet = env["CASHPILOT_API_KEY"] == true;
    let mut result = vec![
        json!({"key":"CASHPILOT_API_KEY","label":"Fleet API Key","secret":true,
            "read_only":false,"description":"Bearer token for worker-to-UI authentication",
            "set_via_env":fleet,"is_set":fleet}),
        json!({"key":"CASHPILOT_SECRET_KEY","label":"Session Secret Key","secret":true,
            "read_only":true,"description":"Secret for JWT session tokens — change from default for security",
            "set_via_env":env["CASHPILOT_SECRET_KEY"] == true,"is_set":true}),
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
        result.push(
            json!({"key":key,"label":label,"secret":false,"read_only":key == "CASHPILOT_DATA_DIR",
            "description":desc,"set_via_env":raw.is_some(),"value":raw.unwrap_or(default)}),
        );
    }
    Value::Array(result)
}
