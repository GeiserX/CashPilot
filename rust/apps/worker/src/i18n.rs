//! Per-request worker translations, read from the bundled `app/i18n/*.json` catalogs
//! using `cashpilot_i18n::Catalog::web` (`app.i18n.t` + `LocaleMiddleware`).

use std::{collections::HashMap, future::Future, sync::LazyLock};

use axum::http::{HeaderMap, header};
use serde_json::Value;

tokio::task_local! {
    static CURRENT_LOCALE: &'static str;
}

static ENGLISH: LazyLock<Value> = LazyLock::new(|| {
    cashpilot_bundled_assets::locale_json("en")
        .and_then(|raw| serde_json::from_slice(raw).ok())
        .unwrap_or(Value::Null)
});

static RAW_LOCALES: LazyLock<HashMap<&'static str, Value>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    for &(code, _) in &cashpilot_i18n::LANGUAGES {
        if code == cashpilot_i18n::SOURCE {
            continue;
        }
        if let Some(val) = cashpilot_bundled_assets::locale_json(code)
            .and_then(|raw| serde_json::from_slice::<Value>(raw).ok())
        {
            map.insert(code, val);
        }
    }
    map
});

static CATALOGS: LazyLock<HashMap<&'static str, cashpilot_i18n::Catalog<'static>>> =
    LazyLock::new(|| {
        let mut map = HashMap::new();
        map.insert(
            cashpilot_i18n::SOURCE,
            cashpilot_i18n::Catalog::web(cashpilot_i18n::SOURCE, &ENGLISH, &Value::Null),
        );
        for (&code, translated) in RAW_LOCALES.iter() {
            map.insert(
                code,
                cashpilot_i18n::Catalog::web(code, &ENGLISH, translated),
            );
        }
        map
    });

/// Active locale for the current async task, defaulting to English outside a request.
pub fn current_locale() -> &'static str {
    CURRENT_LOCALE
        .try_with(|locale| *locale)
        .unwrap_or(cashpilot_i18n::SOURCE)
}

/// Run an async future with `locale` bound for `t(...)` calls.
pub async fn with_locale<F: Future>(locale: &'static str, fut: F) -> F::Output {
    CURRENT_LOCALE.scope(locale, fut).await
}

/// Resolve the request locale from `Cookie` (`cp-lang`) and `Accept-Language`.
pub fn resolve_from_headers(headers: &HeaderMap) -> &'static str {
    let cookie = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| {
            raw.split(';')
                .filter_map(|part| {
                    let (name, value) = part.trim().split_once('=')?;
                    (name == cashpilot_i18n::COOKIE).then(|| value.trim().to_owned())
                })
                .next_back()
        });
    let accept_language = headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok());
    cashpilot_i18n::resolve(None, cookie.as_deref(), accept_language)
}

/// `app.i18n.t(key, **params)` in the current request's locale (English outside a request).
/// An unknown key reads as the key itself, as 3.x shows it.
pub fn t(key: &str, params: Value) -> String {
    let locale = current_locale();
    match CATALOGS
        .get(locale)
        .or_else(|| CATALOGS.get(cashpilot_i18n::SOURCE))
    {
        Some(cat) => cat.t(key, &params),
        None => key.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn guard_held_keys_resolve_in_every_bundled_locale() {
        let keys = [
            "reason.held.restore_unfinished",
            "reason.held.start_failed",
            "reason.held.stop_failed",
        ];
        for &(code, _) in &cashpilot_i18n::LANGUAGES {
            let cat = CATALOGS
                .get(code)
                .unwrap_or_else(|| panic!("missing bundled catalog for locale {code}"));
            for key in keys {
                assert!(
                    cat.lookup(key).is_some(),
                    "locale {code} is missing key {key}"
                );
                assert!(
                    !cat.is_fallback(key),
                    "locale {code} fell back to English for key {key}"
                );
            }
            let start_msg = cat.t("reason.held.start_failed", &json!({ "error": "boom" }));
            assert!(
                start_msg.contains("boom") && start_msg != "reason.held.start_failed",
                "locale {code} did not format reason.held.start_failed: {start_msg}"
            );
            let stop_msg = cat.t(
                "reason.held.stop_failed",
                &json!({ "error": "boom", "reason": "broken" }),
            );
            assert!(
                stop_msg.contains("boom")
                    && stop_msg.contains("broken")
                    && stop_msg != "reason.held.stop_failed",
                "locale {code} did not format reason.held.stop_failed: {stop_msg}"
            );
        }
    }

    #[test]
    fn held_start_and_stop_failed_include_subject_in_non_pro_drop_locales() {
        for (code, prefix) in [("en", "it "), ("de", "er "), ("fr", "il "), ("nl", "hij ")] {
            let cat = CATALOGS
                .get(code)
                .unwrap_or_else(|| panic!("missing bundled catalog for locale {code}"));
            let start_msg = cat.t("reason.held.start_failed", &json!({ "error": "boom" }));
            let stop_msg = cat.t(
                "reason.held.stop_failed",
                &json!({ "error": "boom", "reason": "broken" }),
            );
            assert!(
                start_msg.starts_with(prefix),
                "locale {code} reason.held.start_failed must start with {prefix:?}: {start_msg}"
            );
            assert!(
                stop_msg.starts_with(prefix),
                "locale {code} reason.held.stop_failed must start with {prefix:?}: {stop_msg}"
            );
        }
    }
}
