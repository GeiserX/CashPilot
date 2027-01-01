use super::*;

#[derive(Default)]
struct Probe {
    hidden: bool,
    no_info: bool,
    reject_create: bool,
    reject_delete: bool,
    down: bool,
    sweeps: usize,
    mode: &'static str,
    logs: String,
    timeout: bool,
    creates: Vec<Value>,
    removed: usize,
}

type Engine = axum::extract::State<Arc<Mutex<Probe>>>;

async fn info(engine: Engine) -> (StatusCode, Json<Value>) {
    if engine.lock().unwrap().no_info {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
    }
    let runtimes = json!({
        "gpu": {"path":"nvidia-container-runtime"},
        "alternate": {"path":"/usr/bin/youki"},
        "my-crun":{"path":"/usr/bin/crun"},
        "kata":{"path":"kata-runtime"},
        "runsc":{},
        "runsc-hostnet":{"path":"/usr/bin/runsc","runtimeArgs":["--network=host"]}
    });
    (StatusCode::OK, Json(json!({"Runtimes":runtimes})))
}

async fn inspect(engine: Engine, AxPath(name): AxPath<String>) -> (StatusCode, Json<Value>) {
    let p = engine.lock().unwrap();
    let row = match name.as_str() {
        "cashpilot-worker" if !p.hidden => json!({"Id":"worker", "Image":"sha256:worker"}),
        "cashpilot-a" => json!({
            "Id":"a".repeat(64),"Name":"/cashpilot-a",
            "NetworkSettings":{"Networks":{"bridge":{
                "NetworkID":"bridge","IPAddress":"172.17.0.2","IPPrefixLen":16
            }}},
            "HostConfig":{"NetworkMode":p.mode,"Runtime":"runsc-hostnet","Dns":["192.168.1.1"]}
        }),
        "cashpilot-b" => json!({
            "Id":"b".repeat(64),"Name":"/cashpilot-b",
            "HostConfig":{"NetworkMode":"container:cashpilot-a"}
        }),
        name if name.starts_with("cashpilot-budget-") => json!({
            "Id":name, "Name":format!("/{name}"), "HostConfig":{"NetworkMode":"bridge"}
        }),
        "sandbox" => json!({"Id":"sandbox","HostConfig":{"Runtime":"runsc"}}),
        "self-alias" => json!({"Id":"worker"}),
        "other-probe" => json!({"Id":"other","Config":{"Labels":{"cashpilot.probe":"activity"}}}),
        "relay" => json!({"Id":"b".repeat(64),"HostConfig":{"NetworkMode":"container:gateway"}}),
        "gateway" => json!({"Id":"c".repeat(64),"HostConfig":{"NetworkMode":"host"}}),
        // A failed create can still have left the named container behind.
        _ if p.reject_create
            && !p.creates.is_empty()
            && activity::is_activity_probe_name(&name) =>
        {
            json!({"Id":"probe","Name":name,"Config":{"Labels":{"cashpilot.probe":"activity"}}})
        }
        _ => return (StatusCode::NOT_FOUND, Json(json!({}))),
    };
    (StatusCode::OK, Json(row))
}

async fn create(engine: Engine, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
    let mut p = engine.lock().unwrap();
    p.creates.push(body);
    if p.reject_create {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"message":"create failed"})),
        )
    } else {
        (StatusCode::CREATED, Json(json!({"Id":"probe"})))
    }
}

async fn remove(engine: Engine, Query(q): Query<HashMap<String, String>>) -> StatusCode {
    let mut p = engine.lock().unwrap();
    if q["force"] == "1" && q["v"] == "1" {
        p.removed += 1;
    }
    if p.reject_delete {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        StatusCode::NO_CONTENT
    }
}

async fn wait_for_probe(engine: Engine) -> (StatusCode, Json<Value>) {
    if engine.lock().unwrap().timeout {
        (
            StatusCode::GATEWAY_TIMEOUT,
            Json(json!({"message":"wait timed out"})),
        )
    } else {
        (StatusCode::OK, Json(json!({"StatusCode":0})))
    }
}

