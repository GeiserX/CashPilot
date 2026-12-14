use cashpilot_scheduler::retry::{
    ClaimResult, DeviceLink, ImageRun, LinkDecision, claim_wait_until, next_claim,
};
use std::time::Duration;

fn minutes(m: u64) -> Duration {
    Duration::from_secs(m * 60)
}

#[test]
fn device_link_waits_doubles_caps_and_gives_up_only_after_a_final_failure() {
    let mut row = DeviceLink::pending(Duration::ZERO, None);
    assert_eq!(row.next_at, minutes(6));
    assert_eq!(
        row.tick(minutes(5), || panic!(), || panic!()),
        LinkDecision::Wait
    );
    assert_eq!(
        row.tick(minutes(6), || false, || panic!()),
        LinkDecision::Drop
    );
    for delay in [12, 24, 48, 96, 192, 240, 240] {
        let now = row.next_at;
        let LinkDecision::Retry(next) = row.tick(now, || true, || false) else {
            panic!()
        };
        assert_eq!(next.next_at, now + minutes(delay));
        assert_eq!(next.attempts, row.attempts + 1);
        row = next;
    }
    let day = minutes(1440);
    assert!(row.suppress_notice(day - minutes(1)));
    assert!(!row.suppress_notice(day));
    assert_eq!(row.tick(day, || true, || true), LinkDecision::Linked);
    let LinkDecision::GiveUp(stopped) = row.tick(day, || true, || false) else {
        panic!()
    };
    assert_eq!(stopped.next_at, row.next_at);
    assert_eq!(
        stopped.tick(day, || panic!(), || panic!()),
        LinkDecision::Wait
    );
    assert_eq!(
        DeviceLink::pending(day, Some(stopped)),
        DeviceLink::pending(day, None)
    );
    let live = DeviceLink::pending(minutes(800), Some(row));
    assert_eq!(live.first_at, row.first_at);
    assert_eq!(live.attempts, row.attempts);
    assert_eq!(live.next_at, minutes(806));
}

#[test]
fn daily_image_stamp_belongs_to_the_owners_day_at_start() {
    assert!(ImageRun::due(7, 3, true, None, None, false).is_none());
    assert!(ImageRun::due(7, 21, false, None, None, false).is_none());
    assert!(ImageRun::due(7, 21, true, None, Some(7), false).is_none());
    let manual = ImageRun::due(7, 1, false, None, None, true).unwrap();
    assert_eq!(manual.stamp(true), None);
    let daily = ImageRun::due(7, 4, true, None, Some(6), false).unwrap();
    assert_eq!(daily.stamp(false), None);
    assert_eq!(daily.stamp(true), Some(7));
    assert!(ImageRun::due(8, 5, true, Some(6), Some(7), false).is_none());
    assert!(ImageRun::due(8, 6, true, Some(6), Some(7), false).is_some());
}

#[test]
fn claim_rescheduling_applies_jitter_after_backoff_and_honors_long_waits() {
    let now = minutes(1);
    let retry = |consecutive, wait, posts_in_window| ClaimResult::Failure {
        consecutive,
        retry_after: minutes(wait),
        posts_in_window,
    };
    for (count, wait, delay) in [
        (1, 0, 30),
        (2, 0, 60),
        (3, 0, 120),
        (1_000_000, 0, 1440),
        (1, 2880, 2880),
        (1, 100_000, 31 * 1440),
    ] {
        assert_eq!(
            next_claim(now, retry(count, wait, 1), minutes(4)),
            Some(now + minutes(delay + 4))
        );
    }
    assert_eq!(next_claim(now, retry(3, 0, 3), minutes(0)), None);
    assert_eq!(next_claim(now, ClaimResult::Paused, minutes(0)), None);
    assert_eq!(
        next_claim(now, ClaimResult::NotDue, minutes(60)),
        Some(now + minutes(420))
    );
    let satisfied = ClaimResult::Satisfied {
        next_window: minutes(1440),
    };
    assert_eq!(next_claim(now, satisfied, minutes(0)), Some(minutes(1455)));
    assert_eq!(
        next_claim(now, satisfied, minutes(400)),
        Some(minutes(1800))
    );
}

#[test]
fn later_hold_wins_but_implausible_future_times_do_not_block_a_claim() {
    let now = minutes(100);
    let check = |attempt, hold| {
        claim_wait_until(
            now,
            minutes(1440),
            Some(minutes(attempt)),
            Some(minutes(hold)),
        )
    };
    assert_eq!(check(101, 200), Some(minutes(200)));
    assert_eq!(check(200, 101), Some(minutes(200)));
    assert_eq!(check(100, 99), None);
    assert_eq!(check(100_000, 100_000), None);
    assert_eq!(check(100_000, 2880), Some(minutes(2880)));
    assert_eq!(
        check(100 + 31 * 1440 + 15, 99),
        Some(minutes(100 + 31 * 1440 + 15))
    );
}
