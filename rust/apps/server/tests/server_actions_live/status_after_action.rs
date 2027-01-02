//! What every page reads right after an action, before the worker's next report.

use super::*;

const LISTED: &str = r#"[
    {"slug":"earnfm","name":"cashpilot-earnfm","status":"running","instance":1,"deployed_by":"worker",
     "image":"earnfm/client:1","cpu_percent":1.5,"memory_mb":20.0},
    {"slug":"earnfm","name":"cashpilot-earnfm-2","status":"running","instance":2,"deployed_by":"worker",
     "image":"earnfm/client:1","cpu_percent":1.5,"memory_mb":20.0},
    {"slug":"earnfm","name":"mine","status":"running","deployed_by":"external"}
]"#;

struct Box {
    id: i64,
    worker: Arc<Mutex<FakeWorkerState>>,
}

async fn add_box(env: &TestEnv, name: &str, containers: &str) -> Box {
    let key = runtime_secret("wk", 403);
    let worker = Arc::new(Mutex::new(FakeWorkerState {
        expected_auth: key.clone(),
        ..Default::default()
    }));
    let url = spawn_fake_worker(worker.clone()).await;
    let id = insert_worker(
        &env.store,
        name,
        name,
        &url,
        "online",
        Some(&key),
        containers,
    );
    Box { id, worker }
}

async fn call(env: &TestEnv, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
    let resp = env
        .app
        .clone()
        .oneshot(req(method, path, &env.owner_cookie, body))
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn act(env: &TestEnv, slug: &str, command: &str, query: &str) -> u16 {
    let path = format!("/api/services/{slug}/{command}?{query}");
    call(env, Method::POST, &path, None).await.0
}

fn find(list: &Value, slug: &str) -> Value {
    let rows = list.as_array().unwrap();
    rows.iter()
        .find(|s| s["slug"] == slug)
        .cloned()
        .unwrap_or(Value::Null)
}

/// `box name -> status` of the service's copies, as the dashboard table gets them.
async fn copies(env: &TestEnv, slug: &str) -> Vec<(String, String, String)> {
    let (_, list) = call(env, Method::GET, "/api/services/deployed", None).await;
    let mut out: Vec<_> = find(&list, slug)["instance_details"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let word = |k: &str| d[k].as_str().unwrap_or_default().to_owned();
            (word("node"), word("container_name"), word("status"))
        })
        .collect();
    out.sort();
    out
}

async fn copy(env: &TestEnv, name: &str) -> String {
    let all = copies(env, "earnfm").await;
    let one = all.into_iter().find(|(_, n, _)| n == name);
    one.map(|(_, _, s)| s).unwrap_or_else(|| "gone".into())
}

async fn catalog(env: &TestEnv, slug: &str) -> Value {
    let (_, list) = call(env, Method::GET, "/api/services/available", None).await;
    let (_, one) = call(env, Method::GET, &format!("/api/services/{slug}"), None).await;
    let row = find(&list, slug);
    assert_eq!(row["running"], one["running"], "list and detail differ");
    assert_eq!(row["deployed"], one["deployed"]);
    row
}

#[tokio::test]
async fn a_confirmed_stop_start_and_restart_show_before_the_next_report() {
    let env = setup_server();
    let nas = add_box(&env, "nas", LISTED).await;
    let q = format!("worker_id={}", nas.id);

    assert_eq!(act(&env, "earnfm", "stop", &q).await, 200);
    assert_eq!(copy(&env, "cashpilot-earnfm").await, "exited");
    // Only the copy that was named, never one started outside CashPilot.
    assert_eq!(copy(&env, "cashpilot-earnfm-2").await, "running");
    assert_eq!(copy(&env, "mine").await, "running");

    assert_eq!(
        act(&env, "earnfm", "stop", &format!("{q}&instance=2")).await,
        200
    );
    assert_eq!(copy(&env, "cashpilot-earnfm-2").await, "exited");

    assert_eq!(act(&env, "earnfm", "start", &q).await, 200);
    assert_eq!(copy(&env, "cashpilot-earnfm").await, "running");
    assert_eq!(
        act(&env, "earnfm", "restart", &format!("{q}&instance=2")).await,
        200
    );
    assert_eq!(copy(&env, "cashpilot-earnfm-2").await, "running");
}

