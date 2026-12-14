use cashpilot_scheduler::Job::*;
use cashpilot_scheduler::{
    Action, BEFORE_START, Clock, CollectionAlert, Config, Job, Origin, Outcome, Restored, Run,
    Scheduler, StartupStep,
};
use std::num::NonZeroU32;
use std::time::Duration;

fn sec(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn at(s: u64) -> Clock {
    Clock {
        wall: sec(1_000_000 + s),
        monotonic: sec(s),
    }
}

fn start() -> (Scheduler, Vec<Action>) {
    Scheduler::start(Config::default(), at(0), at(0), Restored::default())
}

fn runs(actions: &[Action]) -> impl Iterator<Item = Run> + '_ {
    actions.iter().filter_map(|action| match action {
        Action::Run(run) => Some(*run),
        _ => None,
    })
}

fn find(actions: &[Action], job: Job) -> Run {
    runs(actions).find(|run| run.job == job).unwrap()
}

fn begin(scheduler: &mut Scheduler, actions: &[Action], now: Clock) -> Run {
    let run = actions
        .iter()
        .find_map(|action| match action {
            Action::BeginCollection(run) => Some(*run),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        scheduler.collection_started(run, now, true),
        [Action::Run(run)]
    );
    run
}

#[test]
fn all_interval_jobs_and_offsets_match_lifespan() {
    let jobs = Config::default().jobs();
    let actual = jobs.map(|s| (s.job.id(), s.interval.as_secs(), s.first.as_secs()));
    assert_eq!(
        actual,
        [
            ("collect", 3600, 3600),
            ("retry_device_links", 180, 180),
            ("health_check", 300, 330),
            ("stale_workers", 120, 120),
            ("windowed_signals", 1800, 1800),
            ("data_retention", 86400, 86400),
            ("rate_backfill", 86400, 86400),
            ("activity_hourly", 3600, 3600),
            ("ip_checks_hourly", 3600, 135),
            ("db_vacuum", 604800, 604800),
            ("update_check", 900, 900),
            ("update_check_android", 900, 900),
            ("update_check_security", 900, 900),
            ("proxy_cap_resets", 3600, 3600),
            ("obligations", 3600, 3600),
            ("exchange_rates", 900, 900),
            ("image_updates", 300, 300),
            ("claims_tick", 1800, 165),
            ("restore_sweep", 300, 300),
        ]
    );
    for spec in jobs.into_iter().filter(|s| s.job != HealthCheck) {
        for t in (spec.first.as_secs()..=172800).step_by(spec.interval.as_secs() as usize) {
            let distance = t.abs_diff(330) % 300;
            assert!(distance.min(300 - distance) >= 20, "{}", spec.job.id());
        }
    }
}

#[test]
fn startup_serves_before_rates_and_collects_after_refresh_returns() {
    assert_eq!(
        BEFORE_START.first(),
        Some(&StartupStep::VerifyKeyPersistence)
    );
    assert_eq!(BEFORE_START.last(), Some(&StartupStep::RestoreSweep));
    let (mut scheduler, startup) = start();
    assert!(scheduler.running());
    assert_eq!(startup.last(), Some(&Action::StartFleetListener));
    assert_eq!(
        runs(&startup).map(|r| r.job).collect::<Vec<_>>(),
        [
            UpdateCheck,
            UpdateCheckAndroid,
            UpdateCheckSecurity,
            DataRetention,
            RateBackfill,
            DbVacuum,
            ActivityPurge,
            ProxyCapResets,
            ExchangeRates,
            WindowedSignals,
        ]
    );
    assert_eq!(scheduler.next_wake_in(at(0)), Some(sec(120)));
    assert!(
        !startup
            .iter()
            .any(|a| matches!(a, Action::BeginCollection(_)))
    );
    let rates = find(&startup, ExchangeRates);
    let after = scheduler.finish(rates, at(15), Outcome::Failed);
    let first = begin(&mut scheduler, &after, at(15));
    assert_eq!(first.origin, Origin::Startup);
    assert_eq!(
        scheduler.finish(first, at(20), Outcome::Success),
        [Action::SaveCollectionSuccess]
    );
    assert!(scheduler.finish(rates, at(30), Outcome::Success).is_empty());
    let tick = scheduler.tick(at(900));
    let later = find(&tick, ExchangeRates);
    assert!(
        scheduler
            .finish(later, at(901), Outcome::Success)
            .is_empty()
    );
    assert_eq!(scheduler.next_at(Collect), Some(at(3600).wall));
}

#[test]
fn coalesce_without_drift_drop_overlap_and_reject_stale_completions() {
    let (mut scheduler, _) = start();
    let tick = scheduler.tick(at(599));
    let first = find(&tick, StaleWorkers);
    assert_eq!(
        first.origin,
        Origin::Interval {
            scheduled_at: at(480).wall
        }
    );
    assert_eq!(runs(&tick).filter(|r| r.job == StaleWorkers).count(), 1);
    assert_eq!(scheduler.next_at(StaleWorkers), Some(at(600).wall));
    assert!(
        scheduler
            .tick(at(600))
            .contains(&Action::Overlap(StaleWorkers))
    );
    assert_eq!(
        scheduler.finish(first, at(610), Outcome::Failed),
        [Action::Failed(first)]
    );
    assert!(scheduler.tick(at(610)).is_empty());
    let second = find(&scheduler.tick(at(720)), StaleWorkers);
    assert!(
        scheduler
            .finish(first, at(721), Outcome::Success)
            .is_empty()
    );
    assert!(
        scheduler
            .tick(at(840))
            .contains(&Action::Overlap(StaleWorkers))
    );
    scheduler.finish(second, at(850), Outcome::Success);
    assert_eq!(scheduler.next_at(StaleWorkers), Some(at(960).wall));
}

#[test]
fn grace_is_inclusive_and_applies_only_to_latest_slot() {
    let (mut scheduler, _) = start();
    let tick = scheduler.tick(at(435));
    assert_eq!(
        find(&tick, IpChecksHourly).origin,
        Origin::Interval {
            scheduled_at: at(135).wall
        }
    );
    scheduler.finish(find(&tick, ClaimsTick), at(436), Outcome::Success);
    let mut late = at(4035);
    late.wall += Duration::from_millis(1);
    let tick = scheduler.tick(late);
    assert!(tick.contains(&Action::Missed {
        job: IpChecksHourly,
        scheduled_at: at(3735).wall
    }));
    assert_eq!(scheduler.next_at(IpChecksHourly), Some(at(7335).wall));
    assert_eq!(
        find(&tick, ClaimsTick).origin,
        Origin::Interval {
            scheduled_at: at(3765).wall
        }
    );
}

#[test]
fn collection_start_failure_does_not_move_health_or_start_the_deadline() {
    let restored = Restored {
        last_collection_attempt: Some(false),
        ..Default::default()
    };
    let (mut scheduler, _) = Scheduler::start(Config::default(), at(0), at(10), restored);
    assert!(scheduler.health().collected);
    assert_eq!(scheduler.health().alert, Some(CollectionAlert::Failed));
    assert!(!scheduler.health().collectors_ran_since_start);
    let Action::BeginCollection(run) = scheduler.collect_now(at(21))[0] else {
        panic!()
    };
    assert_eq!(
        scheduler.collection_started(run, at(25), false),
        [Action::Failed(run)]
    );
    assert_eq!(scheduler.health().age(at(30)), sec(30));
    assert_eq!(
        scheduler.health().alert,
        Some(CollectionAlert::CouldNotStart)
    );
    assert!(scheduler.collection_started(run, at(31), true).is_empty());
    assert!(matches!(
        scheduler.collect_now(at(32))[0],
        Action::BeginCollection(_)
    ));
}

#[test]
fn skips_escalate_without_moving_stamps_and_recovery_rearms() {
    let (mut scheduler, _) = start();
    let actions = scheduler.collect_now(at(2));
    let run = begin(&mut scheduler, &actions, at(2));
    assert_eq!(
        scheduler.collect_now(at(3)),
        [Action::CollectionSkipped { consecutive: 1 }]
    );
    assert_eq!(scheduler.health().alert, None);
    assert_eq!(
        scheduler.collect_now(at(4)),
        [Action::CollectionSkipped { consecutive: 2 }]
    );
    assert_eq!(
        scheduler.health().alert,
        Some(CollectionAlert::RepeatedSkips(2))
    );
    assert!(!scheduler.health().collected);
    assert_eq!(scheduler.health().age(at(5)), sec(5));
    scheduler.finish(
        run,
        at(6),
        Outcome::Collection {
            configured: 4,
            platforms_ok: 1,
        },
    );
    assert_eq!(scheduler.health().alert, None);
    assert_eq!(scheduler.health().consecutive_skips, 0);
    assert_eq!(scheduler.health().last_success_wall, Some(at(6).wall));
    let next = scheduler.collect_now(at(8));
    let run = begin(&mut scheduler, &next, at(8));
    assert!(
        scheduler
            .finish(
                run,
                at(9),
                Outcome::Collection {
                    configured: 4,
                    platforms_ok: 0
                }
            )
            .is_empty()
    );
    assert_eq!(scheduler.health().last_success_wall, Some(at(6).wall));
    assert_eq!(scheduler.health().age(at(10)), sec(1));
    let next = scheduler.collect_now(at(10));
    let run = begin(&mut scheduler, &next, at(10));
    assert_eq!(
        scheduler.finish(
            run,
            at(11),
            Outcome::Collection {
                configured: 0,
                platforms_ok: 0
            }
        ),
        [Action::SaveCollectionSuccess]
    );
}

#[test]
fn deadlines_use_monotonic_time_and_hold_the_lock_through_cancellation() {
    let mut config = Config {
        collection_interval_minutes: NonZeroU32::new(1).unwrap(),
        ..Default::default()
    };
    assert_eq!(config.timeout(), sec(48));
    config.collection_timeout = Some(sec(9999));
    assert_eq!(config.timeout(), sec(54));
    assert_eq!(Config::default().timeout(), sec(600));
    let (mut scheduler, _) = Scheduler::start(config, at(0), at(0), Restored::default());
    let actions = scheduler.collect_now(at(0));
    let run = begin(&mut scheduler, &actions, at(2));
    assert_eq!(scheduler.next_wake_in(at(2)), Some(sec(54)));
    let now = Clock {
        wall: at(1).wall,
        monotonic: sec(56),
    };
    assert_eq!(scheduler.tick(now), [Action::Cancel(run)]);
    assert!(scheduler.tick(now).is_empty());
    assert_eq!(
        scheduler.collect_now(now),
        [Action::CollectionSkipped { consecutive: 1 }]
    );
    assert_eq!(
        scheduler.finish(run, now, Outcome::Cancelled),
        [Action::Failed(run)]
    );
    assert_eq!(scheduler.health().alert, Some(CollectionAlert::TimedOut));
    assert_eq!(scheduler.health().last_success_wall, None);
    assert_eq!(scheduler.health().age(now), Duration::ZERO);
    let tick = scheduler.tick(at(60));
    let later = begin(&mut scheduler, &tick, at(60));
    assert!(scheduler.finish(run, at(61), Outcome::Success).is_empty());
    assert_eq!(
        scheduler.finish(later, at(61), Outcome::Success),
        [Action::SaveCollectionSuccess]
    );
}

#[test]
fn health_age_and_bell_distinguish_liveness_from_success() {
    let (mut scheduler, _) = start();
    let config = Config::default();
    let actions = scheduler.collect_now(at(0));
    let run = begin(&mut scheduler, &actions, at(0));
    scheduler.finish(run, at(30), Outcome::Failed);
    let health = scheduler.health();
    assert!(health.collected);
    assert_eq!(health.last_success_wall, None);
    assert!(!health.stale(at(9030), config));
    let mut now = at(9030);
    now.monotonic += Duration::from_millis(1);
    assert!(health.stale(now, config));
    assert!(!health.bell_stale(now, config));
    assert!(health.bell_stale(at(9031), config));
}

#[test]
fn shutdown_invalidates_outstanding_work_and_stops_ip_before_database() {
    let (mut scheduler, startup) = start();
    let actions = scheduler.collect_now(at(10));
    let run = begin(&mut scheduler, &actions, at(10));
    let actions = scheduler.shutdown(at(12));
    assert!(actions.starts_with(&[Action::StopFleetListener, Action::StopScheduler]));
    assert!(actions.contains(&Action::Cancel(run)));
    assert!(actions.ends_with(&[
        Action::StopIpChecks,
        Action::CloseDatabase,
        Action::CloseCollectors
    ]));
    assert!(!scheduler.running());
    assert!(scheduler.health().collected);
    assert_eq!(scheduler.health().last_success_wall, None);
    assert_eq!(scheduler.health().age(at(13)), sec(1));
    assert_eq!(scheduler.next_wake_in(at(13)), None);
    assert!(
        scheduler
            .finish(find(&startup, ExchangeRates), at(14), Outcome::Success)
            .is_empty()
    );
    assert!(scheduler.finish(run, at(15), Outcome::Success).is_empty());
    assert!(scheduler.tick(at(3600)).is_empty());
    assert!(scheduler.collect_now(at(3600)).is_empty());
    assert!(scheduler.shutdown(at(3600)).is_empty());
}

#[test]
fn check_cooldowns_start_at_completion_and_tracks_remain_independent() {
    let (mut scheduler, startup) = start();
    scheduler.finish(find(&startup, UpdateCheck), at(5), Outcome::Failed);
    scheduler.finish(find(&startup, UpdateCheckAndroid), at(5), Outcome::Success);
    scheduler.finish(find(&startup, UpdateCheckSecurity), at(5), Outcome::Success);
    let server = scheduler.update_stamp(UpdateCheck).unwrap();
    assert!(!server.due(at(3604).wall));
    assert!(server.due(at(3605).wall));
    assert_eq!(server.last_success, None);
    let android = scheduler.update_stamp(UpdateCheckAndroid).unwrap();
    assert!(!android.due(at(86404).wall));
    assert!(android.due(at(86405).wall));
    for t in [900, 1800, 2700, 3600] {
        assert!(!runs(&scheduler.tick(at(t))).any(|r| r.job.is_update()));
    }
    let tick = scheduler.tick(at(4500));
    assert_eq!(runs(&tick).filter(|r| r.job.is_update()).count(), 1);
    let retry = find(&tick, UpdateCheck);
    scheduler.finish(retry, at(4501), Outcome::Success);
    let forced = find(&scheduler.force_update(UpdateCheck, at(4510)), UpdateCheck);
    scheduler.finish(forced, at(4511), Outcome::Failed);
    let server = scheduler.update_stamp(UpdateCheck).unwrap();
    assert!(server.failed);
    assert_eq!(server.last_success, Some(at(4501).wall));
    assert_eq!(scheduler.update_stamp(UpdateCheckAndroid), Some(android));
    assert_eq!(scheduler.update_stamp(UpdateCheckSecurity), Some(android));
}

#[test]
fn opt_out_suppresses_even_forced_update_checks() {
    use cashpilot_scheduler::retry::updates_enabled;
    for setting in [" 0", "NO", "off ", " false "] {
        assert!(!updates_enabled(setting));
    }
    assert!(updates_enabled(""));
    let config = Config {
        updates_enabled: false,
        ..Default::default()
    };
    let (mut scheduler, startup) = Scheduler::start(config, at(0), at(0), Restored::default());
    assert!(!runs(&startup).any(|r| r.job.is_update()));
    assert!(scheduler.force_update(UpdateCheck, at(1)).is_empty());
    assert!(!runs(&scheduler.tick(at(900))).any(|r| r.job.is_update()));
}

#[test]
fn vacuum_is_gated_across_restarts_and_only_records_success() {
    let week = 7 * 86400;
    let restored = Restored {
        last_vacuum_at: Some(at(0).wall - sec(week - 1)),
        ..Default::default()
    };
    let (mut scheduler, startup) = Scheduler::start(Config::default(), at(0), at(0), restored);
    assert!(!runs(&startup).any(|r| r.job == DbVacuum));
    let run = find(&scheduler.tick(at(week)), DbVacuum);
    assert_eq!(
        scheduler.finish(run, at(week + 1), Outcome::Failed),
        [Action::Failed(run)]
    );
    let (mut scheduler, startup) = Scheduler::start(Config::default(), at(1), at(1), restored);
    assert_eq!(
        scheduler.finish(find(&startup, DbVacuum), at(10), Outcome::Success),
        [Action::SaveVacuumStamp(at(10).wall)]
    );
    scheduler.vacuum_saved(at(10).wall, true);
    assert_eq!(scheduler.last_vacuum_at(), Some(at(10).wall));
    assert!(!runs(&scheduler.tick(at(week + 1))).any(|r| r.job == DbVacuum));
}

#[test]
fn a_failed_vacuum_stamp_write_keeps_the_next_weekly_run_eligible() {
    let week = 7 * 86400;
    // Startup vacuum one second after registration, as in the server.
    let (mut scheduler, startup) = start();
    let run = find(&startup, DbVacuum);
    assert_eq!(
        scheduler.finish(run, at(1), Outcome::Success),
        [Action::SaveVacuumStamp(at(1).wall)]
    );
    // Not saved yet: the cooldown has not moved.
    assert_eq!(scheduler.last_vacuum_at(), None);
    scheduler.vacuum_saved(at(1).wall, false);
    assert_eq!(scheduler.last_vacuum_at(), None);
    let run = find(&scheduler.tick(at(week)), DbVacuum);
    assert_eq!(
        scheduler.finish(run, at(week + 5), Outcome::Success),
        [Action::SaveVacuumStamp(at(week + 5).wall)]
    );
    scheduler.vacuum_saved(at(week + 5).wall, true);
    assert_eq!(scheduler.last_vacuum_at(), Some(at(week + 5).wall));
    // A later failed write keeps that saved stamp rather than clearing it.
    let run = find(&scheduler.tick(at(3 * week)), DbVacuum);
    scheduler.finish(run, at(3 * week + 1), Outcome::Success);
    scheduler.vacuum_saved(at(3 * week + 1).wall, false);
    assert_eq!(scheduler.last_vacuum_at(), Some(at(week + 5).wall));
}

#[test]
fn a_confirmed_vacuum_stamp_holds_the_next_weekly_run() {
    let week = 7 * 86400;
    let (mut scheduler, startup) = start();
    scheduler.finish(find(&startup, DbVacuum), at(1), Outcome::Success);
    scheduler.vacuum_saved(at(1).wall, true);
    assert_eq!(scheduler.last_vacuum_at(), Some(at(1).wall));
    // One second short of a week: skipped, like the server's durable gate.
    assert!(!runs(&scheduler.tick(at(week))).any(|r| r.job == DbVacuum));
    assert!(runs(&scheduler.tick(at(2 * week))).any(|r| r.job == DbVacuum));
}

#[test]
fn stale_and_duplicate_vacuum_save_reports_are_ignored() {
    let restored = Restored {
        last_vacuum_at: Some(sec(5)),
        ..Default::default()
    };
    let (mut scheduler, startup) = Scheduler::start(Config::default(), at(0), at(0), restored);
    // Reports with no pending stamp change nothing.
    scheduler.vacuum_saved(at(0).wall, true);
    assert_eq!(scheduler.last_vacuum_at(), Some(sec(5)));
    scheduler.finish(find(&startup, DbVacuum), at(3), Outcome::Success);
    // A report for a stamp that was never emitted is stale.
    scheduler.vacuum_saved(at(2).wall, true);
    assert_eq!(scheduler.last_vacuum_at(), Some(sec(5)));
    scheduler.vacuum_saved(at(3).wall, true);
    assert_eq!(scheduler.last_vacuum_at(), Some(at(3).wall));
    // A late duplicate failure cannot roll the saved stamp back.
    scheduler.vacuum_saved(at(3).wall, false);
    assert_eq!(scheduler.last_vacuum_at(), Some(at(3).wall));
    // Failed and cancelled vacuums ask for no write.
    let (mut scheduler, startup) = start();
    let run = find(&startup, DbVacuum);
    assert_eq!(
        scheduler.finish(run, at(1), Outcome::Failed),
        [Action::Failed(run)]
    );
    assert_eq!(scheduler.last_vacuum_at(), None);
}

#[test]
fn postprocessing_failure_after_gather_keeps_the_settling_latch() {
    let (mut scheduler, _) = start();
    let actions = scheduler.tick(at(3600));
    let run = begin(&mut scheduler, &actions, at(3600));
    scheduler.collectors_ran(run);
    scheduler.finish(run, at(3601), Outcome::Failed);
    let health = scheduler.health();
    assert!(health.collectors_ran_since_start);
    assert_eq!(health.alert, Some(CollectionAlert::Failed));
    assert_eq!(health.last_success_wall, None);
}

#[test]
fn failure_before_gather_and_stale_gather_reports_leave_the_latch_unset() {
    let (mut scheduler, _) = start();
    let actions = scheduler.tick(at(3600));
    let Action::BeginCollection(run) = actions[0] else {
        panic!()
    };
    // Before the attempt write is confirmed the report is premature.
    scheduler.collectors_ran(run);
    assert!(!scheduler.health().collectors_ran_since_start);
    begin(&mut scheduler, &actions, at(3600));
    scheduler.finish(run, at(3601), Outcome::Failed);
    assert!(!scheduler.health().collectors_ran_since_start);
    // A report from the finished run cannot mark the next one.
    let next = scheduler.collect_now(at(3602));
    let next = begin(&mut scheduler, &next, at(3602));
    scheduler.collectors_ran(run);
    assert!(!scheduler.health().collectors_ran_since_start);
    scheduler.collectors_ran(next);
    assert!(scheduler.health().collectors_ran_since_start);
}

#[test]
fn a_scheduled_overlap_does_not_count_as_a_collection_lock_skip() {
    let (mut scheduler, _) = start();
    let first = scheduler.tick(at(3600));
    let Action::BeginCollection(run) = first[0] else {
        panic!()
    };
    assert!(scheduler.tick(at(7200)).contains(&Action::Overlap(Collect)));
    assert_eq!(scheduler.health().consecutive_skips, 0);
    assert!(scheduler.health().stale(at(9001), Config::default()));
    assert_eq!(
        scheduler.collection_started(run, at(9002), true),
        [Action::Run(run)]
    );
    scheduler.collectors_ran(run);
    scheduler.finish(run, at(9003), Outcome::Cancelled);
    assert!(scheduler.health().collectors_ran_since_start);
    assert_eq!(scheduler.health().last_success_wall, None);
    assert_eq!(scheduler.health().age(at(9004)), sec(1));
}

#[test]
fn fake_driver_dispatches_every_job_for_a_week_without_misses_or_overlap() {
    use std::collections::{BTreeMap, VecDeque};

    let (mut scheduler, startup) = start();
    let mut pending = VecDeque::from(startup);
    let mut counts = BTreeMap::new();
    let mut now = at(0);
    let end = at(7 * 86400);
    loop {
        while let Some(action) = pending.pop_front() {
            match action {
                Action::Run(run) => {
                    *counts.entry(run.job).or_insert(0usize) += 1;
                    if run.job == Collect {
                        scheduler.collectors_ran(run);
                    }
                    pending.extend(scheduler.finish(run, now, Outcome::Success));
                }
                Action::BeginCollection(run) => {
                    pending.extend(scheduler.collection_started(run, now, true))
                }
                Action::SaveVacuumStamp(stamp) => scheduler.vacuum_saved(stamp, true),
                Action::StartFleetListener | Action::SaveCollectionSuccess => {}
                other => panic!("unexpected action {other:?}"),
            }
        }
        let wait = scheduler.next_wake_in(now).unwrap();
        assert!(wait > Duration::ZERO);
        now.wall += wait;
        now.monotonic += wait;
        if now.wall > end.wall {
            break;
        }
        pending.extend(scheduler.tick(now));
    }
    assert_eq!(counts.len(), 20);
    assert_eq!(counts[&Collect], 169);
    assert_eq!(counts[&ExchangeRates], 673);
    assert_eq!(counts[&DataRetention], 8);
    assert_eq!(counts[&RateBackfill], 8);
    assert_eq!(counts[&DbVacuum], 2);
    assert_eq!(counts[&UpdateCheck], 8);
    assert_eq!(counts[&UpdateCheckAndroid], 8);
    assert_eq!(counts[&UpdateCheckSecurity], 8);
    assert_eq!(counts[&ActivityPurge], 1);
    assert_eq!(counts[&ActivityHourly], 168);
    assert_eq!(counts[&Obligations], 168);
    assert_eq!(counts[&ClaimsTick], 336);
    assert_eq!(counts[&HealthCheck], 2015);
}
