//! Live HTTP and scheduler replays of app/main.py with a local worker.
use super::*;
use cashpilot_scheduler::{Job, Outcome};
use cashpilot_server_jobs::{IMPLEMENTED_JOBS, ServerJobs, jobs};
use std::time::Duration;
use tokio::time::timeout;

fn oracle() -> Value {
    serde_json::from_str(include_str!("../fixtures/s7b_oracle.json")).unwrap()
}

async fn call(e: &Env, method: &str, path: &str, body: Option<Value>) -> Value {
    let r = send(&e.app, method, path, Who::Cookie(&e.owner), body).await;
    assert_eq!(r.status, 200, "{path} {}", r.text);
    r.json()
}
async fn put(e: &Env, mode: &str, hour: u8) {
    call(
        e,
        "PUT",
        "/api/image-updates",
        Some(json!({"mode":mode,"hour":hour})),
    )
    .await;
}
async fn bell(e: &Env) -> Vec<Value> {
    call(e, "GET", "/api/collector-alerts", None).await["alerts"]
        .as_array()
        .unwrap()
        .clone()
}
fn config(e: &Env, key: &str) -> Value {
    e.store
        .get_config(key)
        .unwrap()
        .map(|s| serde_json::from_str(&s).unwrap())
        .unwrap_or(Value::Null)
}
fn scheduler(e: &Env) -> ServerJobs {
    let settings = cashpilot_config::ServerSettings::read(&cashpilot_config::Env::from_pairs([(
        "CASHPILOT_DATA_DIR",
        e._dir.path().to_str().unwrap(),
    )]))
    .into_result()
    .unwrap();
    let jobs = ServerJobs::new(
        (*e.store).clone(),
        settings,
        Default::default(),
        Default::default(),
    );
    assert!(jobs.image_tick.set(e.image_tick.clone()).is_ok());
    jobs
}
async fn tick(j: &ServerJobs) {
    assert!(IMPLEMENTED_JOBS.contains(&Job::ImageUpdates));
    assert_eq!(jobs::dispatch(j, Job::ImageUpdates).await, Outcome::Success);
}
async fn until(check: impl Fn() -> bool) {
    timeout(Duration::from_secs(5), async {
        while !check() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}
fn seed(e: &Env) {
    worker(&e.store, "Box", "online", FRESH, "[]", COMPLETE);
    exec(
        &e.store,
        "INSERT INTO image_updates(worker_id,slug,result,new_image,detail) VALUES
    (1,'storj','available','a',''),(1,'storj','rolled_back','b','restored'),
    (1,'demo','failed','c','busy'),(1,'x','restore_failed','',''),
    (1,'free','available','z',''),(1,'gone','updated','d',''),(9,'missing','failed','e','')",
    );
}

#[tokio::test]
async fn bell_rebuild() {
    let e = env();
    seed(&e);
    put(&e, "notify", 4).await;
    assert_eq!(
        count(
            &e.store,
            "SELECT count(*) FROM alerts WHERE kind='image_update'"
        ),
        3
    );
    let rows = bell(&e).await;
    assert_eq!(json!(rows), oracle()["bell"]);
    assert!(rows.iter().any(|v| v["error"] == "On Box: restored"));
    assert!(rows.iter().any(|v| v["category"] == "notice"));
    assert!(
        rows.iter()
            .all(|v| v["focus_id"].is_string() && v.get("focus_target").is_none())
    );
    assert_eq!(
        send(
            &e.app,
            "GET",
            "/api/collector-alerts",
            Who::Cookie(&e.viewer),
            None
        )
        .await
        .json()["alerts"],
        json!([])
    );
    until(|| config(&e, "image_updates_pushed") == json!({"1|storj":2,"1|demo":3,"1|x":4})).await;
    put(&e, "off", 4).await;
    assert!(bell(&e).await.is_empty());
    exec(&e.store, "DELETE FROM alerts");
    put(&e, "auto", 4).await;
    assert_eq!(count(&e.store, "SELECT count(*) FROM alerts"), 0);
    assert_eq!(bell(&e).await, rows);
    exec(&e.store, "ALTER TABLE image_updates RENAME TO broken");
    put(&e, "off", 5).await;
    assert_eq!(bell(&e).await, rows);
    exec(&e.store, "ALTER TABLE broken RENAME TO image_updates");
    tick(&scheduler(&e)).await;
    assert!(bell(&e).await.is_empty());
}

#[tokio::test]
async fn push_retry() {
    // Isolate the real notification environment from every other test. Drop
    // the first request before any response, then accept only its retry.
    if std::env::var_os("S7B_WEBHOOK_CHILD").is_none() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let receiver = std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Read, Write};
            let mut seen = Vec::new();
            for attempt in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut size = 0;
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                        size = n.trim().parse().unwrap();
                    }
                }
                let mut data = vec![0; size];
                reader.read_exact(&mut data).unwrap();
                let v: Value = serde_json::from_slice(&data).unwrap();
                seen.push(json!([v["subject"], v["title"], v["message"]]));
                if attempt == 1 {
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                        .unwrap();
                }
            }
            seen
        });
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "s7b::push_retry", "--nocapture"])
            .env("S7B_WEBHOOK_CHILD", "1")
            .env("CASHPILOT_WEBHOOK_URL", url)
            .env_remove("CASHPILOT_NTFY_URL")
            .env_remove("CASHPILOT_TELEGRAM_BOT_TOKEN")
            .status()
            .unwrap();
        assert!(result.success());
        assert_eq!(json!(receiver.join().unwrap()), oracle()["retry"]);
        return;
    }
    let e = env();
    seed(&e);
    exec(&e.store, "DELETE FROM image_updates WHERE id!=3");
    put(&e, "notify", 23).await;
    assert_eq!(count(&e.store, "SELECT count(*) FROM alerts"), 1);
    until(|| count(&e.store, "SELECT count(*) FROM alerts") == 0).await;
    assert!(config(&e, "image_updates_pushed")["1|demo"].is_null());
    tick(&scheduler(&e)).await;
    until(|| config(&e, "image_updates_pushed")["1|demo"] == 3).await;
    assert_eq!(count(&e.store, "SELECT count(*) FROM alerts"), 1);
}

