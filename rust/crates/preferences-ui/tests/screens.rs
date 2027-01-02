#![cfg(feature = "ssr")]

use cashpilot_i18n::Catalog;
use cashpilot_preferences_ui::screen;
use leptos::prelude::*;
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("../fixtures/screens.json")).unwrap()
}

fn render(data: &Value, locale: &str, payouts: bool) -> String {
    let en: Value = serde_json::from_str(include_str!("../../../../app/i18n/en.json")).unwrap();
    let localized = match locale {
        "es" => serde_json::from_str(include_str!("../../../../app/i18n/es.json")).unwrap(),
        "ar" => serde_json::from_str(include_str!("../../../../app/i18n/ar.json")).unwrap(),
        _ => Value::Null,
    };
    let catalog = Catalog::web(locale, &en, &localized);
    Owner::new().with(|| screen(data, &catalog, payouts).to_html())
}

#[test]
fn stored_preferences_use_the_page_locale_and_only_the_display_fields() {
    let mut data = fixture();
    let prefs = &mut data["preferences"];
    prefs["user_id"] = json!(987654321);
    prefs["created_at"] = json!("1999-05-05");
    prefs["extra"] = json!("hidden-metadata");
    let html = render(&data, "es", false);
    for expected in [
        "Ajustes",
        "Español",
        "dark",
        "Europe/Madrid",
        "mixed",
        "Listo",
        "Almacenamiento y Cómputo",
        "<dl",
    ] {
        assert!(html.contains(expected), "{expected}");
    }
    for excluded in [
        "987654321",
        "1999-05-05",
        "hidden-metadata",
        "demo-storage",
        "<form",
        "<input",
    ] {
        assert!(!html.contains(excluded), "{excluded}");
    }
}

#[test]
fn initial_preferences_and_bad_values_are_distinct() {
    let data = json!({
        "setup_mode": "fresh", "selected_categories": "[]", "timezone": "UTC",
        "setup_completed": false, "theme": null, "language": null
    });
    let html = render(&data, "en", false);
    for label in [
        "Automatic (browser language)",
        "Default",
        "Incomplete",
        "none listed",
        "UTC",
        "fresh",
    ] {
        assert!(html.contains(label), "{label}");
    }
    let bad = json!({
        "selected_categories": "opaque", "setup_completed": 2, "timezone": "",
        "theme": "malformed", "language": "unrecognized", "setup_mode": "unexpected"
    });
    let html = render(&bad, "en", false);
    assert_eq!(html.matches("Unknown").count(), 6);
    assert!(!html.contains("opaque"));
}

#[test]
fn history_preserves_calendar_days_units_precision_and_groups() {
    let html = render(&fixture(), "es", true);
    for expected in [
        "Pagos",
        "Preguntas sobre pagos",
        "0,00 EUR",
        "0,00000001 TOK",
        "12,5 JPY",
        "Bank",
        "datetime=\"2024-02-29\"",
        "datetime=\"2026-03-01\"",
        "scope=\"col\"",
        "scope=\"row\"",
    ] {
        assert!(html.contains(expected), "{expected}");
    }
    assert_eq!(html.matches("<table").count(), 2);
    let questions = html.find("Preguntas sobre pagos").unwrap();
    assert!(html.find("demo-storage").unwrap() < html.find("demo-compute").unwrap());
    assert!(html.find("demo-compute").unwrap() < questions);
    assert!(questions < html.find("demo-bandwidth").unwrap());
    for excluded in [
        "2026-03-02",
        "0.007",
        "USD",
        "Europe/Madrid",
        "<button",
        "<form",
    ] {
        assert!(!html.contains(excluded), "{excluded}");
    }
}

