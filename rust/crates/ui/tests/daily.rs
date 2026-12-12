#![cfg(feature = "ssr")]

use cashpilot_ui::{Amount, DailyBar, Dashboard, Direction, Labels, Snapshot, Total};
use leptos::prelude::*;

fn amount(value: f64) -> Amount {
    Amount::new(value, "EUR", |v| format!("{v:.2}").replace('.', ",")).unwrap()
}

fn day(date: &str, value: f64) -> DailyBar {
    DailyBar {
        date: date.into(),
        amount: amount(value),
        value,
    }
}

fn render(total: Total, daily: Vec<DailyBar>) -> String {
    let snapshot = Snapshot {
        total,
        daily,
        services: Vec::new(),
    };
    let labels = Labels {
        language: "ar".into(),
        direction: Direction::Rtl,
        title: "Dashboard".into(),
        balance: "Balance".into(),
        priced: "Priced".into(),
        partial: "Partial".into(),
        unpriced: "Unpriced".into(),
        no_readings: "No readings".into(),
        services: "Services".into(),
        daily: "الأرباح اليومية".into(),
        service: "Service".into(),
        status: "Status".into(),
        native_balance: "Native".into(),
        running: "Running".into(),
        stopped: "Stopped".into(),
        elsewhere: "Elsewhere".into(),
        unknown: "Unknown".into(),
        missing: "Missing".into(),
        empty: "Empty".into(),
    };
    Owner::new().with(|| view! { <Dashboard snapshot=snapshot labels=labels/> }.to_html())
}

#[test]
fn daily_controls_follow_services_and_name_each_localized_reading() {
    let daily = (1..=31)
        .map(|i| {
            day(
                &format!("Jan {i:02}"),
                if i == 1 { 500.0 } else { i as f64 },
            )
        })
        .collect();
    let html = render(Total::Partial(amount(6.25)), daily);
    let (before, after) = html.split_once("</table>").unwrap();
    assert!(before.contains(r#"dir="rtl""#));
    assert!(before.contains("Partial"));
    assert!(!before.contains("<input"));
    assert!(after.contains("الأرباح اليومية"));
    assert!(after.contains(r#"role="radiogroup""#));
    assert!(after.contains(r#"aria-labelledby="cp-daily-title""#));
    assert!(!after.contains("Jan 01"));
    assert_eq!(after.matches("<rect").count(), 30);
    let entries = after.split("<input ").skip(1).collect::<Vec<_>>();
    assert_eq!(entries.len(), 30);
    for (i, entry) in entries.iter().enumerate() {
        let (input, content) = entry.split_once('>').unwrap();
        assert!(input.contains(r#"type="radio""#));
        assert!(input.contains(r#"name="cp-day""#));
        assert!(input.contains(&format!(r#"aria-labelledby="cp-reading-{i}""#)));
        assert_eq!(input.contains("checked"), i == 29);
        let (_, reading) = content
            .split_once(&format!(r#"id="cp-reading-{i}""#))
            .unwrap();
        assert!(reading.contains(&format!("Jan {:02}", i + 2)));
        assert!(reading.contains(r#"<bdi dir="ltr""#));
        assert!(reading.contains(&format!("{},00 EUR", i + 2)));
    }
    assert!(entries.last().unwrap().contains(r#"height="100%""#));
    for forbidden in ["<script", "style=", "onclick=", "tabindex=", "<form"] {
        assert!(!html.contains(forbidden));
    }
}

#[test]
fn empty_or_unpriced_history_is_absent_and_measured_zeros_stay_zero() {
    let zeros = vec![day("Jan 01", 0.0), day("Jan 02", 0.0)];
    for total in [Total::NoReadings, Total::Unpriced] {
        assert!(!render(total, zeros.clone()).contains("cp-daily"));
    }
    let total = Total::Priced(amount(0.0));
    assert!(!render(total.clone(), vec![]).contains("cp-daily"));
    let html = render(total, zeros);
    assert_eq!(html.matches(r#"height="0%""#).count(), 2);
    assert_eq!(html.matches("0,00 EUR").count(), 3);
    assert!(!html.contains("NaN"));
}

#[test]
fn bars_use_raw_magnitudes_and_escape_host_text() {
    let bars = vec![
        day("<script>day</script>", 0.001),
        day("Jan 02", 0.004),
        DailyBar {
            value: f64::INFINITY,
            ..day("invalid", 1.0)
        },
        day("negative", -1.0),
    ];
    let html = render(Total::Priced(amount(1.0)), bars);
    assert!(html.contains(r#"height="25%""#));
    assert!(html.contains(r#"height="100%""#));
    assert!(html.contains("&lt;script"));
    for forbidden in ["<script", "invalid", "negative"] {
        assert!(!html.contains(forbidden));
    }
}
