//! Credential redaction for tunnel messages and errors (`proxy_tunnel.redact`).

use std::{collections::BTreeMap, sync::LazyLock};

use regex::Regex;
use serde_json::{Map, Value};

use crate::{percent_decode, percent_encode_strict, wireguard};

/// Strip URL userinfo (`scheme://...@`) and mask every secret in both raw and percent-encoded form.
pub fn redact(text: &str, secrets: &[String]) -> String {
    static URL_USERINFO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"([a-zA-Z][a-zA-Z0-9+.-]*://)[^/\s'"]*@"#).unwrap());
    let mut out = URL_USERINFO.replace_all(text, "$1").into_owned();
    for secret in secrets {
        if secret.is_empty() {
            continue;
        }
        out = out.replace(secret.as_str(), "***");
        let encoded = percent_encode_strict(secret);
        if !encoded.is_empty() {
            out = out.replace(encoded.as_str(), "***");
        }
    }
    out
}

/// What a `proxy_auth` value (`user:password@`, percent-encoded) gives away.
pub fn auth_secrets(auth: &str) -> Vec<String> {
    let trimmed = auth.trim_end_matches('@');
    let password = trimmed.split_once(':').map(|(_, p)| p).unwrap_or("");
    let decoded = percent_decode(password);
    [auth.to_owned(), password.to_owned(), decoded]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect()
}

/// Secrets contained in a tunnel's secret files map.
pub fn file_secrets(files: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(k) = files.get("auth_key").filter(|s| !s.is_empty()) {
        out.push(k.clone());
    }
    if let Some(auth) = files.get("proxy_auth").filter(|s| !s.is_empty()) {
        out.extend(auth_secrets(auth));
    }
    if let Some(wg) = files.get("wg_conf").filter(|s| !s.is_empty()) {
        out.extend(wireguard::secret_values(wg));
    }
    out
}

/// Secrets contained in a proxy definition object.
pub fn proxy_secret_values(proxy: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["password", "auth_key", "username"] {
        if let Some(s) = proxy
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.push(s.to_owned());
        }
    }
    if let Some(wg) = proxy
        .get("wg_config")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.extend(wireguard::secret_values(wg));
    }
    out
}