#[test]
fn unknown_values_do_not_invent_numbers_units_or_dates() {
    let data = json!({
        "confirmed": [
            {"platform":"<script>","amount":null,"currency":"ABC","method":"<img>",
              "detected_at":"2025-02-29 12:00:00","id":123456789},
            {"platform":"demo","amount":0,"currency":"","detected_at":"2026-01-01T00:01:00+14:00"}
        ],
        "probable": []
    });
    let html = render(&data, "en", true);
    for expected in [
        "Unknown ABC",
        "0.00 Unknown",
        "2026-01-01",
        "&lt;script",
        "&lt;img",
        "none listed",
    ] {
        assert!(html.contains(expected), "{expected}");
    }
    for excluded in [
        "0.00 ABC",
        "USD",
        "2025-02-29",
        "123456789",
        "<script",
        "<img",
    ] {
        assert!(!html.contains(excluded), "{excluded}");
    }
}

#[test]
fn absent_history_is_not_an_empty_ledger_and_layout_follows_catalog() {
    let data = json!({"confirmed":[], "probable":null});
    let html = render(&data, "en", true);
    assert_eq!(html.matches("none listed").count(), 1);
    assert_eq!(html.matches("Cash-outs could not be loaded.").count(), 1);
    for payouts in [true, false] {
        let html = render(&fixture(), "ar", payouts);
        assert!(html.contains("lang=\"ar\""));
        assert!(html.contains("dir=\"rtl\""));
        assert!(html.contains("<bdi"));
    }
}

#[test]
fn compact_hosts_fall_back_to_the_same_app_labels() {
    let source: Value = serde_json::from_str(include_str!("../../../../app/i18n/en.json")).unwrap();
    let labels: Value = serde_json::from_str(include_str!("../src/en.json")).unwrap();
    for (key, value) in labels.as_object().unwrap() {
        assert_eq!(value, &source[key], "{key}");
    }
    let minimal = json!({"app.status.unknown": "Unknown"});
    let catalog = Catalog::web("en", &minimal, &Value::Null);
    let data = fixture();
    for payouts in [true, false] {
        let html = Owner::new().with(|| screen(&data, &catalog, payouts).to_html());
        assert_eq!(html, render(&data, "en", payouts));
    }
}

#[test]
fn payout_history_respects_currency_decimal_precision() {
    let data = json!({
        "confirmed": [
            {"platform":"svc-jpy-int","amount":1500,"currency":"JPY","method":"Bank","detected_at":"2026-03-01 12:00:00"},
            {"platform":"svc-jpy-half","amount":12.5,"currency":"JPY","method":"Bank","detected_at":"2026-03-01 12:00:00"},
            {"platform":"svc-jpy-2dec","amount":12.25,"currency":"JPY","method":"Bank","detected_at":"2026-03-01 12:00:00"},
            {"platform":"svc-jpy-round","amount":12.345,"currency":"JPY","method":"Bank","detected_at":"2026-03-01 12:00:00"},
            {"platform":"svc-jpy-tiny","amount":12.001,"currency":"JPY","method":"Bank","detected_at":"2026-03-01 12:00:00"},
            {"platform":"svc-kwd-pad","amount":1.2,"currency":"KWD","method":"Bank","detected_at":"2026-03-01 12:00:00"},
            {"platform":"svc-kwd-round","amount":1.2345,"currency":"KWD","method":"Bank","detected_at":"2026-03-01 12:00:00"},
            {"platform":"svc-eur-1005","amount":1.005,"currency":"EUR","method":"Bank","detected_at":"2026-03-01 12:00:00"},
            {"platform":"svc-eur-1125","amount":1.125,"currency":"EUR","method":"Bank","detected_at":"2026-03-01 12:00:00"},
            {"platform":"svc-usd-2675","amount":2.675,"currency":"USD","method":"Bank","detected_at":"2026-03-01 12:00:00"}
        ],
        "probable": []
    });
    let html = render(&data, "es", true);
    for expected in [
        "1500 JPY",
        "12,5 JPY",
        "12,25 JPY",
        "12,35 JPY",
        "12 JPY",
        "1,200 KWD",
        "1,235 KWD",
        "1,01 EUR",
        "1,13 EUR",
        "2,68 USD",
    ] {
        assert!(html.contains(expected), "missing {expected} in {html}");
    }
    assert!(
        !html.contains("1500,00 JPY"),
        "JPY must not pad .00: {html}"
    );
}
