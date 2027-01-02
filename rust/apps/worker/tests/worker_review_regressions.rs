//! Regression and mutation-proof tests for Activity, GPU and miners:
//! Activity (19 breaks + 7 fixes + real `activity-probe` CLI),
//! GPU / LAN miners (25 breaks + Minor 1-2 + Nits 1-3).

use std::{
    collections::HashMap,
    fs,
    net::{IpAddr, SocketAddr},
    path::Path,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path as AxPath, Query},
    http::{StatusCode, header},
    routing::{delete, get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, activity, gpu,
    heartbeat::{self, HeartbeatOutcome},
    loops::{self, LoopConfig},
    miner_read::{self, MinerReader, MinerResolver},
    procnet::{self, SocketRow},
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

fn make_state(data_dir: &Path, docker_addr: SocketAddr, ui_url: &str) -> WorkerState {
    let docker = DockerClient::new(DockerEndpoint::Tcp {
        host: docker_addr.ip().to_string(),
        port: docker_addr.port(),
    });
    let auth = WorkerAuthConfig {
        worker_key: None,
        fleet_key: Some(Secret::new("fixture-fleet-key-0123456789abcdef")),
        key_pending: false,
        worker_name: "rev-box".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut state = WorkerState::new(auth, docker);
    state.data_dir = data_dir.to_path_buf();
    state.client_id = "cid-rev-box".to_owned();
    state.hostname = "cashpilot-worker".to_owned();
    state.ui_url = ui_url.to_owned();
    state.egress_detect_off = true;
    state
}

fn docker_stdout_frame(payload: &str) -> Vec<u8> {
    let mut frame = vec![1u8, 0, 0, 0];
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload.as_bytes());
    frame
}

fn good_probe_json(netns: &str, active_opens: i64) -> String {
    json!({
        "v": 1,
        "netns": netns,
        "snmp_start": null,
        "snmp_end": {
            "tcp": {
                "ActiveOpens": active_opens,
                "PassiveOpens": 2,
                "AttemptFails": 1,
                "EstabResets": 0,
                "CurrEstab": 1
            },
            "udp": {"InDatagrams": 5, "OutDatagrams": 6}
        },
        "summary": {
            "est_max": 1,
            "syn_sent_max": 0,
            "udp_bound": 0,
            "listen_ports": [8080],
            "remotes_total": 1,
            "truncated": false,
            "out": [["tcp", "198.51.100.9", 443, 3, {"est": 3}]],
            "in": []
        },
        "files": {"tcp": true},
        "malformed": 0,
        "snapshots": 5
    })
    .to_string()
}

// ===========================================================================
// PART A: Activity review fixes & all 19 green breaks + real binary CLI
// ===========================================================================

#[tokio::test]
async fn activity_major1_shutdown_during_slow_probe_finishes_fast_with_zero_probes() {
    #[derive(Default)]
    struct SlowDocker {
        probes: HashMap<String, Value>,
        created: usize,
    }
    let state_map = Arc::new(Mutex::new(SlowDocker::default()));
    let m_list = state_map.clone();
    let m_insp = state_map.clone();
    let m_create = state_map.clone();
    let m_del = state_map.clone();

    let earner_id = "a".repeat(64);
    let earner_id_c = earner_id.clone();
    let earner_id_l = earner_id.clone();

    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/info",
            get(|| async { Json(json!({"Runtimes": {"runc": {"path": "runc"}}})) }),
        )
        .route(
            "/containers/json",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let m = m_list.clone();
                let eid = earner_id_l.clone();
                async move {
                    let g = m.lock().unwrap();
                    let mut list: Vec<Value> = g.probes.values().cloned().collect();
                    if !q
                        .get("filters")
                        .is_some_and(|s| s.contains("cashpilot.probe=activity"))
                    {
                        list.push(json!({
                            "Id": eid,
                            "Names": ["/cashpilot-earner1"],
                            "Image": "img:earner",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "earner1"},
                            "State": "running",
                            "Status": "Up 1m"
                        }));
                    }
                    Json(list)
                }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(move |AxPath(id): AxPath<String>| {
                let m = m_insp.clone();
                let eid = earner_id_c.clone();
                async move {
                    if id == "cashpilot-worker" || id == "cid-rev-box" {
                        return (
                            StatusCode::OK,
                            Json(json!({
                                "Id": "9".repeat(64),
                                "Name": "/cashpilot-worker",
                                "Image": "sha256:worker",
                                "Config": {"Labels": {}},
                                "HostConfig": {"NetworkMode": "bridge", "Runtime": "runc"}
                            })),
                        );
                    }
                    if id == "cashpilot-earner1" || id == eid {
                        return (
                            StatusCode::OK,
                            Json(json!({
                                "Id": eid,
                                "Name": "/cashpilot-earner1",
                                "State": {"Status": "running"},
                                "Config": {"Labels": {"cashpilot.managed": "true"}},
                                "HostConfig": {"NetworkMode": "bridge", "Runtime": "runc"},
                                "NetworkSettings": {"Networks": {}}
                            })),
                        );
                    }
                    let g = m.lock().unwrap();
                    if let Some(p) = g.probes.get(&id) {
                        return (StatusCode::OK, Json(p.clone()));
                    }
                    (StatusCode::NOT_FOUND, Json(json!({"message": "not found"})))
                }
            }),
        )
        .route(
            "/containers/create",
            post(
                move |Query(q): Query<HashMap<String, String>>, Json(body): Json<Value>| {
                    let m = m_create.clone();
                    async move {
                        let name = q.get("name").cloned().unwrap_or_default();
                        let mut g = m.lock().unwrap();
                        g.created += 1;
                        let pid = format!("slow-probe-{}", g.created);
                        g.probes.insert(
                            pid.clone(),
                            json!({
                                "Id": pid,
                                "Name": format!("/{name}"),
                                "Names": [format!("/{name}")],
                                "Labels": body["Labels"],
                                "Config": {"Labels": body["Labels"]},
                                "State": {"Status": "running"}
                            }),
                        );
                        (StatusCode::CREATED, Json(json!({"Id": pid})))
                    }
                },
            ),
        )
        .route(
            "/containers/{id}/start",
            post(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/containers/{id}/wait",
            post(|| async {
                tokio::time::sleep(Duration::from_secs(8)).await;
                Json(json!({"StatusCode": 0}))
            }),
        )
        .route(
            "/containers/{id}",
            delete(move |AxPath(id): AxPath<String>| {
                let m = m_del.clone();
                async move {
                    m.lock().unwrap().probes.remove(&id);
                    StatusCode::NO_CONTENT
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = listener.local_addr().unwrap();
    let dh = tokio::spawn(async move {
        let _ = axum::serve(listener, docker_app).await;
    });

    let tmp = tempfile::tempdir().unwrap();
    let mut st = make_state(tmp.path(), docker_addr, "http://127.0.0.1:9");
    st.activity.interval_override = Some(Duration::from_millis(20));
    *st.status_cache.lock().unwrap() = Some((
        Instant::now(),
        vec![json!({"name": "cashpilot-earner1", "status": "running"})],
    ));
    let state = Arc::new(st);
    activity::apply_activity_reply(&state, &json!({"activity": {"enabled": true}}), None);

    let handles = loops::spawn_background_loops(
        state.clone(),
        LoopConfig {
            heartbeat_interval: Duration::from_secs(3600),
            guard_interval: Duration::from_secs(3600),
            fence_interval: Duration::from_secs(3600),
            initial_docker_available: true,
        },
    );

    // Wait until the slow probe has been created and is blocked in /wait.
    for _ in 0..400 {
        if state_map.lock().unwrap().created > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        state_map.lock().unwrap().created > 0,
        "probe must have started"
    );

    let t0 = Instant::now();
    state.request_shutdown();
    handles.shutdown(Duration::from_secs(5)).await;
    let elapsed = t0.elapsed();

    assert!(
        elapsed < Duration::from_secs(4),
        "shutdown during slow probe must finish well under 5 s, took {elapsed:?}"
    );
    assert!(
        state_map.lock().unwrap().probes.is_empty(),
        "0 probes must remain after shutdown sweep"
    );
    dh.abort();
}

#[tokio::test]
async fn activity_major2_switchoff_stops_new_probes_and_drops_spanning_round() {
    // Covers Major 2 AND Break 2 (round spanning switch-off is dropped).
    let created = Arc::new(AtomicUsize::new(0));
    let created_c = created.clone();
    let state_slot: Arc<Mutex<Option<Arc<WorkerState>>>> = Arc::new(Mutex::new(None));
    let state_slot_c = state_slot.clone();
    // While set, `/wait` does not answer, so the round cannot end before the test lets it.
    let hold_wait = Arc::new(AtomicBool::new(false));
    let hold_wait_c = hold_wait.clone();

    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/info",
            get(|| async { Json(json!({"Runtimes": {"runc": {"path": "runc"}}})) }),
        )
        .route("/containers/json", get(|| async { Json(json!([])) }))
        .route(
            "/containers/{id}/json",
            get(|AxPath(id): AxPath<String>| async move {
                if id == "cashpilot-worker" {
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "Id": "9".repeat(64),
                            "Name": "/cashpilot-worker",
                            "Image": "sha256:worker",
                            "Config": {"Labels": {}},
                            "HostConfig": {"NetworkMode": "bridge", "Runtime": "runc"}
                        })),
                    );
                }
                if let Some(num) = id.strip_prefix("cashpilot-e") {
                    let cid = format!("{:0>64}", num);
                    return (
                        StatusCode::OK,
                        Json(json!({
                            "Id": cid,
                            "Name": format!("/{id}"),
                            "Config": {"Labels": {"cashpilot.managed": "true"}},
                            "HostConfig": {"NetworkMode": "bridge", "Runtime": "runc"},
                            "NetworkSettings": {"Networks": {}}
                        })),
                    );
                }
                (StatusCode::NOT_FOUND, Json(json!({"message": "not found"})))
            }),
        )
        .route(
            "/containers/create",
            post(move || {
                let c = created_c.clone();
                let slot = state_slot_c.clone();
                async move {
                    let n = c.fetch_add(1, Ordering::SeqCst) + 1;
                    // Once the first batch of 4 starts, switch Activity OFF (then ON again to
                    // also test Break 2: a round spanning off->on is still dropped).
                    // Only in the first round: the second one counts from 0 again, and the test
                    // switches that one itself.
                    if n == 4
                        && let Some(st) = slot.lock().unwrap().take()
                    {
                        activity::apply_activity_reply(
                            &st,
                            &json!({"activity": {"enabled": false}}),
                            None,
                        );
                    }
                    (StatusCode::CREATED, Json(json!({"Id": format!("p-{n}")})))
                }
            }),
        )
        .route(
            "/containers/{id}/start",
            post(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/containers/{id}/wait",
            post(move || {
                let hold = hold_wait_c.clone();
                async move {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    while hold.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    Json(json!({"StatusCode": 0}))
                }
            }),
        )
        .route(
            "/containers/{id}/logs",
            get(|| async { docker_stdout_frame(&good_probe_json("net:[1]", 10)) }),
        )
        .route(
            "/containers/{id}",
            delete(|| async { StatusCode::NO_CONTENT }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let docker_addr = listener.local_addr().unwrap();
    let dh = tokio::spawn(async move {
        let _ = axum::serve(listener, docker_app).await;
    });

    let tmp = tempfile::tempdir().unwrap();
    let st = make_state(tmp.path(), docker_addr, "");
    let earners: Vec<Value> = (1..=12)
        .map(|i| json!({"name": format!("cashpilot-e{i}"), "status": "running"}))
        .collect();
    *st.status_cache.lock().unwrap() = Some((Instant::now(), earners));
    let state = Arc::new(st);
    *state_slot.lock().unwrap() = Some(state.clone());

    activity::apply_activity_reply(&state, &json!({"activity": {"enabled": true}}), None);
    activity::activity_cycle(&state).await;

    let started = created.load(Ordering::SeqCst);
    assert!(
        started <= 4,
        "after switch-off no new probes may start beyond the in-flight 4, got {started}"
    );
    assert!(
        state.activity.pending_for_heartbeat().1.is_none(),
        "round spanning switch-off must be dropped"
    );

    // Break A2: a round that spans off -> on (enabled again before cycle ends) MUST still be dropped.
    // The fake Docker must not switch it off again when the fourth create arrives late.
    *state_slot.lock().unwrap() = None;
    created.store(0, Ordering::SeqCst);
    hold_wait.store(true, Ordering::SeqCst);
    activity::apply_activity_reply(&state, &json!({"activity": {"enabled": true}}), None);
    let state_a2 = state.clone();
    let cycle = tokio::spawn(async move {
        activity::activity_cycle(&state_a2).await;
    });
    for _ in 0..1000 {
        if created.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        created.load(Ordering::SeqCst) > 0,
        "round must have started"
    );
    activity::apply_activity_reply(&state, &json!({"activity": {"enabled": false}}), None);
    activity::apply_activity_reply(&state, &json!({"activity": {"enabled": true}}), None);
    hold_wait.store(false, Ordering::SeqCst);
    cycle.await.unwrap();
    assert!(state.activity.is_enabled());
    assert!(
        state.activity.pending_for_heartbeat().1.is_none(),
        "Break A2: round spanning off->on must be dropped even though Activity is enabled again"
    );
    dh.abort();
}

#[tokio::test]
async fn activity_medium1_unreadable_2xx_reply_switches_off_after_three() {
    let reply_mode = Arc::new(AtomicUsize::new(0));
    let rm = reply_mode.clone();
    let ui_app = Router::new().route(
        "/api/workers/heartbeat",
        post(move || {
            let rm = rm.clone();
            async move {
                match rm.load(Ordering::SeqCst) {
                    0 => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        r#"{"status":"ok","activity":{"enabled":true}}"#.to_owned(),
                    ),
                    _ => (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/html")],
                        "<html>proxy error page</html>".to_owned(),
                    ),
                }
            }
        }),
    );
    let ui_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ui_addr = ui_listener.local_addr().unwrap();
    let uh = tokio::spawn(async move {
        let _ = axum::serve(ui_listener, ui_app).await;
    });

    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route("/containers/json", get(|| async { Json(json!([])) }))
        .route("/info", get(|| async { Json(json!({})) }));
    let dl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let da = dl.local_addr().unwrap();
    let dh = tokio::spawn(async move {
        let _ = axum::serve(dl, docker_app).await;
    });

    let tmp = tempfile::tempdir().unwrap();
    let state = Arc::new(make_state(tmp.path(), da, &format!("http://{ui_addr}")));

    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    assert!(state.activity.is_enabled());

    // Switch to non-JSON HTML 200 replies: 1st and 2nd keep it on, 3rd switches it off.
    reply_mode.store(1, Ordering::SeqCst);
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    assert!(state.activity.is_enabled());
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    assert!(state.activity.is_enabled());
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    assert!(
        !state.activity.is_enabled(),
        "3 non-JSON 2xx replies must switch Activity off"
    );

    uh.abort();
    dh.abort();
}

#[tokio::test]
async fn activity_breaks_and_minors_comprehensive() {
    // Covers:
    // - Break 3: waiting round not sent when Activity is off
    // - Break 5: probe removed after its sample (checked right after run_round)
    // - Break 6: another worker's stopped probe kept < 30 s, removed > 30 s
    // - Break 7: unlabelled running probe NOT removed
    // - Break 8: newer round (seq=2) NOT dropped when older round (seq=1) is confirmed
    // - Break 9: counters NOT compared across two different netns
    // - Break 10: counters going backwards rejected
    // - Break 11: host-network earner behind socket proxy reports host_network, 0 probes
    // - Break 12: shared non-earner namespace strips out/in destinations
    // - Break 13: fit() caps samples (64), destinations (400), and bytes (128 KiB)
    // - Break 14: sandboxed (runsc) earner reports sandboxed, 0 probes
    // - Break 18: probe non-zero exit -> probe_failed / exit_nonzero
    // - Break 19: counters cleared on switch-on
    // - Minor 1: stale status_cache (> 600 s) refreshes from Docker
    // - Minor 2: non-integer est_max (900 KB string) becomes null, not copied

    // Break 6 & Break 7: is_removable_probe timing & unlabelled running
    let now = 1_700_000_100.0;
    let fresh_other = json!({
        "Name": "/cashpilot-activity-probe-deadbeef-111111111111",
        "Config": {"Labels": {"cashpilot.probe": "activity", "cashpilot.probe.worker": "other"}},
        "State": {"Status": "exited", "FinishedAt": "2023-11-14T22:14:50Z"} // 10s ago
    });
    assert!(
        !activity::is_removable_probe(&fresh_other, "cid-rev-box", now),
        "other worker's fresh (<30s) stopped probe must NOT be removed"
    );
    let stale_other = json!({
        "Name": "/cashpilot-activity-probe-deadbeef-111111111111",
        "Config": {"Labels": {"cashpilot.probe": "activity", "cashpilot.probe.worker": "other"}},
        "State": {"Status": "exited", "FinishedAt": "2023-11-14T22:14:00Z"} // 60s ago
    });
    assert!(
        activity::is_removable_probe(&stale_other, "cid-rev-box", now),
        "other worker's stale (>30s) stopped probe must be removed"
    );
    let unlabelled_running = json!({
        "Name": "/cashpilot-activity-probe-old3x-222222222222",
        "Config": {"Labels": {"cashpilot.probe": "activity"}},
        "State": {"Status": "running"}
    });
    assert!(
        !activity::is_removable_probe(&unlabelled_running, "cid-rev-box", now),
        "running probe without worker label must NOT be removed"
    );

    // Break 13: fit() caps samples, destinations, and bytes
    let big_samples: Vec<Value> = (0..70)
        .map(|i| {
            let outs: Vec<Value> = (0..30)
                .map(|j| json!(["tcp", format!("198.51.100.{j}"), 443, "public", 1, {"est": 1}]))
                .collect();
            json!({
                "container": format!("c-{i:02}"),
                "members": [format!("c-{i:02}")],
                "network_mode": "bridge",
                "status": "ok",
                "reason": "",
                "truncated": false,
                "out": outs,
                "in": []
            })
        })
        .collect();
    let fitted = activity::fit(json!({
        "v": 1,
        "window_end": 300,
        "worker_status": "ok",
        "leftover_probes": [],
        "samples": big_samples,
    }));
    assert_eq!(fitted["samples"].as_array().unwrap().len(), 64);
    assert_eq!(fitted["samples_dropped"], json!(6));
    let total_dests: usize = fitted["samples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["out"].as_array().unwrap().len() + s["in"].as_array().unwrap().len())
        .sum();
    assert!(total_dests <= activity::MAX_DESTINATIONS);
    assert!(serde_json::to_string(&fitted).unwrap().len() <= activity::MAX_BYTES);
    assert!(
        fitted["samples"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["truncated"] == json!(true))
    );

    // Fake Docker for Breaks 5, 9, 10, 11, 12, 14, 18, 19, Minor 1, Minor 2
    let probe_mode = Arc::new(Mutex::new((
        "net:[100]".to_owned(),
        100i64,
        0i64,  // exit code
        false, // huge string in est_max (Minor 2)
    )));
    let pm_wait = probe_mode.clone();
    let pm_logs = probe_mode.clone();
    let active_probes = Arc::new(Mutex::new(HashMap::<String, Value>::new()));
    let ap_create = active_probes.clone();
    let ap_del = active_probes.clone();
    let created_targets = Arc::new(Mutex::new(Vec::<String>::new()));
    let ct_create = created_targets.clone();
    let list_calls = Arc::new(AtomicUsize::new(0));
    let lc = list_calls.clone();

    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/info",
            get(|| async {
                Json(json!({
                    "Runtimes": {
                        "runc": {"path": "runc"},
                        "runsc": {"path": "/usr/bin/runsc"}
                    }
                }))
            }),
        )
        .route(
            "/containers/json",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let lc = lc.clone();
                async move {
                    if q.get("filters")
                        .is_some_and(|s| s.contains("cashpilot.probe=activity"))
                    {
                        return Json(json!([]));
                    }
                    lc.fetch_add(1, Ordering::SeqCst);
                    Json(json!([
                        {
                            "Id": "1".repeat(64),
                            "Names": ["/cashpilot-normal"],
                            "Image": "img:1",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "normal"},
                            "State": "running",
                            "Status": "Up 1m"
                        },
                        {
                            "Id": "2".repeat(64),
                            "Names": ["/cashpilot-hostnet"],
                            "Image": "img:2",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "hostnet"},
                            "State": "running",
                            "Status": "Up 1m"
                        },
                        {
                            "Id": "3".repeat(64),
                            "Names": ["/cashpilot-gvisor"],
                            "Image": "img:3",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "gvisor"},
                            "State": "running",
                            "Status": "Up 1m"
                        },
                        {
                            "Id": "4".repeat(64),
                            "Names": ["/cashpilot-shared"],
                            "Image": "img:4",
                            "Labels": {"cashpilot.managed": "true", "cashpilot.service": "shared"},
                            "State": "running",
                            "Status": "Up 1m"
                        }
                    ]))
                }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(|AxPath(id): AxPath<String>| async move {
                let id1 = "1".repeat(64);
                let id2 = "2".repeat(64);
                let id3 = "3".repeat(64);
                let id4 = "4".repeat(64);
                let id5 = "5".repeat(64);
                match id.as_str() {
                    "cashpilot-worker" | "cid-rev-box" => (
                        StatusCode::OK,
                        Json(json!({
                            "Id": "9".repeat(64),
                            "Name": "/cashpilot-worker",
                            "Image": "sha256:worker",
                            "Config": {"Labels": {}},
                            "HostConfig": {"NetworkMode": "bridge", "Runtime": "runc"}
                        })),
                    ),
                    s if s == "cashpilot-normal" || s == id1 => (
                        StatusCode::OK,
                        Json(json!({
                            "Id": id1,
                            "Name": "/cashpilot-normal",
                            "State": {"Status": "running"},
                            "Config": {"Labels": {"cashpilot.managed": "true"}},
                            "HostConfig": {"NetworkMode": "bridge", "Runtime": "runc"},
                            "NetworkSettings": {"Networks": {}}
                        })),
                    ),
                    s if s == "cashpilot-hostnet" || s == id2 => (
                        StatusCode::OK,
                        Json(json!({
                            "Id": id2,
                            "Name": "/cashpilot-hostnet",
                            "State": {"Status": "running"},
                            "Config": {"Labels": {"cashpilot.managed": "true"}},
                            "HostConfig": {"NetworkMode": "host", "Runtime": "runc"},
                            "NetworkSettings": {"Networks": {}}
                        })),
                    ),
                    s if s == "cashpilot-gvisor" || s == id3 => (
                        StatusCode::OK,
                        Json(json!({
                            "Id": id3,
                            "Name": "/cashpilot-gvisor",
                            "State": {"Status": "running"},
                            "Config": {"Labels": {"cashpilot.managed": "true"}},
                            "HostConfig": {"NetworkMode": "bridge", "Runtime": "runsc"},
                            "NetworkSettings": {"Networks": {}}
                        })),
                    ),
                    s if s == "cashpilot-shared" || s == id4 => (
                        StatusCode::OK,
                        Json(json!({
                            "Id": id4,
                            "Name": "/cashpilot-shared",
                            "State": {"Status": "running"},
                            "Config": {"Labels": {"cashpilot.managed": "true"}},
                            "HostConfig": {"NetworkMode": "container:vpn-sidecar", "Runtime": "runc"},
                            "NetworkSettings": {"Networks": {}}
                        })),
                    ),
                    s if s == "vpn-sidecar" || s == id5 => (
                        StatusCode::OK,
                        Json(json!({
                            "Id": id5,
                            "Name": "/vpn-sidecar",
                            "State": {"Status": "running"},
                            "Config": {"Labels": {}},
                            "HostConfig": {"NetworkMode": "bridge", "Runtime": "runc"},
                            "NetworkSettings": {"Networks": {}}
                        })),
                    ),
                    _ => (StatusCode::NOT_FOUND, Json(json!({"message": "not found"}))),
                }
            }),
        )
        .route(
            "/containers/create",
            post(move |Json(body): Json<Value>| {
                let ap = ap_create.clone();
                let ct = ct_create.clone();
                async move {
                    let nm = body["HostConfig"]["NetworkMode"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned();
                    ct.lock().unwrap().push(nm.clone());
                    let pid = format!("probe-{}", ct.lock().unwrap().len());
                    ap.lock().unwrap().insert(pid.clone(), body);
                    (StatusCode::CREATED, Json(json!({"Id": pid})))
                }
            }),
        )
        .route(
            "/containers/{id}/start",
            post(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/containers/{id}/wait",
            post(move || {
                let pm = pm_wait.clone();
                async move {
                    let code = pm.lock().unwrap().2;
                    Json(json!({"StatusCode": code}))
                }
            }),
        )
        .route(
            "/containers/{id}/logs",
            get(move || {
                let pm = pm_logs.clone();
                async move {
                    let (ns, opens, _, huge) = pm.lock().unwrap().clone();
                    let mut val: Value = serde_json::from_str(&good_probe_json(&ns, opens)).unwrap();
                    if huge {
                        val["summary"]["est_max"] = json!("x".repeat(300_000));
                    }
                    docker_stdout_frame(&val.to_string())
                }
            }),
        )
        .route(
            "/containers/{id}",
            delete(move |AxPath(id): AxPath<String>| {
                let ap = ap_del.clone();
                async move {
                    ap.lock().unwrap().remove(&id);
                    StatusCode::NO_CONTENT
                }
            }),
        );

    let dl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let da = dl.local_addr().unwrap();
    let dh = tokio::spawn(async move {
        let _ = axum::serve(dl, docker_app).await;
    });

    let tmp = tempfile::tempdir().unwrap();
    let mut st = make_state(tmp.path(), da, "");
    st.docker_proxied = true; // Break 11: proxied must never probe host-network earner
    // Minor 1: seed an expired status_cache (> 600 s old) so run_round must refresh via Docker.
    // Windows cannot go back past the last boot; an empty cache forces the same refresh.
    *st.status_cache.lock().unwrap() =
        Instant::now()
            .checked_sub(Duration::from_secs(700))
            .map(|t| {
                (
                    t,
                    vec![json!({"name": "cashpilot-stale-only", "status": "running"})],
                )
            });
    let state = Arc::new(st);
    activity::apply_activity_reply(&state, &json!({"activity": {"enabled": true}}), None);

    // Round 1 (baseline counters=100, netns=net:[100])
    let r1 = activity::run_round(&state, 1_700_000_000).await.unwrap();
    assert!(
        list_calls.load(Ordering::SeqCst) > 0,
        "Minor 1: stale cache (>600s) must trigger fresh Docker listing"
    );
    assert!(
        active_probes.lock().unwrap().is_empty(),
        "Break 5: every probe must be removed right after its sample"
    );
    let probed = created_targets.lock().unwrap().clone();
    assert!(
        !probed.iter().any(|nm| nm == "host"),
        "Break 11: host-network probe must NOT be sent through socket proxy: {probed:?}"
    );
    assert!(
        !probed.iter().any(|nm| nm.contains(&"3".repeat(12))),
        "Break 14: sandboxed runsc earner must NOT be probed: {probed:?}"
    );
    let by_name = |w: &Value, n: &str| -> Value {
        w["samples"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["container"] == n)
            .cloned()
            .unwrap_or_else(|| panic!("missing sample {n} in {:?}", w["samples"]))
    };
    assert_eq!(
        by_name(&r1, "cashpilot-hostnet")["status"],
        json!("host_network")
    );
    assert_eq!(
        by_name(&r1, "cashpilot-gvisor")["status"],
        json!("sandboxed")
    );
    let shared = by_name(&r1, "vpn-sidecar");
    assert_eq!(shared["reason"], json!("shared_namespace"));
    assert_eq!(
        shared["out"],
        json!([]),
        "Break 12: shared sidecar out must be empty"
    );
    assert_eq!(
        shared["in"],
        json!([]),
        "Break 12: shared sidecar in must be empty"
    );

    // Round 2: same netns, opens=125 -> delta=25
    *probe_mode.lock().unwrap() = ("net:[100]".to_owned(), 125, 0, false);
    let r2 = activity::run_round(&state, 1_700_000_300).await.unwrap();
    assert_eq!(by_name(&r2, "cashpilot-normal")["opens"], json!(25));

    // Break 9: different netns (net:[200]), opens=150 -> delta must be null
    *probe_mode.lock().unwrap() = ("net:[200]".to_owned(), 150, 0, false);
    let r3 = activity::run_round(&state, 1_700_000_600).await.unwrap();
    assert_eq!(by_name(&r3, "cashpilot-normal")["opens"], Value::Null);

    // Break 10: backwards counters (150 -> 50) -> delta must be null
    *probe_mode.lock().unwrap() = ("net:[200]".to_owned(), 50, 0, false);
    let r4 = activity::run_round(&state, 1_700_000_900).await.unwrap();
    assert_eq!(by_name(&r4, "cashpilot-normal")["opens"], Value::Null);

    // Break 19: switch off then on clears prev counters so next round has opens=null
    activity::apply_activity_reply(&state, &json!({"activity": {"enabled": false}}), None);
    activity::apply_activity_reply(&state, &json!({"activity": {"enabled": true}}), None);
    *probe_mode.lock().unwrap() = ("net:[200]".to_owned(), 80, 0, false);
    let r5 = activity::run_round(&state, 1_700_001_200).await.unwrap();
    assert_eq!(by_name(&r5, "cashpilot-normal")["opens"], Value::Null);

    // Minor 2: huge string in est_max becomes null (and window stays <= 128 KiB)
    *probe_mode.lock().unwrap() = ("net:[200]".to_owned(), 90, 0, true);
    let r6 = activity::run_round(&state, 1_700_001_500).await.unwrap();
    assert_eq!(by_name(&r6, "cashpilot-normal")["est_max"], Value::Null);
    assert!(serde_json::to_string(&r6).unwrap().len() <= activity::MAX_BYTES);

    // Break 18: non-zero exit code -> probe_failed / exit_nonzero
    *probe_mode.lock().unwrap() = ("net:[200]".to_owned(), 90, 1, false);
    let r7 = activity::run_round(&state, 1_700_001_800).await.unwrap();
    assert_eq!(
        by_name(&r7, "cashpilot-normal")["status"],
        json!("probe_failed")
    );
    assert_eq!(
        by_name(&r7, "cashpilot-normal")["reason"],
        json!("exit_nonzero")
    );

    // Break 3 & Break 8: pending_for_heartbeat & seq confirmation
    {
        let mut st_g = state.activity.state.lock().unwrap();
        st_g.enabled = false;
        st_g.seq = 1;
        st_g.pending = Some(json!({"v": 1}));
    }
    assert!(
        state.activity.pending_for_heartbeat().1.is_none(),
        "Break 3: waiting round must NOT be sent when Activity is off"
    );
    activity::apply_activity_reply(&state, &json!({"activity": {"enabled": true}}), None);
    {
        let mut st_g = state.activity.state.lock().unwrap();
        st_g.seq = 2;
        st_g.pending = Some(json!({"v": 1, "window_end": 600}));
    }
    // Confirming older seq=1 must NOT drop newer seq=2.
    activity::apply_activity_reply(
        &state,
        &json!({"activity": {"enabled": true, "stored": true}}),
        Some(1),
    );
    assert!(
        state.activity.pending_for_heartbeat().1.is_some(),
        "Break 8: confirming older seq must NOT drop newer pending round"
    );

    dh.abort();
}

#[tokio::test]
async fn activity_break20_and_21_startup_and_shutdown_sweeps_run_independently() {
    // Break 21: startup sweep runs immediately before the 1-hour interval elapses.
    // Break 20: shutdown sweep removes a probe created while loop is idle.
    let probes = Arc::new(Mutex::new(HashMap::<String, Value>::new()));
    let startup_id = "startup-probe-1".to_owned();
    probes.lock().unwrap().insert(
        startup_id.clone(),
        json!({
            "Id": startup_id,
            "Name": "/cashpilot-activity-probe-old3x-aaaaaaaaaaaa",
            "Names": ["/cashpilot-activity-probe-old3x-aaaaaaaaaaaa"],
            "Labels": {"cashpilot.probe": "activity"},
            "Config": {"Labels": {"cashpilot.probe": "activity"}},
            "State": {"Status": "exited"}
        }),
    );
    let p_list = probes.clone();
    let p_insp = probes.clone();
    let p_del = probes.clone();
    let docker_app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/containers/json",
            get(move || {
                let p = p_list.clone();
                async move { Json(p.lock().unwrap().values().cloned().collect::<Vec<_>>()) }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(move |AxPath(id): AxPath<String>| {
                let p = p_insp.clone();
                async move {
                    if let Some(v) = p.lock().unwrap().get(&id) {
                        (StatusCode::OK, Json(v.clone()))
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({"message": "not found"})))
                    }
                }
            }),
        )
        .route(
            "/containers/{id}",
            delete(move |AxPath(id): AxPath<String>| {
                let p = p_del.clone();
                async move {
                    p.lock().unwrap().remove(&id);
                    StatusCode::NO_CONTENT
                }
            }),
        );
    let dl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let da = dl.local_addr().unwrap();
    let dh = tokio::spawn(async move {
        let _ = axum::serve(dl, docker_app).await;
    });

    let tmp = tempfile::tempdir().unwrap();
    let mut st = make_state(tmp.path(), da, "http://127.0.0.1:9");
    st.activity.interval_override = Some(Duration::from_secs(3600)); // next cycle never fires
    let state = Arc::new(st);

    let handle = tokio::spawn(loops::run_activity_loop(state.clone()));
    for _ in 0..40 {
        if probes.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        probes.lock().unwrap().is_empty(),
        "Break 21: startup sweep must remove leftover probe before first interval"
    );

    // Now plant a probe while the loop is sleeping and trigger shutdown.
    let shutdown_id = "shutdown-probe-2".to_owned();
    probes.lock().unwrap().insert(
        shutdown_id.clone(),
        json!({
            "Id": shutdown_id,
            "Name": "/cashpilot-activity-probe-mine-bbbbbbbbbbbb",
            "Names": ["/cashpilot-activity-probe-mine-bbbbbbbbbbbb"],
            "Labels": {"cashpilot.probe": "activity", "cashpilot.probe.worker": "cid-rev-box"},
            "Config": {"Labels": {"cashpilot.probe": "activity", "cashpilot.probe.worker": "cid-rev-box"}},
            "State": {"Status": "running"}
        }),
    );
    state.request_shutdown();
    tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .unwrap()
        .unwrap();
    assert!(
        probes.lock().unwrap().is_empty(),
        "Break 20: shutdown sweep must remove probe before loop exits"
    );
    dh.abort();
}

