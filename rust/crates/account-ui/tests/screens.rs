#![cfg(feature = "ssr")]

use cashpilot_account_ui::{Response, Scope, Screen, screen};
use cashpilot_i18n::{Catalog, source_hash};
use leptos::prelude::*;
use serde_json::{Value, json};

fn fixture() -> Screen {
    serde_json::from_str(include_str!("../fixtures/screen.json")).unwrap()
}

fn render_with(data: &Screen, messages: &Catalog<'_>) -> String {
    Owner::new().with(|| {
        let callback: Callback<Response> = Callback::new(|_| panic!("event during render"));
        screen(data, messages, callback).to_html()
    })
}

fn render(data: &Screen) -> String {
    render_with(data, &Catalog::web("en", &Value::Null, &Value::Null))
}

#[test]
fn one_picker_per_platform_with_public_labels_only() {
    let mut data = fixture();
    data.preview = None;
    let html = render(&data);
    assert_eq!(html.matches("<fieldset").count(), 2);
    assert_eq!(html.matches("type=\"checkbox\"").count(), 3);
    assert_eq!(html.matches("Preview changes").count(), 2);
    assert_eq!(html.matches("value=\"future\"").count(), 2);
    assert!(html.contains("Scheduled group 2"));
    assert!(html.contains("Legacy readings"));
    assert!(html.contains("Retired"));
    assert!(html.contains("0.00000017 PTS"));
    assert!(!html.contains("sample-"));
    assert!(!html.contains("Confirm"));
    assert!(!html.contains("<form"));
    assert!(render(&Screen::default()).contains("No account readings"));
}

#[test]
fn review_shows_every_changed_day_and_requires_fresh_consent() {
    let data = fixture();
    let html = render(&data);
    assert_eq!(html.matches("<table").count(), 4);
    assert_eq!(html.matches("type=\"checkbox\"").count(), 1);
    for text in [
        "24 USD",
        "12 USD",
        "4 USD",
        "2 USD",
        "2026-01-02",
        "2026-01-03",
        "Unknown",
        "Cancel",
        "Confirm",
    ] {
        assert!(html.contains(text), "{text}");
    }
    assert!(!html.contains("sample-"));
    assert!(!html.contains("orchard"));
    assert!(!html.contains("Preview changes"));
    assert!(!html.contains(" checked"));
    let buttons: Vec<_> = html
        .split("<button")
        .skip(1)
        .map(|b| b.split_once('>').unwrap().0)
        .collect();
    assert_eq!(buttons.len(), 2);
    assert!(!buttons[0].contains("disabled"));
    assert!(buttons[1].contains("disabled"));
}

#[test]
fn future_split_distinguishes_zero_missing_and_partial_quotes() {
    let mut data = fixture();
    let p = data.preview.as_mut().unwrap();
    p.selection.ids = vec!["sample-south".into()];
    p.selection.scope = Scope::Future;
    p.effective_date = "2026-01-04".parse().unwrap();
    p.before.balances = [("PTS".into(), 0.00000017)].into();
    p.before.accrued_native = [("PTS".into(), 0.0)].into();
    p.before.accrued_usd = None;
    p.before.unpriced = true;
    p.after = p.before.clone();
    p.changes.clear();
    let html = render(&data);
    assert!(html.contains("Count this row separately"));
    assert!(html.contains("From tomorrow"));
    assert!(html.contains("No recorded days change"));
    assert_eq!(html.matches("Some readings have no USD price").count(), 2);
    assert!(html.contains("0 PTS"));
    assert!(html.contains("Unknown"));
    assert!(!html.contains("0 USD"));
    assert_eq!(html.matches("<table").count(), 1);
}

#[test]
fn unpriced_days_and_mixed_units_stay_visible_even_without_a_total_warning() {
    let mut data = fixture();
    let after = &mut data.preview.as_mut().unwrap().changes[1].after;
    after.unpriced = true;
    after.accrued_native.insert("PTS".into(), 0.000000013);
    let html = render(&data);
    assert_eq!(html.matches("Some readings have no USD price").count(), 1);
    assert!(html.contains("0.000000013 PTS · 1 USD"));
}

#[test]
fn invalid_snapshots_cannot_be_approved() {
    fn rejected(data: &Screen) {
        let html = render(data);
        assert!(html.contains("role=\"alert\""));
        assert!(!html.contains("<button"));
    }
    for keys in [
        vec![],
        vec!["missing"],
        vec!["sample-east"; 2],
        vec!["sample-east", "sample-south"],
    ] {
        let mut data = fixture();
        data.preview.as_mut().unwrap().selection.ids =
            keys.into_iter().map(str::to_owned).collect();
        rejected(&data);
    }
    let mut data = fixture();
    data.accounts = (0..257)
        .map(|i| {
            let mut row = data.accounts[0].clone();
            row.key = i.to_string();
            row
        })
        .collect();
    data.preview.as_mut().unwrap().selection.ids =
        data.accounts.iter().map(|a| a.key.clone()).collect();
    rejected(&data);
    data.preview.as_mut().unwrap().selection.ids.pop();
    assert!(render(&data).contains("Confirm"));
    let mut data = fixture();
    data.accounts[0].balance = f64::NAN;
    rejected(&data);
    let mut data = fixture();
    data.preview.as_mut().unwrap().selection.scope = Scope::Future;
    rejected(&data);
    let mut data = fixture();
    data.accounts[0].platform = "<private>".into();
    rejected(&data);
    assert!(!render(&data).contains("private"));
    let mut data = fixture();
    data.accounts.push(data.accounts[0].clone());
    rejected(&data);
}

#[test]
fn serde_rejects_extra_private_fields_and_preserves_intents() {
    let data = fixture();
    let mut value = serde_json::to_value(&data).unwrap();
    assert_eq!(
        serde_json::from_value::<Screen>(value.clone()).unwrap(),
        data
    );
    value["accounts"][0]["worker_id"] = json!("private");
    assert!(serde_json::from_value::<Screen>(value).is_err());
    let p = data.preview.unwrap();
    let response = Response::Confirm {
        key: p.key,
        selection: p.selection,
    };
    let wire = serde_json::to_value(&response).unwrap();
    assert_eq!(wire["confirm"]["selection"]["scope"], "history");
    assert_eq!(serde_json::from_value::<Response>(wire).unwrap(), response);
}

#[test]
fn catalog_translation_is_escaped_and_missing_keys_use_english() {
    let english = json!({"app.cancel": "Cancel"});
    let translated = json!({"app.cancel": {"text": "<إلغاء>", "source": source_hash("Cancel")}});
    let html = render_with(&fixture(), &Catalog::web("ar", &english, &translated));
    assert!(html.contains("dir=\"rtl\""));
    assert!(html.contains("lang=\"ar\""));
    assert!(html.contains("&lt;إلغاء"));
    assert!(!html.contains("<إلغاء>"));
    assert!(html.contains("Review changes"));
}
