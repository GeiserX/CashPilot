use std::{
    future::{pending, ready},
    time::Duration,
};

use cashpilot_fleet::{
    desktop::{Container, parse_earnings},
    worker::{Account, ActivitySetting, Registry},
};
use cashpilot_health::{Docker, Health, Heartbeat, HeartbeatError};
use cashpilot_heartbeat::{
    Attempt, Clock, DeliveryFailed, Disk, Handle, Inventory, Observation, PreparationFailed,
    Profile, Reply, Reporter, Sample, Unit, Window,
};
use serde_json::json;
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, advance, timeout},
};

fn worker() -> Profile {
    Profile::Worker {
        name: "lab".into(),
        client_id: "stable".into(),
        version: Some("1.2.3".into()),
    }
}

fn desktop(minutes: i32) -> Profile {
    Profile::Desktop {
        host: "desk".into(),
        build_tag: " v2.3.4 ".into(),
        interval_minutes: minutes,
    }
}

fn observed() -> Observation {
    Observation {
        inventory: Inventory::Listed(vec![]),
        proxied: Some(vec![]),
        proxied_listed: true,
        routes_read: true,
        disk: None,
    }
}

fn unit() -> Unit {
    Unit {
        name: "sample-1".into(),
        status: "running".into(),
        counters: Container {
            slug: "sample".into(),
            instance: 0,
            container_id: "a".repeat(64),
            cpu_percent: Some(0.0),
            memory_mb: None,
            net_rx_bytes: Some(0),
            net_tx_bytes: Some(0),
        },
    }
}

fn clock() -> Clock {
    Clock {
        origin: Instant::now(),
        utc_at_origin: Duration::from_secs(86398),
    }
}

