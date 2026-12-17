#![cfg(feature = "ssr")]

use cashpilot_dashboard::{Dashboard, Summary};
use cashpilot_web::{render_dashboard, render_dashboard_localized};
use serde_json::json;

#[test]
fn host_payload_uses_the_web_catalog_and_escaped_text_in_a_standalone_page() {
    let data: Dashboard = serde_json::from_value(json!({
        "summary": {
            "totalKnown": true, "total": 7.25, "displayCurrency": "EUR",
            "unpricedPlatforms": ["points"]
        },
        "services": [
            {"name": "<script>bad()</script>", "status": "running", "balance": 0, "currency": "USD"},
            {"name": "Missing", "status": "stopped", "balance": null},
            {"name": "Points", "status": "elsewhere", "balance": 9000, "currency": "<img src=x>"}
        ]
    }))
    .unwrap();
    let html = render_dashboard(&data);
    assert!(html.starts_with("<!doctype html>"));
    assert!(html.contains("<style>"));
    assert!(!html.contains("<script"));
    assert!(!html.contains("<img"));
    assert!(!html.contains("<link"));
    assert_eq!(html.matches("scope=\"row\"").count(), 3);
    for text in [
        "Offline demo",
        "7.25 EUR",
        "Incomplete",
        "&lt;script",
        "0.00 USD",
        "no reading",
        "Tracking only",
        "9000.00 &lt;img",
    ] {
        assert!(html.contains(text), "missing {text}");
    }
    assert!(!html.contains("Honeygain"));
}

#[test]
fn empty_history_and_unavailable_valuation_do_not_use_the_static_fixture() {
    let mut data = Dashboard::default();
    let html = render_dashboard(&data);
    assert!(html.contains("No services deployed yet"));
    assert!(html.contains("Unknown"));
    assert!(!html.contains(" USD"));

    data.summary = Some(Summary {
        has_readings: Some(false),
        total: Some(0.0),
        ..Summary::default()
    });
    let html = render_dashboard(&data);
    assert!(html.contains("Nothing collected yet"));
    assert!(!html.contains("0.00 USD"));
}

#[test]
fn spanish_localizes_labels_and_both_kinds_of_amounts() {
    let data: Dashboard = serde_json::from_value(json!({
        "summary": {"totalKnown": true, "total": 7.25, "displayCurrency": "EUR"},
        "services": [{"name": "One", "status": "running", "balance": 0.0001, "currency": "MYST"}]
    }))
    .unwrap();
    let html = render_dashboard_localized(&data, "es-MX");
    for text in [
        r#"<html lang="es" dir="ltr">"#,
        "<title>CashPilot · Panel</title>",
        "Saldo",
        "En ejecución",
        "7,25 EUR",
        "0,0001 MYST",
    ] {
        assert!(html.contains(text), "missing {text}");
    }
}

#[test]
fn arabic_uses_rtl_on_the_page_and_dashboard_and_keeps_values_isolated() {
    let data: Dashboard = serde_json::from_value(json!({
        "services": [{"name": "<script>bad()</script>", "status": "running", "balance": 0, "currency": "<img>"}]
    }))
    .unwrap();
    let html = render_dashboard_localized(&data, "ar-EG");
    assert!(html.contains(r#"<html lang="ar" dir="rtl">"#));
    let main = html
        .split_once("<main ")
        .unwrap()
        .1
        .split_once('>')
        .unwrap()
        .0;
    assert!(main.contains(r#"lang="ar""#));
    assert!(main.contains(r#"dir="rtl""#));
    for text in [
        "لوحة التحكم",
        "الرصيد",
        "قيد التشغيل",
        r#"<bdi dir="ltr""#,
        "0.00 &lt;img",
        "&lt;script",
    ] {
        assert!(html.contains(text), "missing {text}");
    }
    assert!(!html.contains("<script"));
    assert!(!html.contains("<img"));
}

#[test]
fn document_language_uses_only_canonical_picker_codes() {
    let data = Dashboard::default();
    let english = render_dashboard(&data);
    for tag in ["en", "", "xx-ZZ", r#"xx" onload="bad()"#] {
        assert_eq!(render_dashboard_localized(&data, tag), english);
    }
    for (tag, code) in [("pt_PT", "pt-BR"), ("zh-CN", "zh-Hans"), ("tl", "fil")] {
        let html = render_dashboard_localized(&data, tag);
        assert!(html.contains(&format!(r#"<html lang="{code}" dir="ltr">"#)));
    }
}

#[test]
fn daily_earnings_follow_the_selected_locale_and_hide_absent_history() {
    let mut data: Dashboard = serde_json::from_value(json!({
        "summary": {"totalKnown": true, "total": 7.25, "displayCurrency": "EUR"},
        "services": [],
        "daily": [
            {"date": "Jan 01", "amount": 0},
            {"date": "Jan 02", "amount": 1.75}
        ]
    }))
    .unwrap();
    let html = render_dashboard_localized(&data, "es-MX");
    assert!(html.contains("Ganado por día"));
    assert!(html.contains("1,75 EUR"));
    assert!(html.contains("0,00 EUR"));
    assert!(render_dashboard_localized(&data, "ar").contains("الربح اليومي"));

    data.daily.clear();
    assert!(!render_dashboard_localized(&data, "es").contains("Ganado por día"));
}