#[test]
fn activity_breaks_16_17_26_and_procnet_nits_and_real_binary() {
    // Nit 1: hex_ip on non-ASCII 32-byte string returns Err, never panics.
    let non_ascii_32 = "é".repeat(16); // 32 bytes in UTF-8
    assert_eq!(non_ascii_32.len(), 32);
    assert!(procnet::hex_ip(&non_ascii_32).is_err());

    // Break 16: host sockets with cgroup: None are NEVER attributed to the earner.
    let ids = std::collections::BTreeSet::from([42u64]);
    let dump_none = |_proto: &str,
                     _fam: u8,
                     _ipp: u8,
                     keep: &mut dyn FnMut(&SocketRow) -> bool,
                     _cap: usize| {
        let rows = vec![
            SocketRow {
                proto: "tcp".into(),
                lip: "10.0.0.2".into(),
                lport: 40000,
                rip: "198.51.100.1".into(),
                rport: 443,
                state: "est".into(),
                cgroup: None,
            },
            SocketRow {
                proto: "tcp".into(),
                lip: "10.0.0.2".into(),
                lport: 40001,
                rip: "198.51.100.2".into(),
                rport: 443,
                state: "est".into(),
                cgroup: Some(42),
            },
        ];
        Ok((rows.into_iter().filter(|r| keep(r)).collect(), false))
    };
    let (mine, tagged, worked, partial) = procnet::cgroup_snapshot(&ids, &dump_none);
    assert!(tagged);
    assert_eq!(worked, 4);
    assert!(!partial);
    assert!(
        mine.iter().all(|s| s.rip == "198.51.100.2"),
        "Break 16: socket with cgroup=None must never be kept"
    );

    // Break 17: a failed netlink dump sets partial = true.
    let dump_fail_udp = |proto: &str,
                         _fam: u8,
                         _ipp: u8,
                         _keep: &mut dyn FnMut(&SocketRow) -> bool,
                         _cap: usize| {
        if proto.starts_with("udp") {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "denied",
            ));
        }
        Ok((vec![], false))
    };
    let (_, _, worked2, partial2) = procnet::cgroup_snapshot(&ids, &dump_fail_udp);
    assert_eq!(worked2, 2);
    assert!(
        partial2,
        "Break 17: failed netlink dump must mark partial=true"
    );

    // Break 26: a truncated netlink dump marks summary.truncated = true.
    let tmp_cg = tempfile::tempdir().unwrap();
    fs::write(tmp_cg.path().join("cgroup.controllers"), "cpu\n").unwrap();
    let cid = "c".repeat(64);
    fs::create_dir_all(tmp_cg.path().join(format!("docker-{cid}.scope"))).unwrap();
    let dump_trunc = |_proto: &str,
                      _fam: u8,
                      _ipp: u8,
                      keep: &mut dyn FnMut(&SocketRow) -> bool,
                      _cap: usize| {
        let r = SocketRow {
            proto: "tcp".into(),
            lip: "10.0.0.2".into(),
            lport: 40001,
            rip: "198.51.100.2".into(),
            rport: 443,
            state: "est".into(),
            cgroup: Some(999_999),
        };
        let _ = keep(&r);
        Ok((vec![], true))
    };
    // Verify via cgroup_snapshot -> partial=true propagates to truncated=true.
    let (_, _, _, partial_trunc) = procnet::cgroup_snapshot(&ids, &dump_trunc);
    assert!(
        partial_trunc,
        "Break 26: truncated dump must set partial=true"
    );

    // Real binary test: run `cashpilot-worker activity-probe` with fixture /proc/net files
    // AND test Nit 2 (PROBE_SNAPSHOTS=-5 clamps to 1, not default 5).
    let proc_dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(proc_dir.path().join("net")).unwrap();
    let v4_hex = if cfg!(target_endian = "little") {
        "0A01A8C0"
    } else {
        "C0A8010A"
    };
    let v4_pub = if cfg!(target_endian = "little") {
        "096433C6"
    } else {
        "C6336409"
    };
    fs::write(
        proc_dir.path().join("net/tcp"),
        format!(
            "  sl  local_address rem_address   st tx_queue rx_queue\n\
               0: {v4_hex}:C000 {v4_pub}:01BB 01 00000000:00000000\n"
        ),
    )
    .unwrap();
    fs::write(
        proc_dir.path().join("net/snmp"),
        "Tcp: RtoAlgorithm RtoMin RtoMax MaxConn ActiveOpens PassiveOpens AttemptFails EstabResets CurrEstab\n\
         Tcp: 1 200 120000 -1 42 3 1 0 1\n",
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_cashpilot-worker");
    let out = Command::new(bin)
        .arg("activity-probe")
        .env("PROBE_PROC_ROOT", proc_dir.path())
        .env("PROBE_SNAPSHOTS", "-5")
        .env("PROBE_GAP", "0")
        .output()
        .expect("run cashpilot-worker activity-probe");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["v"], json!(1));
    assert_eq!(
        parsed["snapshots"],
        json!(1),
        "Nit 2: negative PROBE_SNAPSHOTS must clamp to 1"
    );
    assert_eq!(parsed["snmp_end"]["tcp"]["ActiveOpens"], json!(42));
    assert_eq!(
        parsed["summary"]["out"],
        json!([["tcp", "198.51.100.9", 443, 1, {"est": 1}]])
    );
}

