use std::{
    future::{pending, ready},
    time::Duration,
};

use axum::Router;
use cashpilot_fleet::{
    desktop::Container,
    worker::{Account, Registry},
};
use cashpilot_heartbeat::{
    Attempt, Clock, DeliveryFailed, Inventory, Observation, Profile, Reporter, Unit, Window,
};
use cashpilot_heartbeat_api::{ActivityMode, Caller, deliver, routes};
use serde_json::json;
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, timeout},
};

fn app() -> Router {
    routes(
        Registry::new(7),
        "3.1.4".into(),
        Account {
            measured_usd: [("grass".into(), Some(0.0))].into(),
            shared: ["grass".into()].into(),
        },
    )
}

fn caller(id: &str, activity: ActivityMode) -> Option<Caller> {
    Some(Caller {
        client_id: id.into(),
        activity,
        key_kind: cashpilot_heartbeat_api::AuthKeyKind::OwnKey,
    })
}

fn clock() -> Clock {
    Clock {
        origin: Instant::now(),
        utc_at_origin: Duration::ZERO,
    }
}

fn observation(slugs: &[&str]) -> Observation {
    let units = slugs
        .iter()
        .map(|slug| Unit {
            name: format!("{slug}-1"),
            status: "running".into(),
            counters: Container {
                slug: (*slug).into(),
                instance: 1,
                container_id: String::new(),
                cpu_percent: None,
                memory_mb: None,
                net_rx_bytes: Some(0),
                net_tx_bytes: Some(0),
            },
        })
        .collect();
    Observation {
        inventory: Inventory::Listed(units),
        proxied: Some(vec![]),
        proxied_listed: true,
        routes_read: true,
        disk: None,
    }
}

// Receiving the next turn also synchronizes with the preceding reply.
async fn next(attempts: &mut mpsc::Receiver<Attempt>) -> Attempt {
    timeout(Duration::from_secs(90), attempts.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn worker_retries_a_window_until_tower_acknowledges_it() {
    let app = app();
    let (tx, mut rx) = mpsc::channel(1);
    let (reporter, handle) = Reporter::new(
        Profile::Worker {
            name: "renamed".into(),
            client_id: "box".into(),
            version: Some("3.1.4".into()),
        },
        clock(),
        tx,
    );
    let accept = caller("box", ActivityMode::Accept);
    let scenario = async {
        let first = next(&mut rx).await;
        assert!(first.report.activity.is_none());
        deliver(&app, accept.clone(), first).await;
        let in_flight = next(&mut rx).await;
        assert_eq!(handle.activity(), (true, None));
        assert!(handle.queue(Window {
            window_end: 60,
            worker_status: "online".into(),
            samples: vec![],
        }));
        deliver(&app, accept.clone(), in_flight).await;
        let attempt = next(&mut rx).await;
        assert_eq!(attempt.report.activity.as_ref().unwrap()["window_end"], 60);
        deliver(&app, caller("box", ActivityMode::Retry), attempt).await;
        let retry = next(&mut rx).await;
        assert_eq!(handle.activity(), (true, Some(1)));
        assert_eq!(retry.report.activity.as_ref().unwrap()["window_end"], 60);
        deliver(&app, accept, retry).await;
        let last = next(&mut rx).await;
        assert!(last.report.activity.is_none());
        assert_eq!(handle.activity(), (true, None));
        assert!(handle.status().last_success.is_some());
    };
    tokio::select! {
        () = reporter.run(|| ready(Ok(observation(&[]))), pending()) => panic!("reporter stopped"),
        () = scenario => (),
    }
}

#[tokio::test(start_paused = true)]
async fn desktop_distinguishes_missing_unknown_and_zero_earnings() {
    let app = app();
    let (tx, mut rx) = mpsc::channel(1);
    let (reporter, handle) = Reporter::new(
        Profile::Desktop {
            host: "desk".into(),
            build_tag: "v1.2.3".into(),
            interval_minutes: 1,
        },
        clock(),
        tx,
    );
    let desk = caller("desk", ActivityMode::Disabled);
    let mut observations = [observation(&["titan"]), observation(&["titan", "grass"])].into_iter();
    let scenario = async {
        let first = next(&mut rx).await;
        assert_eq!(first.report.system_info["device_type"], "desktop");
        deliver(&app, desk.clone(), first).await;
        let mixed = next(&mut rx).await;
        let unknown = handle.status().earnings.unwrap();
        assert_eq!(unknown.total_usd, None);
        assert_eq!(
            unknown.platforms_without_readings.as_ref().unwrap()[0].as_deref(),
            Some("titan")
        );
        deliver(&app, desk.clone(), mixed).await;
        let empty = next(&mut rx).await;
        let measured = handle.status().earnings.unwrap();
        assert_eq!(measured.total_usd, Some(0.0));
        let rows = measured.platforms.as_ref().unwrap();
        let grass = rows[0].as_ref().unwrap();
        assert_eq!(grass.slug.as_deref(), Some("grass"));
        assert_eq!(grass.usd, Some(0.0));
        assert_eq!(grass.shared_with_other_workers, Some(true));
        assert_eq!(rows[1].as_ref().unwrap().usd, None);
        assert!(empty.report.containers.is_empty());
        deliver(&app, desk, empty).await;
        let _last = next(&mut rx).await;
        assert_eq!(handle.status().earnings.unwrap().total_usd, Some(0.0));
        assert_eq!(handle.status().consecutive_failures, 0);
    };
    tokio::select! {
        () = reporter.run(|| ready(Ok(observations.next().unwrap_or_else(|| observation(&[])))), pending()) => panic!("reporter stopped"),
        () = scenario => (),
    }
    assert!(handle.status().earnings.is_none());
}

#[tokio::test]
async fn missing_and_inconsistent_callers_reach_the_original_responder_as_failures() {
    let app = app();
    for identity in [None, caller("other", ActivityMode::Accept)] {
        let missing = identity.is_none();
        let (respond, answer) = oneshot::channel();
        let report = serde_json::from_value(json!({"name":"box"})).unwrap();
        deliver(&app, identity, Attempt { report, respond }).await;
        match answer.await.unwrap().unwrap_err() {
            DeliveryFailed::Unauthorized => assert!(missing),
            DeliveryFailed::Forbidden => assert!(!missing),
            DeliveryFailed::Connection => panic!("unexpected delivery failure"),
        }
    }
}
