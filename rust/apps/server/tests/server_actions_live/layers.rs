use super::live_helpers::call;
use super::*;

const KEY: &str = "worker_c7_runtime_choice";

fn fixture(containers: Value) -> (TestEnv, String) {
    let env = setup_server();
    let id = insert_worker(
        &env.store,
        "c7",
        "Box",
        "http://127.0.0.1:1",
        "online",
        None,
        &containers.to_string(),
    );
    (env, format!("/api/workers/{id}/runtime-choice"))
}

fn report(env: &TestEnv, runtimes: Value, pins: Value, isolation: Value) {
    let info = json!({"os":"Linux","features":["runtime_choice"],"isolation":isolation,
        "layers":{"runtimes":runtimes,"pins":pins}});
    let n = env
        .store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET system_info=?1 WHERE client_id='c7'",
                [info.to_string()],
            )
        })
        .unwrap();
    assert_eq!(n, 1);
}

fn installed(raw: bool) -> Value {
    json!([{"name":"runsc-hostnet","gvisor":true,"hostnet":true,"net_raw":raw}])
}

fn choices(env: &TestEnv) -> Value {
    serde_json::from_str(&env.store.get_config(KEY).unwrap().unwrap()).unwrap()
}

#[tokio::test]
async fn runtime_choice_returns_the_lock_reason_without_saving() {
    let (env, path) = fixture(json!([]));
    for (slug, runtimes, pins, expected) in [
        (
            Some("mysterium"),
            installed(true),
            json!({}),
            "kernel WireGuard",
        ),
        (
            Some("honeygain"),
            installed(true),
            json!({"overrides":{"honeygain":"runsc-hostnet"}}),
            "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES",
        ),
        (
            None,
            installed(true),
            json!({"default":"runc"}),
            "CASHPILOT_CONTAINER_RUNTIME",
        ),
        (Some("bitping"), installed(false), json!({}), "--net-raw"),
        (Some("honeygain"), json!([]), json!({}), "Install gVisor"),
    ] {
        report(&env, runtimes, pins, json!({}));
        let (code, body) = call(
            &env,
            Method::POST,
            &path,
            json!({"slug":slug,"choice":"gvisor"}),
        )
        .await;
        assert_eq!(code, 409, "{slug:?} {body}");
        let why = body["detail"].as_str().unwrap();
        assert!(why.contains(expected), "{why}");
        if expected.ends_with("OVERRIDES") {
            assert!(why.contains("honeygain=runsc-hostnet"));
        }
        assert!(env.store.get_config(KEY).unwrap().is_none());
    }
    // Reverting to runc is possible even on the worker without gVisor.
    assert_eq!(
        call(
            &env,
            Method::POST,
            &path,
            json!({"slug":"honeygain","choice":"runc"})
        )
        .await
        .0,
        200
    );
    report(&env, installed(true), json!({}), json!({}));
    assert_eq!(
        call(
            &env,
            Method::POST,
            &path,
            json!({"slug":"bitping","choice":"gvisor"})
        )
        .await
        .0,
        200
    );
    assert_eq!(
        choices(&env)["earners"],
        json!({"honeygain":"runc","bitping":"gvisor"})
    );
}

#[tokio::test]
async fn worker_default_records_existing_managed_earners_once() {
    let (env, path) = fixture(json!([
        {"slug":"honeygain","runtime":"runc"},{"slug":"earnapp"},
        {"slug":"bitping","runtime":"runsc-hostnet"},{"slug":"mysterium","runtime":"runc","deployed_by":"external"}
    ]));
    report(&env, installed(true), json!({}), json!({}));
    for default in ["gvisor", "runc"] {
        let (code, body) = call(&env, Method::POST, &path, json!({"choice":default})).await;
        assert_eq!(code, 200, "{body}");
        assert_eq!(
            choices(&env),
            json!({"default":default,"earners":{"honeygain":"runc","earnapp":null,"bitping":"gvisor"}})
        );
        env.store.with_connection(|c|c.execute("UPDATE workers SET containers='[{\"slug\":\"honeygain\",\"runtime\":\"runsc-hostnet\"}]' WHERE client_id='c7'",[])).unwrap();
    }
}

#[tokio::test]
async fn only_a_registered_custom_service_can_save_a_runtime() {
    let (env, path) = fixture(json!([{"slug":"custom-demo","runtime":"runc"}]));
    report(&env, installed(true), json!({}), json!({}));
    let body = json!({"slug":"custom-demo","choice":"gvisor"});
    assert_eq!(call(&env, Method::POST, &path, body.clone()).await.0, 404);
    assert!(env.store.get_config(KEY).unwrap().is_none());
    let def = env
        .store
        .fernet()
        .encrypt_value(r#"{"name":"Demo","image":"demo:v1"}"#)
        .unwrap();
    env.store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-demo',?1)",
                [def],
            )
        })
        .unwrap();
    let (code, view) = call(&env, Method::POST, &path, body).await;
    assert_eq!(code, 200, "{view}");
    assert_eq!(choices(&env)["earners"], json!({"custom-demo":"gvisor"}));
    assert!(!view.to_string().contains("demo:v1"));
}
