//! Embedded CashPilot-Desktop (`9aeb83bc`) translations for `go.app.*`, `language.*`,
//! and `tray.*` across all 20 shipped locales.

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

/// Look up `key` in `locale` with English fallback and substitute `{name}` arguments,
/// matching Go `internal/i18n.T`.
pub fn t(locale: &str, key: &str, args: &[(&str, &str)]) -> String {
    let tbl = table();
    let template = tbl
        .get(locale)
        .and_then(|m| m.get(key))
        .or_else(|| tbl.get(cashpilot_i18n::SOURCE).and_then(|m| m.get(key)))
        .map(String::as_str)
        .unwrap_or(key);
    let mut out = template.to_owned();
    for &(name, val) in args {
        let needle = format!("{{{name}}}");
        out = out.replace(&needle, val);
    }
    out
}
