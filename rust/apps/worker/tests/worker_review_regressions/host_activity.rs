use super::*;

struct Probe {
    mode: &'static str,
    logs: String,
    timeout: bool,
    creates: Vec<Value>,
    removed: usize,
}

async fn fixture() -> (tempfile::TempDir, Arc<WorkerState>, Arc<Mutex<Probe>>) {
    let mut data: Value = serde_json::from_str(&good_probe_json("net:[1]", 42)).unwrap();
    data["attribution"] = json!("cgroup");
    data["summary"]["in"] = json!([["203.0.113.7", 4449, 2]]);
    let probe = Arc::new(Mutex::new(Probe {
        mode: "host",
        logs: data.to_string(),
        timeout: false,
        creates: vec![],
        removed: 0,
    }));
    let inspect = probe.clone();
    let create = probe.clone();
    let wait = probe.clone();
    let logs = probe.clone();
    let remove = probe.clone();
    let app = Router::new()
        .route("/info", get(|| async { Json(json!({"Runtimes": {
            "gpu": {"path":"nvidia-container-runtime"}, "alternate": {"path":"/usr/bin/youki"},
            "my-crun":{"path":"/usr/bin/crun"}, "kata":{"path":"kata-runtime"},
            "runsc":{}, "runsc-hostnet":{"path":"/usr/bin/runsc","runtimeArgs":["--network=host"]}
        }})) }))
        .route("/containers/json", get(|| async { Json(json!([])) }))
        .route("/containers/{name}/json", get(move |AxPath(name): AxPath<String>| {
            let mode = inspect.lock().unwrap().mode;
            async move {
                let row = match name.as_str() {
                    "cashpilot-worker" => json!({"Id":"worker", "Image":"sha256:worker"}),
                    "cashpilot-a" => json!({"Id":"a".repeat(64),"Name":"/cashpilot-a",
                        "HostConfig":{"NetworkMode":mode,"Runtime":"runsc-hostnet"}}),
                    "relay" => json!({"Id":"b".repeat(64),"HostConfig":{"NetworkMode":"container:gateway"}}),
                    "gateway" => json!({"Id":"c".repeat(64),"HostConfig":{"NetworkMode":"host"}}),
                    _ => return (StatusCode::NOT_FOUND, Json(json!({}))),
                };
                (StatusCode::OK, Json(row))
            }
        }))
        .route("/containers/create", post(move |Json(body): Json<Value>| {
            create.lock().unwrap().creates.push(body);
            async { (StatusCode::CREATED, Json(json!({"Id":"probe"}))) }
        }))
        .route("/containers/probe/start", post(|| async { StatusCode::NO_CONTENT }))
        .route("/containers/probe/wait", post(move || {
            let timeout = wait.lock().unwrap().timeout;
            async move {
                if timeout {
                    (StatusCode::GATEWAY_TIMEOUT, Json(json!({"message":"wait timed out"})))
                } else {
                    (StatusCode::OK, Json(json!({"StatusCode":0})))
                }
            }
        }))
        .route("/containers/probe/logs", get(move || {
            let frame = docker_stdout_frame(&logs.lock().unwrap().logs);
            async move { frame }
        }))
        .route("/containers/probe", delete(move || {
            remove.lock().unwrap().removed += 1;
            async { StatusCode::NO_CONTENT }
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut state = make_state(tmp.path(), listener.local_addr().unwrap(), "");
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    state.docker_proxied = false;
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
    let (_tmp, state, _) = fixture().await;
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
