//! The worker's English texts, read from the same `app/i18n/en.json` 3.x formats its
//! errors from (`app.i18n.t`), so every refusal this listener writes is 3.x's byte for byte.

use std::sync::LazyLock;

use serde_json::Value;

static ENGLISH: LazyLock<Value> = LazyLock::new(|| {
    cashpilot_bundled_assets::locale_json("en")
        .and_then(|raw| serde_json::from_slice(raw).ok())
        .unwrap_or(Value::Null)
});

/// `app.i18n.t(key, **params)` for the worker, which always answers in English.
/// An unknown key reads as the key itself, as 3.x shows it.
pub fn t(key: &str, params: Value) -> String {
    match ENGLISH.get(key).and_then(Value::as_str) {
        Some(message) => cashpilot_i18n::format_message("en", message, &params),
        None => key.to_owned(),
    }
}
