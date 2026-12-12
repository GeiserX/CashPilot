// The standalone CSR and hydration fixtures do not use host catalogs.
#[cfg(not(any(feature = "ssr", feature = "desktop")))]
fn main() {}

#[cfg(any(feature = "ssr", feature = "desktop"))]
fn main() {
    use cashpilot_i18n::{LANGUAGES, SOURCE};
    use serde_json::{Map, Value};
    use std::{env, fs, path::PathBuf};

    // Web keys consumed by cashpilot_dashboard::view::labels and the WebView.
    // Keep each translated entry intact so Catalog::web can verify its stamp.
    const KEYS: &[&str] = &[
        "dashboard.heading",
        "dashboard.money.balance",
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

    let mut catalogs = Map::new();
    for (locale, _) in LANGUAGES {
        let path = format!("../../../app/i18n/{locale}.json");
        println!("cargo:rerun-if-changed={path}");
        let bytes = fs::read(&path).unwrap_or_else(|err| panic!("{path}: {err}"));
        let mut messages: Map<String, Value> =
            serde_json::from_slice(&bytes).unwrap_or_else(|err| panic!("{path}: {err}"));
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
    fs::write(
        out.join("dashboard.json"),
        serde_json::to_vec(&catalogs).unwrap(),
    )
    .unwrap();
}
