//! Only dashboard entries are bundled. English owns the keys and fallback text.
use cashpilot_i18n::{Catalog, SOURCE, match_locale};
use serde_json::Value;
use std::sync::LazyLock;

static MESSAGES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/dashboard.json")))
        .expect("build script emitted invalid dashboard catalogs")
});

pub(super) fn dashboard_catalog(locale: &str) -> Catalog<'static> {
    let locale = match_locale(&[locale]).unwrap_or(SOURCE);
    Catalog::web(locale, &MESSAGES[SOURCE], &MESSAGES[locale])
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_dashboard::view::labels;
    use cashpilot_i18n::LANGUAGES;

    #[test]
    fn every_picker_language_has_a_compact_catalog() {
        for (code, _) in LANGUAGES {
            let messages = MESSAGES[code].as_object().unwrap();
            assert!(messages.contains_key("dashboard.heading"), "{code}");
            assert!(!messages.contains_key("base.nav.dashboard"), "{code}");
            assert_eq!(dashboard_catalog(code).locale(), code);
        }
    }

    #[test]
    fn stale_and_missing_entries_fall_back_individually() {
        let mut es = MESSAGES["es"].clone();
        es["dashboard.heading"]["source"] = Value::from("stale");
        es.as_object_mut().unwrap().remove("app.status.running");
        let catalog = Catalog::web("es", &MESSAGES[SOURCE], &es);
        let labels = labels(&catalog);
        assert_eq!(labels.title, "Dashboard");
        assert_eq!(labels.running, "Running");
        assert_eq!(labels.balance, "Saldo");
        assert_eq!(labels.language, "es");
    }
}
