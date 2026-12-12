use cashpilot_reading_health::{HealthCounts, Reading, quiet_verdict};
use chrono::{Days, NaiveDate};

fn ago(n: u64) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 10, 29).unwrap() - Days::new(n)
}

fn series(points: &[(u64, f64)]) -> Vec<Reading> {
    points
        .iter()
        .map(|&(offset, balance)| Reading {
            day: ago(offset),
            balance,
            source: "server".into(),
            currency: "USD".into(),
        })
        .collect()
}

#[test]
fn penalties_precede_weighting_and_clamping_and_pct_rounds_ties_to_even() {
    let counts = HealthCounts {
        crashes: 6,
        ..Default::default()
    };
    assert_eq!(counts.score(), 0.0);
    assert_eq!(counts.uptime_pct(), None);
    let weighted = HealthCounts {
        uptime_checks: 16,
        total_checks: 16,
        ..counts
    };
    assert_eq!(weighted.score(), 52.0);
    let tied = HealthCounts {
        uptime_checks: 1,
        total_checks: 16,
        ..weighted
    };
    assert_eq!(tied.uptime_pct(), Some(6.2));
    assert_eq!(tied.score(), 0.0);
}

#[test]
fn no_growth_uses_later_start_and_strict_grace_period() {
    let today = ago(0);
    assert!(quiet_verdict(&[], today, None, None).is_none());
    let rows = series(&[(8, 0.0), (0, 0.0)]);
    assert!(quiet_verdict(&rows[..1], today, None, None).is_none());
    assert!(quiet_verdict(&rows, today, None, Some(ago(7))).is_none());
    assert!(quiet_verdict(&rows, today, Some(8), None).is_none());
    let flat = quiet_verdict(&rows, today, Some(0), Some(ago(400))).unwrap();
    assert_eq!(flat.since, ago(8));
    assert_eq!(flat.days_flat, 8);
    assert_eq!(flat.last_increase, None);
    let young = series(&[(2, 5.0), (0, 5.0)]);
    assert!(quiet_verdict(&young, today, None, Some(ago(90))).is_none());
    assert!(quiet_verdict(&young, today, Some(1), None).is_some());
}

#[test]
fn daily_growth_respects_floor_payout_and_recovery() {
    for days in [3, 4] {
        let rows = series(&[(7, 1.0), (days + 1, 2.0), (days, 3.0), (0, 0.5)]);
        assert_eq!(quiet_verdict(&rows, ago(0), None, None).is_some(), days > 3);
        assert!(quiet_verdict(&rows, ago(0), Some(4), None).is_none());
    }
    let recovered = series(&[(20, 1.0), (19, 5.0), (1, 0.1), (0, 0.2)]);
    assert!(quiet_verdict(&recovered, ago(0), None, None).is_none());
}

#[test]
fn upper_median_counts_distinct_growth_dates_within_inclusive_window() {
    // Growth on days -30, -29 and -22 gives gaps of 1 and 7. Day -31
    // would change the median, as would duplicated dates across sources.
    let mut rows = series(&[
        (40, 0.0),
        (31, 1.0),
        (30, 2.0),
        (29, 3.0),
        (22, 4.0),
        (0, 4.0),
    ]);
    let mut worker = series(&[(40, 9.0), (30, 10.0), (29, 11.0)]);
    for row in &mut worker {
        row.source = "worker".into();
    }
    rows.extend(worker);
    rows.sort_by_key(|row| row.day);
    let verdict = quiet_verdict(&rows, ago(0), None, None).unwrap();
    assert_eq!(verdict.usual_gap_days, Some(7));
    assert_eq!(verdict.days_flat, 22);
    assert_eq!(verdict.last_increase, Some(ago(22)));
    let weekly = series(&[(30, 1.0), (28, 2.0), (21, 3.0), (0, 3.0)]);
    assert!(quiet_verdict(&weekly, ago(0), None, None).is_none());
}

#[test]
fn rare_growth_uses_seven_days_and_keeps_an_old_last_increase() {
    for n in [7, 8, 60] {
        let rows = series(&[(90, 3.0), (n, 4.0), (0, 4.0)]);
        let verdict = quiet_verdict(&rows, ago(0), Some(1), None);
        assert_eq!(verdict.is_some(), n > 7);
        if let Some(flat) = verdict {
            assert_eq!(flat.usual_gap_days, None);
            assert_eq!(flat.since, ago(n));
        }
    }
}
