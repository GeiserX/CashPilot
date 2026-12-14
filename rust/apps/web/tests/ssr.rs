#![cfg(feature = "ssr")]

use cashpilot_ui::{Amount, Dashboard, Direction, Labels, Snapshot, Total};
use cashpilot_web::{demo, render_document};
use leptos::prelude::*;

fn render(snapshot: Snapshot, labels: Labels) -> String {
    Owner::new().with(|| view! { <Dashboard snapshot=snapshot labels=labels/> }.to_html())
}

#[test]
fn offline_document_and_hydration_share_the_same_body() {
    let html = render_document(false);
    assert!(html.starts_with("<!doctype html>"));
    assert!(!html.contains("<script"));
    assert!(html.contains("Offline demo"));
    for desktop_only in [
        "<nav",
        "cp-screen",
        "cp-catalog",
        "cp-preferences",
        "cp-fleet",
    ] {
        assert!(!html.contains(desktop_only));
    }
    assert!(html.contains("24.91 USD"));
    // PacketStream has no reading, so the demo total must not look complete.
    assert!(html.contains("Some balances could not be priced"));
    assert!(!html.contains("Across convertible services"));
    assert!(html.contains("1.20 MYST"));
    assert!(html.contains("9000.00 GRASS"));
    assert!(html.contains("aria-labelledby=\"cp-services\""));
    assert!(html.contains("scope=\"col\""));
    assert_eq!(html.matches("scope=\"row\"").count(), 8);

    let hydrated = render_document(true);
    assert!(hydrated.contains("src=\"./bootstrap.js\""));
    assert_eq!(
        html.split_once("<body>").unwrap().1,
        hydrated.split_once("<body>").unwrap().1
    );
}

#[test]
fn missing_and_measured_zero_are_different_even_in_the_same_table() {
    let html = render(demo::snapshot(), demo::labels());
    let zero = html
        .split("</tr>")
        .find(|row| row.contains("Repocket"))
        .unwrap();
    let missing = html
        .split("</tr>")
        .find(|row| row.contains("PacketStream"))
        .unwrap();
    assert!(zero.contains("0.00 USD"));
    assert!(!zero.contains("Unavailable"));
    assert!(missing.contains('—'));
    assert!(missing.contains("Unavailable"));
    assert!(!missing.contains("0.00"));
}

#[test]
fn total_does_not_guess_from_rows_or_hide_omissions() {
    let mut snapshot = demo::snapshot();
    snapshot.services.clear();
    for (total, caption) in [
        (Total::NoReadings, "No balances have been read yet"),
        (Total::Unpriced, "Balances could not be priced"),
    ] {
        snapshot.total = total;
        let html = render(snapshot.clone(), demo::labels());
        assert!(html.contains(caption));
        assert!(html.contains('—'));
        assert!(!html.contains("0.00"));
        assert!(html.contains("No services to show"));
    }
    let zero = Amount::new(0.0, "EUR", |n| format!("{n:.2}")).unwrap();
    snapshot.total = Total::Priced(zero.clone());
    assert!(render(snapshot.clone(), demo::labels()).contains("0.00 EUR"));
    snapshot.total = Total::Partial(zero);
    let html = render(snapshot, demo::labels());
    assert!(html.contains("0.00 EUR"));
    assert!(html.contains("Some balances could not be priced"));
}

#[test]
fn translations_and_current_reading_survive_rtl_and_markup() {
    let mut snapshot = demo::snapshot();
    let service = &mut snapshot.services[0];
    service.name = "<script>test</script>".into();
    service.native = Amount::new(1e-12, "XMR", |n| format!("{n:.12}"));
    let mut labels = demo::labels();
    labels.language = "ar".into();
    labels.direction = Direction::Rtl;
    labels.title = "لوحة التحكم".into();
    labels.running = "قيد التشغيل".into();
    labels.missing = "غير متاح".into();
    let html = render(snapshot, labels);
    for text in [
        "lang=\"ar\"",
        "dir=\"rtl\"",
        "لوحة التحكم",
        "قيد التشغيل",
        "غير متاح",
        "<bdi dir=\"ltr\"",
        "0.000000000001 XMR",
    ] {
        assert!(html.contains(text), "missing {text}");
    }
    assert!(!html.contains("14.60 USD"));
    assert!(!html.contains("<script>"));
    assert!(html.contains("&lt;script"));
}

#[test]
fn unusable_readings_stay_missing() {
    for n in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(Amount::new(n, "USD", |_| panic!("invalid number reached formatter")).is_none());
    }
    assert!(Amount::new(1.0, " ", |n| n.to_string()).is_none());
    assert!(Amount::new(1.0, "USD", |_| String::new()).is_none());
}
