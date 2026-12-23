//! Earner credentials outside Docker's container config (`CASHPILOT_EARNER_SECRETS=file`),
//! ported from `app/secret_env.py`.
//!
//! Shared constants and read-side helpers (`is_shimmed`, `logical_view`) used by
//! container status reporting and compatible with the deploy-side `secret_env` module.

use serde_json::Value;

/// Path and filename constants shared with the `cashpilot-env` shim.
pub mod shim_format {
    /// Directory inside the earner where the secret volume is mounted.
    pub const SECRET_DIR: &str = "/run/cashpilot-secret";
    /// Executable shim binary name inside `SECRET_DIR`.
    pub const SHIM_NAME: &str = "cashpilot-env";
    /// Full path to the shim entrypoint inside the earner.
    pub const SHIM_PATH: &str = "/run/cashpilot-secret/cashpilot-env";
    /// Secret environment file name inside `SECRET_DIR`.
    pub const ENV_NAME: &str = "env";
}

pub use shim_format::{ENV_NAME, SECRET_DIR, SHIM_NAME, SHIM_PATH};

pub const LABEL_KEYS: &str = "cashpilot.secret-env";
pub const LABEL_ENTRYPOINT_LEN: &str = "cashpilot.secret-env-entrypoint";
pub const VOLUME_LABEL: &str = "cashpilot.secret-env-for";
pub const VOLUME_PREFIX: &str = "cashpilot-secret-";

/// True when the inspected container runs through the `cashpilot-env` shim and carries
/// the secret-key label (`secret_env.is_shimmed`).
pub fn is_shimmed(attrs: &Value) -> bool {
    let Some(config) = attrs.get("Config").and_then(Value::as_object) else {
        return false;
    };
    let entrypoint_is_shim = config
        .get("Entrypoint")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.len() == 1 && arr[0].as_str() == Some(SHIM_PATH));
    if !entrypoint_is_shim {
        return false;
    }
    config
        .get("Labels")
        .and_then(Value::as_object)
        .is_some_and(|labels| labels.contains_key(LABEL_KEYS))
}

/// The earner's own entrypoint and the secret variable names stored in its credentials file,
/// for drift-comparison shape reporting (`secret_env.logical_view`).
pub fn logical_view(attrs: &Value) -> (Option<Vec<String>>, Vec<String>) {
    let config = attrs.get("Config").and_then(Value::as_object);
    let labels = config
        .and_then(|c| c.get("Labels"))
        .and_then(Value::as_object);
    let n = labels
        .and_then(|l| l.get(LABEL_ENTRYPOINT_LEN))
        .and_then(Value::as_str)
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let cmd: Vec<String> = config
        .and_then(|c| c.get("Cmd"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|v| match v.as_str() {
                    Some(s) => s.to_owned(),
                    None => v.to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let entrypoint = if n == 0 || cmd.is_empty() {
        None
    } else {
        Some(cmd.into_iter().take(n).collect())
    };
    let keys: Vec<String> = labels
        .and_then(|l| l.get(LABEL_KEYS))
        .and_then(Value::as_str)
        .unwrap_or("")
        .split(',')
        .filter(|k| !k.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    (entrypoint, keys)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn is_shimmed_and_logical_view_match_3x() {
        let shimmed = json!({
            "Config": {
                "Entrypoint": [SHIM_PATH],
                "Cmd": ["/usr/bin/earner", "--flag", "val"],
                "Labels": {
                    LABEL_KEYS: "EARNFM_TOKEN,API_SECRET",
                    LABEL_ENTRYPOINT_LEN: "1"
                }
            }
        });
        assert!(is_shimmed(&shimmed));
        let (ep, keys) = logical_view(&shimmed);
        assert_eq!(ep, Some(vec!["/usr/bin/earner".to_owned()]));
        assert_eq!(
            keys,
            vec!["EARNFM_TOKEN".to_owned(), "API_SECRET".to_owned()]
        );

        let no_ep = json!({
            "Config": {
                "Entrypoint": [SHIM_PATH],
                "Cmd": ["--arg"],
                "Labels": {
                    LABEL_KEYS: "TOKEN",
                    LABEL_ENTRYPOINT_LEN: "0"
                }
            }
        });
        assert!(is_shimmed(&no_ep));
        assert_eq!(logical_view(&no_ep), (None, vec!["TOKEN".to_owned()]));

        let plain = json!({
            "Config": {
                "Entrypoint": ["/usr/bin/earner"],
                "Labels": {
                    "cashpilot.secrets-file": "true"
                }
            }
        });
        assert!(!is_shimmed(&plain));
    }
}
