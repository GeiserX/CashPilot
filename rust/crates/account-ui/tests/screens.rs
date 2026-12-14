#![cfg(feature = "ssr")]

use cashpilot_account_ui::{
    CommittedReport, Response, ReviewResult, Scope, Screen, review, screen,
};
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

fn sample() -> ReviewResult {
    let mut screen = fixture();
    screen.accounts.truncate(2);
    for account in &mut screen.accounts {
        account.platform = "repocket".into();
    }
    ReviewResult {
        screen,
        report: CommittedReport {
            balance_usd: 24.0,
            accrued_usd: 4.0,
            income_csv: "service,amount\nrepocket,4.00\n".into(),
        },
    }
}

fn render_review(data: &ReviewResult, messages: &Catalog<'_>) -> String {
    Owner::new().with(|| {
        let callback = Callback::new(|_: Response| panic!("event during render"));
        review(data, messages, callback).to_html()
    })
}

#[test]
fn saved_history_stays_separate_from_the_proposal() {
    let mut data = sample();
    let messages = Catalog::web("en", &Value::Null, &Value::Null);
    let html = render_review(&data, &messages);
    assert_eq!(html.matches("<main").count(), 1);
    let (saved, proposal) = html.split_once("</section>").unwrap();
    for expected in [
        "Committed history",
        "Repocket",
        "exclude the preview",
        "Balance",
        "24 USD",
        "Earned in total",
        "4 USD",
        "<details",
        "<summary",
        "CashPilot CSV",
        "repocket,4.00",
    ] {
        assert!(saved.contains(expected), "{expected}");
    }
    assert!(!saved.contains("12 USD"));
    assert!(proposal.contains("Review changes"));
    assert!(proposal.contains("12 USD"));
    assert!(proposal.contains("Confirm"));
    assert!(!html.contains("sample-"));
    assert!(!render(&data.screen).contains("Committed history"));

    data.screen.preview = None;
    let picker = render_review(&data, &messages);
    assert!(picker.contains("Committed history"));
    assert!(picker.contains("repocket,4.00"));
    assert!(picker.contains("<fieldset"));
    assert!(!picker.contains("exclude the preview"));
}

#[test]
fn report_uses_localized_labels_and_escaped_inline_csv() {
    let mut data = sample();
    data.report.balance_usd = 12.125;
    data.report.accrued_usd = 0.00000017;
    data.report.income_csv = "service,amount\n</pre><script>&,1.25\n".into();
    let english = json!({
        "app.col.balance": "Balance",
        "app.progress.earned_total": "Earned in total",
        "payouts.income.format_cashpilot": "CashPilot CSV (all rows)"
    });
    let translated = json!({
        "app.col.balance": {"text": "Saldo", "source": source_hash("Balance")},
        "app.progress.earned_total": {"text": "Ganado en total", "source": source_hash("Earned in total")},
        "payouts.income.format_cashpilot": {"text": "CSV de CashPilot", "source": source_hash("CashPilot CSV (all rows)")}
    });
    let html = render_review(&data, &Catalog::web("es", &english, &translated));
    for expected in [
        "Saldo",
        "Ganado en total",
        "CSV de CashPilot",
        "12,125 USD",
        "0,00000017 USD",
        "service,amount\n&lt;/pre",
        "&lt;script",
        "&amp;,1.25",
    ] {
        assert!(html.contains(expected), "{expected}");
    }
    for forbidden in ["<script", "href=", "download", "<form"] {
        assert!(!html.contains(forbidden), "{forbidden}");
    }
    let rtl = render_review(&data, &Catalog::web("ar", &english, &Value::Null));
    assert!(rtl.contains("dir=\"rtl\""));
    assert!(rtl.contains("<bdi dir=\"ltr\""));
    assert!(rtl.contains("<pre dir=\"ltr\""));
    assert!(rtl.contains("Committed history"));
}

#[test]
fn review_wire_shape_is_strict_and_invalid_reports_block_actions() {
    let data = sample();
    let mut wire = serde_json::to_value(&data).unwrap();
    assert_eq!(
        serde_json::from_value::<ReviewResult>(wire.clone()).unwrap(),
        data
    );
    wire["report"]["extra"] = json!(true);
    assert!(serde_json::from_value::<ReviewResult>(wire).is_err());
    let mut invalid = [sample(), sample(), sample(), sample()];
    invalid[0].report.balance_usd = f64::INFINITY;
    invalid[1].report.accrued_usd = f64::NAN;
    invalid[2].report.income_csv = "x".repeat(16 * 1024 + 1);
    invalid[3].screen.accounts[0].key.clear();
    for data in invalid {
        let html = render_review(&data, &Catalog::web("en", &Value::Null, &Value::Null));
        assert!(html.contains("role=\"alert\""));
        assert!(!html.contains("<details"));
        assert!(!html.contains("<button"));
    }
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