// ===========================================================================
// PART B: GPU & Miners review fixes & all 25 green breaks
// ===========================================================================

#[test]
fn gpu_breaks_sysfs_wsl_utf8_reasons_rocm_and_nvidia_smi_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let osrel = tmp.path().join("osrelease");
    fs::write(&osrel, "6.8.0-generic\n").unwrap();

    // Break G3: WSL2 returns inconclusive on Linux even when run on macOS.
    let wsl = tmp.path().join("osrelease-wsl");
    fs::write(&wsl, "5.15.146.1-microsoft-standard-WSL2\n").unwrap();
    let h_wsl =
        gpu::host_gpus_for_platform(tmp.path(), "unix:///var/run/docker.sock", &wsl, "Linux");
    assert!(!h_wsl.conclusive);
    assert!(h_wsl.reason.as_deref().unwrap_or("").contains("WSL"));

    // Break G4 + Nit 2: unreadable PCI device (missing class) -> inconclusive with OS cause.
    let sys_bad_pci = tmp.path().join("sys-bad-pci");
    fs::create_dir_all(sys_bad_pci.join("bus/pci/devices/0000_01_00.0")).unwrap();
    let h_bad_pci =
        gpu::host_gpus_for_platform(&sys_bad_pci, "unix:///var/run/docker.sock", &osrel, "Linux");
    assert!(
        !h_bad_pci.conclusive,
        "Break G4: missing PCI class must be inconclusive"
    );
    assert!(
        h_bad_pci.reason.as_deref().unwrap_or("").contains('('),
        "Nit 2: reason must include OS cause: {:?}",
        h_bad_pci.reason
    );

    // Break G5: empty sysfs file -> inconclusive (never conclusive no-GPU).
    let sys_empty = tmp.path().join("sys-empty-attr");
    let dev = sys_empty.join("bus/pci/devices/0000_01_00.0");
    fs::create_dir_all(&dev).unwrap();
    fs::write(dev.join("class"), "   \n").unwrap();
    let h_empty =
        gpu::host_gpus_for_platform(&sys_empty, "unix:///var/run/docker.sock", &osrel, "Linux");
    assert!(
        !h_empty.conclusive,
        "Break G5: empty sysfs file must be inconclusive"
    );

    // Break G6: unreadable render node vendor (directory -> EISDIR) -> inconclusive.
    let sys_bad_drm = tmp.path().join("sys-bad-drm");
    fs::create_dir_all(sys_bad_drm.join("bus/pci/devices")).unwrap();
    fs::create_dir_all(sys_bad_drm.join("class/drm/renderD128/device/vendor")).unwrap();
    let h_bad_drm =
        gpu::host_gpus_for_platform(&sys_bad_drm, "unix:///var/run/docker.sock", &osrel, "Linux");
    assert!(
        !h_bad_drm.conclusive,
        "Break G6: unreadable render node must be inconclusive"
    );

    // Nit 1: invalid UTF-8 bytes in sysfs vendor file still parse lossily as NVIDIA.
    let sys_utf8 = tmp.path().join("sys-utf8");
    let dev_u = sys_utf8.join("bus/pci/devices/0000_01_00.0");
    fs::create_dir_all(&dev_u).unwrap();
    fs::write(dev_u.join("class"), b"0x030000\n").unwrap();
    fs::write(dev_u.join("vendor"), b"0x10de\n").unwrap();
    // Invalid UTF-8 byte in class suffix (still starts with 0x03)
    fs::write(dev_u.join("class"), b"0x0300\xff\n").unwrap();
    let h_utf8 =
        gpu::host_gpus_for_platform(&sys_utf8, "unix:///var/run/docker.sock", &osrel, "Linux");
    assert!(h_utf8.conclusive);
    assert!(h_utf8.vendors.contains_key("nvidia"));

    // Break G9: ROCm grant without /dev/kfd is refused by missing() and docker_kwargs().
    let sys_amd_no_kfd = tmp.path().join("sys-amd-nokfd");
    let dev_a = sys_amd_no_kfd.join("bus/pci/devices/0000_02_00.0");
    fs::create_dir_all(&dev_a).unwrap();
    fs::write(dev_a.join("class"), "0x030000\n").unwrap();
    fs::write(dev_a.join("vendor"), "0x1002\n").unwrap();
    let r_a = sys_amd_no_kfd.join("class/drm/renderD128/device");
    fs::create_dir_all(&r_a).unwrap();
    fs::write(r_a.join("vendor"), "0x1002\n").unwrap();
    let h_amd = gpu::host_gpus_for_platform(
        &sys_amd_no_kfd,
        "unix:///var/run/docker.sock",
        &osrel,
        "Linux",
    );
    assert!(h_amd.conclusive && !h_amd.kfd);
    let rocm_grant = gpu::GpuGrant {
        vendor: "amd".into(),
        count_all: false,
        rocm: true,
    };
    assert!(
        gpu::missing(&rocm_grant, &h_amd)
            .as_deref()
            .is_some_and(|m| m.contains("/dev/kfd")),
        "Break G9: ROCm without /dev/kfd must be refused"
    );
    assert!(gpu::docker_kwargs(Some(&rocm_grant), &h_amd).is_err());

    // Break G7: non-zero exit code from nvidia-smi returns None.
    #[cfg(unix)]
    {
        assert!(
            gpu::run_nvidia_smi_cmd(
                "sh",
                &["-c", "echo RTX-4090; exit 1"],
                Duration::from_secs(2)
            )
            .is_none(),
            "Break G7: non-zero nvidia-smi exit must be rejected"
        );

        // Minor 2 + Break G8: child exits 0 but grandchild keeps stdout open -> bounded by timeout.
        let t0 = Instant::now();
        let res = gpu::run_nvidia_smi_cmd(
            "sh",
            &["-c", "sleep 3 & echo RTX-4090; exit 0"],
            Duration::from_millis(300),
        );
        assert!(
            res.is_none(),
            "Minor 2: grandchild holding stdout open must time out"
        );
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "Minor 2: timeout must cover stdout drain, took {:?}",
            t0.elapsed()
        );

        // Plain hang also cut by timeout.
        let t1 = Instant::now();
        assert!(
            gpu::run_nvidia_smi_cmd("sh", &["-c", "sleep 3"], Duration::from_millis(300)).is_none()
        );
        assert!(t1.elapsed() < Duration::from_secs(2));
    }
}

