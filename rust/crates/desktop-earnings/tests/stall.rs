//! E12 vectors from Go `internal/stall/stall_test.go` at `9aeb83bc`.

use cashpilot_desktop_earnings::stall::{
    DEFAULT_HOURS, DEFAULT_PEER_MIN_MB_PER_HOUR, DEFAULT_SHARE, MAX_HOURS, MB, Spec, TrafficStall,
    UsageHour, judge, last_whole_hour, spec_of,
};

const NOW: i64 = 1_800_000_000 / 3600 * 3600 + 1500;
const LAST_HOUR: i64 = 1_800_000_000 / 3600 * 3600 - 3600;
const SPEC: Spec = Spec {
    share: 0.05,
    peer_min_bytes: 10.0 * MB,
    hours: 12,
};

fn hours(container: &str, n: i64, per_hour: i64, current: bool) -> Vec<UsageHour> {
    let row = |hour, net_seconds| UsageHour {
        container: container.into(),
        slug: "honeygain".into(),
        hour,
        tx_bytes: Some(per_hour),
        net_seconds,
    };
    let mut rows: Vec<_> = (0..n).map(|i| row(LAST_HOUR - 3600 * i, 3600.0)).collect();
    if current {
        rows.push(row(LAST_HOUR + 3600, 1500.0));
    }
    rows
}

const MB_I: i64 = 1_000_000;

#[test]
fn last_whole_hour_is_the_hour_that_ended() {
    assert_eq!(last_whole_hour(NOW), LAST_HOUR);
}

#[test]
fn judge_finds_the_quiet_copy() {
    let rows = [
        hours("hg-1", 14, 30 * MB_I, false),
        hours("hg-2", 14, 100_000, false),
        hours("hg-3", 14, 32 * MB_I, false),
    ]
    .concat();
    let (stalled, carrying) = judge(&rows, SPEC, NOW);
    assert_eq!(stalled.len(), 1);
    let got = stalled["hg-2"];
    assert_eq!((got.hours, got.since), (14, LAST_HOUR - 13 * 3600));
    assert_eq!((got.sent, got.peers), (100_000.0, 31.0 * MB));
    assert!(carrying.contains("hg-1") && carrying.contains("hg-3") && !carrying.contains("hg-2"));
}

#[test]
fn judge_waits_for_the_whole_window() {
    let rows = [
        hours("hg-1", 12, 30 * MB_I, false),
        hours("hg-2", 11, 100_000, false),
    ]
    .concat();
    assert!(judge(&rows, SPEC, NOW).0.is_empty());
}

#[test]
fn judge_needs_busy_peers() {
    assert!(judge(&hours("hg-1", 12, 0, false), SPEC, NOW).0.is_empty());
    let rows = [
        hours("hg-1", 12, 5 * MB_I, false),
        hours("hg-2", 12, 0, false),
    ]
    .concat();
    assert!(judge(&rows, SPEC, NOW).0.is_empty());
}

#[test]
fn judge_ignores_the_hour_in_progress() {
    let mut quiet = hours("hg-2", 12, 0, false);
    quiet.push(UsageHour {
        container: "hg-2".into(),
        slug: "honeygain".into(),
        hour: LAST_HOUR + 3600,
        tx_bytes: Some(50 * MB_I),
        net_seconds: 1500.0,
    });
    let rows = [hours("hg-1", 12, 30 * MB_I, true), quiet].concat();
    assert!(judge(&rows, SPEC, NOW).0.contains_key("hg-2"));
}

#[test]
fn judge_treats_a_missing_counter_as_a_gap() {
    let mut quiet = hours("hg-2", 12, 0, false);
    quiet[5].tx_bytes = None;
    let rows = [hours("hg-1", 12, 30 * MB_I, false), quiet].concat();
    assert!(judge(&rows, SPEC, NOW).0.is_empty());
}

#[test]
fn judge_sees_traffic_come_back() {
    let mut back = hours("hg-2", 12, 0, false);
    back[0].tx_bytes = Some(2 * MB_I);
    let rows = [hours("hg-1", 12, 30 * MB_I, false), back].concat();
    let (stalled, carrying) = judge(&rows, SPEC, NOW);
    assert!(stalled.is_empty() && carrying.contains("hg-2"));
}

#[test]
fn spec_of_fills_defaults_and_refuses_bad_blocks() {
    assert_eq!(spec_of(None), None);
    assert_eq!(
        spec_of(Some(TrafficStall::default())),
        Some(Spec {
            share: DEFAULT_SHARE,
            peer_min_bytes: DEFAULT_PEER_MIN_MB_PER_HOUR * MB,
            hours: DEFAULT_HOURS,
        })
    );
    let t = |share, peer_min_mb_per_hour, hours| TrafficStall {
        share,
        peer_min_mb_per_hour,
        hours,
    };
    for bad in [
        t(1.0, 0.0, 0),
        t(-0.1, 0.0, 0),
        t(0.0, -1.0, 0),
        t(0.0, 0.0, MAX_HOURS + 1),
        t(0.0, 0.0, -2),
    ] {
        assert_eq!(spec_of(Some(bad)), None, "{bad:?}");
    }
}