#[tokio::test]
async fn an_action_the_worker_refuses_changes_no_state() {
    let env = setup_server();
    let nas = add_box(&env, "nas", LISTED).await;
    let q = format!("worker_id={}", nas.id);
    let refuse = |on: bool| {
        nas.worker.lock().unwrap().fail_status =
            on.then(|| (StatusCode::CONFLICT, json!({"detail":"no"})));
    };
    let before = copies(&env, "earnfm").await;
    refuse(true);
    assert_ne!(act(&env, "earnfm", "stop", &q).await, 200);
    let path = format!("/api/services/earnfm?worker_id={}", nas.id);
    assert_ne!(call(&env, Method::DELETE, &path, None).await.0, 200);
    let deploy = format!("/api/deploy/honeygain?worker_id={}", nas.id);
    let login =
        json!({"env":{"HONEYGAIN_EMAIL":"a@example.com","HONEYGAIN_PASSWORD":runtime_pw()}});
    assert_ne!(call(&env, Method::POST, &deploy, Some(login)).await.0, 200);
    assert_eq!(copies(&env, "earnfm").await, before);
    assert_eq!(copies(&env, "honeygain").await, vec![]);

    refuse(false);
    assert_eq!(act(&env, "earnfm", "stop", &q).await, 200);
    refuse(true);
    assert_ne!(act(&env, "earnfm", "start", &q).await, 200);
    assert_eq!(copy(&env, "cashpilot-earnfm").await, "exited");
}

#[tokio::test]
async fn on_two_boxes_only_the_one_that_confirmed_changes() {
    let env = setup_server();
    let one = r#"[{"slug":"earnfm","name":"cashpilot-earnfm","status":"running","deployed_by":"worker"}]"#;
    let nas = add_box(&env, "nas", one).await;
    let attic = add_box(&env, "attic", one).await;
    attic.worker.lock().unwrap().fail_status =
        Some((StatusCode::INTERNAL_SERVER_ERROR, json!({"detail":"no"})));
    assert_eq!(
        act(&env, "earnfm", "stop", &format!("worker_id={}", nas.id)).await,
        200
    );
    assert_ne!(
        act(&env, "earnfm", "stop", &format!("worker_id={}", attic.id)).await,
        200
    );
    let state: Vec<_> = copies(&env, "earnfm")
        .await
        .into_iter()
        .map(|(node, _, status)| format!("{node} {status}"))
        .collect();
    assert_eq!(state, ["attic running", "nas exited"]);
    assert_eq!(catalog(&env, "earnfm").await["running"], true);
}

#[tokio::test]
async fn a_confirmed_deploy_and_removal_show_before_the_next_report() {
    let env = setup_server();
    let nas = add_box(&env, "nas", "[]").await;
    assert_eq!(catalog(&env, "honeygain").await["deployed"], false);

    let deploy = format!("/api/deploy/honeygain?worker_id={}", nas.id);
    let login =
        json!({"env":{"HONEYGAIN_EMAIL":"a@example.com","HONEYGAIN_PASSWORD":runtime_pw()}});
    let (status, answer) = call(&env, Method::POST, &deploy, Some(login)).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(
        copies(&env, "honeygain").await,
        [("nas".into(), "cashpilot-honeygain".into(), "running".into())]
    );
    let svc = catalog(&env, "honeygain").await;
    assert_eq!(
        (&svc["deployed"], &svc["running"]),
        (&json!(true), &json!(true))
    );

    let gone = format!("/api/services/honeygain?worker_id={}", nas.id);
    assert_eq!(call(&env, Method::DELETE, &gone, None).await.0, 200);
    assert_eq!(copies(&env, "honeygain").await, vec![]);
    let svc = catalog(&env, "honeygain").await;
    assert_eq!(
        (&svc["deployed"], &svc["running"]),
        (&json!(false), &Value::Null)
    );
}