#[tokio::test]
async fn gpu_breaks_toolkit_null_and_cdi_discovered_devices() {
    // Break G1: no nvidia runtime & no CDI -> nvidia_toolkit is null (NOT false).
    let d1_app = Router::new().route("/_ping", get(|| async { "OK" })).route(
        "/info",
        get(|| async { Json(json!({"Runtimes": {"runc": {}}})) }),
    );
    let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a1 = l1.local_addr().unwrap();
    let h1 = tokio::spawn(async move {
        let _ = axum::serve(l1, d1_app).await;
    });
    let tmp = tempfile::tempdir().unwrap();
    let st1 = make_state(tmp.path(), a1, "");
    let p1 = heartbeat::build_heartbeat_payload(&st1, vec![], true, true, None, None).await;
    assert_eq!(
        p1["system_info"]["gpu"]["nvidia_toolkit"],
        Value::Null,
        "Break G1: nvidia_toolkit must be null, never false, when absent"
    );
    h1.abort();

    // Break G2: CDI DiscoveredDevices nvidia.com/gpu sets nvidia_toolkit = true.
    let d2_app = Router::new().route("/_ping", get(|| async { "OK" })).route(
        "/info",
        get(|| async {
            Json(json!({
                "Runtimes": {"runc": {}},
                "DiscoveredDevices": [{"ID": "nvidia.com/gpu=all"}]
            }))
        }),
    );
    let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a2 = l2.local_addr().unwrap();
    let h2 = tokio::spawn(async move {
        let _ = axum::serve(l2, d2_app).await;
    });
    let st2 = make_state(tmp.path(), a2, "");
    let p2 = heartbeat::build_heartbeat_payload(&st2, vec![], true, true, None, None).await;
    assert_eq!(
        p2["system_info"]["gpu"]["nvidia_toolkit"],
        json!(true),
        "Break G2: CDI nvidia.com/gpu device must set nvidia_toolkit=true"
    );
    h2.abort();
}

