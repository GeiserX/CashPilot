// The standalone CSR and hydration fixtures do not use host catalogs.
#[cfg(not(any(feature = "ssr", feature = "desktop")))]
fn main() {}

#[cfg(any(feature = "ssr", feature = "desktop"))]
fn main() {
    use cashpilot_i18n::{LANGUAGES, SOURCE};
    use serde_json::{Map, Value};
    use std::{collections::BTreeSet, env, fs, path::PathBuf};

    // Web keys consumed by cashpilot_dashboard::view::labels and the WebView.
    // Keep each translated entry intact so Catalog::web can verify its stamp.
    const KEYS: &[&str] = &[
        "dashboard.heading",
        "dashboard.money.balance",
        "dashboard.chart.title",
        "base.total.title",
        "app.coll.incomplete",
        "app.status.unknown",
        "dashboard.money.no_readings",
        "dashboard.services.title",
        "app.col.service",
        "app.col.status",
        "app.col.balance",
        "app.status.running",
        "app.status.stopped",
        "app.status.external",
        "app.row.no_reading",
        "app.services.empty_title",
        "dashboard.cred.loading",
        "app.load_failed",
        "dashboard.refresh",
        "app.retry",
        "app.stats.refresh_failed",
        "app.services.refreshed",
    ];

    // Read the components' message inventories, but take both source text
    // and translation stamps from the same web catalogs as the dashboard.
    let mut screen_keys = BTreeSet::from([
        "base.nav.aria".to_owned(),
        "base.nav.dashboard".to_owned(),
        "base.nav.fleet".to_owned(),
        "base.nav.catalog".to_owned(),
        "base.nav.payouts".to_owned(),
        "base.nav.activity".to_owned(),
        "base.nav.settings".to_owned(),
        "base.add_service".to_owned(),
        "dashboard.heading".to_owned(),
        // account-ui supplies its own fallback for account-specific messages.
        // Include the existing shared labels in the web catalog.
        "app.cancel".to_owned(),
        "app.progress.earned_total".to_owned(),
        "payouts.income.format_cashpilot".to_owned(),
        "app.col.balance".to_owned(),
        "app.col.service".to_owned(),
        "app.status.unknown".to_owned(),
        "base.stepup.confirm".to_owned(),
        "dashboard.usage.server".to_owned(),
        "fleet.col.box".to_owned(),
    ]);
    for component in ["catalog-ui", "preferences-ui", "fleet-ui"] {
        let path = format!("../../crates/{component}/src/en.json");
        println!("cargo:rerun-if-changed={path}");
        let inventory: Map<String, Value> =
            serde_json::from_slice(&fs::read(&path).unwrap_or_else(|err| panic!("{path}: {err}")))
                .unwrap_or_else(|err| panic!("{path}: {err}"));
        screen_keys.extend(inventory.into_iter().map(|(key, _)| key));
    }

    let mut screens = Map::new();
    let mut catalogs = Map::new();
    for (locale, _) in LANGUAGES {
        let path = format!("../../../app/i18n/{locale}.json");
        println!("cargo:rerun-if-changed={path}");
        let bytes = fs::read(&path).unwrap_or_else(|err| panic!("{path}: {err}"));
        let mut messages: Map<String, Value> =
            serde_json::from_slice(&bytes).unwrap_or_else(|err| panic!("{path}: {err}"));
        let screen: Map<String, Value> = messages
            .iter()
            .filter(|(key, _)| screen_keys.contains(*key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if locale == SOURCE {
            for key in &screen_keys {
                assert!(
                    screen.get(key).is_some_and(Value::is_string),
                    "{path} missing {key}"
                );
            }
        }
        screens.insert(locale.to_owned(), Value::Object(screen));
        messages.retain(|key, _| KEYS.contains(&key.as_str()));
        if locale == SOURCE {
            for &key in KEYS {
                assert!(
                    messages.get(key).is_some_and(Value::is_string),
                    "{path} missing {key}"
                );
            }
        }
        catalogs.insert(locale.to_owned(), Value::Object(messages));
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    // The native SSR library only includes dashboard.json. The second
    // file is consumed by the Desktop WebView and native unit tests.
    fs::write(
        out.join("screens.json"),
        serde_json::to_vec(&screens).unwrap(),
    )
    .unwrap();
    fs::write(
        out.join("dashboard.json"),
        serde_json::to_vec(&catalogs).unwrap(),
    )
    .unwrap();
}