#[tokio::test]
async fn the_catalog_says_running_only_when_a_copy_runs() {
    let env = setup_server();
    let nas = add_box(&env, "nas", "[]").await;
    let report = |column: &str, value: Value| {
        env.store.with_connection(|c| {
            let sql = format!("UPDATE workers SET {column}=?1 WHERE id=?2");
            c.execute(&sql, rusqlite::params![value.to_string(), nas.id])
                .unwrap()
        })
    };
    for (status, running) in [
        ("running", json!(true)),
        ("restarting", json!(false)),
        ("paused", json!(false)),
        ("created", json!(false)),
        ("exited", json!(false)),
        ("dead", json!(false)),
        ("stopped", json!(false)),
        // No state is not a stop: the page keeps the service where it was.
        ("unknown", Value::Null),
        ("", Value::Null),
    ] {
        report("containers", json!([{"slug":"earnfm","status":status}]));
        let svc = catalog(&env, "earnfm").await;
        assert_eq!(svc["running"], running, "{status:?}");
        assert_eq!(svc["deployed"], true, "{status:?} is still installed");
        assert_eq!(svc["node_count"], 1, "{status:?}");
    }
    report(
        "containers",
        json!([{"slug":"earnfm","status":"exited"},{"slug":"earnfm","status":"running","instance":2}]),
    );
    assert_eq!(catalog(&env, "earnfm").await["running"], true);

    // A service that runs only behind a proxy is reported apart.
    report("containers", json!([]));
    for (status, running) in [("running", true), ("exited", false)] {
        report(
            "system_info",
            json!({"proxied":[{"slug":"earnfm","proxy_id":3,"routed":true,"status":status}]}),
        );
        assert_eq!(catalog(&env, "earnfm").await["running"], running);
    }
    assert!(catalog(&env, "honeygain").await.get("running").is_none());

    // Older workers name the service of a routed copy `service`.
    report(
        "system_info",
        json!({"proxied":[{"service":"earnfm","proxy_id":3,"routed":true,"status":"running"}]}),
    );
    assert_eq!(catalog(&env, "earnfm").await["running"], true);
}

#[tokio::test]
async fn an_offline_box_leaves_the_catalog_unsure_unless_a_copy_runs_elsewhere() {
    let env = setup_server();
    let row = |status: &str| json!([{"slug":"earnfm","status":status}]).to_string();
    let nas = add_box(&env, "nas", &row("exited")).await;
    let attic = add_box(&env, "attic", &row("running")).await;
    let set = |id: i64, status: &str, state: &str| {
        env.store.with_connection(|c| {
            let sql = "UPDATE workers SET status=?1, containers=?2 WHERE id=?3";
            c.execute(sql, rusqlite::params![status, row(state), id])
                .unwrap()
        })
    };
    for last in ["running", "exited"] {
        for (here, running) in [("exited", Value::Null), ("running", json!(true))] {
            set(nas.id, "online", here);
            set(attic.id, "offline", last);
            let svc = catalog(&env, "earnfm").await;
            assert_eq!(
                svc["running"], running,
                "{here} here, {last} on the offline box"
            );
            assert!(running == true || svc.get("running").is_none());
        }
    }
    set(attic.id, "online", "exited");
    set(nas.id, "online", "exited");
    assert_eq!(catalog(&env, "earnfm").await["running"], false);
}