#[tokio::test]
async fn miners_minor1_and_all_16_green_breaks() {
    // Break M3 & M16: default constants and runtime defaults match 3.x exactly.
    assert_eq!(miner_read::READ_TIMEOUT, Duration::from_secs(3));
    assert_eq!(miner_read::READ_BUDGET, Duration::from_secs(10));
    assert_eq!(miner_read::READ_INTERVAL, Duration::from_secs(60));
    {
        let tmp_def = tempfile::tempdir().unwrap();
        let st_def = make_state(tmp_def.path(), "127.0.0.1:9".parse().unwrap(), "");
        assert_eq!(
            st_def.miner_interval,
            Duration::from_secs(60),
            "Break M16: default miner_interval must be 60 s"
        );
    }

    // Minor 1: NaN, Infinity, -Infinity, 1e999, lone surrogate drop ONLY the bad field.
    let odd_json = br#"{"hashRate":1000,"temp":NaN,"power":15,"vrTemp":Infinity,"bestDiff":1e999,"model":"\ud800bad"}"#;
    let decoded = miner_read::decode_object(odd_json).expect("lenient JSON must decode");
    let mut parsed = miner_read::parse_axeos(&decoded);
    parsed.insert("target".into(), json!("axeos://10.0.0.5"));
    parsed.insert("protocol".into(), json!("axeos"));
    parsed.insert("ok".into(), json!(true));
    parsed.insert("read_at".into(), json!("2026-11-25T12:00:00Z"));
    let san = miner_read::sanitize_row(&parsed).unwrap();
    assert_eq!(san["ok"], json!(true));
    assert_eq!(san["hashrate_ghs"], json!(1000.0));
    assert_eq!(san["watts"], json!(15.0));
    assert_eq!(san["temp_c"], Value::Null);
    assert_eq!(san["vr_temp_c"], Value::Null);
    assert_eq!(san["best_diff"], Value::Null);
    assert_eq!(san["model"], Value::Null);

    // Break M4: MHS scaled to GHS (1/1000).
    let cg_mhs = json!({"SUMMARY": [{"MHS 1m": 65536000, "MHS av": 44539601.86}]});
    let parsed_cg = miner_read::parse_cgminer(cg_mhs.as_object().unwrap(), None);
    assert_eq!(parsed_cg["hashrate_ghs"], json!(65536.0));
    assert!((parsed_cg["hashrate_avg_ghs"].as_f64().unwrap() - 44539.60186).abs() < 1e-4);

    // Break M8 (pool_user length 128), M9 ("no figures"), M11 (temp bounds -40..150).
    let row_bounds = json!({
        "target": "axeos://10.0.0.5",
        "protocol": "axeos",
        "ok": true,
        "read_at": "2026-11-25T12:00:00Z",
        "temp_c": 151,
        "vr_temp_c": -41,
        "watts": 10,
        "pool_user": "u".repeat(160)
    });
    let sb = miner_read::sanitize_row(row_bounds.as_object().unwrap()).unwrap();
    assert_eq!(
        sb["temp_c"],
        Value::Null,
        "Break M11: temp > 150 must be null"
    );
    assert_eq!(
        sb["vr_temp_c"],
        Value::Null,
        "Break M11: temp < -40 must be null"
    );
    assert_eq!(
        sb["pool_user"].as_str().unwrap().len(),
        128,
        "Break M8: pool_user must cap at 128 chars"
    );
    let no_fig = json!({
        "target": "axeos://10.0.0.5",
        "protocol": "axeos",
        "ok": true,
        "read_at": "2026-11-25T12:00:00Z"
    });
    let nf = miner_read::sanitize_row(no_fig.as_object().unwrap()).unwrap();
    assert_eq!(nf["ok"], json!(false));
    assert_eq!(
        nf["error"],
        json!("no figures"),
        "Break M9: ok with 0 figures -> no figures"
    );

    // Local test servers for M1, M2, M5, M6, M7, M10, M14, M15:
    let read_counter = Arc::new(AtomicUsize::new(0));
    let rc = read_counter.clone();
    let axe_ok_app = Router::new().route(
        "/api/system/info",
        get(move || {
            let n = rc.fetch_add(1, Ordering::SeqCst) + 1;
            async move { Json(json!({"hashRate_1m": (n as f64) * 100.0})) }
        }),
    );
    let l_ok = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a_ok = l_ok.local_addr().unwrap();
    let h_ok = tokio::spawn(async move {
        let _ = axum::serve(l_ok, axe_ok_app).await;
    });

    // 401 server (Break M6)
    let l_401 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a_401 = l_401.local_addr().unwrap();
    let h_401 = tokio::spawn(async move {
        let app = Router::new().route(
            "/api/system/info",
            get(|| async { (StatusCode::UNAUTHORIZED, "no") }),
        );
        let _ = axum::serve(l_401, app).await;
    });

    // Closed port (refused immediately) for M1 fallback
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let a_closed = closed.local_addr().unwrap();
    drop(closed);

    // Hanging TCP server for M2 budget & M7 shutdown
    let l_hang = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a_hang = l_hang.local_addr().unwrap();
    let h_hang = tokio::spawn(async move {
        while let Ok((_s, _)) = l_hang.accept().await {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });

    // CGMiner where summary succeeds and pools immediately closes (Break M5)
    let l_cg_nopools = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a_cg_nopools = l_cg_nopools.local_addr().unwrap();
    let h_cg_nopools = tokio::spawn(async move {
        while let Ok((mut s, _)) = l_cg_nopools.accept().await {
            let mut buf = [0u8; 128];
            let n = s.read(&mut buf).await.unwrap_or(0);
            if String::from_utf8_lossy(&buf[..n]).contains("summary") {
                let _ = s.write_all(br#"{"SUMMARY":[{"GHS 5s":500.0}]}"#).await;
                let _ = s.write_all(b"\0").await;
            }
            // pools: close immediately without writing
        }
    });

    // CGMiner sending > 256 KiB (Break M10)
    let l_cg_huge = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a_cg_huge = l_cg_huge.local_addr().unwrap();
    let h_cg_huge = tokio::spawn(async move {
        while let Ok((mut s, _)) = l_cg_huge.accept().await {
            let mut buf = [0u8; 128];
            let _ = s.read(&mut buf).await;
            let big = vec![b'a'; miner_read::MAX_BYTES + 2048];
            let _ = s.write_all(&big).await;
        }
    });

    let tried = Arc::new(Mutex::new(Vec::<String>::new()));
    let tried_c = tried.clone();
    let connect_override = Arc::new(move |ip: IpAddr, _port: u16| -> SocketAddr {
        let s = ip.to_string();
        tried_c.lock().unwrap().push(s.clone());
        match s.as_str() {
            "10.0.1.1" => a_closed,
            "10.0.1.2" => a_ok,
            "10.0.1.3" => a_401,
            "10.0.1.4" => a_cg_nopools,
            "10.0.1.5" => a_cg_huge,
            _ => a_hang,
        }
    });
    let resolver: MinerResolver = Arc::new(|host: &str, _port: u16| {
        let host = host.to_owned();
        Box::pin(async move {
            match host.as_str() {
                "fallback.local" => Ok(vec![
                    "10.0.1.1".parse().unwrap(),
                    "10.0.1.2".parse().unwrap(),
                ]),
                "budget.local" => Ok(vec![
                    "10.0.1.1".parse().unwrap(),
                    "10.0.1.9".parse().unwrap(),
                    "10.0.1.10".parse().unwrap(),
                ]),
                _ => Err("nx".into()),
            }
        })
    });

    // Default limits: Windows needs about 2 s to refuse a closed port, longer than the short
    // budget below.
    let default_reader = MinerReader::new()
        .unwrap()
        .with_connect_override(connect_override.clone())
        .with_resolver(resolver.clone());
    let reader = Arc::new(
        MinerReader::new()
            .unwrap()
            .with_connect_override(connect_override)
            .with_resolver(resolver)
            .with_timeouts(Duration::from_millis(350), Duration::from_millis(250)),
    );

    let (targets, _) = miner_read::parse_targets(
        "axeos://fallback.local,axeos://10.0.1.3,cgminer://10.0.1.4,cgminer://10.0.1.5",
    );
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let snap = default_reader.read_all(&targets, rx.clone()).await;
    let devs = snap["devices"].as_array().unwrap();
    assert_eq!(
        devs[0]["ok"],
        json!(true),
        "Break M1: fallback to next private IP must succeed"
    );
    assert_eq!(
        devs[1]["error"],
        json!("refused (401)"),
        "Break M6: 401 -> refused (401)"
    );
    assert_eq!(
        devs[2]["ok"],
        json!(true),
        "Break M5: failed cgminer pools must keep summary"
    );
    assert_eq!(devs[2]["hashrate_ghs"], json!(500.0));
    assert_eq!(
        devs[3]["error"],
        json!("too large"),
        "Break M10: cgminer > 256 KiB -> too large"
    );

    // Break M2: 10 s budget (450ms here) stops before trying 3rd address.
    tried.lock().unwrap().clear();
    let (bt, _) = miner_read::parse_targets("axeos://budget.local");
    let t_b = Instant::now();
    let bsnap = reader.read_all(&bt, rx).await;
    assert_eq!(bsnap["devices"][0]["error"], json!("timed out"));
    assert!(t_b.elapsed() < Duration::from_secs(2));
    assert!(
        !tried.lock().unwrap().contains(&"10.0.1.10".to_owned()),
        "Break M2: budget must stop before 3rd address: {:?}",
        tried.lock().unwrap()
    );

    // Break M14 (second read updates snapshot) + Break M7 (shutdown stops hanging miner fast)
    // + Break M15 (errors-only list still sets has_miners_configured and reports errors).
    let tmp = tempfile::tempdir().unwrap();
    let docker_app = Router::new().route("/_ping", get(|| async { "OK" }));
    let dl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let da = dl.local_addr().unwrap();
    let dh = tokio::spawn(async move {
        let _ = axum::serve(dl, docker_app).await;
    });

    // Break M15: errors-only config
    let mut err_only = make_state(tmp.path(), da, "");
    let (et, ee) = miner_read::parse_targets("axeos://8.8.8.8");
    err_only.miner_targets = et;
    err_only.miner_errors = ee;
    assert!(
        err_only.has_miners_configured(),
        "Break M15: errors-only list must be configured"
    );
    let ep = heartbeat::build_heartbeat_payload(&err_only, vec![], true, true, None, None).await;
    assert_eq!(
        ep["system_info"]["miners"]["errors"],
        json!(["axeos://8.8.8.8: address not allowed"])
    );

    // Break M14: second read replaces first in run_miner_loop
    read_counter.store(0, Ordering::SeqCst);
    let mut st_m14 = make_state(tmp.path(), da, "");
    let (t14, _) = miner_read::parse_targets("axeos://10.0.1.2");
    st_m14.miner_targets = t14;
    st_m14.miner_reader = reader.clone();
    st_m14.miner_interval = Duration::from_millis(40);
    let st_m14 = Arc::new(st_m14);
    let mh = tokio::spawn(loops::run_miner_loop(st_m14.clone(), st_m14.miner_interval));
    let mut saw_second = false;
    for _ in 0..50 {
        if let Some(snap) = st_m14.miner_snapshot.lock().unwrap().clone()
            && snap["devices"][0]["hashrate_ghs"].as_f64().unwrap_or(0.0) >= 200.0
        {
            saw_second = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    st_m14.request_shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(2), mh).await;
    assert!(
        saw_second,
        "Break M14: second miner read must replace first snapshot"
    );

    // Break M7: shutdown during hanging miner ends immediately (< 1s, not 10s).
    let slow_reader = Arc::new(
        MinerReader::new()
            .unwrap()
            .with_connect_override(Arc::new(move |_, _| a_hang))
            .with_timeouts(Duration::from_secs(10), Duration::from_secs(10)),
    );
    let mut st_m7 = make_state(tmp.path(), da, "");
    let (t7, _) = miner_read::parse_targets("axeos://10.0.1.9");
    st_m7.miner_targets = t7;
    st_m7.miner_reader = slow_reader;
    let st_m7 = Arc::new(st_m7);
    let mh7 = tokio::spawn(loops::run_miner_loop(
        st_m7.clone(),
        Duration::from_secs(60),
    ));
    tokio::time::sleep(Duration::from_millis(80)).await;
    let t_stop = Instant::now();
    st_m7.request_shutdown();
    tokio::time::timeout(Duration::from_secs(2), mh7)
        .await
        .unwrap()
        .unwrap();
    assert!(
        t_stop.elapsed() < Duration::from_secs(1),
        "Break M7: miner loop must stop promptly on shutdown, took {:?}",
        t_stop.elapsed()
    );

    // Break M3: default 3 s timeout (without with_timeouts override) cuts a hanging miner well under 5 s.
    {
        let def_reader = MinerReader::new()
            .unwrap()
            .with_connect_override(Arc::new(move |_, _| a_hang));
        let (t_m3, _) = miner_read::parse_targets("axeos://10.0.1.9");
        let (_tx3, rx3) = tokio::sync::watch::channel(false);
        let t_m3_start = Instant::now();
        let snap_m3 = tokio::time::timeout(Duration::from_secs(5), def_reader.read_all(&t_m3, rx3))
            .await
            .expect("Break M3: default 3 s timeout must cut a hanging miner within 5 s");
        assert_eq!(snap_m3["devices"][0]["error"], json!("timed out"));
        assert!(
            t_m3_start.elapsed() >= Duration::from_millis(2500),
            "Break M3: default timeout should be ~3 s, took {:?}",
            t_m3_start.elapsed()
        );
    }

    h_ok.abort();
    h_401.abort();
    h_hang.abort();
    h_cg_nopools.abort();
    h_cg_huge.abort();
    dh.abort();
}

#[tokio::test]
async fn miners_m12_ignores_http_proxy() {
    // Break M12: HTTP_PROXY / http_proxy / ALL_PROXY must be ignored by MinerReader.
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let ph = proxy_hits.clone();
    let l_proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a_proxy = l_proxy.local_addr().unwrap();
    let h_proxy = tokio::spawn(async move {
        let app = Router::new().fallback(move || {
            let ph = ph.clone();
            async move {
                ph.fetch_add(1, Ordering::SeqCst);
                (StatusCode::INTERNAL_SERVER_ERROR, "proxy hit")
            }
        });
        let _ = axum::serve(l_proxy, app).await;
    });

    let l_axe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a_axe = l_axe.local_addr().unwrap();
    let h_axe = tokio::spawn(async move {
        let app = Router::new().route(
            "/api/system/info",
            get(|| async { Json(json!({"hashRate_1m": 420.0})) }),
        );
        let _ = axum::serve(l_axe, app).await;
    });

    let exe = std::env::current_exe().unwrap();
    let proxy_url = format!("http://{a_proxy}");
    let out = tokio::task::spawn_blocking(move || {
        Command::new(exe)
            .args([
                "--exact",
                "miners_m12_ignores_http_proxy_child",
                "--ignored",
            ])
            .env("HTTP_PROXY", &proxy_url)
            .env("http_proxy", &proxy_url)
            .env("ALL_PROXY", &proxy_url)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env("CP_TEST_AXEOS_ADDR", a_axe.to_string())
            .output()
            .expect("spawn child test for M12")
    })
    .await
    .unwrap();

    h_proxy.abort();
    h_axe.abort();

    assert!(
        out.status.success(),
        "Break M12 child failed (proxy_hits={}):\nstdout: {}\nstderr: {}",
        proxy_hits.load(Ordering::SeqCst),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        proxy_hits.load(Ordering::SeqCst),
        0,
        "Break M12: MinerReader must never contact HTTP_PROXY"
    );
}

#[tokio::test]
#[ignore = "invoked by miners_m12_ignores_http_proxy with HTTP_PROXY set"]
async fn miners_m12_ignores_http_proxy_child() {
    let addr: SocketAddr = std::env::var("CP_TEST_AXEOS_ADDR")
        .expect("CP_TEST_AXEOS_ADDR")
        .parse()
        .unwrap();
    let reader = MinerReader::new()
        .unwrap()
        .with_connect_override(Arc::new(move |_, _| addr));
    let (targets, _) = miner_read::parse_targets("axeos://10.0.1.2");
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let snap = reader.read_all(&targets, rx).await;
    assert_eq!(snap["devices"][0]["ok"], json!(true));
    assert_eq!(snap["devices"][0]["hashrate_ghs"], json!(420.0));
}

#[tokio::test]
async fn miners_m13_rejected_entry_logged_once() {
    // Break M13 + Nit 3: spawn_background_loops logs rejected CASHPILOT_MINERS entries to stderr
    // when miner_errors_logged is false, and skips them when already logged at startup.
    let exe = std::env::current_exe().unwrap();
    let out = tokio::task::spawn_blocking(move || {
        Command::new(exe)
            .args([
                "--exact",
                "miners_m13_rejected_entry_logged_once_child",
                "--ignored",
                "--nocapture",
            ])
            .output()
            .expect("spawn child test for M13")
    })
    .await
    .unwrap();

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "M13 child failed:\nstdout: {}\nstderr: {stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
    let matches = stderr
        .matches(
            "WARNING: CASHPILOT_MINERS rejected an entry (axeos://8.8.8.8: address not allowed)",
        )
        .count();
    assert_eq!(
        matches, 1,
        "Break M13 + Nit 3: rejected entry must be logged exactly once, got {matches} in stderr:\n{stderr}"
    );
}

#[tokio::test]
#[ignore = "invoked by miners_m13_rejected_entry_logged_once to inspect stderr"]
async fn miners_m13_rejected_entry_logged_once_child() {
    let tmp = tempfile::tempdir().unwrap();
    let docker_app = Router::new().route("/_ping", get(|| async { "OK" }));
    let dl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let da = dl.local_addr().unwrap();
    let dh = tokio::spawn(async move {
        let _ = axum::serve(dl, docker_app).await;
    });

    let mut st = make_state(tmp.path(), da, "");
    let (targets, errors) = miner_read::parse_targets("axeos://8.8.8.8");
    st.miner_targets = targets;
    st.miner_errors = errors;
    let st = Arc::new(st);

    let cfg = loops::LoopConfig {
        heartbeat_interval: Duration::from_secs(60),
        guard_interval: Duration::from_secs(60),
        fence_interval: Duration::from_secs(60),
        initial_docker_available: false,
    };
    let handles1 = loops::spawn_background_loops(st.clone(), cfg);
    // Second spawn on the same state must not log again (Nit 3 deduplication).
    let handles2 = loops::spawn_background_loops(st.clone(), cfg);
    st.request_shutdown();
    handles1.shutdown(Duration::from_secs(2)).await;
    handles2.shutdown(Duration::from_secs(2)).await;
    dh.abort();
}

// Unix only, like its child: a cgroup is found by its inode.
#[cfg(unix)]
#[test]
fn activity_break26_probe_mode_cgroup_marks_truncated() {
    // Break 26: cut netlink dump in cgroup probe mode must set summary.truncated = true.
    let exe = std::env::current_exe().unwrap();
    let cid = "0123456789abcdef".repeat(4);
    let out = Command::new(exe)
        .args([
            "--exact",
            "activity_break26_probe_mode_cgroup_marks_truncated_child",
            "--ignored",
        ])
        .env("PROBE_MODE", "cgroup")
        .env("PROBE_CONTAINER", &cid)
        .env("PROBE_SNAPSHOTS", "1")
        .env("PROBE_GAP", "0")
        .output()
        .expect("spawn child test for Break 26");
    assert!(
        out.status.success(),
        "Break 26 child failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
#[ignore = "invoked by activity_break26_probe_mode_cgroup_marks_truncated with PROBE_MODE=cgroup"]
fn activity_break26_probe_mode_cgroup_marks_truncated_child() {
    let cid = "0123456789abcdef".repeat(4);
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("cgroup.controllers"), "cpu memory\n").unwrap();
    let cg_dir = tmp.path().join(format!("system.slice/docker-{cid}.scope"));
    fs::create_dir_all(&cg_dir).unwrap();
    let (ids, reason) = procnet::cgroup_ids(&cid, tmp.path(), 6, 4000);
    assert!(reason.is_empty());
    let target_cg = *ids.iter().next().expect("at least one cgroup id");

    let dump_trunc =
        |proto: &str, _fam: u8, _ipp: u8, keep: &mut dyn FnMut(&SocketRow) -> bool, _cap: usize| {
            if proto == "tcp" {
                let row = SocketRow {
                    proto: "tcp".into(),
                    lip: "10.0.0.5".into(),
                    lport: 40000,
                    rip: "198.51.100.7".into(),
                    rport: 443,
                    state: "est".into(),
                    cgroup: Some(target_cg),
                };
                let rows = if keep(&row) { vec![row] } else { vec![] };
                Ok((rows, true)) // truncated!
            } else {
                Ok((Vec::new(), false))
            }
        };
    let out = procnet::run_probe_mode(tmp.path(), tmp.path(), &dump_trunc);
    assert_eq!(out["attribution"], json!("cgroup"));
    assert_eq!(out["reason"], json!(""));
    assert_eq!(
        out["summary"]["truncated"],
        json!(true),
        "Break 26: cut netlink dump must set summary.truncated = true"
    );
}

#[cfg(unix)]
#[test]
fn gpu_nvidia_smi_grandchild_killed_without_kill_in_path() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let pidfile = tmp.path().join("grandchild.pid");

    // Populate PATH with ONLY sh and sleep — explicitly NO `kill` binary (like debian:trixie-slim).
    symlink("/bin/sh", bin_dir.join("sh")).unwrap();
    let sleep_path = if std::path::Path::new("/bin/sleep").exists() {
        "/bin/sleep"
    } else {
        "/usr/bin/sleep"
    };
    symlink(sleep_path, bin_dir.join("sleep")).unwrap();
    assert!(!bin_dir.join("kill").exists());

    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "gpu_nvidia_smi_grandchild_killed_without_kill_in_path_child",
            "--ignored",
        ])
        .env("PATH", &bin_dir)
        .env("CP_TEST_PIDFILE", &pidfile)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn child test without kill in PATH");

    let deadline = Instant::now() + Duration::from_secs(4);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(st) => break Some(st),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    };

    // Always clean up any surviving grandchild before asserting.
    let gc_pid = fs::read_to_string(&pidfile)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    let mut gc_alive = false;
    if let Some(pid) = gc_pid {
        // Give the OS a brief moment to reap the killed grandchild.
        for _ in 0..10 {
            let alive = Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !alive {
                gc_alive = false;
                break;
            }
            gc_alive = true;
            std::thread::sleep(Duration::from_millis(20));
        }
        if gc_alive {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
    }

    let status = status.expect(
        "run_nvidia_smi_cmd hung > 4 s when PATH has no `kill` binary (grandchild kept stdout open)",
    );
    assert!(status.success(), "child test failed with status {status:?}");
    assert!(
        gc_pid.is_some(),
        "grandchild must have written its PID to {}",
        pidfile.display()
    );
    assert!(
        !gc_alive,
        "grandchild PID {:?} must be killed by process-group syscall even without `kill` in PATH",
        gc_pid
    );
}

#[cfg(unix)]
#[test]
#[ignore = "invoked by gpu_nvidia_smi_grandchild_killed_without_kill_in_path with restricted PATH"]
fn gpu_nvidia_smi_grandchild_killed_without_kill_in_path_child() {
    let t0 = Instant::now();
    let res = gpu::run_nvidia_smi_cmd(
        "sh",
        &[
            "-c",
            "sleep 25 & echo $! > \"$CP_TEST_PIDFILE\"; echo RTX-4090; exit 0",
        ],
        Duration::from_millis(1000),
    );
    assert!(
        res.is_none(),
        "grandchild holding stdout open must time out and return None"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "run_nvidia_smi_cmd must return promptly without `kill` in PATH, took {:?}",
        t0.elapsed()
    );
}

#[cfg(unix)]
#[test]
#[ignore = "invoked by gpu_nvidia_smi_new_session_grandchild_does_not_hang"]
fn gpu_detached_stdout_holder() {
    let path = std::env::var_os("CP_TEST_PIDFILE").unwrap();
    let session = rustix::process::setsid().expect("start a separate session");
    let id = session.as_raw_nonzero().get();
    assert_eq!(u32::try_from(id).unwrap(), std::process::id());
    fs::write(path, id.to_string()).unwrap();
    std::thread::sleep(Duration::from_secs(20));
}

#[cfg(unix)]
#[test]
fn gpu_nvidia_smi_new_session_grandchild_does_not_hang() {
    // The same successful probe must return its output when no one holds stdout open.
    assert_eq!(
        gpu::run_nvidia_smi_cmd(
            "sh",
            &["-c", "echo RTX-4090; exit 0"],
            Duration::from_secs(2)
        ),
        Some(vec!["RTX-4090".to_owned()])
    );
    let tmp = tempfile::tempdir().unwrap();
    let pidfile = tmp.path().join("setsid.pid");
    let child_pidfile = pidfile.clone();
    let exe = std::env::current_exe().unwrap();

    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let t0 = Instant::now();
        let res = gpu::run_nvidia_smi_cmd(
            "sh",
            &[
                "-c",
                r#"CP_TEST_PIDFILE="$1" "$0" --exact gpu_detached_stdout_holder --ignored & echo RTX-4090; exit 0"#,
                exe.to_str().unwrap(),
                child_pidfile.to_str().unwrap(),
            ],
            Duration::from_millis(300),
        );
        let _ = tx.send((res, t0.elapsed()));
    });

    let outcome = rx.recv_timeout(Duration::from_secs(3));

    // A missing helper must fail the test even if the probe itself timed out.
    let mut killed = false;
    for _ in 0..20 {
        if let Ok(raw) = fs::read_to_string(&pidfile)
            && let Ok(pid) = raw.trim().parse::<i32>()
            && let Some(pid) = rustix::process::Pid::from_raw(pid)
        {
            rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
            killed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(killed, "the detached stdout holder never started");

    let (res, elapsed) = outcome.expect(
        "run_nvidia_smi_cmd hung > 3 s when a detached new-session grandchild kept stdout open",
    );
    assert!(
        res.is_none(),
        "detached grandchild holding stdout open must time out and return None"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "run_nvidia_smi_cmd must return within timeout even when grandchild left the process group, took {elapsed:?}"
    );
}

/// A made-up Docker with one earner. `on_create` runs while a probe is created. The list of
/// leftover probes waits while `lists.1` is closed, and is counted after that.
async fn probe_docker(
    on_create: Arc<dyn Fn() + Send + Sync>,
    lists: (Arc<AtomicUsize>, tokio::sync::watch::Receiver<bool>),
    leftover: Arc<Mutex<bool>>,
    calls: Arc<Mutex<Vec<String>>>,
) -> SocketAddr {
    let probe = || {
        json!({
            "Id": "p".repeat(64),
            "Name": "/cashpilot-activity-probe-x-1",
            "Names": ["/cashpilot-activity-probe-x-1"],
            "Labels": {"cashpilot.probe": "activity", "cashpilot.probe.worker": "cid-rev-box"},
            "Config": {"Labels": {"cashpilot.probe": "activity", "cashpilot.probe.worker": "cid-rev-box"}},
            "State": {"Status": "running"}
        })
    };
    let (c_create, c_start, c_delete) = (calls.clone(), calls.clone(), calls);
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/info",
            get(|| async { Json(json!({"DefaultRuntime": "runc", "Runtimes": {"runc": {"path": "runc"}}})) }),
        )
        .route(
            "/containers/json",
            get(move || {
                let mut open = lists.1.clone();
                let count = lists.0.clone();
                let list = if *leftover.lock().unwrap() { vec![probe()] } else { vec![] };
                async move {
                    let _ = open.wait_for(|open| *open).await;
                    count.fetch_add(1, Ordering::SeqCst);
                    Json(list)
                }
            }),
        )
        .route(
            "/containers/{id}/json",
            get(move |AxPath(id): AxPath<String>| async move {
                let found = match id.as_str() {
                    "cashpilot-worker" => json!({
                        "Id": "9".repeat(64), "Name": "/cashpilot-worker", "Image": "sha256:worker",
                        "Config": {"Labels": {}}, "HostConfig": {"NetworkMode": "bridge", "Runtime": "runc"}
                    }),
                    "cashpilot-honeygain" => json!({
                        "Id": "e".repeat(64), "Name": "/cashpilot-honeygain", "State": {"Status": "running"},
                        "Config": {"Labels": {"cashpilot.managed": "true"}},
                        "HostConfig": {"NetworkMode": "bridge", "Runtime": "runc"},
                        "NetworkSettings": {"Networks": {}}
                    }),
                    s if s == "p".repeat(64) => probe(),
                    _ => return (StatusCode::NOT_FOUND, Json(json!({"message": "not found"}))),
                };
                (StatusCode::OK, Json(found))
            }),
        )
        .route(
            "/containers/create",
            post(move || {
                c_create.lock().unwrap().push("create".to_owned());
                on_create();
                async { (StatusCode::CREATED, Json(json!({"Id": "new-probe"}))) }
            }),
        )
        .route(
            "/containers/{id}/start",
            post(move || {
                c_start.lock().unwrap().push("start".to_owned());
                async { StatusCode::NO_CONTENT }
            }),
        )
        .route(
            "/containers/{id}",
            delete(move |AxPath(id): AxPath<String>| {
                c_delete.lock().unwrap().push(format!("delete {}", &id[..9]));
                async { StatusCode::NO_CONTENT }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

#[tokio::test]
async fn activity_probe_created_while_switched_off_is_removed_without_a_start() {
    let slot: Arc<Mutex<Option<Arc<WorkerState>>>> = Default::default();
    let calls: Arc<Mutex<Vec<String>>> = Default::default();
    let (_open, lists_open) = tokio::sync::watch::channel(true);
    let on_create = {
        let slot = slot.clone();
        Arc::new(move || {
            let state = slot.lock().unwrap().clone().unwrap();
            activity::apply_activity_reply(&state, &json!({"activity": {"enabled": false}}), None);
        })
    };
    let addr = probe_docker(
        on_create,
        (Default::default(), lists_open),
        Default::default(),
        calls.clone(),
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let state = Arc::new(make_state(tmp.path(), addr, ""));
    *state.status_cache.lock().unwrap() = Some((
        Instant::now(),
        vec![json!({"name": "cashpilot-honeygain", "status": "running"})],
    ));
    *slot.lock().unwrap() = Some(state.clone());
    activity::apply_activity_reply(&state, &json!({"activity": {"enabled": true}}), None);
    let round = activity::run_round(&state, 1_700_000_000).await.unwrap();
    assert_eq!(*calls.lock().unwrap(), ["create", "delete new-probe"]);
    assert_eq!(round["samples"][0]["status"], json!("skipped_budget"));
}

#[tokio::test]
async fn slow_probe_cleanup_at_shutdown_finishes_in_the_cleanup_drain() {
    let calls: Arc<Mutex<Vec<String>>> = Default::default();
    let leftover: Arc<Mutex<bool>> = Default::default();
    let listed = Arc::new(AtomicUsize::new(0));
    let (open, lists_open) = tokio::sync::watch::channel(true);
    let addr = probe_docker(
        Arc::new(|| ()),
        (listed.clone(), lists_open),
        leftover.clone(),
        calls.clone(),
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let state = Arc::new(make_state(tmp.path(), addr, ""));
    let running = tokio::spawn(loops::run_activity_loop(state.clone()));
    // The sweep at the start has read its empty list.
    for _ in 0..400 {
        if listed.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(listed.load(Ordering::SeqCst), 1);
    open.send_replace(false);
    *leftover.lock().unwrap() = true;
    state.request_shutdown();
    running.await.unwrap();
    assert!(calls.lock().unwrap().is_empty(), "the sweep still waits");
    open.send_replace(true);
    assert!(
        state
            .drain_cleanup_tasks(Duration::from_secs(20))
            .await
            .is_empty()
    );
    assert_eq!(*calls.lock().unwrap(), ["delete ppppppppp"]);
}

#[path = "worker_review_regressions/host_activity.rs"]
mod host_activity;

#[path = "worker_review_regressions/docker_guard.rs"]
mod docker_guard;
