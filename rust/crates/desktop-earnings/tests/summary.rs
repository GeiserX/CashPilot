//! E02, E15 and E16 vectors from Go `earnings_total_known_test.go` at
//! `9aeb83bc`: MYST at 0.25 USD, the clock at 2026-11-02 12:00 UTC.

use cashpilot_desktop_earnings::store::{self, StoredEarnings};
use cashpilot_desktop_earnings::testing::{Harness, started};
use cashpilot_desktop_earnings::{EarningsSummary, ServiceMeta};
use std::collections::BTreeMap;
use tempfile::TempDir;

/// 2026-11-02T12:00:00Z.
const NOW_MS: i64 = 1_793_620_800_000;

fn svc(slug: &str, name: &str) -> ServiceMeta {
    ServiceMeta {
        slug: slug.into(),
        name: name.into(),
        status: "active".into(),
        ..Default::default()
    }
}

/// Go `summaryFor`.
async fn summary_for(
    dir: &TempDir,
    display: &str,
    fiat: &[(&str, f64)],
    seed: &[(&str, f64, &str, &str)],
) -> (Harness, EarningsSummary) {
    let h = started(
        dir.path(),
        vec![svc("honeygain", "Honeygain"), svc("nosana", "Nosana")],
        NOW_MS,
        &[("MYST", 0.25)],
        fiat,
    );
    if display != "USD" {
        let state = h.desktop.get_settings_state().unwrap();
        let mut values: BTreeMap<String, String> = state
            .environment
            .iter()
            .filter(|row| !row.read_only)
            .map(|row| (row.key.clone(), row.value.clone()))
            .collect();
        values.insert("displayCurrency".into(), display.into());
        h.desktop.save_settings(&values).await.unwrap();
    }
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                for (platform, balance, currency, created_at) in seed {
                    let mut rec = StoredEarnings {
                        platform: (*platform).into(),
                        balance: *balance,
                        currency: (*currency).into(),
                        created_at: (*created_at).into(),
                        ..Default::default()
                    };
                    store::insert_earnings(tx, &mut rec)?;
                }
                Ok(())
            })
            .unwrap()
        })
        .unwrap();
    let latest = h
        .desktop
        .with_store(|s| store::list_latest_earnings(s.connection()))
        .unwrap();
    let sum = h.earnings.compute_earnings_summary_at(&latest, NOW_MS);
    (h, sum)
}

const YESTERDAY: &str = "2026-11-01T10:00:00Z";
const TODAY: &str = "2026-11-02T10:00:00Z";

fn real_money() -> Vec<(&'static str, f64, &'static str, &'static str)> {
    vec![
        ("honeygain", 1.0, "USD", YESTERDAY),
        ("honeygain", 250.0, "USD", TODAY),
    ]
}

#[tokio::test]
async fn total_known_separates_unpriceable_from_zero() {
    struct Case {
        name: &'static str,
        display: &'static str,
        seed: Vec<(&'static str, f64, &'static str, &'static str)>,
        known: bool,
        stale: bool,
        /// `None`: exactly 0; `Some(x)`: strictly greater than x.
        above: Option<f64>,
    }
    let mut partial = real_money();
    partial.push(("nosana", 5.0, "NOS", TODAY));
    let cases = [
        Case {
            name: "display currency has no rate",
            display: "JPY",
            seed: real_money(),
            known: false,
            stale: true,
            above: None,
        },
        Case {
            name: "display currency is priced",
            display: "EUR",
            seed: real_money(),
            known: true,
            stale: false,
            above: Some(0.0),
        },
        Case {
            name: "no earnings at all is a real zero",
            display: "USD",
            seed: vec![],
            known: true,
            stale: false,
            above: None,
        },
        Case {
            name: "a priced balance that is genuinely zero",
            display: "USD",
            seed: vec![
                ("honeygain", 0.0, "USD", YESTERDAY),
                ("honeygain", 0.0, "USD", TODAY),
            ],
            known: true,
            stale: false,
            above: None,
        },
        Case {
            name: "one platform unpriceable, another priced",
            display: "USD",
            seed: partial,
            known: true,
            stale: true,
            above: Some(0.0),
        },
    ];
    for c in cases {
        let dir = TempDir::new().unwrap();
        let (_, sum) = summary_for(&dir, c.display, &[("EUR", 0.9)], &c.seed).await;
        assert_eq!(sum.total_known, c.known, "{}: known", c.name);
        assert_eq!(sum.rates_stale, c.stale, "{}: stale", c.name);
        match c.above {
            None => assert_eq!(sum.total, 0.0, "{}", c.name),
            Some(x) => assert!(sum.total > x, "{}: total {}", c.name, sum.total),
        }
    }
}

#[tokio::test]
async fn total_known_false_hides_real_money() {
    let dir = TempDir::new().unwrap();
    let (_, sum) = summary_for(&dir, "JPY", &[("EUR", 0.9)], &real_money()).await;
    assert_eq!(sum.total, 0.0);
    let hg = sum
        .breakdown
        .iter()
        .find(|b| b.platform == "honeygain")
        .unwrap();
    assert_eq!(hg.balance, 250.0);
    assert!(!sum.total_known);
}

#[tokio::test]
async fn the_summary_json_has_gos_shape() {
    let dir = TempDir::new().unwrap();
    let (_, sum) = summary_for(&dir, "USD", &[("EUR", 0.9)], &real_money()).await;
    assert_eq!(sum.total, 250.0);
    assert_eq!(
        sum.today, 249.0,
        "today is the change since yesterday's close"
    );
    assert_eq!(sum.daily.len(), 30);
    let v = serde_json::to_value(&sum).unwrap();
    for key in [
        "displayCurrency",
        "total",
        "totalKnown",
        "today",
        "month",
        "todayChange",
        "monthChange",
        "breakdown",
        "points",
        "daily",
        "ratesStale",
        "ratesUpdated",
        "paidOut",
        "earnedAllTime",
        "unpricedPayouts",
    ] {
        assert!(v.get(key).is_some(), "Go JSON key {key}");
    }
    assert_eq!(v["breakdown"][0]["name"], "Honeygain");
}