#[tokio::test]
async fn a_copy_the_user_stopped_is_told_from_one_that_crashed() {
    let env = setup_server();
    let nas = add_box(&env, "nas", LISTED).await;
    let q = format!("worker_id={}", nas.id);
    let by_user = async || {
        let (_, list) = call(&env, Method::GET, "/api/services/deployed", None).await;
        let svc = find(&list, "earnfm");
        let rows = svc["instance_details"].as_array().unwrap().clone();
        let one = rows
            .iter()
            .find(|d| d["container_name"] == "cashpilot-earnfm");
        one.unwrap()["stopped_by_user"] == true
    };
    let ended = |at: chrono::DateTime<chrono::Utc>| {
        let row = json!([{"slug":"earnfm","name":"cashpilot-earnfm","status":"exited",
            "deployed_by":"worker","exit_code":0,"finished_at":at.to_rfc3339()}]);
        env.store.with_connection(|c| {
            let sql = "UPDATE workers SET containers=?1 WHERE id=?2";
            c.execute(sql, rusqlite::params![row.to_string(), nas.id])
                .unwrap()
        })
    };
    let now = chrono::Utc::now();

    // Nobody pressed Stop, whatever the exit code says: a crash, or the worker's guard.
    ended(now);
    assert!(!by_user().await);

    assert_eq!(act(&env, "earnfm", "stop", &q).await, 200);
    assert!(by_user().await, "right after the Stop");
    ended(now);
    assert!(by_user().await, "with the worker's own report");

    // Started again outside CashPilot, then it crashed.
    ended(now + chrono::TimeDelta::hours(1));
    assert!(!by_user().await);

    // Started again here, then it crashed.
    ended(now);
    assert_eq!(act(&env, "earnfm", "start", &q).await, 200);
    assert!(!by_user().await);
    ended(now);
    assert!(!by_user().await);

    // A Stop the worker refused is no Stop.
    nas.worker.lock().unwrap().fail_status = Some((StatusCode::CONFLICT, json!({"detail":"no"})));
    assert_ne!(act(&env, "earnfm", "stop", &q).await, 200);
    assert!(!by_user().await);
}

#[tokio::test]
async fn a_stop_with_no_known_end_time_is_not_hidden() {
    let env = setup_server();
    let nas = add_box(&env, "nas", LISTED).await;
    let q = format!("worker_id={}", nas.id);
    let marked = async |containers: Value, info: Value| {
        env.store.with_connection(|c| {
            let sql = "UPDATE workers SET containers=?1, system_info=?2 WHERE id=?3";
            let values = rusqlite::params![containers.to_string(), info.to_string(), nas.id];
            c.execute(sql, values).unwrap()
        });
        let (_, list) = call(&env, Method::GET, "/api/services/deployed", None).await;
        let rows = find(&list, "earnfm")["instance_details"].clone();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        rows[0]["stopped_by_user"] == true
    };
    assert_eq!(act(&env, "earnfm", "stop", &q).await, 200);
    let now = chrono::Utc::now().to_rfc3339();
    let ended =
        json!([{"slug":"earnfm","status":"exited","deployed_by":"worker","finished_at":now}]);
    assert!(marked(ended, json!({})).await, "the control");
    let unknown = json!([{"slug":"earnfm","status":"exited","deployed_by":"worker"}]);
    assert!(!marked(unknown, json!({})).await);
    // Started again through its proxy, which records no start, then crashed.
    let routed =
        json!({"proxied":[{"slug":"earnfm","proxy_id":3,"routed":true,"status":"exited"}]});
    assert!(!marked(json!([]), routed).await);
}

