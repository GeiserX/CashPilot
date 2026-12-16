//! Embedded CashPilot-Desktop (`9aeb83bc`) translations across all 20 shipped locales
//! (full Go locale maps with source-hash staleness filtering applied, plus 4.0 Settings keys),
//! formatted through `cashpilot_i18n::format_desktop` (ICU `{name}`, `plural`, and `select`).

use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

const DESKTOP_MESSAGES_JSON: &str = include_str!("../locales/desktop_messages.json");

type LocaleTable = BTreeMap<String, BTreeMap<String, String>>;

fn table() -> &'static LocaleTable {
    static TABLE: OnceLock<LocaleTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        serde_json::from_str(DESKTOP_MESSAGES_JSON)
            .expect("embedded desktop_messages.json must be valid JSON")
    })
}

/// Return the full translation map for `locale`, or `None` when `locale == "en"`.
pub fn messages_for(locale: &str) -> Option<BTreeMap<String, String>> {
    if locale == cashpilot_i18n::SOURCE {
        return None;
    }
    Some(table().get(locale).cloned().unwrap_or_default())
}

/// Format a raw ICU message template using Go `internal/i18n.Format` rules
/// (arguments, `plural`, `select`, `#` number grouping, and apostrophe escaping).
pub fn format(locale: &str, message: &str, params: &Value) -> String {
    cashpilot_i18n::format_desktop(locale, message, params)
}

/// Look up `key` in `locale` with English fallback and format with JSON parameters
/// (supports numeric arguments for ICU `plural` and string arguments for `select`).
pub fn t_params(locale: &str, key: &str, params: &Value) -> String {
    let tbl = table();
    let template = tbl
        .get(locale)
        .and_then(|m| m.get(key))
        .or_else(|| tbl.get(cashpilot_i18n::SOURCE).and_then(|m| m.get(key)))
        .map(String::as_str)
        .unwrap_or(key);
    format(locale, template, params)
}

/// Look up `key` in `locale` with English fallback and format with `(name, value)` pairs,
/// matching Go `internal/i18n.TL`.
pub fn t(locale: &str, key: &str, args: &[(&str, &str)]) -> String {
    let mut map = Map::with_capacity(args.len());
    for &(name, val) in args {
        map.insert(name.to_owned(), Value::String(val.to_owned()));
    }
    t_params(locale, key, &Value::Object(map))
}
