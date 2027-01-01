//! Embedded Desktop translations across all 20 shipped locales, generated from the locale
//! files of the Desktop screens and native app by `build.rs`, with stale translations omitted,
//! formatted through `cashpilot_i18n::format_desktop` (ICU `{name}`, `plural`, and `select`).

use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

const DESKTOP_MESSAGES_JSON: &str =
    include_str!(concat!(env!("OUT_DIR"), "/desktop_messages.json"));

type LocaleTable = BTreeMap<String, BTreeMap<String, String>>;

/// The app and the Windows installer use the same compiled messages.
pub fn table() -> &'static LocaleTable {
    static TABLE: OnceLock<LocaleTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        serde_json::from_str(DESKTOP_MESSAGES_JSON)
            .expect("embedded desktop_messages.json must be valid JSON")
    })
}

/// The language Go text follows now (Go `internal/i18n` `current`, i18n.go:143-151): the
/// app sets it wherever it settles the active language (Go `applyLanguage`,
/// i18n_app.go:64), and backend messages such as the GPU hints read it. Empty reads as
/// English. Tests keep it per thread, so parallel tests that start an app do not race.
#[cfg(not(test))]
static CURRENT: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());
#[cfg(test)]
thread_local! {
    static CURRENT: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Make `code` the language [`current`] reports (Go `i18n.SetLocale`).
pub fn set_current(code: &str) {
    #[cfg(not(test))]
    {
        *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = code.to_owned();
    }
    #[cfg(test)]
    CURRENT.with(|c| *c.borrow_mut() = code.to_owned());
}

/// The language Go text uses now (Go `i18n.Current`), English when none was set.
pub fn current() -> String {
    #[cfg(not(test))]
    let code = CURRENT.read().unwrap_or_else(|e| e.into_inner()).clone();
    #[cfg(test)]
    let code = CURRENT.with(|c| c.borrow().clone());
    if code.trim().is_empty() {
        cashpilot_i18n::SOURCE.to_owned()
    } else {
        code
    }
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

/// [`t`] in the [`current`] language.
pub fn say(key: &str, args: &[(&str, &str)]) -> String {
    t(&current(), key, args)
}

/// Two sentences, one after the other, as the current language joins them. A message has no full
/// stop at its end, but what Docker says can have one.
pub fn join(first: &str, then: &str) -> String {
    let args = [
        ("first", first.trim_end_matches(['.', '。'])),
        ("then", then),
    ];
    say("go.runtime.recover.join", &args)
}