struct Run {
    handle: Handle,
    attempts: mpsc::Receiver<Attempt>,
    cancel: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Run {
    fn start(
        profile: Profile,
        mut source: impl FnMut() -> Result<Observation, PreparationFailed> + Send + 'static,
    ) -> Self {
        let (tx, attempts) = mpsc::channel(1);
        let (reporter, handle) = Reporter::new(profile, clock(), tx);
        let (cancel, stopped) = oneshot::channel();
        let task = tokio::spawn(reporter.run(move || ready(source()), async move {
            let _ = stopped.await;
        }));
        Self {
            handle,
            attempts,
            cancel,
            task,
        }
    }

    async fn next(&mut self) -> Attempt {
        timeout(Duration::from_secs(180), self.attempts.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn stop(mut self) {
        self.cancel.send(()).unwrap();
        self.task.await.unwrap();
        assert!(self.attempts.recv().await.is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn worker_starts_now_and_waits_after_completion() {
    let start = Instant::now();
    let mut run = Run::start(worker(), || Ok(observed()));
    assert!(run.handle.status().last_attempt.is_none());
    let first = run.next().await;
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert!(first.report.complete());
    assert!(first.report.system_info["disk"].is_null());
    let registration = Registry::new(7)
        .receive(
            &first.report,
            "1.2.0",
            &Account {
                measured_usd: Default::default(),
                shared: Default::default(),
            },
        )
        .unwrap();
    assert_eq!(registration.client_id, "stable");
    assert!(!registration.version_skew);
    advance(Duration::from_secs(5)).await;
    first.respond.send(Ok(Reply::default())).unwrap();
    let retry = run.next().await;
    assert_eq!(start.elapsed().as_secs(), 65);
    let Heartbeat::Configured {
        last_heartbeat,
        last_success_age_ms,
        ..
    } = run.handle.health(Docker::Reachable).heartbeat
    else {
        panic!()
    };
    assert_eq!(last_heartbeat, "00:00:03 UTC");
    assert_eq!(last_success_age_ms / 1000, 60);
    run.stop().await;
    assert!(retry.respond.send(Ok(Reply::default())).is_err());
}

#[tokio::test(start_paused = true)]
async fn preparation_and_delivery_errors_accumulate_until_recovery() {
    let mut initial = true;
    let mut run = Run::start(worker(), move || {
        if std::mem::take(&mut initial) {
            Err(PreparationFailed)
        } else {
            Ok(observed())
        }
    });
    for failures in 1..=12 {
        let attempt = run.next().await;
        let status = run.handle.status();
        assert_eq!(status.consecutive_failures, failures);
        if failures == 1 {
            assert!(matches!(status.error, Some(HeartbeatError::Preparation)));
        }
        let (code, body) = run.handle.health(Docker::Reachable).report(Duration::ZERO);
        if failures < 12 {
            assert_eq!(code.as_u16(), 200);
            attempt
                .respond
                .send(Err(DeliveryFailed::Connection))
                .unwrap();
        } else {
            assert_eq!(code.as_u16(), 503);
            assert_eq!(body.0["consecutive_failures"], "12");
            assert_eq!(body.0["last_heartbeat"], "never");
            assert_eq!(body.0["error"], "connection failed");
            attempt.respond.send(Ok(Reply::default())).unwrap();
        }
    }
    let _next = run.next().await;
    let status = run.handle.status();
    assert!(status.last_success.is_some());
    assert!(status.error.is_none());
    assert_eq!(status.consecutive_failures, 0);
    assert_eq!(
        run.handle
            .health(Docker::Reachable)
            .report(Duration::ZERO)
            .0
            .as_u16(),
        200
    );
    run.stop().await;
}

#[tokio::test(start_paused = true)]
async fn timed_out_reply_cannot_reach_a_retry() {
    for (profile, seconds) in [(worker(), 75), (desktop(-1), 90)] {
        let mut run = Run::start(profile, || Ok(observed()));
        let old = run.next().await;
        let start = Instant::now();
        let _retry = run.next().await;
        assert_eq!(start.elapsed().as_secs(), seconds);
        assert_eq!(run.handle.status().consecutive_failures, 1);
        assert!(old.respond.send(Ok(Reply::default())).is_err());
        run.stop().await;
    }
}

#[tokio::test(start_paused = true)]
async fn desktop_uses_a_ticker_and_keeps_zero_earnings_until_stop() {
    let mut run = Run::start(desktop(2), || Ok(observed()));
    let first = run.next().await;
    assert_eq!(first.report.name, "desk");
    assert_eq!(first.report.client_id, "desk");
    assert_eq!(first.report.system_info["device_type"], "desktop");
    assert_eq!(first.report.system_info["version"], "2.3.4");
    advance(Duration::from_secs(3)).await;
    let epoch = Instant::now();
    first
        .respond
        .send(Ok(Reply {
            earnings: parse_earnings(Some(&json!({"total_usd": 0}))).unwrap(),
            ..Reply::default()
        }))
        .unwrap();
    let second = run.next().await;
    assert_eq!(epoch.elapsed().as_secs(), 120);
    advance(Duration::from_secs(12)).await;
    second.respond.send(Ok(Reply::default())).unwrap();
    let _third = run.next().await;
    assert_eq!(epoch.elapsed().as_secs(), 240);
    let handle = run.handle.clone();
    assert_eq!(handle.status().earnings.unwrap().total_usd, Some(0.0));
    run.stop().await;
    assert!(handle.status().earnings.is_none());
}

#[tokio::test(start_paused = true)]
async fn desktop_distinguishes_unknown_empty_and_zero_on_each_read() {
    let mut partial = unit();
    partial.counters.net_tx_bytes = None;
    let mut readings = [
        Observation {
            inventory: Inventory::Incomplete(vec![unit()]),
            proxied: None,
            ..observed()
        },
        Observation {
            inventory: Inventory::Listed(vec![unit(), partial]),
            ..observed()
        },
        observed(),
    ]
    .into_iter();
    let mut run = Run::start(desktop(0), move || Ok(readings.next().unwrap()));
    let start = Instant::now();
    let stored = run.next().await;
    assert!(!stored.report.complete());
    assert!(stored.report.system_info["proxied"].is_null());
    assert!(stored.report.containers[0]["cpu_percent"].is_null());
    assert!(stored.report.containers[0]["net_rx_bytes"].is_null());
    stored.respond.send(Ok(Reply::default())).unwrap();
    let live = run.next().await;
    assert_eq!(start.elapsed().as_secs(), 60);
    assert!(live.report.complete());
    let row = &live.report.containers[0];
    assert_eq!(row["instance"], 1);
    assert_eq!(row["container_id"], "aaaaaaaaaaaa");
    assert_eq!(row["cpu_percent"], 0.0);
    assert!(row["memory_mb"].is_null());
    assert_eq!(row["net_rx_bytes"], 0);
    assert!(live.report.containers[1]["net_rx_bytes"].is_null());
    live.respond.send(Ok(Reply::default())).unwrap();
    let empty = run.next().await;
    assert!(empty.report.complete());
    assert!(empty.report.containers.is_empty());
    assert_eq!(empty.report.system_info["proxied"], json!([]));
    run.stop().await;
}

#[tokio::test(start_paused = true)]
async fn partial_worker_read_keeps_measured_values() {
    let mut run = Run::start(worker(), || {
        Ok(Observation {
            inventory: Inventory::Incomplete(vec![unit()]),
            disk: Some(Disk {
                free_bytes: 0,
                total_bytes: 100,
            }),
            ..observed()
        })
    });
    let partial = run.next().await;
    assert!(!partial.report.complete());
    assert_eq!(partial.report.system_info["disk"]["free_bytes"], 0);
    assert_eq!(partial.report.containers[0]["net_rx_bytes"], 0);
    run.stop().await;
}

fn window(end: u64) -> Window {
    Window {
        window_end: end,
        worker_status: "ok".into(),
        samples: vec![Sample {
            container: "sample".into(),
            status: "ok".into(),
            opens: Some(0),
            resets: None,
        }],
    }
}

fn enabled(stored: Option<bool>) -> Reply {
    Reply {
        activity: Some(ActivitySetting {
            enabled: true,
            stored,
        }),
        ..Reply::default()
    }
}

#[tokio::test(start_paused = true)]
async fn only_the_delivered_window_can_be_acknowledged() {
    let mut run = Run::start(worker(), || Ok(observed()));
    assert!(!run.handle.queue(window(0)));
    let first = run.next().await;
    assert!(first.report.activity.is_none());
    first.respond.send(Ok(enabled(None))).unwrap();
    let before_window = run.next().await;
    assert!(before_window.report.activity.is_none());
    assert!(run.handle.queue(window(300)));
    before_window.respond.send(Ok(enabled(Some(true)))).unwrap();
    let old = run.next().await;
    let activity = old.report.activity.unwrap();
    assert_eq!(activity["window_end"], 300);
    assert_eq!(activity["samples"][0]["opens"], 0);
    assert!(activity["samples"][0]["resets"].is_null());
    assert!(run.handle.queue(window(600)));
    old.respond.send(Ok(enabled(Some(true)))).unwrap();
    for result in [
        Err(DeliveryFailed::Connection),
        Ok(enabled(Some(false))),
        Ok(enabled(None)),
    ] {
        let current = run.next().await;
        assert_eq!(current.report.activity.unwrap()["window_end"], 600);
        current.respond.send(result).unwrap();
    }
    let acknowledged = run.next().await;
    assert!(acknowledged.report.activity.is_none());
    assert_eq!(run.handle.activity(), (true, None));
    assert!(run.handle.queue(window(900)));
    acknowledged.respond.send(Ok(Reply::default())).unwrap();
    for _ in 0..2 {
        let missing = run.next().await;
        assert!(missing.report.activity.is_some());
        missing.respond.send(Ok(Reply::default())).unwrap();
    }
    let disabled = run.next().await;
    assert!(disabled.report.activity.is_none());
    assert_eq!(run.handle.activity(), (false, None));
    run.stop().await;
}

#[tokio::test(start_paused = true)]
async fn blocked_source_ages_from_start_and_cancels_without_failure() {
    let (tx, mut rx) = mpsc::channel(1);
    let (reporter, handle) = Reporter::new(worker(), clock(), tx);
    let (cancel, stopped) = oneshot::channel();
    let task = tokio::spawn(reporter.run(pending, async move { stopped.await.unwrap() }));
    tokio::task::yield_now().await;
    advance(Duration::from_secs(960)).await;
    assert_eq!(
        handle
            .health(Docker::Reachable)
            .report(Duration::ZERO)
            .0
            .as_u16(),
        200
    );
    advance(Duration::from_millis(1)).await;
    let (code, body) = handle.health(Docker::Reachable).report(Duration::ZERO);
    assert_eq!(code.as_u16(), 503);
    assert_eq!(body.0["consecutive_failures"], "0");
    cancel.send(()).unwrap();
    task.await.unwrap();
    assert!(rx.recv().await.is_none());
    assert!(handle.status().last_attempt.is_none());
}

#[tokio::test(start_paused = true)]
async fn cancelling_delivery_does_not_commit_a_result_or_schedule_another_attempt() {
    let mut run = Run::start(desktop(1), || Ok(observed()));
    let handle = run.handle.clone();
    let inflight = run.next().await;
    run.stop().await;
    assert!(inflight.respond.send(Ok(Reply::default())).is_err());
    advance(Duration::from_secs(300)).await;
    assert!(handle.status().last_attempt.is_none());
    assert_eq!(handle.status().consecutive_failures, 0);
}

#[tokio::test(start_paused = true)]
async fn inactive_profiles_and_pre_cancelled_start_never_observe() {
    for (profile, expected) in [
        (
            Profile::Unconfigured {
                name: "idle".into(),
            },
            200,
        ),
        (
            Profile::Refused {
                name: "held".into(),
            },
            503,
        ),
    ] {
        let (tx, mut rx) = mpsc::channel(1);
        let (reporter, handle) = Reporter::new(profile, clock(), tx);
        reporter
            .run(|| async { panic!("unexpected observation") }, pending())
            .await;
        assert!(rx.recv().await.is_none());
        assert_eq!(
            handle
                .health(Docker::Reachable)
                .report(Duration::ZERO)
                .0
                .as_u16(),
            expected
        );
    }
    let (tx, mut rx) = mpsc::channel(1);
    let (reporter, handle) = Reporter::new(worker(), clock(), tx);
    reporter
        .run(|| async { panic!("cancelled") }, ready(()))
        .await;
    assert!(rx.recv().await.is_none());
    assert!(handle.status().last_attempt.is_none());
}

#[tokio::test(start_paused = true)]
async fn worker_preserves_rejection_categories_in_health() {
    let mut run = Run::start(worker(), || Ok(observed()));
    for _ in 0..12 {
        run.next()
            .await
            .respond
            .send(Err(DeliveryFailed::Unauthorized))
            .unwrap();
    }
    let retry = run.next().await;
    let (_, body) = run.handle.health(Docker::Reachable).report(Duration::ZERO);
    assert_eq!(body.0["error"], "authentication rejected (401)");
    retry.respond.send(Err(DeliveryFailed::Forbidden)).unwrap();
    let _retry = run.next().await;
    let (code, body) = run.handle.health(Docker::Reachable).report(Duration::ZERO);
    assert_eq!(code.as_u16(), 503);
    assert_eq!(body.0["error"], "authentication rejected (403)");
    run.stop().await;
}

#[tokio::test(start_paused = true)]
async fn abort_discards_pending_activity_and_closes_the_inflight_reply() {
    let mut run = Run::start(worker(), || Ok(observed()));
    run.next().await.respond.send(Ok(enabled(None))).unwrap();
    let inflight = run.next().await;
    assert!(run.handle.queue(window(300)));
    run.task.abort();
    assert!(run.task.await.unwrap_err().is_cancelled());
    assert_eq!(run.handle.activity(), (false, None));
    assert!(!run.handle.queue(window(600)));
    assert!(inflight.respond.send(Ok(enabled(None))).is_err());
}
