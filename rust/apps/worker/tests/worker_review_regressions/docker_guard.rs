//! Drive the real guard loop. Observe the Docker requests that distinguish its
//! startup work from its periodic passes, including the detached tunnel task.
use super::*;
use axum::extract::State;
use tokio::sync::mpsc;

#[derive(Clone)]
struct Docker {
    worker: Arc<WorkerState>,
    events: mpsc::UnboundedSender<&'static str>,
    failed_pings: Arc<AtomicUsize>,
}

impl Docker {
    fn event(&self, name: &'static str) {
        // A ping during reconcile says it started. The completion counter says
        // when the guard may release held earners or retry failed starts.
        if matches!(name, "guard" | "retry" | "start" | "inventory")
            && *self.worker.fence.reconcile_done.borrow() == 0
        {
            self.events.send("before fence completion").unwrap();
        }
        self.events.send(name).unwrap();
    }

    fn egress(&self) -> bool {
        self.worker.fence.egress_ip.lock().unwrap().as_deref() == Some("8.8.4.4")
    }
}

async fn ping(State(d): State<Docker>) -> StatusCode {
    if d.failed_pings
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
    {
        d.event("down");
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    if d.worker.fence.reconcile_state.load(Ordering::Acquire)
        != cashpilot_worker::lan_fence::RECONCILE_IDLE
    {
        d.event(if d.egress() {
            "fence"
        } else {
            "fence without egress"
        });
    } else if !d.worker.fence.guard_running.load(Ordering::Acquire) {
        d.event("up");
    }
    StatusCode::OK
}

async fn list(State(d): State<Docker>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let filters = q.get("filters").map(String::as_str).unwrap_or_default();
    if filters.contains("paused") {
        d.event(if d.egress() { "hold" } else { "initial hold" });
    } else if filters.contains("exited") {
        d.event("retry");
        if !d.worker.proxied_only {
            return Json(json!([{"Id":"failed"}]));
        }
    } else if filters.contains("cashpilot.service=proxy-test") {
        d.event("sweep");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        return Json(json!([
            {"Id":"fresh","Names":["/fresh"],"Created":now - 1},
            {"Id":"old","Names":["/old"],"Created":now - 3600}
        ]));
    } else if filters.is_empty() {
        // recover_moves and replace_restarting_tunnels each list all containers,
        // on opposite sides of the test-tunnel sweep.
        d.event("inventory");
    } else if filters.contains("cashpilot.managed")
        && !filters.contains("cashpilot.role")
        && d.worker.fence.guard_running.load(Ordering::Acquire)
    {
        d.event("guard");
    }
    Json(json!([]))
}

async fn failed_earner() -> Json<Value> {
    Json(json!({
        "Id":"failed", "Name":"/cashpilot-honeygain",
        "State":{"Status":"exited","Error":"start failed"},
        "HostConfig":{"NetworkMode":"bridge","RestartPolicy":{"Name":"unless-stopped"}},
        "Config":{"Labels":{"cashpilot.managed":"true","cashpilot.service":"honeygain","cashpilot.instance":"1"}}
    }))
}

async fn exercise(initial: bool, proxied: bool, failures: usize) -> Vec<&'static str> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut worker = make_state(dir.path(), listener.local_addr().unwrap(), "");
    worker.proxied_only = proxied;
    // Put the process start between the two test tunnels without a wall-clock wait.
    worker.proxied.started_at = Instant::now() - Duration::from_secs(10);
    worker.isolation_env = "off".into();
    worker.egress_detect_off = false;
    worker.egress_ip_override = Some("8.8.4.4".into());
    worker.egress_ip_url = Some("http://127.0.0.1:1".into());
    let worker = Arc::new(worker);
    worker.startup.begin();
    let (events, mut rx) = mpsc::unbounded_channel();
    let app = Router::new()
        .route("/_ping", get(ping))
        .route("/networks", get(|| async { Json(json!([])) }))
        .route("/containers/json", get(list))
        .route("/containers/failed/json", get(failed_earner))
        .route("/containers/cashpilot-honeygain/json", get(failed_earner))
        .route(
            "/containers/failed/start",
            post(|State(d): State<Docker>| async move {
                d.event("start");
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/containers/old",
            delete(|State(d): State<Docker>| async move {
                d.event("removed old tunnel");
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/containers/fresh",
            delete(|State(d): State<Docker>| async move {
                d.event("removed fresh tunnel");
                StatusCode::NO_CONTENT
            }),
        )
        .with_state(Docker {
            worker: worker.clone(),
            events,
            failed_pings: Arc::new(AtomicUsize::new(failures)),
        });
    let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let task = tokio::spawn(loops::run_docker_guard_loop(
        worker.clone(),
        Duration::from_millis(20),
        initial,
    ));
    let mut seen = Vec::new();
    let until = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let event = tokio::time::timeout_at(until, rx.recv())
            .await
            .unwrap_or_else(|_| panic!("guard stalled: {seen:?}"))
            .unwrap();
        seen.push(event);
        if failures == usize::MAX {
            if seen.iter().filter(|&&e| e == "down").count() == 5 {
                break;
            }
        } else if seen.iter().filter(|&&e| e == "retry").count() >= 3
            && seen.iter().filter(|&&e| e == "inventory").count() >= 2
        {
            break;
        }
    }
    worker.request_shutdown();
    tokio::time::timeout_at(until, task).await.unwrap().unwrap();
    worker.drain_background_rounds(until).await;
    while let Ok(event) = rx.try_recv() {
        seen.push(event);
    }
    mock.abort();
    seen
}

#[tokio::test]
async fn docker_outage_only_polls_after_one_proxied_hold() {
    for proxied in [false, true] {
        let mut expected = vec!["down"; 5];
        if proxied {
            expected.insert(1, "initial hold");
        }
        assert_eq!(exercise(false, proxied, usize::MAX).await, expected);
    }
}

#[tokio::test]
async fn docker_recovery_runs_startup_once_then_repeats_guard_and_hold() {
    for (initial, proxied) in [(false, true), (false, false), (true, true), (true, false)] {
        let seen = exercise(initial, proxied, if initial { 0 } else { 3 }).await;
        let mut startup = Vec::new();
        if !initial {
            startup.push("down");
            if proxied {
                startup.push("initial hold");
            }
            startup.extend(["down", "down", "up"]);
        }
        if proxied {
            startup.push("initial hold");
        }
        startup.extend(["fence", "guard"]);
        if proxied {
            startup.push("hold");
        }
        startup.push("retry");
        if !proxied {
            startup.push("start");
        }
        assert!(!seen.contains(&"before fence completion"), "{seen:?}");
        assert!(!seen.contains(&"removed fresh tunnel"), "{seen:?}");
        assert!(seen.starts_with(&startup), "{seen:?}");
        // The detached resumption can overlap a later periodic pass.
        let (tunnels, passes): (Vec<_>, Vec<_>) = seen[startup.len()..]
            .iter()
            .copied()
            .partition(|e| matches!(*e, "inventory" | "sweep" | "removed old tunnel"));
        assert_eq!(
            tunnels,
            ["inventory", "sweep", "removed old tunnel", "inventory"]
        );
        let cycle: &[&str] = if proxied {
            &["guard", "hold", "retry"]
        } else {
            &["guard", "retry"]
        };
        assert!(passes.len() >= 2 * cycle.len(), "{passes:?}");
        assert!(
            passes.iter().eq(cycle.iter().cycle().take(passes.len())),
            "{passes:?}"
        );
    }
}