#[tokio::test]
async fn a_dead_container_is_never_taken_for_a_stop() {
    let env = setup_server();
    let nas = add_box(&env, "nas", LISTED).await;
    let q = format!("worker_id={}", nas.id);
    assert_eq!(act(&env, "earnfm", "stop", &q).await, 200);
    // Docker's `dead` is a removal that failed.
    let now = chrono::Utc::now().to_rfc3339();
    let row = json!([{"slug":"earnfm","status":"dead","deployed_by":"worker","finished_at":now}]);
    env.store.with_connection(|c| {
        let sql = "UPDATE workers SET containers=?1 WHERE id=?2";
        c.execute(sql, rusqlite::params![row.to_string(), nas.id])
            .unwrap()
    });
    let (_, list) = call(&env, Method::GET, "/api/services/deployed", None).await;
    let detail = &find(&list, "earnfm")["instance_details"][0];
    assert_eq!(detail["status"], "dead");
    assert!(detail.get("stopped_by_user").is_none());
}

/// `(event, detail, worker, copy)` of every action recorded, oldest first; empties the record.
fn recorded(env: &TestEnv) -> Vec<(String, String, Option<i64>, Option<i64>)> {
    env.store.with_connection(|c| {
        let rows = c
            .prepare("SELECT event, detail, worker_id, instance FROM health_events ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        c.execute("DELETE FROM health_events", []).unwrap();
        rows
    })
}

#[tokio::test]
async fn each_action_is_recorded_with_its_box_and_copy() {
    let env = setup_server();
    add_box(&env, "other", "[]").await;
    let nas = add_box(&env, "nas", LISTED).await;
    let on_nas = |event: &str, detail: &str, copy: Option<i64>| {
        vec![(event.to_owned(), detail.to_owned(), Some(nas.id), copy)]
    };
    let command = format!("/api/workers/{}/command", nas.id);

    for event in ["stop", "restart", "start"] {
        let q = format!("worker_id={}&instance=2", nas.id);
        assert_eq!(act(&env, "earnfm", event, &q).await, 200);
        assert_eq!(recorded(&env), on_nas(event, "", Some(2)));

        // The worker's plain route acts on copy 1.
        let body = json!({"command": event, "slug": "earnfm"});
        assert_eq!(call(&env, Method::POST, &command, Some(body)).await.0, 200);
        assert_eq!(recorded(&env), on_nas(event, "", Some(1)));
    }

    // A removal takes every copy with it.
    let path = format!("/api/services/earnfm?worker_id={}", nas.id);
    assert_eq!(call(&env, Method::DELETE, &path, None).await.0, 200);
    assert_eq!(recorded(&env), on_nas("remove", "", None));

    for (copy, spec) in [
        (1, json!({"image": "honeygain/honeygain"})),
        (2, json!({"image": "honeygain/honeygain", "instance": 2})),
    ] {
        let body = json!({"command": "deploy", "slug": "honeygain", "spec": spec});
        let (code, answer) = call(&env, Method::POST, &command, Some(body)).await;
        assert_eq!(code, 200, "{answer}");
        let detail = format!("deployed to worker {}", nas.id);
        assert_eq!(recorded(&env), on_nas("start", &detail, Some(copy)));
    }
}

#[tokio::test]
async fn a_start_the_worker_may_have_done_unanswered_is_recorded() {
    let env = setup_server();
    let nas = add_box(&env, "nas", LISTED).await;
    let q = format!("worker_id={}&instance=2", nas.id);
    // 504: the worker got it and may have done it. 503 never reached it; 409 is a refusal.
    for (answer, commands) in [
        (504, &["start", "restart"][..]),
        (503, &[][..]),
        (409, &[][..]),
    ] {
        let status = StatusCode::from_u16(answer).unwrap();
        nas.worker.lock().unwrap().fail_status = Some((status, json!({"detail": "no"})));
        for event in ["start", "restart", "stop"] {
            assert_eq!(act(&env, "earnfm", event, &q).await, answer);
            let kept: Vec<_> = commands
                .iter()
                .filter(|c| **c == event)
                .map(|c| (c.to_string(), String::new(), Some(nas.id), Some(2)))
                .collect();
            assert_eq!(recorded(&env), kept, "{event} answered {answer}");
        }
    }
}
