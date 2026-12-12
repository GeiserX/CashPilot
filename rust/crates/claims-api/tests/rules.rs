use cashpilot_claims_api::{
    calendar::{Clock, Facts, clock_start, merge_anchor, open_occurrences, stage_for},
    reminders::{State, evaluate, finish},
    rewards::{Entry, Observation, award, log, marks, scrub, unavailable},
    schedule::{Time, Window, backoff, iso, provider_wait},
};
use chrono::{Duration, NaiveDate};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn date(s: &str) -> NaiveDate {
    s.parse().unwrap()
}
fn now() -> Time {
    "2026-12-09T15:30:00Z".parse().unwrap()
}

#[test]
fn utc_rollover_rolling_boundary_and_skew() {
    let t = now();
    let day = Window::Day;
    let month = Window::Month;
    let rolling = Window::Rolling(8);
    assert_eq!(iso(day.start(t).unwrap()), "2026-12-09T00:00:00+00:00");
    assert_eq!(
        iso(month.next(t, None).unwrap()),
        "2027-01-01T00:00:00+00:00"
    );
    assert!(rolling.satisfied(t, Some(t - Duration::minutes(479))));
    assert!(!rolling.satisfied(t, Some(t - Duration::hours(8))));
    assert!(!day.satisfied(t, Some(t + Duration::seconds(301))));
    assert!(day.satisfied(t, Some(t + Duration::seconds(300))));
    assert_eq!(rolling.key(t, None), "first");
    assert_eq!(
        day.next_attempt(t, "claimed", 0, 0., 0.),
        day.next(t, None).map(|v| v + Duration::minutes(15))
    );
    assert_eq!(day.next_attempt(t, "auth", 0, 0., 1.), None);
    assert_eq!(provider_wait(f64::INFINITY), Duration::zero());
    assert_eq!(backoff(1, 0.), Duration::minutes(30));
    assert_eq!(backoff(u32::MAX, 0.), Duration::days(1));
    assert_eq!(backoff(1, 1e20), Duration::days(31));
    let row =
        json!({"hold_until":iso(t+Duration::days(32)),"next_attempt_at":iso(t+Duration::days(90))});
    assert!(month.next_try(t, &row).is_none());
}

#[test]
fn amount_and_offer_fallbacks() {
    for value in [
        json!("NaN"),
        json!("Infinity"),
        json!("-1"),
        json!("1e900"),
        json!("bad"),
    ] {
        let o = award(&json!({"status":"awarded","amount":value}));
        assert_eq!(
            (o.result, o.detail.as_str(), o.amount),
            ("error", "unexpected answer", None)
        );
    }
    assert_eq!(
        award(&json!({"status":"awarded","amount":0})).result,
        "not_due"
    );
    assert_eq!(
        award(&json!({"status":"private text","amount":3})).detail,
        "unknown status"
    );
    assert_eq!(
        award(&json!({"status":"AWARDED","amount":"3.25"})).amount,
        Some(3.25)
    );
    let mut obs = Observation::default();
    let reward = json!({"auto_claim":{"verdict":"allowed"}});
    assert_eq!(unavailable(&Value::Null, &obs), Some("unknown"));
    assert_eq!(unavailable(&reward, &obs), Some("no_adapter"));
    obs.adapter = true;
    assert_eq!(unavailable(&reward, &obs), Some("no_credentials"));
    obs.account = Some(1);
    assert_eq!(unavailable(&reward, &obs), None);
    assert_eq!(
        unavailable(&json!({"auto_claim":{"verdict":"forbidden"}}), &obs),
        Some("forbidden")
    );
}

