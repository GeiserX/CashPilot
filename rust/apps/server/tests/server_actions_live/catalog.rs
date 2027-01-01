use super::{live_helpers::call, *};
use cashpilot_deployment_api::drift::shlex_split;

async fn worker(env: &TestEnv, info: Value) -> Arc<Mutex<FakeWorkerState>> {
    let state = Arc::new(Mutex::new(FakeWorkerState::default()));
    let url = spawn_fake_worker(state.clone()).await;
    insert_worker(
        &env.store,
        "box-id",
        "Box",
        &url,
        "online",
        Some(&runtime_secret("wk", 88)),
        "[]",
    );
    env.store.with_connection(|c| {
        c.execute("UPDATE workers SET system_info=?", [info.to_string()])
            .unwrap()
    });
    state
}

#[tokio::test]
async fn earnapp_trims_a_pasted_id_and_rejects_wrong_ids_before_deploy() {
    let good = format!("sdk-node-{}", "0123456789abcdef".repeat(2));
    let env = setup_server();
    let state = worker(&env, json!({})).await;
    for uuid in [
        good.replace("abcdef", "ABCDEF"),
        good[..good.len() - 1].to_owned(),
        format!("{good}0"),
        good[9..].to_owned(),
        "my-earnapp-node".to_owned(),
    ] {
        let (code, body) = call(
            &env,
            Method::POST,
            "/api/deploy/earnapp",
            json!({"env":{"EARNAPP_UUID":uuid}}),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(body["detail"].as_str().unwrap().contains("Node UUID"));
        assert!(state.lock().unwrap().last_body.is_none());
    }
    let (code, _) = call(
        &env,
        Method::POST,
        "/api/deploy/earnapp",
        json!({"env":{"EARNAPP_UUID":format!(" {good}\n")}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        state.lock().unwrap().last_body.as_ref().unwrap()["env"]["EARNAPP_UUID"],
        good
    );
}

#[tokio::test]
async fn pool_login_is_one_argument_and_invalid_fields_never_reach_the_worker() {
    let catalog =
        cashpilot_catalog::Catalog::load(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../services"))
            .unwrap();
    for slug in [
        "kryptex-pearl",
        "kryptex-quantus",
        "kryptex-ravencoin",
        "kryptex-ergo",
        "kryptex-xelis",
        "kryptex-quai",
    ] {
        let d = &catalog.get(slug).unwrap().data()["docker"];
        let env = setup_server();
        let state = worker(
            &env,
            json!({"gpu_grants":{(slug):{"vendor":"nvidia","count":1,"rocm":false}}}),
        )
        .await;
        let path = format!("/api/deploy/{slug}");
        let (key, account) = if slug == "kryptex-quai" {
            ("WALLET", format!("0x003a{}", "ab".repeat(18)))
        } else {
            ("KRYPTEX_EMAIL", "miner+rig@example.com".to_owned())
        };
        for bad in [
            json!({}),
            json!({(key):format!("{account}/rig"),"WORKER_NAME":"rig"}),
            json!({(key):account,"WORKER_NAME":"rig --url elsewhere"}),
        ] {
            let (code, body) = call(&env, Method::POST, &path, json!({"env":bad})).await;
            assert_eq!(code, StatusCode::BAD_REQUEST, "{slug}");
            let label = if bad.get(key).is_none() {
                "Missing required fields"
            } else if bad["WORKER_NAME"] == "rig" {
                if key == "WALLET" {
                    "Quai address"
                } else {
                    "Kryptex account email"
                }
            } else {
                "Worker name"
            };
            assert!(
                body["detail"].as_str().unwrap().contains(label),
                "{slug} {label}"
            );
            assert!(state.lock().unwrap().last_body.is_none(), "{slug}");
        }
        let (code, _) = call(
            &env,
            Method::POST,
            &path,
            json!({"env":{(key):account,"WORKER_NAME":"rig-2"}}),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{slug}");
        let guard = state.lock().unwrap();
        let sent = guard.last_body.as_ref().unwrap();
        assert_eq!(sent["image"], d["image"], "{slug}");
        let login = format!("{account}/rig-2");
        let cmd = shlex_split(sent["command"].as_str().unwrap()).unwrap();
        let template = d["command"]
            .as_str()
            .unwrap()
            .replace(&format!("${{{key}}}"), &account)
            .replace("${WORKER_NAME}", "rig-2");
        assert_eq!(cmd, shlex_split(&template).unwrap(), "{slug}");
        assert_eq!(cmd.iter().filter(|v| **v == login).count(), 1, "{slug}");
    }
}

async fn get(env: &TestEnv, path: &str) -> Value {
    let (code, response) = call(env, Method::GET, path, Value::Null).await;
    assert_eq!(code, StatusCode::OK, "{path}");
    response
}
#[tokio::test]
async fn list_and_details_agree_on_udp_and_exclude_dropped_links() {
    let env = setup_server();
    let available = get(&env, "/api/services/available").await;
    let rows = available.as_array().unwrap();
    for (slug, udp) in [("mysterium", true), ("honeygain", false)] {
        let card = rows.iter().find(|s| s["slug"] == slug).unwrap();
        let detail = get(&env, &format!("/api/services/{slug}")).await;
        assert_eq!(card["route_udp"], udp, "{slug}");
        assert_eq!(detail["route_udp"], udp, "{slug}");
    }
    let compose = get(&env, "/api/compose").await;
    for (slug, domain) in [("noderr", "noderr.xyz"), ("nodepay", "nodepay.ai")] {
        assert!(!rows.iter().any(|s| s["slug"] == slug), "{slug}");
        assert!(!compose.as_str().unwrap().contains(slug), "{slug}");
        let detail = get(&env, &format!("/api/services/{slug}")).await;
        assert!(!detail.to_string().contains(domain), "{slug}");
        assert_eq!(
            call(
                &env,
                Method::POST,
                &format!("/api/deploy/{slug}"),
                json!({"env":{}})
            )
            .await
            .0,
            StatusCode::GONE,
            "{slug}"
        );
    }
}

#[tokio::test]
async fn removing_the_noderr_tracking_row_keeps_history() {
    let env = setup_server();
    let _state = worker(&env, json!({"os":"Android","device_type":"android"})).await;
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET apps=?",
            [json!([{"slug":"noderr","running":true}]).to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployments(slug,container_id,status) VALUES ('noderr','','external')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO earnings(platform,balance,currency,date,source,account_id)
             VALUES ('noderr',1.5,'USD',date('now'),'server','')",
            [],
        )
        .unwrap();
    });
    for expected in ["running", "external"] {
        let deployed = get(&env, "/api/services/deployed").await;
        let row = deployed
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["slug"] == "noderr")
            .unwrap();
        assert_eq!(row["name"], "Noderr Micronodes");
        assert_eq!(row["balance"], 1.5);
        assert_eq!(row["container_status"], expected);
        assert!(!row.to_string().contains("noderr.xyz"));
        if expected == "running" {
            env.store
                .with_connection(|c| c.execute("DELETE FROM workers", []).unwrap());
        }
    }
    assert_eq!(
        call(&env, Method::DELETE, "/api/deployments/noderr", Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    assert!(
        !get(&env, "/api/services/deployed")
            .await
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["slug"] == "noderr")
    );
    assert!(
        get(&env, "/api/earnings")
            .await
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["platform"] == "noderr" && s["balance"] == 1.5)
    );
}

#[tokio::test]
async fn anyone_relay_command_reaches_the_fingerprint_field() {
    let env = setup_server();
    let meta = get(&env, "/api/collectors/meta").await;
    let row = meta
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["slug"] == "anyone-protocol")
        .unwrap();
    assert_eq!(row["fields"].as_array().unwrap().len(), 1);
    assert_eq!(row["fields"][0]["key"], "anyone-protocol_fingerprints");
    assert!(
        row["hint"]
            .as_str()
            .unwrap()
            .contains("cat /var/lib/anon/fingerprint")
    );
}

#[tokio::test]
async fn gpu_power_uses_entered_watts_but_mixed_cpu_readings_have_no_price() {
    let env = setup_server();
    for (key, value) in [
        ("power_price_per_kwh", "0.20"),
        ("power_currency", "USD"),
        ("power_device_kryptex-pearl_watts", "200"),
    ] {
        env.store.set_config(key, value).unwrap();
    }
    let add = |id: &str, slug: &str, cpu: Value| {
        let containers = json!([{"slug":slug,"status":"running","cpu_percent":cpu}]);
        insert_worker(
            &env.store,
            id,
            id,
            "",
            "online",
            None,
            &containers.to_string(),
        );
    };
    let path = "/api/earnings/net?days=30";
    for cpu in [Value::Null, json!(3)] {
        add("rig", "kryptex-pearl", cpu);
        let result = get(&env, path).await;
        let row = &result["services"][0];
        assert_eq!(row["platform"], "kryptex-pearl");
        assert_eq!(row["watts"], 200.0);
        assert_eq!(row["watts_source"], "entered");
        assert_eq!(row["cost"], 28.8);
        assert_eq!(result["cost_known"], true);
        env.store
            .with_connection(|c| c.execute("DELETE FROM workers", []).unwrap());
    }
    env.store
        .set_config("worker_rig_unmetered", "true")
        .unwrap();
    add("rig", "xmrig", json!(100));
    add("home", "xmrig", Value::Null);
    let result = get(&env, path).await;
    assert_eq!(result["cost_known"], false);
    assert!(
        result["cost_unavailable_reason"]
            .as_str()
            .unwrap()
            .contains("no CPU reading")
    );
}

#[tokio::test]
async fn pawns_ip_refusal_shows_a_hint_until_sharing_resumes() {
    use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
    use cashpilot_config::{Env, ServerSettings};
    use cashpilot_scheduler::Outcome;
    use cashpilot_server_jobs::{
        ServerJobs, WorkerCaller, WorkerJsonFuture, WorkerRestartFuture,
        jobs::windowed_signals::run_windowed_signals,
    };

    struct Logs(Mutex<String>);
    impl WorkerCaller for Logs {
        fn get_json(
            &self,
            _: i64,
            path: String,
            _: Vec<(String, String)>,
            _: std::time::Duration,
        ) -> WorkerJsonFuture {
            assert_eq!(path, "/api/containers/iproyal/logs");
            let logs = self.0.lock().unwrap().clone();
            Box::pin(async move { Ok(json!({"filtered":true,"logs":logs})) })
        }

        fn restart_copy(&self, _: i64, _: String, _: i64, _: Option<i64>) -> WorkerRestartFuture {
            panic!("an IP conflict does not call for a restart")
        }
    }

    let mut env = setup_server();
    let config = Env::from_pairs([("CASHPILOT_DATA_DIR", env._dir.path().to_str().unwrap())]);
    let jobs = ServerJobs::new(
        env.store.as_ref().clone(),
        ServerSettings::read(&config).into_result().unwrap(),
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    let logs = Arc::new(Logs(Mutex::new(String::new())));
    assert!(jobs.worker_caller.set(logs.clone()).is_ok());
    env.app = env.app.layer(axum::Extension(jobs.fleet.clone()));
    let containers = json!([{"slug":"iproyal","name":"cashpilot-iproyal","instance":1,"status":"running","deployed_by":"direct"}]);
    let id = insert_worker(
        &env.store,
        "worker",
        "Box",
        "",
        "online",
        Some(&runtime_secret("wk", 88)),
        &containers.to_string(),
    );
    let blocked = "{\"name\":\"not_running\",\"error\":\"ip_used\"}\n".repeat(24);
    let sharing = format!("{blocked}{{\"name\":\"running\"}}");
    for (lines, expected) in [
        (&blocked[..], true),
        (&sharing, false),
        (&blocked, true),
        ("", false),
    ] {
        *logs.0.lock().unwrap() = lines.to_owned();
        assert_eq!(run_windowed_signals(&jobs).await, Outcome::Success);
        let hints = jobs.fleet.windowed_hints_for("iproyal", id, 1);
        assert_eq!(hints.len(), usize::from(expected));
        if expected {
            assert!(hints[0].contains("another live device on this IP address"));
        }
        let rows = get(&env, "/api/services/deployed").await;
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["slug"] == "iproyal")
            .unwrap();
        assert_eq!(row["container_status"], "running");
        assert_eq!(row["account_disabled"], false);
        assert_eq!(row["instance_details"][0]["hints"], json!(hints));
    }
}
