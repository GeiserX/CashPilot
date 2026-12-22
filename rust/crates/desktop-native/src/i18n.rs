//! Go `internal/i18n.T` for the B19c crates: one process-wide UI language (Go keeps it
//! in a package global), English until the app sets another.

use serde_json::{Map, Value};
use std::sync::RwLock;

static LOCALE: RwLock<String> = RwLock::new(String::new());

/// Sets the language later messages are written in (Go `i18n.SetLocale`).
pub fn set_locale(locale: &str) {
    if let Ok(mut l) = LOCALE.write() {
        *l = locale.to_owned();
    }
}

fn locale() -> String {
    let l = LOCALE.read().map(|l| l.clone()).unwrap_or_default();
    if l.is_empty() { "en".to_owned() } else { l }
}

/// A message argument: Go passes strings and numbers.
pub enum Arg<'a> {
    S(&'a str),
    N(i64),
}

/// Go `i18n.T(key, name, value, ...)`.
pub fn t(key: &str, args: &[(&str, Arg<'_>)]) -> String {
    let mut map = Map::with_capacity(args.len());
    for (name, value) in args {
        let v = match value {
            Arg::S(s) => Value::String((*s).to_owned()),
            Arg::N(n) => Value::from(*n),
        };
        map.insert((*name).to_owned(), v);
    }
    cashpilot_desktop_app::i18n::t_params(&locale(), key, &Value::Object(map))
}

/// [`t`] with string arguments only.
pub fn ts(key: &str, args: &[(&str, &str)]) -> String {
    let args: Vec<(&str, Arg<'_>)> = args.iter().map(|(k, v)| (*k, Arg::S(v))).collect();
    t(key, &args)
}