#[test]
fn account_scoped_marks_keep_public_history_and_ignore_clock_jumps() {
    let t = now();
    let make = |at, result: &str, account| Entry {
        slug: "a".into(),
        at: iso(at),
        result: result.into(),
        account,
        ..Default::default()
    };
    let entries = [
        make(t - Duration::hours(2), "claimed", None),
        make(t, "claimed", Some(3)),
        make(t, "opened", Some(3)),
        make(t + Duration::hours(2), "skipped", Some(4)),
    ];
    let m = marks(&entries, "a", Some(4), t);
    assert_eq!(m.satisfied, Some(t - Duration::hours(2)));
    assert_eq!(m.last.unwrap()["result"], "opened");
    assert_eq!(m.opened, Some(t));
    assert_eq!(log(&entries, "a", 0)[0]["result"], "skipped");
    assert_eq!(
        scrub(&format!(" 0x{} a@b.invalid ", "a".repeat(42))),
        "0x… …@…"
    );
    assert_eq!(scrub(&"ø".repeat(250)).chars().count(), 200);
}

#[test]
fn clock_anchor_tracks_earnings_separately_from_payouts() {
    let start = date("2026-01-01");
    let second = date("2026-01-03");
    let third = date("2026-01-06");
    let mut f = Facts {
        readings: vec![(start, 2.), (second, 8.), (third, 6.)],
        payouts: vec![third],
        balance: Some(6.),
        ..Default::default()
    };
    assert_eq!(
        clock_start("last_increase", &f),
        Clock::Active {
            start: second,
            censored: false
        }
    );
    assert_eq!(
        clock_start("last_activity", &f),
        Clock::Active {
            start: third,
            censored: false
        }
    );
    assert_eq!(clock_start("over_minimum", &f), Clock::Unknown);
    f.minimum = Some(5.);
    assert_eq!(
        clock_start("over_minimum", &f),
        Clock::Active {
            start: third,
            censored: false
        }
    );
    f.balance = Some(0.);
    assert_eq!(clock_start("last_payout", &f), Clock::Inactive);
    assert_eq!(
        merge_anchor(third, true, Some(second), false),
        (second, false)
    );
    assert_eq!(
        merge_anchor(third, false, Some(second), true),
        (third, false)
    );
}

#[test]
fn leap_month_overlaps_and_fixed_safe_day() {
    let today = date("2024-03-01");
    let monthly = json!({"when":{"on":1,"due_days":30}});
    let fixed = json!({"when":{"date":"2024-03-01"}});
    assert_eq!(open_occurrences(&monthly, today).len(), 2);
    assert_eq!(
        open_occurrences(&fixed, today),
        vec![(today, date("2024-02-29"))]
    );
    assert!(open_occurrences(&fixed, date("2024-03-02")).is_empty());
    assert_eq!(stage_for(0, &[30, 7, 1]).as_deref(), Some("d0"));
    assert_eq!(stage_for(2, &[30, 7, 1]).as_deref(), Some("d7"));
    assert_eq!(stage_for(31, &[30, 7, 1]), None);
}

#[test]
fn cash_out_floor_sorting_and_recheck() {
    let today = date("2026-02-01");
    let mut state = State::new();
    let mut facts = BTreeMap::new();
    let mut services = vec![];
    for (slug, balance) in [("a", 5.), ("b", 4.99), ("c", 9.)] {
        services.push(json!({"slug":slug}));
        facts.insert(
            slug.into(),
            Facts {
                balance: Some(balance),
                balance_usd: Some(balance),
                minimum: Some(0.),
                collected: true,
                ..Default::default()
            },
        );
    }
    let rows = evaluate(&services, &facts, &mut state, today).items;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["slug"], "c");
    finish(
        state.get_mut("c").unwrap().get_mut("cash-out").unwrap(),
        &Value::Null,
        "2026-02-01",
        today,
        Some(2),
    );
    let later = |days| today + Duration::days(days);
    assert_eq!(
        evaluate(&services, &facts, &mut state, later(13))
            .items
            .len(),
        1
    );
    assert_eq!(
        evaluate(&services, &facts, &mut state, later(14)).items[0]["stage"],
        "recheck"
    );
    assert_eq!(
        evaluate(&services, &facts, &mut state, later(30)).items[1]["stage"],
        "still-ready"
    );
}