async fn network() -> Json<Value> {
    Json(json!({"Driver":"bridge","Containers":{
        "b":{"Name":"cashpilot-b","IPv4Address":"172.17.0.3/16"},
        "c":{"Name":"outside","IPv4Address":"172.17.0.5/16"}
    }}))
}

async fn fixture() -> (tempfile::TempDir, Arc<WorkerState>, Arc<Mutex<Probe>>) {
    let mut data: Value = serde_json::from_str(&good_probe_json("net:[1]", 42)).unwrap();
    data["attribution"] = json!("cgroup");
    data["summary"]["in"] = json!([["203.0.113.7", 4449, 2]]);
    let probe = Arc::new(Mutex::new(Probe {
        mode: "host",
        logs: data.to_string(),
        ..Probe::default()
    }));
    let app = Router::new()
        .route(
            "/_ping",
            get(|engine: Engine| async move {
                if engine.lock().unwrap().down {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::OK
                }
            }),
        )
        .route("/info", get(info))
        .route(
            "/containers/json",
            get(|engine: Engine| async move {
                engine.lock().unwrap().sweeps += 1;
                Json(json!([]))
            }),
        )
        .route("/networks/bridge", get(network))
        .route("/containers/{name}/json", get(inspect))
        .route("/containers/create", post(create))
        .route(
            "/containers/probe/start",
            post(|| async { StatusCode::NO_CONTENT }),
        )
        .route("/containers/probe/wait", post(wait_for_probe))
        .route(
            "/containers/probe/logs",
            get(|engine: Engine| async move { docker_stdout_frame(&engine.lock().unwrap().logs) }),
        )
        .route("/containers/probe", delete(remove))
        .with_state(probe.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut state = make_state(tmp.path(), listener.local_addr().unwrap(), "");
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    state.docker_proxied = false;
    state.helper_image = None;
    *state.status_cache.lock().unwrap() = Some((
        Instant::now(),
        vec![json!({"name":"cashpilot-a","status":"running"})],
    ));
    activity::apply_activity_reply(&state, &json!({"activity":{"enabled":true}}), None);
    (tmp, Arc::new(state), probe)
}

async fn sample(state: &Arc<WorkerState>) -> Value {
    let window = activity::run_round(state, 1_700_000_000).await.unwrap();
    let rows = window["samples"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{window}");
    rows[0].clone()
}

#[tokio::test]
async fn runtime_aliases_follow_the_binary_and_runsc_network_flag() {
    let (_tmp, state, probe) = fixture().await;
    let runtimes = activity::joinable_runtimes(&state.docker).await;
    for runtime in [
        "runc",
        "io.containerd.runc.v2",
        "gpu",
        "alternate",
        "my-crun",
        "runsc-hostnet",
    ] {
        assert!(runtimes.contains(runtime), "{runtime}");
    }
    assert!(!runtimes.contains("runsc") && !runtimes.contains("kata"));
    probe.lock().unwrap().no_info = true;
    assert_eq!(
        activity::joinable_runtimes(&state.docker).await,
        ["", "runc", "io.containerd.runc.v2", "crun"]
            .map(str::to_owned)
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
    );
}

#[tokio::test]
async fn host_and_relay_use_the_earners_cgroup_and_forget_bridge_counters() {
    let (_tmp, state, probe) = fixture().await;
    probe.lock().unwrap().mode = "bridge";
    assert!(sample(&state).await["opens"].is_null());
    assert_eq!(sample(&state).await["opens"], 0);
    for mode in ["host", "host", "container:relay"] {
        probe.lock().unwrap().mode = mode;
        let row = sample(&state).await;
        assert_eq!(row["container"], "cashpilot-a");
        assert_eq!(row["network_mode"], mode);
        assert_eq!(row["status"], "ok");
        assert_eq!(row["reason"], "host_cgroup");
        assert_eq!(row["in"], json!([["203.0.113.7", 4449, "public", 2]]));
        assert_eq!(row["out"][0][3], "public");
        for key in [
            "opens",
            "passive_opens",
            "resets",
            "attempt_fails",
            "udp_in",
            "udp_out",
            "delta_seconds",
        ] {
            assert_eq!(row.get(key), Some(&Value::Null), "{row}");
        }
        let p = probe.lock().unwrap();
        let body = p.creates.last().unwrap();
        assert_eq!(body["Labels"][activity::WORKER_LABEL], state.client_id);
        assert_eq!(body["HostConfig"]["NetworkMode"], "host");
        assert_eq!(body["HostConfig"]["CgroupnsMode"], "host");
        let env = body["Env"].as_array().unwrap();
        assert!(env.contains(&json!("PROBE_MODE=cgroup")));
        assert!(env.contains(&json!(format!("PROBE_CONTAINER={}", "a".repeat(64)))));
    }
    probe.lock().unwrap().mode = "bridge";
    assert!(sample(&state).await["opens"].is_null());
}

#[tokio::test]
async fn host_samples_hide_unattributed_sockets_and_keep_the_reason() {
    let (_tmp, state, probe) = fixture().await;
    let mut data: Value = serde_json::from_str(&probe.lock().unwrap().logs).unwrap();
    for reason in [
        "cgroup_v1",
        "cgroup_missing",
        "sock_diag_refused",
        "kernel_no_cgroup_id",
        "",
    ] {
        data["reason"] = json!(reason);
        if reason.is_empty() {
            data["attribution"] = json!("netns");
        }
        probe.lock().unwrap().logs = data.to_string();
        let row = sample(&state).await;
        assert_eq!(row["status"], "host_network");
        assert_eq!(
            row["reason"],
            if reason.is_empty() {
                "cgroup_missing"
            } else {
                reason
            }
        );
        assert_eq!(row["out"], json!([]));
        assert_eq!(row["in"], json!([]));
        assert!(row["est_max"].is_null());
    }
}

#[tokio::test]
async fn timeout_and_bad_output_both_remove_the_probe() {
    let (_tmp, state, probe) = fixture().await;
    for (i, reason) in ["timeout", "bad_output"].into_iter().enumerate() {
        probe.lock().unwrap().timeout = i == 0;
        probe.lock().unwrap().logs = "not json".into();
        let row = sample(&state).await;
        assert_eq!(row["status"], "probe_failed");
        assert_eq!(row["reason"], reason);
        assert_eq!(probe.lock().unwrap().removed, i + 1);
    }
}

#[tokio::test]
async fn failed_create_rechecks_the_probe_name_and_reports_a_failed_removal() {
    let (_tmp, state, probe) = fixture().await;
    let name = activity::probe_name(&state.client_id, &"a".repeat(64));
    probe.lock().unwrap().reject_create = true;
    probe.lock().unwrap().reject_delete = true;
    let window = activity::run_round(&state, 0).await.unwrap();
    assert_eq!(window["samples"][0]["reason"], "run_error");
    assert_eq!(window["leftover_probes"], json!([name]));
    assert_eq!(probe.lock().unwrap().removed, 1);
    probe.lock().unwrap().reject_create = false;
    let window = activity::run_round(&state, 300).await.unwrap();
    assert_eq!(window["samples"][0]["status"], "ok");
    assert_eq!(window["leftover_probes"], json!([name]));
    assert_eq!(probe.lock().unwrap().removed, 2);
}

#[tokio::test]
async fn a_hidden_worker_only_probes_with_its_configured_helper_image() {
    let (_tmp, mut state, probe) = fixture().await;
    probe.lock().unwrap().hidden = true;
    probe.lock().unwrap().mode = "bridge";
    let window = activity::run_round(&state, 0).await.unwrap();
    assert_eq!(window["worker_status"], "no_image");
    assert!(probe.lock().unwrap().creates.is_empty());
    let pin = format!("worker@sha256:{}", "a".repeat(64));
    Arc::get_mut(&mut state).unwrap().helper_image = Some(pin.clone());
    assert_eq!(sample(&state).await["status"], "ok");
    assert_eq!(probe.lock().unwrap().creates[0]["Image"], pin);
}

fn running(state: &WorkerState, names: &[&str]) {
    let rows = names
        .iter()
        .map(|name| json!({"name":name,"status":"running"}))
        .collect();
    *state.status_cache.lock().unwrap() = Some((Instant::now(), rows));
}

#[tokio::test]
async fn an_expired_round_skips_every_probe_while_activity_is_enabled() {
    let (_tmp, mut state, probe) = fixture().await;
    let names = [
        "cashpilot-budget-1",
        "cashpilot-budget-2",
        "cashpilot-budget-3",
        "cashpilot-budget-4",
        "cashpilot-budget-5",
        "cashpilot-budget-6",
    ];
    running(&state, &names);
    Arc::get_mut(&mut state).unwrap().activity.deadline_override =
        Some(Instant::now() - Duration::from_millis(1));
    let window = activity::run_round(&state, 0).await.unwrap();
    let rows = window["samples"].as_array().unwrap();
    assert!(state.activity.is_enabled());
    assert_eq!(rows.len(), names.len(), "{window}");
    for (row, name) in rows.iter().zip(names) {
        assert_eq!(row["container"], name);
        assert_eq!(row["status"], "skipped_budget", "{row}");
    }
    assert!(probe.lock().unwrap().creates.is_empty());

    Arc::get_mut(&mut state).unwrap().activity.deadline_override = None;
    running(&state, &names[..1]);
    assert_eq!(sample(&state).await["status"], "ok");
    assert_eq!(probe.lock().unwrap().creates.len(), 1);
}

#[tokio::test]
async fn a_busy_round_skips_work_and_isolation_does_not_block_sampling() {
    let (_tmp, state, probe) = fixture().await;
    state.activity.round_running.store(true, Ordering::Release);
    assert!(activity::run_round(&state, 0).await.is_none());
    assert_eq!(probe.lock().unwrap().sweeps, 0);
    state.activity.round_running.store(false, Ordering::Release);
    assert!(state.try_acquire_isolation_check());
    assert_eq!(sample(&state).await["status"], "ok");
    state.release_isolation_check();
    assert_eq!(probe.lock().unwrap().creates.len(), 1);
    activity::apply_activity_reply(&state, &json!({"activity":{"enabled":false}}), None);
    assert_eq!(sample(&state).await["status"], "skipped_budget");
    assert_eq!(probe.lock().unwrap().creates.len(), 1);
}

#[tokio::test]
async fn skip_the_worker_and_other_probes_and_explain_unjoinable_networks() {
    let (_tmp, state, probe) = fixture().await;
    running(
        &state,
        &[
            "cashpilot-a",
            "sandbox",
            "self-alias",
            "other-probe",
            "cashpilot-worker",
        ],
    );
    probe.lock().unwrap().mode = "none";
    let window = activity::run_round(&state, 0).await.unwrap();
    let rows = window["samples"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{window}");
    assert!(
        rows.iter()
            .any(|r| r["container"] == "sandbox" && r["status"] == "sandboxed")
    );
    assert!(
        rows.iter()
            .any(|r| r["container"] == "cashpilot-a" && r["status"] == "no_network")
    );
    assert!(probe.lock().unwrap().creates.is_empty());
}

#[tokio::test]
async fn shared_bridge_uses_one_probe_and_only_earners_count_as_peers() {
    let (_tmp, state, probe) = fixture().await;
    running(&state, &["cashpilot-b", "cashpilot-a"]);
    probe.lock().unwrap().mode = "bridge";
    let mut data: Value = serde_json::from_str(&probe.lock().unwrap().logs).unwrap();
    data["summary"]["out"] = json!([
        ["tcp","172.17.0.3",443,1,{"est":1}],
        ["tcp","172.17.0.5",443,1,{"est":1}],
        ["tcp","192.168.1.11",22,1,{"est":1}]
    ]);
    probe.lock().unwrap().logs = data.to_string();
    let row = sample(&state).await;
    assert_eq!(row["container"], "cashpilot-a");
    assert_eq!(row["members"], json!(["cashpilot-a", "cashpilot-b"]));
    assert_eq!(row["reason"], "");
    assert_eq!(row["out"][0][3], "peer");
    assert_eq!(row["out"][1][3], "docker_peer");
    assert_eq!(row["out"][2][3], "lan");
    assert_eq!(probe.lock().unwrap().creates.len(), 1);
    running(&state, &["cashpilot-b"]);
    let row = sample(&state).await;
    assert_eq!(row["reason"], "shared_namespace");
    assert_eq!(row["out"], json!([]));
    assert_eq!(row["in"], json!([]));
    assert_eq!(row["opens"], 0);
}

#[tokio::test]
async fn proxied_host_and_relay_clear_the_previous_bridge_without_a_host_probe() {
    let (_tmp, mut state, probe) = fixture().await;
    Arc::get_mut(&mut state).unwrap().docker_proxied = true;
    for mode in ["host", "container:relay"] {
        probe.lock().unwrap().mode = "bridge";
        assert!(sample(&state).await["opens"].is_null());
        assert_eq!(sample(&state).await["opens"], 0);
        probe.lock().unwrap().mode = mode;
        assert_eq!(sample(&state).await["status"], "host_network");
        assert!(state.activity.state.lock().unwrap().prev.is_empty());
    }
    assert_eq!(probe.lock().unwrap().creates.len(), 4);
}

#[tokio::test]
async fn missing_replies_preserve_the_window_until_three_consecutive_omissions() {
    let (_tmp, state, probe) = fixture().await;
    probe.lock().unwrap().mode = "bridge";
    activity::activity_cycle(&state).await;
    let pending = state.activity.pending_for_heartbeat();
    assert!(pending.1.is_some());
    let missing = json!({});
    let retry = json!({"activity":{"enabled":true,"stored":false}});
    for reply in [&missing, &missing, &retry, &missing, &missing] {
        activity::apply_activity_reply(&state, reply, pending.0);
        assert_eq!(state.activity.pending_for_heartbeat(), pending);
        assert_eq!(state.activity.state.lock().unwrap().prev.len(), 1);
    }
    activity::apply_activity_reply(&state, &missing, pending.0);
    assert!(!state.activity.is_enabled());
    assert_eq!(state.activity.pending_for_heartbeat(), (None, None));
    assert!(state.activity.state.lock().unwrap().prev.is_empty());

    // A worker that has never received the setting has no grace period.
    {
        let mut current = state.activity.state.lock().unwrap();
        current.setting_seen = false;
        current.missing_replies = 0;
        current.enabled = true;
        current.pending = pending.1;
        current
            .prev
            .insert("a".into(), ("ns".into(), json!({}), Instant::now()));
    }
    activity::apply_activity_reply(&state, &missing, None);
    let current = state.activity.state.lock().unwrap();
    assert!(!current.enabled && current.pending.is_none() && current.prev.is_empty());
}

#[tokio::test]
async fn disabled_cycles_only_sweep_when_docker_answers_and_probe_errors_leave_health_alone() {
    let (_tmp, state, probe) = fixture().await;
    activity::apply_activity_reply(&state, &json!({"activity":{"enabled":false}}), None);
    for (down, sweeps) in [(true, 0), (false, 1)] {
        probe.lock().unwrap().down = down;
        activity::activity_cycle(&state).await;
        assert_eq!(probe.lock().unwrap().sweeps, sweeps);
        assert!(probe.lock().unwrap().creates.is_empty());
        assert_eq!(
            heartbeat::advertised_features(!down, false).contains(&"activity"),
            !down
        );
    }
    activity::apply_activity_reply(&state, &json!({"activity":{"enabled":true}}), None);
    let health = || {
        let h = state.health.lock().unwrap();
        (
            h.consecutive_heartbeat_failures,
            h.ui_connected,
            h.last_heartbeat_ok,
        )
    };
    let before = health();
    probe.lock().unwrap().logs.clear();
    activity::activity_cycle(&state).await;
    assert_eq!(health(), before);
    assert_eq!(
        state.activity.pending_for_heartbeat().1.unwrap()["samples"][0]["reason"],
        "bad_output"
    );
}

#[tokio::test]
async fn failed_heartbeat_keeps_the_window_for_the_next_send() {
    let (_tmp, mut state, _probe) = fixture().await;
    let sent = Arc::new(Mutex::new(Vec::new()));
    let capture = sent.clone();
    let app = Router::new().route(
        "/api/workers/heartbeat",
        post(move |Json(body): Json<Value>| async move {
            let mut sent = capture.lock().unwrap();
            sent.push(body["activity"].clone());
            let status = if sent.len() == 1 {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::OK
            };
            (
                status,
                Json(json!({"status":"ok","activity":{"enabled":true,"stored":true}})),
            )
        }),
    );
    let ui = TcpListener::bind("127.0.0.1:0").await.unwrap();
    Arc::get_mut(&mut state).unwrap().ui_url = format!("http://{}", ui.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(ui, app).await.unwrap() });
    activity::activity_cycle(&state).await;
    let pending = state.activity.pending_for_heartbeat();
    let window = pending.1.clone().unwrap();
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Failed
    );
    assert_eq!(state.activity.pending_for_heartbeat(), pending);
    assert_eq!(
        heartbeat::send_heartbeat(&state).await,
        HeartbeatOutcome::Ok
    );
    assert_eq!(state.activity.pending_for_heartbeat(), (None, None));
    assert_eq!(*sent.lock().unwrap(), [window.clone(), window]);
}

#[test]
fn another_workers_finished_probe_is_left_for_the_owner_for_thirty_seconds() {
    let now = 1_700_000_000;
    let name = activity::probe_name("another", "container");
    assert_ne!(name, activity::probe_name("mine", "container"));
    let legacy = json!({"Name":name,"Labels":{"cashpilot.probe":"activity"},"State":"running"});
    assert!(!activity::is_removable_probe(
        &legacy,
        "mine",
        f64::from(now)
    ));
    for status in ["created", "dead", "exited"] {
        let unknown_age = json!({
            "Name":name, "State":status,
            "Labels":{"cashpilot.probe":"activity","cashpilot.probe.worker":"another"}
        });
        assert!(activity::is_removable_probe(
            &unknown_age,
            "mine",
            f64::from(now)
        ));
        for age in [29, 30, 31] {
            let created = if status == "created" {
                now - age
            } else {
                now - 120
            };
            let probe = json!({
                "Name":name, "Created":created,
                "Config":{"Labels":{"cashpilot.probe":"activity","cashpilot.probe.worker":"another"}},
                "State":{"Status":status,"FinishedAt":now-age}
            });
            assert_eq!(
                activity::is_removable_probe(&probe, "mine", f64::from(now)),
                age > 30,
                "{status} {age}"
            );
        }
    }
}

#[test]
fn host_and_bridge_probes_have_the_same_limits_and_worker_labels() {
    let mut bridge = activity::probe_create_body("worker", "owner", "box", false);
    let host = activity::probe_create_body("worker", "owner", "box", true);
    assert_eq!(bridge["Env"], json!(["PROBE_SNAPSHOTS=5", "PROBE_GAP=2"]));
    assert_eq!(bridge["Healthcheck"], json!({"Test":["NONE"]}));
    bridge["HostConfig"]["NetworkMode"] = json!("host");
    bridge["HostConfig"]["CgroupnsMode"] = json!("host");
    bridge["Env"]
        .as_array_mut()
        .unwrap()
        .extend([json!("PROBE_MODE=cgroup"), json!("PROBE_CONTAINER=owner")]);
    assert_eq!(host, bridge);
}