#[tokio::test]
async fn daily_hour_and_stamp() {
    let e = env();
    let j = scheduler(&e);
    exec(
        &e.store,
        "INSERT OR REPLACE INTO user_preferences(user_id,timezone) VALUES(1,'Asia/Tokyo')",
    );
    put(&e, "notify", 22).await;
    tick(&j).await;
    assert!(config(&e, "image_updates")["last_run"].is_null());
    put(&e, "off", 21).await;
    tick(&j).await;
    assert!(config(&e, "image_updates")["last_run"].is_null());
    call(
        &e,
        "PUT",
        "/api/image-updates",
        Some(json!({"mode":"off","hour":21,"workers":{"1":"auto"}})),
    )
    .await;
    exec(&e.store, "ALTER TABLE workers RENAME TO broken");
    assert_eq!(jobs::dispatch(&j, Job::ImageUpdates).await, Outcome::Failed);
    assert!(config(&e, "image_updates")["last_run"].is_null());
    exec(&e.store, "ALTER TABLE broken RENAME TO workers");
    tick(&j).await;
    assert_eq!(config(&e, "image_updates")["last_run"], oracle()["stamp"]);
    exec(&e.store, "ALTER TABLE workers RENAME TO broken");
    tick(&j).await;
}

async fn local_worker(e: &Env) -> Arc<tokio::sync::Notify> {
    use axum::{Json, body::Bytes, http::Uri};
    // Select a local interface without transmitting a datagram. Worker URLs reject loopback.
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("192.0.2.1:9").unwrap();
    let listener = tokio::net::TcpListener::bind((socket.local_addr().unwrap().ip(), 0))
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = release.clone();
    let stub=Router::new().fallback(move |uri:Uri,bytes:Bytes|{
        let gate=gate.clone();
        async move{
            if uri.path().ends_with("image-check"){
                gate.notified().await;
                return (StatusCode::OK,Json(json!({"latest":{"id":"new","digest":"new-digest"},"ref":"honeygain/honeygain:0.9.0@sha256:159d120caac9f482074d3e8d82d4cc247cd07e65af37bcc8e6b89c60674d5ed4","floating":true,"containers":[{"image_id":"old","digest":"old-digest","container_id":"a".repeat(64),"status":"running"}]})))
            }
            assert!(uri.path().ends_with("deploy-checked"));
            if bytes.is_empty(){return (StatusCode::OK,Json(json!({"expected_container":"none"})))}
            let body:Value=serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["expect_image"],"new");
            assert_eq!(body["settle_seconds"],120);
            (StatusCode::CONFLICT,Json(json!({"detail":{"error":"image_update_rolled_back","message":"old container restored"}})))
        }
    });
    tokio::spawn(async move { axum::serve(listener, stub).await.unwrap() });
    worker(&e.store,"Box","online",FRESH,&json!([{"slug":"honeygain","deployed_by":"worker","container_id":"a".repeat(12),"shape":{}}]).to_string(),r#"{"features":["image_updates"]}"#);
    let enc=e.store.fernet().encrypt_value(&json!({"env":{"HONEYGAIN_EMAIL":"owner@example.org","HONEYGAIN_PASSWORD":"fixture".repeat(4)}}).to_string()).unwrap();
    let key = e
        .store
        .fernet()
        .encrypt_value(&"fixture".repeat(8))
        .unwrap();
    e.store.with_connection(|c| {
        c.execute("UPDATE workers SET url=?,api_key_enc=?", [url, key])
            .unwrap();
        c.execute(
            "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'honeygain',?)",
            [enc],
        )
        .unwrap();
    });
    release
}
#[tokio::test]
async fn run_lock() {
    let e = env();
    let gate = local_worker(&e).await;
    put(&e, "notify", 1).await;
    let path = "/api/image-updates/run";
    assert_eq!(call(&e, "POST", path, None).await, oracle()["started"]);
    assert_eq!(
        call(&e, "GET", "/api/image-updates", None).await["running"],
        true
    );
    let busy = send(&e.app, "POST", path, Who::Cookie(&e.owner), None).await;
    assert_eq!(busy.status, 409);
    assert_eq!(busy.json(), oracle()["conflict"]);
    let j = scheduler(&e);
    tick(&j).await;
    gate.notify_one();
    until(|| {
        count(
            &e.store,
            "SELECT count(*) FROM image_updates WHERE result='available'",
        ) == 1
    })
    .await;
    assert!(config(&e, "image_updates")["last_run"].is_null());
    timeout(Duration::from_secs(5), async {
        while call(&e, "GET", "/api/image-updates", None).await["running"] == true {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(bell(&e).await[0]["category"], "notice");
}
#[tokio::test]
async fn auto_retry_unsaved() {
    let e = env();
    let gate = local_worker(&e).await;
    put(&e, "auto", 1).await;
    exec(
        &e.store,
        "CREATE TRIGGER refuse BEFORE INSERT ON image_updates BEGIN SELECT RAISE(ABORT,'full'); END;",
    );
    let j = scheduler(&e);
    gate.notify_one();
    tick(&j).await;
    assert_eq!(count(&e.store, "SELECT count(*) FROM image_updates"), 0);
    put(&e, "off", 1).await;
    exec(&e.store, "DROP TRIGGER refuse");
    tick(&j).await;
    assert_eq!(
        count(
            &e.store,
            "SELECT count(*) FROM image_updates WHERE result='rolled_back' AND new_image='new'"
        ),
        1
    );
    assert!(bell(&e).await.is_empty());
    put(&e, "auto", 1).await;
    assert_eq!(bell(&e).await.len(), 1);
}
#[tokio::test]
async fn activity_round() {
    let e = env();
    let summary = "/api/activity/summary";
    let settings = "/api/activity/settings";
    e.store
        .set_config("worker_box-id_activity", "true")
        .unwrap();
    let mut key = FLEET_KEY.to_owned();
    for (i, path) in ["/api/activity/delete", settings].into_iter().enumerate() {
        let window = json!({
            "v":1,"worker_status":"busy","window_end":now().timestamp()+5,"leftover_probes":["one"],
            "samples":[{"container":"demo","status":"ok","opens":3,
                "out":[["tcp","192.0.2.1",443,"public",2,{}]]}]
        });
        let report = json!({"name":"Box","client_id":"box-id","url":"http://10.0.0.2:8081",
            "system_info":{"features":["activity"]},"containers":[],"activity":window});
        let result = send(
            &e.app,
            "POST",
            "/api/workers/heartbeat",
            Who::Bearer(&key),
            Some(report),
        )
        .await;
        assert_eq!(result.status, 200, "{}", result.text);
        if let Some(k) = result.json()["worker_key"].as_str() {
            key = k.to_owned()
        }
        let before = call(&e, "GET", summary, None).await;
        assert_eq!(before["workers"][0]["round"], oracle()["rounds"][i][1]);
        assert_eq!(result.json()["activity"]["stored"], true);
        assert_eq!(before["workers"][0]["last_window"], now().timestamp());
        assert_eq!(count(&e.store, "SELECT COUNT(*) FROM activity_dest_raw"), 1);
        if i == 0 {
            exec(
                &e.store,
                "CREATE TRIGGER refuse BEFORE DELETE ON activity_samples BEGIN SELECT RAISE(ABORT,'busy'); END",
            );
            assert_eq!(
                send(
                    &e.app,
                    "POST",
                    path,
                    Who::Cookie(&e.owner),
                    Some(json!({"worker_id":1}))
                )
                .await
                .status,
                500
            );
            assert_eq!(
                call(&e, "GET", summary, None).await["workers"][0]["round"],
                before["workers"][0]["round"]
            );
            exec(&e.store, "DROP TRIGGER refuse");
        }
        call(
            &e,
            "POST",
            path,
            Some(json!({"worker_id":1,"enabled":false})),
        )
        .await;
        assert!(call(&e, "GET", summary, None).await["workers"][0]["round"].is_null());
        assert_eq!(count(&e.store, "SELECT count(*) FROM activity_dest_raw"), 0);
        assert_eq!(
            count(&e.store, "SELECT count(*) FROM activity_samples"),
            i as i64
        );
    }
    exec(&e.store, "ALTER TABLE activity_samples RENAME TO broken");
    assert_eq!(
        send(&e.app, "GET", summary, Who::Cookie(&e.owner), None)
            .await
            .status,
        500
    );
}

#[tokio::test]
async fn daily_notify_and_retry_stamp() {
    let e = env();
    let worker = local_worker(&e).await;
    let j = scheduler(&e);
    put(&e, "notify", 0).await;
    // A checked tag was held. Seeing it answers the original entry even
    // if persisting the day and rebuilding the bell both fail this time.
    exec(&e.store,"INSERT INTO image_updates(worker_id,slug,result,new_image) VALUES(1,'honeygain','rolled_back','new');
        CREATE TRIGGER refuse_stamp BEFORE UPDATE ON config WHEN NEW.key='image_updates' BEGIN SELECT RAISE(ABORT,'full'); END;
        ALTER TABLE custom_services RENAME TO broken;");
    worker.notify_one();
    assert!(IMPLEMENTED_JOBS.contains(&Job::ImageUpdates));
    assert_eq!(jobs::dispatch(&j, Job::ImageUpdates).await, Outcome::Failed);
    assert!(config(&e, "image_updates")["last_run"].is_null());
    exec(
        &e.store,
        "DROP TRIGGER refuse_stamp; ALTER TABLE broken RENAME TO custom_services",
    );
    put(&e, "off", 0).await;
    assert_eq!(
        config(&e, "image_updates_cleared"),
        oracle()["retry_stamp_cleared"]
    );
    assert!(bell(&e).await.is_empty());
    exec(&e.store, "UPDATE image_updates SET new_image='older'");
    call(
        &e,
        "PUT",
        "/api/image-updates",
        Some(json!({"mode":"off","hour":0,"services":{"honeygain":"notify"}})),
    )
    .await;
    worker.notify_one();
    tick(&j).await;
    assert_eq!(config(&e, "image_updates")["last_run"], oracle()["stamp"]);
    assert_eq!(
        count(
            &e.store,
            "SELECT count(*) FROM image_updates WHERE result='available' AND new_image='new'"
        ),
        1
    );
    assert_eq!(bell(&e).await[0]["category"], "notice");
    assert_eq!(config(&e, "image_updates_cleared"), json!({}));
}
