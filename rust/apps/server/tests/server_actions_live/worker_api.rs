use super::live_helpers::{approval, call, count, honey, local_ip};
use super::*;
use axum::body::Bytes;
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

#[path = "worker_api/copy_removal.rs"]
mod copy_removal;
#[path = "worker_api/wireguard.rs"]
mod wireguard;

#[derive(Debug)]
struct Seen {
    method: Method,
    path: String,
    body: Value,
    headers: HeaderMap,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum WorkerMode {
    #[default]
    Normal,
    FloatingImage,
    MalformedJson,
    ProxyTestError,
    KeyRefused,
    Timeout,
    Worker5xx,
    Busy,
    NoSuchRoute,
}
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<Seen>>>, Arc<Mutex<WorkerMode>>);
impl Capture {
    fn mode(&self) -> &Arc<Mutex<WorkerMode>> {
        &self.1
    }
}
impl Capture {
    fn take(&self, method: Method, path: &str) -> Seen {
        let request = self.0.lock().unwrap().remove(0);
        assert_eq!(request.method, method);
        assert_eq!(request.path, path);
        assert_eq!(
            request.headers[header::AUTHORIZATION],
            format!("Bearer {}", runtime_secret("wk", 88))
        );
        if !path.ends_with("/wallet-seed") {
            assert!(!request.headers.contains_key("x-cashpilot-step-up"))
        }
        request
    }
    fn empty(&self) {
        assert!(self.0.lock().unwrap().is_empty());
    }
}
async fn observe(
    State(seen): State<Capture>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    bytes: Bytes,
) -> axum::response::Response {
    let mode = *seen.mode().lock().unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    seen.0.lock().unwrap().push(Seen {
        method,
        path: uri.to_string(),
        body,
        headers,
    });
    if mode == WorkerMode::MalformedJson {
        return (StatusCode::OK, "<html>not json</html>").into_response();
    }
    if mode == WorkerMode::Timeout {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        return Json(json!({"answer":"late"})).into_response();
    }
    if mode == WorkerMode::Worker5xx {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail":"worker unavailable"})),
        )
            .into_response();
    }
    if mode == WorkerMode::Busy {
        return (StatusCode::CONFLICT, Json(json!({"detail":"busy"}))).into_response();
    }
    if mode == WorkerMode::ProxyTestError && uri.path() == "/api/proxy-test" {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"detail":"upstream unavailable"})),
        )
            .into_response();
    }
    if mode == WorkerMode::NoSuchRoute {
        return StatusCode::NOT_FOUND.into_response();
    }
    if mode == WorkerMode::KeyRefused {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"detail":"Invalid API key"})),
        )
            .into_response();
    }
    let result = match uri.path() {
        "/api/proxied/honeygain/2/deploy" | "/api/proxied/honeygain/3/deploy" | "/api/proxied/honeygain/4/deploy" | "/api/proxied/honeygain/6/deploy" | "/api/proxied/honeygain/7/deploy" | "/api/proxied/honeygain/8/deploy" | "/api/proxied/honeygain/53/deploy" | "/api/proxied/custom-hash/1/deploy" if bytes.is_empty() => json!({"expected_container":"none"}),
        "/api/proxied/honeygain/2/deploy" => return (StatusCode::CONFLICT,Json(json!({"detail":"Copy is busy"}))).into_response(),
        "/api/proxied/honeygain/3/deploy" => return (StatusCode::GATEWAY_TIMEOUT,Json(json!({"detail":"no answer"}))).into_response(),
        "/api/proxied/honeygain/4/deploy" => return (StatusCode::BAD_GATEWAY,Json(json!({"detail":"upstream down"}))).into_response(),
        "/api/proxied/honeygain/6/deploy" => return (StatusCode::OK, "<html>broken json").into_response(),
        "/api/proxied/honeygain/7/deploy" => return (StatusCode::from_u16(520).unwrap(), Json(json!({"detail":"cf unknown error"}))).into_response(),
        "/api/proxied/honeygain/8/deploy" => return (StatusCode::from_u16(524).unwrap(), Json(json!({"detail":"cf timeout"}))).into_response(),
        "/api/containers/honeygain/start" | "/api/containers/honeygain/restart" => {
            return (StatusCode::NOT_FOUND, Json(json!({"detail":"Container not found"}))).into_response();
        }
        "/api/containers/custom-cmd/image-check" | "/api/containers/custom-nocmd/image-check" | "/api/containers/custom-badjson/image-check" | "/api/containers/custom-hn/image-check" => {
            json!({"latest":{"id":"new","digest":"new-digest"},"ref":"nginx:1.27","floating":true,"containers":[{"image_id":"old","digest":"old-digest","container_id":"a".repeat(64),"status":"running"}]})
        }
        "/api/containers/custom-cmd/deploy-checked" | "/api/containers/custom-nocmd/deploy-checked" | "/api/containers/custom-badjson/deploy-checked" | "/api/containers/custom-hn/deploy-checked" if uri.query().is_some() => {
            json!({"expected_container":"a".repeat(64)})
        }
        "/api/containers/custom-badjson/deploy-checked" => {
            return (StatusCode::OK, "<html>broken json").into_response();
        }
        "/api/containers/custom-cmd/deploy-checked" | "/api/containers/custom-nocmd/deploy-checked" | "/api/containers/custom-hn/deploy-checked" => {
            json!({"container_id":"b".repeat(64)})
        }
        "/api/proxied/honeygain/1/deploy" if bytes.is_empty()=>json!({"expected_container":"a".repeat(64)}),
        "/api/proxied/honeygain/1/deploy" | "/api/proxied/honeygain/53/deploy"=>json!({"exit":{"ip":"1.1.1.1","country":"AU"}}),
        "/api/containers/traffmonetizer/image-check" if mode == WorkerMode::FloatingImage =>
            json!({"latest":{"id":"new"},"ref":"traffmonetizer/cli_v2:latest","floating":true,"containers":[{"image_id":"old","container_id":"a".repeat(64),"status":"running"}]}),
        "/api/containers/traffmonetizer/image-check" =>
            json!({"floating":false,"ref":traffmonetizer()["image"]}),
        "/api/containers/honeygain/image-check"=>{
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            json!({"latest":{"id":"new","digest":"new-digest"},"ref":"honeygain/honeygain:0.9.0@sha256:159d120caac9f482074d3e8d82d4cc247cd07e65af37bcc8e6b89c60674d5ed4","floating":true,"containers":[{"image_id":"old","digest":"old-digest","container_id":"a".repeat(64),"status":"running"}]})
        }
        "/api/containers/unknown/image-check" => json!({"latest":{"id":"new","digest":"new-digest"},"floating":true,"containers":[{"image_id":"old","digest":"old-digest","container_id":"a".repeat(64),"status":"running"}]}),
        "/api/containers/honeygain/deploy-checked" if !bytes.is_empty() && serde_json::from_slice::<Value>(&bytes).unwrap()["expect_image"]=="new"=>{
            return (StatusCode::CONFLICT,Json(json!({"detail":{"error":"image_update_rolled_back","message":"old container restored"}}))).into_response()
        }
        "/api/update/info" => json!({"can_update":true,"current":"old"}),
        "/api/proxy-test" => json!({"exit_ip":"1.1.1.1","country":"AU","ms":42}),
        "/api/containers/mysterium/logs" => json!({"logs":""}),
        "/api/payout-addresses" => {
            json!({"addresses":[{"slug":"mysterium","address":"worker-address"}]})
        }
        "/api/containers/mysterium/backup" => {
            json!({"bundle_b64":STANDARD.encode(runtime_secret("bundle",8)),"bytes":8,"targets":["/data"],"state_id":"test-volume"})
        }
        "/api/containers/sia-hostd/wallet-seed" => {
            json!({"phrase":runtime_secret("fixture",7),"ignored":true})
        }
        "/api/proxied/legacy/1/start-checked" => {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        "/api/proxied/legacy/1/start" => {
            json!({"warning":"original","warning_wire":{"code":"reason.tunnel.busy","params":{}}})
        }
        "/api/proxied/refused/1" => {
            return (StatusCode::CONFLICT, Json(json!({"detail":"Copy is busy"}))).into_response();
        }
        "/api/proxied/honeygain/1" => json!({"status":"removed","containers":["earner","tunnel"]}),
        "/api/containers/honeygain/deploy-checked" if uri.query().is_some() => {
            json!({"expected_container":"none"})
        }
        "/api/containers/honeygain/deploy-checked" => json!({"container_id":"fromdraft"}),
        _ => json!({"answer":"worker reply"}),
    };
    Json(result).into_response()
}
async fn setup() -> (TestEnv, Capture) {
    let env = setup_server();
    let seen = Capture::default();
    let app = Router::new().fallback(observe).with_state(seen.clone());
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    insert_worker(
        &env.store,
        "box-id",
        "Demo box",
        &url,
        "online",
        Some(&runtime_secret("wk", 88)),
        &json!([{"slug":"mysterium","status":"running"}]).to_string(),
    );
    env.store.with_connection(|c|c.execute("UPDATE workers SET system_info=?",[json!({"version":"3.2.4","features":["wallet_seed_file","state_backup","proxy_tunnel"]}).to_string()]).unwrap());
    (env, seen)
}
async fn refused(env: &TestEnv, method: Method, path: &str) {
    let response = env
        .app
        .clone()
        .oneshot(req(method, path, &env.writer_cookie, Some(json!({}))))
        .await
        .unwrap();
    assert_eq!(response.status(), 403, "{path}");
}
macro_rules! check_worker{
    ($name:ident,$route:literal,$worker:literal,$payload:expr)=>{
        #[tokio::test]
        async fn $name(){
            let (env,seen)=setup().await;
            let route=concat!("/api/workers/1/",$route);
            refused(&env,Method::POST,route).await;
            assert_eq!(call(&env,Method::POST,route,json!({"enable":false})).await,(StatusCode::OK,json!({"answer":"worker reply"})));
            assert_eq!(seen.take(Method::POST,$worker).body,$payload);
            env.store.with_connection(|c|c.execute("UPDATE workers SET status='offline'",[]).unwrap());
            assert_eq!(call(&env,Method::POST,route,json!({})).await,(StatusCode::SERVICE_UNAVAILABLE,json!({"detail":"Worker is offline"})));
            seen.empty();
        }
    }
}
check_worker!(
    isolation_check,
    "isolation-check",
    "/api/isolation-check",
    Value::Null
);
check_worker!(
    secure_vm,
    "secure-vm/selftest",
    "/api/secure-vm/selftest",
    Value::Null
);
check_worker!(
    gvisor,
    "gvisor-check",
    "/api/layers/gvisor-check",
    Value::Null
);
check_worker!(
    isolation,
    "isolation",
    "/api/isolation",
    json!({"enable":true})
);

#[tokio::test]
async fn update_info() {
    let (env, seen) = setup().await;
    refused(&env, Method::GET, "/api/update-info").await;
    assert_eq!(
        call(
            &env,
            Method::GET,
            "/api/update-info?worker_id=bad",
            Value::Null
        )
        .await,
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"detail":[{"type":"int_parsing","loc":["query","worker_id"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"bad"}]})
        )
    );
    assert_eq!(
        call(&env, Method::GET, "/api/update-info", Value::Null).await,
        (
            StatusCode::OK,
            json!({"can_update":true,"current":"3.2.4","client_id":"box-id","upgrade_mode":"announce","current_display":"v3.2.4","latest":null,"known":false,"behind":false,"patch_available":false})
        )
    );
    assert_eq!(seen.take(Method::GET, "/api/update/info").body, Value::Null);
    seen.empty();
}

#[tokio::test]
async fn cross_site_bad_worker_id_is_rejected_before_parameter_parsing() {
    let (env, _) = setup().await;
    let mut request = req(
        Method::POST,
        "/api/workers/bad/isolation-check",
        &env.owner_cookie,
        Some(json!({})),
    );
    request
        .headers_mut()
        .insert(header::ORIGIN, "https://evil.example".parse().unwrap());
    let response = env.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(body["detail"], "Cross-site request refused");
}
#[tokio::test]
async fn update() {
    let (env, seen) = setup().await;
    let path = "/api/update?worker_id=1";
    env.store
        .set_config("worker_1_upgrade_mode", "managed")
        .unwrap();
    assert_eq!(
        call(&env, Method::POST, path, json!({})).await,
        (
            StatusCode::CONFLICT,
            json!({"detail":"This server only announces new releases. In Settings, About and updates, set Updates from CashPilot Club to Allowed for it, then try again."})
        )
    );
    env.store
        .set_config("worker_box-id_upgrade_mode", "managed")
        .unwrap();
    assert_eq!(
        call(&env, Method::POST, path, json!({})).await,
        (StatusCode::OK, json!({"answer":"worker reply"}))
    );
    assert_eq!(
        seen.take(Method::POST, "/api/update/self").body,
        Value::Null
    );
    seen.empty();
}
#[tokio::test]
async fn import_draft() {
    let (env, seen) = setup().await;
    let path = "/api/import/drafts/honeygain/deploy";
    refused(&env, Method::POST, path).await;
    assert_eq!(
        call(&env, Method::POST, path, json!({})).await,
        (
            StatusCode::NOT_FOUND,
            json!({"detail":"Nothing imported for this service."})
        )
    );
    let encrypted = env
        .store
        .fernet()
        .encrypt_value(&honey()["env"].to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO import_drafts(slug,source,env_encrypted) VALUES('honeygain','test',?)",
            [encrypted],
        )
        .unwrap()
    });
    let (code, result) = call(
        &env,
        Method::POST,
        path,
        json!({"env":{"HONEYGAIN_EMAIL":"override"}}),
    )
    .await;
    assert_eq!(code, 200, "{result}");
    assert_eq!(result["container_id"], "fromdraft");
    assert_eq!(
        seen.take(
            Method::GET,
            "/api/containers/honeygain/deploy-checked?instance=1"
        )
        .body,
        Value::Null
    );
    let sent = seen.take(Method::POST, "/api/containers/honeygain/deploy-checked");
    assert_eq!(sent.body["env"]["HONEYGAIN_EMAIL"], "owner@example.org");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM deployments WHERE container_id='fromdraft'"
        ),
        1
    );
    seen.empty();
}
#[tokio::test]
async fn restore_missing_upload() {
    let (env, seen) = setup().await;
    refused(&env, Method::POST, "/api/restore").await;
    assert_eq!(
        call(&env, Method::POST, "/api/restore", json!([])).await,
        (
            StatusCode::BAD_REQUEST,
            json!({"detail":"Expected a JSON object."})
        )
    );
    assert_eq!(
        call(
            &env,
            Method::POST,
            "/api/restore",
            json!({"upload_id":"absent"})
        )
        .await,
        (
            StatusCode::NOT_FOUND,
            json!({"detail":"That backup file is no longer here. Choose it again."})
        )
    );
    assert_eq!(count(&env, "SELECT count(*) FROM audit_events"), 0);
    seen.empty();
}

#[tokio::test]
async fn owner_session_routes_match_3x_for_every_caller() {
    let (env, _) = setup().await;
    let callers = [
        (
            "anonymous",
            "",
            None,
            StatusCode::UNAUTHORIZED,
            "Not authenticated",
            "No autenticado",
        ),
        (
            "owner session",
            "owner",
            None,
            StatusCode::NOT_FOUND,
            "route-specific",
            "route-specific",
        ),
        (
            "writer session",
            "writer",
            None,
            StatusCode::FORBIDDEN,
            "Owner access required",
            "Se requiere acceso de propietario",
        ),
        (
            "viewer session",
            "viewer",
            None,
            StatusCode::FORBIDDEN,
            "Owner access required",
            "Se requiere acceso de propietario",
        ),
        (
            "admin bearer",
            "",
            Some(runtime_secret("adm", 2)),
            StatusCode::FORBIDDEN,
            "Sign in to the dashboard as the owner to see device ids",
            "Inicia sesión en el panel como propietario para ver los IDs de dispositivo",
        ),
        (
            "fleet bearer",
            "",
            Some(env.fleet_key.clone()),
            StatusCode::FORBIDDEN,
            "The fleet key only enrolls workers",
            "La clave de flota solo sirve para dar de alta workers",
        ),
    ];
    for (caller, cookie_kind, bearer, expected_status, expected_en, expected_es) in callers {
        let cookie = match cookie_kind {
            "owner" => &env.owner_cookie,
            "writer" => &env.writer_cookie,
            "viewer" => &env.viewer_cookie,
            _ => "",
        };
        for (lang, expected_detail) in [("en", expected_en), ("es", expected_es)] {
            for path in ["/api/restore", "/api/identities/1/change"] {
                let mut request = req(
                    Method::POST,
                    path,
                    cookie,
                    Some(if path == "/api/restore" {
                        json!({"upload_id":"missing"})
                    } else {
                        json!({})
                    }),
                );
                request
                    .headers_mut()
                    .insert(header::ACCEPT_LANGUAGE, lang.parse().unwrap());
                if let Some(key) = bearer.as_deref() {
                    request.headers_mut().insert(
                        header::AUTHORIZATION,
                        format!("Bearer {key}").parse().unwrap(),
                    );
                }
                let response = env.app.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), expected_status, "{caller} {lang} {path}");
                let body: Value =
                    serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap())
                        .unwrap();
                if expected_detail == "route-specific" {
                    assert_eq!(
                        body["detail"],
                        match (lang, path) {
                            ("es", "/api/restore") => {
                                "Ese archivo de copia de seguridad ya no está aquí. Vuelve a elegirlo."
                            }
                            ("es", _) => "No existe ese ID de dispositivo",
                            (_, "/api/restore") => {
                                "That backup file is no longer here. Choose it again."
                            }
                            (_, _) => "No such device id",
                        },
                        "{caller} {lang} {path}"
                    );
                } else {
                    assert_eq!(body["detail"], expected_detail, "{caller} {lang} {path}");
                }
            }
        }
    }
}
#[tokio::test]
async fn reveal() {
    let (env, seen) = setup().await;
    let path = "/api/services/sia-hostd/wallet-seed/reveal?worker_id=1";
    refused(&env, Method::POST, path).await;
    assert_eq!(
        call(&env, Method::POST, path, json!({})).await.1["detail"]["error"],
        "step_up_required"
    );
    let response = env
        .app
        .clone()
        .oneshot(req(
            Method::POST,
            path,
            &env.owner_cookie,
            Some(json!({"step_up_password":runtime_pw()})),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["Cache-Control"], "no-store");
    assert_eq!(
        serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 8192).await.unwrap())
            .unwrap(),
        json!({"phrase":runtime_secret("fixture",7)})
    );
    let sent = seen.take(Method::POST, "/api/containers/sia-hostd/wallet-seed");
    assert_eq!(sent.body, Value::Null);
    let proof = approval(sent.headers["x-cashpilot-step-up"].to_str().unwrap());
    assert_eq!(proof["a"], "reveal-wallet-seed");
    assert_eq!(proof["t"], "sia-hostd|box-id");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM audit_events WHERE action='reveal-wallet-seed' AND target='sia-hostd|1' AND outcome='confirmed' AND actor_uid=1"
        ),
        1
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM audit_events WHERE action='wallet_seed_reveal' AND target='sia-hostd' AND outcome='revealed' AND worker_id=1 AND actor_uid=1"
        ),
        1
    );
    seen.empty();
}

#[tokio::test]
async fn reveal_wrong_step_up_password_is_forbidden_without_worker_call() {
    let (env, seen) = setup().await;
    let path = "/api/services/sia-hostd/wallet-seed/reveal?worker_id=1";
    let (status, body) = call(
        &env,
        Method::POST,
        path,
        json!({"step_up_password":"wrong-password"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["detail"]["error"], "step_up_failed");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM audit_events WHERE action='reveal-wallet-seed' AND outcome='failed'"
        ),
        1
    );
    seen.empty();
}

#[tokio::test]
async fn reveal_is_rate_limited_after_five_successes() {
    let (env, seen) = setup().await;
    let path = "/api/services/sia-hostd/wallet-seed/reveal?worker_id=1";
    for _ in 0..5 {
        assert_eq!(
            call(
                &env,
                Method::POST,
                path,
                json!({"step_up_password":runtime_pw()}),
            )
            .await
            .0,
            StatusCode::OK
        );
        seen.take(Method::POST, "/api/containers/sia-hostd/wallet-seed");
    }
    let (status, body) = call(
        &env,
        Method::POST,
        path,
        json!({"step_up_password":runtime_pw()}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        body["detail"],
        "Too many seed reveals. Try again in an hour."
    );
    seen.empty();
}
#[tokio::test]
async fn backup_export() {
    let (env, seen) = setup().await;
    let path = "/api/payout-registry/mysterium/backup-export";
    let pw = runtime_pw();
    assert_eq!(
        call(
            &env,
            Method::POST,
            path,
            json!({"worker_id":1,"passphrase":pw})
        )
        .await,
        (
            StatusCode::BAD_REQUEST,
            json!({"detail":"The two passphrases differ. Type it again."})
        )
    );
    let (code, result) = call(
        &env,
        Method::POST,
        path,
        json!({"worker_id":1,"passphrase":pw,"passphrase_repeat":pw}),
    )
    .await;
    assert_eq!(code, 200, "{result}");
    assert_eq!(
        result["filename"],
        format!(
            "cashpilot-mysterium-Demo-box-{}.cpbackup",
            chrono::Utc::now().format("%Y%m%d")
        )
    );
    assert_eq!(
        result["bundle_b64"],
        STANDARD.encode(runtime_secret("bundle", 8))
    );
    assert_eq!(
        seen.take(Method::POST, "/api/containers/mysterium/backup")
            .body,
        json!({"passphrase":pw})
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM state_backups WHERE slug='mysterium' AND worker_id=1 AND state_id='test-volume' AND method='export'"
        ),
        1
    );
    let enc:String=env.store.with_connection(|c|c.query_row("SELECT value_encrypted FROM device_identities WHERE slug='mysterium' AND worker_id=1 AND kind='backup' AND source='export'",[],|r|r.get(0)).unwrap());
    assert_eq!(
        env.store.fernet().decrypt_value(&enc).unwrap(),
        hex::encode(Sha256::digest(runtime_secret("bundle", 8)))
    );
    seen.empty();
}

/// A worker from before the export either says so or does not know the route.
#[tokio::test]
async fn a_worker_too_old_for_backup_export_is_named_as_the_reason() {
    let (env, seen) = setup().await;
    let pw = runtime_pw();
    let export = || {
        call(
            &env,
            Method::POST,
            "/api/payout-registry/mysterium/backup-export",
            json!({"worker_id":1,"passphrase":pw,"passphrase_repeat":pw}),
        )
    };
    let too_old = (
        StatusCode::CONFLICT,
        json!({"detail":"This worker is too old to export backups. Update the worker first."}),
    );
    *seen.mode().lock().unwrap() = WorkerMode::NoSuchRoute;
    assert_eq!(export().await, too_old);
    seen.take(Method::POST, "/api/containers/mysterium/backup");

    *seen.mode().lock().unwrap() = WorkerMode::Normal;
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET system_info=?",
            [json!({"version":"3.2.4","features":["proxy_tunnel"]}).to_string()],
        )
        .unwrap()
    });
    assert_eq!(export().await, too_old);
    seen.empty();
    assert_eq!(count(&env, "SELECT count(*) FROM state_backups"), 0);
}

#[tokio::test]
async fn registry() {
    let (env, seen) = setup().await;
    refused(&env, Method::GET, "/api/payout-registry").await;
    let (code, result) = call(&env, Method::GET, "/api/payout-registry", Value::Null).await;
    assert_eq!(code, 200, "{result}");
    let entry = result["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["slug"] == "mysterium")
        .unwrap();
    assert_eq!(entry["address"], "worker-address", "{entry}");
    assert_eq!(
        seen.take(Method::GET, "/api/payout-addresses").body,
        Value::Null
    );
    seen.empty();
}
#[tokio::test]
async fn producer() {
    let (env, seen) = setup().await;
    assert_eq!(
        call(
            &env,
            Method::GET,
            "/api/services/absent/producer-state",
            Value::Null
        )
        .await,
        (
            StatusCode::NOT_FOUND,
            json!({"detail":"Unknown service 'absent'"})
        )
    );
    let (status, result) = call(
        &env,
        Method::GET,
        "/api/services/mysterium/producer-state?worker_id=1",
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["slug"], "mysterium");
    assert_eq!(result["state"], "unknown", "{result}");
    assert_eq!(result["log_hits"], json!([]));
    assert_eq!(
        seen.take(Method::GET, "/api/containers/mysterium/logs?lines=200")
            .body,
        Value::Null
    );
    seen.empty();
}
#[tokio::test]
async fn test_credentials() {
    let (env, seen) = setup().await;
    refused(
        &env,
        Method::POST,
        "/api/services/honeygain/test-credentials",
    )
    .await;
    assert_eq!(
        call(
            &env,
            Method::POST,
            "/api/services/absent/test-credentials",
            json!({})
        )
        .await,
        (
            StatusCode::NOT_FOUND,
            json!({"detail":"Unknown service 'absent'"})
        )
    );
    assert_eq!(
        call(
            &env,
            Method::POST,
            "/api/services/honeygain/test-credentials",
            json!({})
        )
        .await,
        (
            StatusCode::OK,
            json!({"outcome":"not_configured","ok":false,"message":"Honeygain has no credentials saved yet."})
        )
    );
    seen.empty();
}

fn seed_proxy(env: &TestEnv, capped: bool) {
    let def = env
        .store
        .fernet()
        .encrypt_value(
            &json!({"name":"Home","cap_gb":1.0,"kind":"http","host":"example.org","port":8080,"password":runtime_pw()})
                .to_string(),
        )
        .unwrap();
    let mut state = json!({"used_bytes":40,"counter":15});
    if capped {
        state["capped_at"] = json!("yesterday");
        state["cap_reason"] = json!("Exceeded quota");
    }
    env.store.with_connection(|c|{
        c.execute("INSERT INTO proxies(definition_encrypted,state) VALUES(?,?)",rusqlite::params![def,state.to_string()]).unwrap();
        c.execute("INSERT INTO proxied_copies(proxy_id,worker_id,slug,stopped_by_cap) VALUES(1,1,'honeygain',1)",[]).unwrap();
    });
}
fn spec() -> Value {
    json!({"kind":"http","host":"example.org","port":8080,"username":null,"password":runtime_pw(),"auth_key":null,"exit_node":"","login_server":"","wg_config":null})
}
fn proxy_state(env: &TestEnv) -> Value {
    let raw: String = env.store.with_connection(|c| {
        c.query_row("SELECT state FROM proxies WHERE id=1", [], |r| r.get(0))
            .unwrap()
    });
    serde_json::from_str(&raw).unwrap()
}

fn set_worker_mode(seen: &Capture, mode: WorkerMode) {
    *seen.mode().lock().unwrap() = mode;
}
#[tokio::test]
async fn proxy_test() {
    let (env, seen) = setup().await;
    let path = "/api/proxies/1/test?worker_id=1";
    assert_eq!(
        call(&env, Method::POST, path, json!({})).await,
        (StatusCode::NOT_FOUND, json!({"detail":"No such proxy"}))
    );
    seed_proxy(&env, false);
    assert_eq!(
        call(&env, Method::POST, path, json!({})).await,
        (
            StatusCode::OK,
            json!({"exit_ip":"1.1.1.1","country":"AU","ms":42,"worker":"Demo box"})
        )
    );
    assert_eq!(
        seen.take(Method::POST, "/api/proxy-test").body,
        json!({"proxy":spec()})
    );
    let state = proxy_state(&env);
    assert_eq!(state["last_test_exit_ip"], "1.1.1.1");
    assert_eq!(state["last_test"]["worker"], "Demo box");
    assert_eq!(state["last_test"]["ok"], true);
    assert_eq!(state["counter"], 15);
    seen.empty();
}

#[tokio::test]
async fn proxy_test_malformed_worker_json_fails_closed_without_state_change() {
    let (env, seen) = setup().await;
    seed_proxy(&env, false);
    set_worker_mode(&seen, WorkerMode::MalformedJson);
    assert_eq!(
        call(
            &env,
            Method::POST,
            "/api/proxies/1/test?worker_id=1",
            json!({})
        )
        .await,
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"detail":"Internal Server Error"})
        )
    );
    assert_eq!(proxy_state(&env), json!({"used_bytes":40,"counter":15}));
}

#[tokio::test]
async fn copy_delete_malformed_worker_json_keeps_pending_row() {
    let (env, seen) = setup().await;
    seed_proxy(&env, false);
    set_worker_mode(&seen, WorkerMode::MalformedJson);
    let (status, body) = call(
        &env,
        Method::DELETE,
        "/api/proxies/1/copies/1/honeygain",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["detail"], "Internal Server Error");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE removing_since IS NOT NULL"
        ),
        1
    );
}

#[tokio::test]
async fn proxy_test_non_2xx_records_failed_test_and_masks_secrets() {
    let (env, seen) = setup().await;
    seed_proxy(&env, false);
    set_worker_mode(&seen, WorkerMode::ProxyTestError);
    let (status, body) = call(
        &env,
        Method::POST,
        "/api/proxies/1/test?worker_id=1",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(
        body["detail"],
        "Worker request failed (HTTP 502); the worker's log has the reason"
    );
    let state = proxy_state(&env);
    assert_eq!(state["last_test"]["ok"], false);
    assert_eq!(state["last_test"]["worker"], "Demo box");
    assert!(state["last_test"]["error"].as_str().unwrap().len() <= 400);
}

#[tokio::test]
async fn proxy_test_refused_connection_returns_503() {
    let (env, seen) = setup().await;
    seed_proxy(&env, false);
    // Nothing listens on port 1, and no test gets it.
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET url=?",
            [format!("http://{}:1", local_ip())],
        )
        .unwrap();
    });
    let (status, body) = call(
        &env,
        Method::POST,
        "/api/proxies/1/test?worker_id=1",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["detail"], "Worker communication failed");
    assert!(
        seen.0.lock().unwrap().is_empty(),
        "the original worker was contacted"
    );
}

#[tokio::test]
async fn proxy_worker_timeout_returns_504() {
    let (env, seen) = setup().await;
    set_worker_mode(&seen, WorkerMode::Timeout);
    let result = cashpilot_server::worker_proxy::proxy_to_worker(
        &env.store,
        None,
        1,
        Method::POST,
        "/api/proxy-test",
        None,
        None,
        None,
        "en",
        std::time::Duration::from_millis(10),
    )
    .await;
    let error = result.unwrap_err();
    assert_eq!(error.status, StatusCode::GATEWAY_TIMEOUT);
    assert!(error.outcome_unknown);
}
#[tokio::test]
async fn copy_command() {
    let (env, seen) = setup().await;
    seed_proxy(&env, false);
    let path = "/api/proxies/1/copies/1/honeygain/start";
    assert_eq!(
        call(
            &env,
            Method::POST,
            path,
            json!({"expected_container":"bad"})
        )
        .await,
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"detail":"Expected a full Docker container ID or 'none'."})
        )
    );
    let id = "a".repeat(64);
    assert_eq!(
        call(&env, Method::POST, path, json!({"expected_container":id})).await,
        (StatusCode::OK, json!({"answer":"worker reply"}))
    );
    assert_eq!(
        seen.take(Method::POST, "/api/proxied/honeygain/1/start-checked")
            .body,
        json!({"proxy":spec(),"expected_container":id})
    );
    assert_eq!(count(&env, "SELECT stopped_by_cap FROM proxied_copies"), 0);
    assert_eq!(
        call(
            &env,
            Method::POST,
            "/api/proxies/1/copies/1/honeygain/stop",
            json!({})
        )
        .await
        .0,
        200
    );
    assert_eq!(
        seen.take(Method::POST, "/api/proxied/honeygain/1/stop")
            .body,
        Value::Null
    );
    seen.empty();
}
#[tokio::test]
async fn copy_delete() {
    let (env, seen) = setup().await;
    let path = "/api/proxies/1/copies/1/honeygain";
    refused(&env, Method::DELETE, path).await;
    seed_proxy(&env, false);
    env.store.with_connection(|c| {
        c.execute("UPDATE workers SET status='offline'", [])
            .unwrap()
    });
    assert_eq!(call(&env, Method::DELETE, path, json!({})).await.0, 202);
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE removing_since IS NOT NULL"
        ),
        1
    );
    env.store
        .with_connection(|c| c.execute("UPDATE workers SET status='online'", []).unwrap());
    assert_eq!(
        call(&env, Method::DELETE, path, json!({})).await,
        (
            StatusCode::OK,
            json!({"status":"removed","containers":["earner","tunnel"]})
        )
    );
    assert_eq!(
        seen.take(Method::DELETE, "/api/proxied/honeygain/1").body,
        Value::Null
    );
    assert_eq!(count(&env, "SELECT count(*) FROM proxied_copies"), 0);
    seen.empty();
}

#[tokio::test]
async fn copy_delete_key_refusal_is_typed_and_clears_pending_in_spanish() {
    let (env, seen) = setup().await;
    seed_proxy(&env, false);
    set_worker_mode(&seen, WorkerMode::KeyRefused);
    let path = "/api/proxies/1/copies/1/honeygain";
    for locale in ["es", "de"] {
        let mut request = req(Method::DELETE, path, &env.owner_cookie, Some(json!({})));
        request
            .headers_mut()
            .insert(header::ACCEPT_LANGUAGE, locale.parse().unwrap());
        let response = env.app.clone().oneshot(request).await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{locale}"
        );
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
        assert!(body["detail"].as_str().is_some_and(|s| !s.is_empty()));
        seen.take(Method::DELETE, "/api/proxied/honeygain/1");
        assert_eq!(
            count(
                &env,
                "SELECT count(*) FROM proxied_copies WHERE removing_since IS NOT NULL"
            ),
            0
        );
    }
    seen.empty();
}
#[tokio::test]
async fn reset_usage() {
    let (env, seen) = setup().await;
    let path = "/api/proxies/1/reset-usage";
    assert_eq!(
        call(&env, Method::POST, path, json!({})).await,
        (StatusCode::NOT_FOUND, json!({"detail":"No such proxy"}))
    );
    seed_proxy(&env, true);
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO alerts(kind,subject) VALUES('proxy_cap','1')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO proxied_copies(proxy_id,worker_id,slug) VALUES(1,1,'grass')",
            [],
        )
        .unwrap();
    });
    let start = "/api/proxies/1/copies/1/honeygain/start";
    assert_eq!(
        call(&env, Method::POST, start, json!({})).await,
        (StatusCode::CONFLICT, json!({"detail":"Exceeded quota"}))
    );
    assert_eq!(
        call(&env, Method::POST, path, json!({})).await,
        (
            StatusCode::OK,
            json!({"status":"reset","started":["honeygain on worker 1"]})
        )
    );
    assert_eq!(
        seen.take(Method::POST, "/api/proxied/honeygain/1/start-checked")
            .body,
        json!({"expected_container":null,"proxy":spec(),"unless_tripped":true})
    );
    assert_eq!(
        count(&env, "SELECT count(*) FROM alerts WHERE kind='proxy_cap'"),
        0
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE stopped_by_cap=1"
        ),
        0
    );
    let state = proxy_state(&env);
    assert_eq!(state["used_bytes"], 0);
    assert_eq!(state["counter"], 15);
    assert!(state.get("cap_reason").is_none());
    seen.empty();
}

#[tokio::test]
async fn proxy_edit() {
    let (env, seen) = setup().await;
    let path = "/api/proxies/1";
    refused(&env, Method::PATCH, path).await;
    seed_proxy(&env, true);
    assert_eq!(
        call(&env, Method::PATCH, path, json!({"port":0})).await,
        (
            StatusCode::BAD_REQUEST,
            json!({"detail":"The port must be between 1 and 65535"})
        )
    );
    assert_eq!(
        call(
            &env,
            Method::PATCH,
            path,
            json!({"host":"different.example.org"})
        )
        .await,
        (
            StatusCode::BAD_REQUEST,
            json!({"detail":"The host or port changed, so type the password again, or tick Remove the stored password to save without that value. CashPilot Club never sends a stored secret to a server it was not entered for."})
        )
    );
    seen.empty();
    let (code, result) = call(
        &env,
        Method::PATCH,
        path,
        json!({"cap_gb":null,"name":"Renamed"}),
    )
    .await;
    assert_eq!(code, 200, "{result}");
    assert_eq!(
        seen.take(Method::POST, "/api/proxied/honeygain/1/start-checked")
            .body,
        json!({"expected_container":null,"proxy":spec(),"unless_tripped":true})
    );
    assert_eq!(result["name"], "Renamed");
    assert_eq!(result["secrets"]["password"], true);
    assert!(!result.to_string().contains(&runtime_pw()));
    assert_eq!(result["cap"]["enabled"], false);
    assert_eq!(result["cap"]["used_bytes"], 40);
    assert_eq!(count(&env, "SELECT stopped_by_cap FROM proxied_copies"), 0);
    let encrypted: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT definition_encrypted FROM proxies WHERE id=1",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    let saved: Value =
        serde_json::from_str(&env.store.fernet().decrypt_value(&encrypted).unwrap()).unwrap();
    assert_eq!(saved["name"], "Renamed");
    assert_eq!(saved["password"], runtime_pw());
    assert!(saved["cap_gb"].is_null());
    seen.empty();
}

macro_rules! live_route {
    ($name:ident,$method:ident,$path:literal,$body:expr,$code:literal) => {
        #[tokio::test]
        async fn $name() {
            let (env, seen) = setup().await;
            refused(&env, Method::$method, $path).await;
            let (status, reply) = call(&env, Method::$method, $path, $body).await;
            assert_eq!(status, $code, "{reply}");
            if Method::$method == Method::GET {
                seen.take(Method::GET, "/api/payout-addresses");
                if $path == "/api/payout-balances" {
                    assert_eq!(reply["balances"]["mysterium"]["state"], "invalid");
                    assert_eq!(reply["unreadable"], 1);
                } else {
                    assert_eq!(reply["receipts"]["mysterium"]["reason"], "invalid_address");
                    assert_eq!(reply["findings"], json!({}));
                }
            }
            seen.empty();
        }
    };
}
live_route!(
    s6b2_rename,
    POST,
    "/api/deploy/honeygain/device-names/copies",
    json!({}),
    409
);
live_route!(
    s6b2_add,
    POST,
    "/api/proxies/99/copies",
    json!({"slug":"honeygain","worker_id":1}),
    404
);
live_route!(s6b2_balances, GET, "/api/payout-balances", Value::Null, 200);
live_route!(s6b2_receipts, GET, "/api/payout-receipts", Value::Null, 200);
live_route!(s6b2_run, POST, "/api/image-updates/run", json!({}), 200);
live_route!(
    s6b2_change,
    POST,
    "/api/identities/99/change",
    json!({}),
    404
);

#[tokio::test]
async fn wireguard_edit_respects_existing_tunnels_and_hides_key_material() {
    let (env, seen) = setup().await;
    seed_proxy(&env, false);
    let path = "/api/proxies/1";
    let private = STANDARD.encode(Sha256::digest(runtime_secret("private", 11)));
    let public = STANDARD.encode(Sha256::digest(runtime_secret("public", 14)));
    let config = format!(
        "[Interface]\nPrivateKey={private}\nAddress=10.0.0.9/24\n[Peer]\nPublicKey={public}\nEndpoint=example.org:51820\nAllowedIPs=0.0.0.0/0"
    );
    let patch = json!({"kind":"wireguard","wg_config":config});
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxied_copies(proxy_id,worker_id,slug,runs_alone) VALUES(1,1,'grass',1)",
            [],
        )
        .unwrap()
    });
    assert_eq!(
        call(&env, Method::PATCH, path, patch.clone()).await,
        (
            StatusCode::CONFLICT,
            json!({"detail":"This proxy cannot become a WireGuard VPN: its copies run in more than one tunnel, and one WireGuard file is one tunnel. Remove copies until they share one box and none runs alone, or add a new WireGuard proxy."})
        )
    );
    env.store.with_connection(|c| {
        c.execute("DELETE FROM proxied_copies WHERE slug='grass'", [])
            .unwrap()
    });
    let (status, body) = call(&env, Method::PATCH, path, patch).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["secrets"]["wg_config"], true);
    assert_eq!(body["secrets"]["password"], false);
    assert_eq!(
        body["wg"],
        json!({"address":"10.0.0.9/32","endpoint":"example.org:51820","peer":&public[..8],"mtu":1420,"dns":""})
    );
    for secret in [private, public, runtime_pw()] {
        assert!(!body.to_string().contains(&secret));
    }
    assert_eq!(
        call(&env, Method::PATCH, path, json!({"kind":"http"})).await,
        (
            StatusCode::CONFLICT,
            json!({"detail":"This proxy has copies, and their tunnels run its current WireGuard file until each starts again. Remove its copies before you give it a new file or another type, or add the new file as a new proxy. A new name or other settings can be saved now."})
        )
    );
    seen.empty();
}

#[tokio::test]
async fn legacy_start_and_localized_warning() {
    let (env, seen) = setup().await;
    seed_proxy(&env, false);
    let (code, reply) = call(
        &env,
        Method::POST,
        "/api/proxies/1/copies/1/legacy/start",
        json!({"group_approval":"owner","expected_containers":{"legacy":"none"}}),
    )
    .await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(
        reply["warning"],
        "Another change to this proxy is running on this worker."
    );
    assert_eq!(
        seen.take(Method::POST, "/api/proxied/legacy/1/start-checked")
            .body,
        json!({"proxy":spec(),"expected_container":null,"group_approval":"owner","expected_containers":{"legacy":"none"}})
    );
    assert_eq!(
        seen.take(Method::POST, "/api/proxied/legacy/1/start").body,
        json!({"proxy":spec()})
    );
    seen.empty();
}

#[tokio::test]
async fn final_copy_refusal_clears_pending_and_releases_unkept_route() {
    let (env, seen) = setup().await;
    seed_proxy(&env, false);
    let enc = env
        .store
        .fernet()
        .encrypt_value(&json!({"route":{"proxy_id":2}}).to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE proxied_copies SET slug='refused',removing_since=datetime('now')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployment_specs(slug,worker_id,spec_encrypted) VALUES('refused',1,?)",
            [enc],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployments(slug,container_id) VALUES('refused','remote')",
            [],
        )
        .unwrap();
    });
    assert_eq!(
        call(
            &env,
            Method::DELETE,
            "/api/proxies/1/copies/1/refused",
            json!({})
        )
        .await
        .0,
        409
    );
    assert_eq!(
        seen.take(Method::DELETE, "/api/proxied/refused/1").body,
        Value::Null
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE removing_since IS NULL"
        ),
        1
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM deployment_specs WHERE slug='refused'"
        ),
        0
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM deployments WHERE slug='refused'"
        ),
        0
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM config WHERE key='_removed_deployment:refused'"
        ),
        1
    );
    seen.empty();
}

#[tokio::test]
async fn delete_copy_drops_only_its_pending_device_link() {
    let (env, seen) = setup().await;
    seed_proxy(&env, false);
    // app.proxies.copy_device_id("ab12", 1) returns "4a6a".
    let enc = env
        .store
        .fernet()
        .encrypt_value(&json!({"env":{"UUID":"ab12"}}).to_string())
        .unwrap();
    env.store.with_connection(|c|{
        c.execute("UPDATE proxied_copies SET slug='proxyrack'",[]).unwrap();
        c.execute("INSERT INTO deployment_specs(slug,worker_id,spec_encrypted) VALUES('proxyrack',1,?)",[enc]).unwrap();
        c.execute("INSERT INTO pending_device_links(slug,device_id,next_at) VALUES('proxyrack','ab12','now'),('proxyrack','4a6a','now')",[]).unwrap();
    });
    assert_eq!(
        call(
            &env,
            Method::DELETE,
            "/api/proxies/1/copies/1/proxyrack",
            json!({})
        )
        .await
        .0,
        200
    );
    assert_eq!(
        seen.take(Method::DELETE, "/api/proxied/proxyrack/1").body,
        Value::Null
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM pending_device_links WHERE device_id='4a6a'"
        ),
        0
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM pending_device_links WHERE device_id='ab12'"
        ),
        1
    );
    seen.empty();
}

#[tokio::test]
async fn invalid_model_fields_are_reported_before_the_worker_call() {
    let (env, seen) = setup().await;
    assert_eq!(call(&env,Method::POST,"/api/import/drafts/honeygain/deploy",json!({"step_up_password":12,"expected_containers":{"box":42},"allow_shared_identity":"sometimes"})).await,
        (StatusCode::UNPROCESSABLE_ENTITY,json!({"detail":[
            {"type":"string_type","loc":["body","expected_containers","box"],"msg":"Input should be a valid string","input":42},
            {"type":"bool_parsing","loc":["body","allow_shared_identity"],"msg":"Input should be a valid boolean, unable to interpret input","input":"sometimes"},
            {"type":"string_type","loc":["body","step_up_password"],"msg":"Input should be a valid string","input":12}
        ]})));
    assert_eq!(
        call(
            &env,
            Method::POST,
            "/api/proxies/1/copies/1/honeygain/start",
            json!({"expected_containers":1})
        )
        .await,
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"detail":[{"type":"dict_type","loc":["body","expected_containers"],"msg":"Input should be a valid dictionary"}]})
        )
    );
    assert_eq!(
        call(
            &env,
            Method::POST,
            "/api/services/sia-hostd/wallet-seed/reveal",
            Value::Null
        )
        .await,
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"detail":[{"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from"}]})
        )
    );
    seen.empty();
}

fn copy_fixture(env: &TestEnv) {
    seed_proxy(env, false);
    let mut spec = honey();
    spec["image"] = json!("demo:latest");
    spec["command"] = json!("original");
    spec["env"]["HONEYGAIN_DEVICE_NAME"] = json!("new-box");
    spec["volumes"] = json!({"data":{"bind":"/data","mode":"rw"}});
    let enc = env.store.fernet().encrypt_value(&spec.to_string()).unwrap();
    let info = json!({"features":["proxy_tunnel","proxied_if_running"],"docker_available":true,"proxied":[{"slug":"honeygain","proxy_id":1,"status":"running","held":false}]});
    env.store.with_connection(|c|{
        c.execute("INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'honeygain',?)",[enc]).unwrap();
        c.execute("UPDATE workers SET system_info=?,containers='[]' WHERE id=1",[info.to_string()]).unwrap();
        c.execute("UPDATE proxied_copies SET acknowledged='[\"account_risk\"]',stopped_by_cap=0,rename_pending=1 WHERE proxy_id=1",[]).unwrap();
    });
}
const ADD: &str = "/api/proxies/1/copies";
const RENAME: &str = "/api/deploy/honeygain/device-names/copies";
const SEND: &str = "/api/proxied/honeygain/1/deploy";
#[tokio::test]
async fn s6b2_copy_add_and_rollback() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    let mut body = json!({"slug":"honeygain","worker_id":1});
    let (status, r) = call(&env, Method::POST, ADD, body.clone()).await;
    assert_eq!(status, 400, "{r}");
    assert_eq!(r["detail"]["needs"], json!(["account_risk"]));
    body["acknowledged"] = json!(["account_risk", "net_admin"]);
    env.store
        .with_connection(|c| c.execute("DELETE FROM proxied_copies", []).unwrap());
    env.store
        .set_config(
            "worker_box-id_runtime_choice",
            r#"{"earners":{"honeygain":"gvisor"}}"#,
        )
        .unwrap();
    assert_eq!(call(&env, Method::POST, ADD, body.clone()).await.0, 409);
    assert_eq!(count(&env, "SELECT count(*) FROM proxied_copies"), 0);
    env.store
        .set_config("worker_box-id_runtime_choice", "{}")
        .unwrap();
    seen.empty();
    let (code, reply) = call(&env, Method::POST, ADD, body.clone()).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(reply["country"], "AU");
    assert_eq!(reply["exit_ip"], "1.1.1.1");
    seen.take(Method::GET, SEND);
    let sent = seen.take(Method::POST, SEND).body;
    assert_eq!(sent["expected_container"], "none");
    assert_eq!(sent["earner"]["env"]["HONEYGAIN_DEVICE_NAME"], "new-box-p1");
    assert_eq!(
        sent["earner"]["volumes"],
        json!({"data-p1":{"bind":"/data","mode":"rw"}})
    );
    assert_eq!(
        sent["earner"]["command"],
        format!(
            "-tou-accept -email owner@example.org -pass {} -device new-box-p1",
            runtime_pw()
        )
    );
    assert_eq!(sent["proxy"]["password"], runtime_pw());
    assert_eq!(sent["acknowledged"], json!(["account_risk"]));
    assert!(sent.get("routed").is_none());
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM device_identities WHERE instance='p1' AND status='active'"
        ),
        1
    );
    assert_eq!(count(&env, "SELECT rename_pending FROM proxied_copies"), 0);
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE proxies SET state='{\"capped_at\":\"today\",\"cap_reason\":\"limit\"}'",
            [],
        )
        .unwrap()
    });
    assert_eq!(
        call(&env, Method::POST, ADD, body).await,
        (StatusCode::CONFLICT, json!({"detail":"limit"}))
    );
    seen.empty();
}

#[tokio::test]
async fn s6b2_malformed_copy_reply_does_not_record_identity_or_audit() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    set_worker_mode(&seen, WorkerMode::MalformedJson);
    let (status, body) = call(
        &env,
        Method::POST,
        ADD,
        json!({"slug":"honeygain","worker_id":1,"acknowledged":["account_risk"]}),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(count(&env, "SELECT count(*) FROM device_identities"), 0);
    assert_eq!(count(&env, "SELECT count(*) FROM audit_events"), 0);
}

#[tokio::test]
async fn s6b2_worker_5xx_copy_failure_does_not_record_identity() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    set_worker_mode(&seen, WorkerMode::Worker5xx);
    let (status, body) = call(
        &env,
        Method::POST,
        ADD,
        json!({"slug":"honeygain","worker_id":1,"acknowledged":["account_risk"]}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(count(&env, "SELECT count(*) FROM device_identities"), 0);
}
#[tokio::test]
async fn s6b2_pending_requires_approval_and_running_report() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    let id = "a".repeat(64);
    let (code, reply) = call(&env, Method::POST, RENAME, json!({"replace_existing":true})).await;
    assert_eq!(code, 409, "{reply}");
    assert_eq!(reply["detail"]["error"], "confirm_deploy_targets");
    assert_eq!(reply["detail"]["expected_containers"]["p1"], id);
    seen.take(Method::GET, SEND);
    let (_, unapproved) = call(&env, Method::POST, RENAME, json!({})).await;
    assert_eq!(
        unapproved["kept_from_previous_deployment"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    seen.empty();
    let approved = json!({"expected_containers":{"p1":id}});
    let (code, r) = call(&env, Method::POST, RENAME, approved.clone()).await;
    assert_eq!(code, 200, "{r}");
    assert_eq!(
        r,
        json!({"status":"renamed","kept_from_previous_deployment":[]})
    );
    seen.take(Method::GET, SEND);
    let sent = seen.take(Method::POST, SEND).body;
    assert_eq!(sent["only_if_running"], true);
    assert_eq!(sent["expected_container"], id);
    assert_eq!(count(&env, "SELECT rename_pending FROM proxied_copies"), 0);
    call(&env, Method::POST, RENAME, approved.clone()).await;
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE proxied_copies SET stopped_by_cap=1,rename_pending=1",
            [],
        )
        .unwrap()
    });
    let (_, r) = call(&env, Method::POST, RENAME, approved).await;
    assert!(
        r["kept_from_previous_deployment"][0]
            .as_str()
            .unwrap()
            .contains("stopped")
    );
    assert_eq!(count(&env, "SELECT rename_pending FROM proxied_copies"), 1);
    seen.empty();
}
#[tokio::test]
async fn s6b2_identity_shared_then_confirmed() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    insert_worker(
        &env.store,
        "other",
        "Other",
        "http://example.invalid",
        "offline",
        None,
        "[]",
    );
    let old = env.store.fernet().encrypt_value("new-box").unwrap();
    let other = env.store.fernet().encrypt_value("SHARED").unwrap();
    env.store.with_connection(|c|{
        for (id,enc) in [(1,old),(2,other)]{
            c.execute("INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source) VALUES('honeygain',?,'1','env','HONEYGAIN_DEVICE_NAME',?,'deploy')",rusqlite::params![id,enc]).unwrap();
        }
    });
    let path = "/api/identities/1/change";
    for value in ["new-box", "two words", "cashpilot-{hostname}"] {
        assert_eq!(
            call(&env, Method::POST, path, json!({"value":value}))
                .await
                .0,
            400
        );
    }
    let (code, r) = call(&env, Method::POST, path, json!({"value":"shared"})).await;
    assert_eq!(code, 409, "{r}");
    assert_eq!(r["detail"]["error"], "identity_in_use");
    assert_eq!(
        call(
            &env,
            Method::POST,
            path,
            json!({"value":"fresh","expected_containers":{"1":42}})
        )
        .await
        .0,
        422
    );
    seen.empty();
    let (code,r)=call(&env,Method::POST,path,json!({"value":" shared ","allow_shared_identity":true,"expected_containers":{"1":"none","p1":"a".repeat(64)}})).await;
    assert_eq!(code, 200, "{r}");
    seen.take(
        Method::GET,
        "/api/containers/honeygain/deploy-checked?instance=1",
    );
    assert_eq!(
        seen.take(Method::POST, "/api/containers/honeygain/deploy-checked")
            .body["env"]["HONEYGAIN_DEVICE_NAME"],
        "shared"
    );
    seen.take(Method::GET, SEND);
    assert_eq!(
        seen.take(Method::POST, SEND).body["earner"]["env"]["HONEYGAIN_DEVICE_NAME"],
        "shared-p1"
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM audit_events WHERE action='identity_change' AND outcome='changed' AND worker_id=1"
        ),
        1
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM device_identities WHERE worker_id=1 AND status='active'"
        ),
        2
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM device_identities WHERE id=1 AND status='retired'"
        ),
        1
    );
    seen.empty();
}

/// The id is changed by then: an error would make the owner change it again, and stopping
/// there left the proxied copies on the old id.
#[test]
fn an_identity_change_succeeds_when_only_its_audit_row_cannot_be_written() {
    const NAME: &str =
        "worker_api::an_identity_change_succeeds_when_only_its_audit_row_cannot_be_written";
    const CHILD: &str = "CASHPILOT_TEST_AUDIT_REFUSED";
    if std::env::var_os(CHILD).is_some() {
        return tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(change_without_audit_row());
    }
    // The server writes its log to stderr, so a child process is what makes it readable.
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&child.stderr);
    let ran = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success(), "{log}");
    assert!(ran.contains("1 passed"), "{ran}");
    let lines: Vec<_> = log.lines().filter(|l| l.contains("audit row")).collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(
        lines[0].contains("identity_change \"honeygain|HONEYGAIN_DEVICE_NAME|copy 1\" changed"),
        "{log}"
    );
    for private in ["new-box", "fresh-name", &runtime_pw()] {
        assert!(!log.contains(private), "the log shows a private value");
    }
}

async fn change_without_audit_row() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    let old = env.store.fernet().encrypt_value("new-box").unwrap();
    env.store.with_connection(|c| {
        c.execute("INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source) VALUES('honeygain',1,'1','env','HONEYGAIN_DEVICE_NAME',?,'deploy')", [old]).unwrap();
        c.execute_batch("CREATE TRIGGER refuse_audit BEFORE INSERT ON audit_events BEGIN SELECT RAISE(ABORT,'refused'); END;").unwrap();
    });
    let (code, reply) = call(
        &env,
        Method::POST,
        "/api/identities/1/change",
        json!({"value":"fresh-name","expected_containers":{"1":"none","p1":"a".repeat(64)}}),
    )
    .await;
    assert_eq!(code, 200, "{reply}");
    let deploy = "/api/containers/honeygain/deploy-checked";
    seen.take(Method::GET, &format!("{deploy}?instance=1"));
    let sent = seen.take(Method::POST, deploy).body;
    assert_eq!(sent["env"]["HONEYGAIN_DEVICE_NAME"], "fresh-name");
    seen.take(Method::GET, SEND);
    let copy = seen.take(Method::POST, SEND).body;
    assert_eq!(
        copy["earner"]["env"]["HONEYGAIN_DEVICE_NAME"],
        "fresh-name-p1"
    );
    assert_eq!(count(&env, "SELECT count(*) FROM audit_events"), 0);
}

#[tokio::test]
async fn s6b2_malformed_identity_reply_does_not_retire_or_audit() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    let old = env.store.fernet().encrypt_value("new-box").unwrap();
    env.store.with_connection(|c| {
        c.execute("INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source) VALUES('honeygain',1,'1','env','HONEYGAIN_DEVICE_NAME',?,'deploy')", [old]).unwrap();
    });
    set_worker_mode(&seen, WorkerMode::MalformedJson);
    let (status, body) = call(
        &env,
        Method::POST,
        "/api/identities/1/change",
        json!({"value":"fresh","allow_shared_identity":true,"expected_containers":{"1":"none"}}),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM device_identities WHERE status='retired'"
        ),
        0
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM audit_events WHERE action='identity_change'"
        ),
        0
    );
}

#[tokio::test]
async fn s6b2_concurrent_identity_replacements_serialize_on_service_claim() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    let old = env.store.fernet().encrypt_value("new-box").unwrap();
    env.store.with_connection(|c| {
        c.execute("INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source) VALUES('honeygain',1,'1','env','HONEYGAIN_DEVICE_NAME',?,'deploy')", [old]).unwrap();
    });
    let app1 = env.app.clone();
    let app2 = env.app.clone();
    let cookie = env.owner_cookie.clone();
    let request = |value: &'static str| {
        req(
            Method::POST,
            "/api/identities/1/change",
            &cookie,
            Some(
                json!({"value":value,"allow_shared_identity":true,"expected_containers":{"1":"none"}}),
            ),
        )
    };
    let (first, second) = tokio::join!(
        app1.oneshot(request("fresh-one")),
        app2.oneshot(request("fresh-two"))
    );
    let mut statuses = vec![first.unwrap().status(), second.unwrap().status()];
    statuses.sort();
    assert_eq!(statuses, vec![StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM audit_events WHERE action='identity_change' AND outcome='changed'"
        ),
        1
    );
    assert!(!seen.0.lock().unwrap().is_empty());
    seen.0.lock().unwrap().clear();
}
#[tokio::test]
async fn s6b2_check_now_has_one_job_and_does_not_stamp_day() {
    let (env, seen) = setup().await;
    let config = r#"{"mode":"notify","last_run":"2026-12-19"}"#;
    env.store.set_config("image_updates", config).unwrap();
    env.store.with_connection(|c|c.execute("UPDATE workers SET containers=?,system_info=?",rusqlite::params![json!([{"slug":"honeygain","deployed_by":"worker"},{"slug":"honeygain","deployed_by":"worker"},{"slug":"other","deployed_by":"external"}]).to_string(),json!({"features":["image_updates"]}).to_string()]).unwrap());
    let path = "/api/image-updates/run";
    assert_eq!(
        call(&env, Method::POST, path, json!({})).await,
        (StatusCode::OK, json!({"status":"started"}))
    );
    assert_eq!(
        call(&env, Method::POST, path, json!({})).await,
        (
            StatusCode::CONFLICT,
            json!({"detail":"A check is already running."})
        )
    );
    assert!(env.image_updates.running());
    wait_result(&env, "available").await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while env.image_updates.running() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let notices = env.image_updates.alerts();
    assert_eq!(notices[0]["category"], "notice");
    assert_eq!(notices[0]["focus_target"], "1|honeygain");
    assert_eq!(
        env.store.get_config("image_updates").unwrap().as_deref(),
        Some(config)
    );
    assert_eq!(
        seen.take(Method::POST, "/api/containers/honeygain/image-check")
            .body,
        Value::Null
    );
    seen.empty();
}

#[tokio::test]
async fn s6b2_malformed_image_check_keeps_existing_bell_alert() {
    let (env, seen) = setup().await;
    env.store
        .set_config("image_updates", r#"{"mode":"notify"}"#)
        .unwrap();
    env.store.with_connection(|c| {
        c.execute("UPDATE workers SET containers=?,system_info=?", rusqlite::params![
            json!([{"slug":"honeygain","deployed_by":"worker"}]).to_string(),
            json!({"features":["image_updates"]}).to_string()
        ]).unwrap();
        c.execute("INSERT INTO image_updates(worker_id,slug,result,new_image) VALUES(1,'honeygain','available','new')", []).unwrap();
    });
    env.store
        .record_alert("image_update", "1|honeygain", "existing", None, None)
        .unwrap();
    set_worker_mode(&seen, WorkerMode::MalformedJson);
    assert_eq!(
        call(&env, Method::POST, "/api/image-updates/run", json!({}))
            .await
            .0,
        StatusCode::OK
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while env.image_updates.running() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let cleared = env
        .store
        .get_config("image_updates_cleared")
        .unwrap()
        .unwrap_or_default();
    assert!(
        !cleared.contains("1|honeygain"),
        "malformed check was cleared"
    );
    assert!(
        env.image_updates
            .alerts()
            .iter()
            .any(|entry| entry["focus_target"] == "1|honeygain"),
        "existing image-update bell alert disappeared"
    );
}

#[tokio::test]
async fn confirmation_check_requires_step_up_for_critical_custom_image() {
    let (env, seen) = setup().await;
    let (status, body) = call(
        &env,
        Method::POST,
        "/api/deploy/proxybase-xyz",
        json!({"image":"example/other:latest"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["detail"]["error"], "step_up_required");
    seen.empty();
}

#[test]
fn plan_tracks_implemented_service_routes_and_carried_image_tick() {
    let plan = include_str!("../../../../PLAN.md");
    assert!(plan.contains("| `GET /api/services/available` | IMPLEMENTED |"));
    assert!(plan.contains("| `GET /api/services/{slug}` | IMPLEMENTED |"));
    assert!(plan.contains("Scheduled image-update tick (`Job::ImageUpdates`) | IMPLEMENTED"));
}
async fn wait_result(env: &TestEnv, result: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(8),async{
        while count(env,&format!("SELECT COUNT(*) FROM image_updates WHERE worker_id=1 AND result='{result}' AND new_image='new' AND old_image='old'"))==0{
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }).await.unwrap();
}

#[tokio::test]
async fn s6b2_automatic_update_uses_checked_deploy_and_holds_rollback() {
    let (env, seen) = setup().await;
    env.store
        .set_config("image_updates", r#"{"mode":"auto"}"#)
        .unwrap();
    let enc = env
        .store
        .fernet()
        .encrypt_value(&honey().to_string())
        .unwrap();
    env.store.with_connection(|c|{
        c.execute("INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'honeygain',?)",[enc]).unwrap();
        c.execute("UPDATE workers SET containers=?,system_info=?",rusqlite::params![json!([{"slug":"honeygain","deployed_by":"worker","container_id":"a".repeat(12),"shape":{}}]).to_string(),json!({"features":["image_updates"]}).to_string()]).unwrap();
    });
    assert_eq!(
        call(&env, Method::POST, "/api/image-updates/run", json!({}))
            .await
            .0,
        200
    );
    wait_result(&env, "rolled_back").await;
    seen.take(Method::POST, "/api/containers/honeygain/image-check");
    seen.take(
        Method::GET,
        "/api/containers/honeygain/deploy-checked?instance=1",
    );
    let sent = seen
        .take(Method::POST, "/api/containers/honeygain/deploy-checked")
        .body;
    assert_eq!(sent["settle_seconds"], 120);
    assert_eq!(sent["expect_image"], "new");
    assert_eq!(sent["expected_container"], "a".repeat(64));
    assert_eq!(count(&env, "SELECT count(*) FROM deployments"), 0);
    seen.empty();
}

#[tokio::test]
async fn s6b2_auto_image_update_unknown_slug_is_skipped() {
    let (env, seen) = setup().await;
    env.store
        .set_config("image_updates", r#"{"mode":"auto"}"#)
        .unwrap();
    env.store.with_connection(|c| {
        c.execute("UPDATE workers SET containers=?,system_info=?", rusqlite::params![
            json!([{"slug":"unknown","deployed_by":"worker","container_id":"a".repeat(64),"image_id":"old","status":"running"}]).to_string(),
            json!({"features":["image_updates"]}).to_string()
        ]).unwrap();
    });
    assert_eq!(
        call(&env, Method::POST, "/api/image-updates/run", json!({}))
            .await
            .0,
        StatusCode::OK
    );
    wait_result(&env, "skipped").await;
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM image_updates WHERE slug='unknown' AND result='skipped'"
        ),
        1
    );
    seen.take(Method::POST, "/api/containers/unknown/image-check");
    seen.empty();
}

#[tokio::test]
async fn s6b2_admin_key_cannot_change_device_identity() {
    let (env, seen) = setup().await;
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/identities/1/change")
        .header(
            header::AUTHORIZATION,
            format!("Bearer {}", runtime_secret("adm", 2)),
        )
        .body(Body::empty())
        .unwrap();
    let response = env.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 403);
    let detail: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024).await.unwrap()).unwrap();
    assert_eq!(
        detail["detail"],
        "Sign in to the dashboard as the owner to see device ids"
    );
    assert_eq!(
        call(&env, Method::POST, "/api/identities/bad/change", json!({}))
            .await
            .0,
        422
    );
    seen.empty();
}

#[tokio::test]
async fn s6b2_definitive_failure_removes_only_new_records_but_timeout_keeps_them() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    env.store.with_connection(|c|{
        for id in [2,3]{
            c.execute("INSERT INTO proxies(id,definition_encrypted,state) SELECT ?,definition_encrypted,state FROM proxies WHERE id=1",[id]).unwrap();
        }
    });
    for (pid, status, count_after) in [(2, 409, 1), (3, 504, 2)] {
        let (code, r) = call(
            &env,
            Method::POST,
            &format!("/api/proxies/{pid}/copies"),
            json!({"worker_id":1,"slug":"honeygain","acknowledged":["account_risk"]}),
        )
        .await;
        assert_eq!(code, status, "{r}");
        let path = format!("/api/proxied/honeygain/{pid}/deploy");
        seen.take(Method::GET, &path);
        let body = seen.take(Method::POST, &path).body;
        assert_eq!(
            body["earner"]["env"]["HONEYGAIN_DEVICE_NAME"],
            format!("new-box-p{pid}")
        );
        assert_eq!(
            count(&env, "SELECT count(*) FROM proxied_copies"),
            count_after
        );
        assert_eq!(count(&env, "SELECT count(*) FROM device_identities"), 0);
    }
    seen.empty();
}

#[tokio::test]
async fn worker_routes_integer_matches_3x_and_proxy_delete_patch_agree() {
    // Expected status/types recorded from real 3.x FastAPI TestClient against
    // DELETE/PATCH /api/proxies/{id} and GET /api/update-info?worker_id=...
    // (64-bit overflow returns 422 int_parsing_size per PLAN.md).
    let (env, _seen) = setup().await;
    let proxy_cases: &[(&str, StatusCode, Option<&str>)] = &[
        ("1_0", StatusCode::NOT_FOUND, None),
        ("1_0.00", StatusCode::NOT_FOUND, None),
        ("1.0", StatusCode::NOT_FOUND, None),
        ("1.5", StatusCode::UNPROCESSABLE_ENTITY, Some("int_parsing")),
        ("abc", StatusCode::UNPROCESSABLE_ENTITY, Some("int_parsing")),
        (
            "99999999999999999999",
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("int_parsing_size"),
        ),
    ];
    for &(raw, expected_status, expected_type) in proxy_cases {
        let path = format!("/api/proxies/{raw}");
        let del = call(&env, Method::DELETE, &path, Value::Null).await;
        let pat = call(&env, Method::PATCH, &path, json!({})).await;
        assert_eq!(del.0, expected_status, "DELETE {path}: {}", del.1);
        assert_eq!(pat.0, expected_status, "PATCH {path}: {}", pat.1);
        assert_eq!(
            del, pat,
            "DELETE and PATCH /api/proxies/{raw} must give the same answer"
        );
        if let Some(kind) = expected_type {
            assert_eq!(pat.1["detail"][0]["type"], kind, "PATCH {path}: {}", pat.1);
            assert_eq!(
                pat.1["detail"][0]["loc"],
                json!(["path", "proxy_id"]),
                "PATCH {path}: {}",
                pat.1
            );
        }
    }

    let query_cases: &[(&str, StatusCode, Option<&str>)] = &[
        ("1_0", StatusCode::NOT_FOUND, None),
        ("1_0.00", StatusCode::NOT_FOUND, None),
        ("1.0", StatusCode::OK, None),
        ("1.5", StatusCode::UNPROCESSABLE_ENTITY, Some("int_parsing")),
        (
            "99999999999999999999",
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("int_parsing_size"),
        ),
    ];
    for &(raw, expected_status, expected_type) in query_cases {
        let path = format!("/api/update-info?worker_id={raw}");
        let (st, body) = call(&env, Method::GET, &path, Value::Null).await;
        assert_eq!(st, expected_status, "GET {path}: {body}");
        if let Some(kind) = expected_type {
            assert_eq!(body["detail"][0]["type"], kind, "GET {path}: {body}");
            assert_eq!(
                body["detail"][0]["loc"],
                json!(["query", "worker_id"]),
                "GET {path}: {body}"
            );
        }
    }
}

#[tokio::test]
async fn worker_routes_model_distinguishes_null_from_empty_body() {
    let (env, _seen) = setup().await;
    let send_raw = |path: &str, raw: &'static [u8]| {
        let app = env.app.clone();
        let cookie = env.owner_cookie.clone();
        let path = path.to_owned();
        async move {
            let mut req = Request::builder()
                .method(Method::POST)
                .uri(&path)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::COOKIE, cookie);
            if !raw.is_empty() {
                req = req.header(header::CONTENT_TYPE, "application/json");
            }
            let resp = app
                .oneshot(req.body(Body::from(raw)).unwrap())
                .await
                .unwrap();
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (status, body)
        }
    };

    // Required model bodies: null -> 422 model_attributes_type; empty -> 422 missing.
    for path in [
        "/api/proxies/1/copies",
        "/api/services/sia-hostd/wallet-seed/reveal",
    ] {
        let (st, body) = send_raw(path, b"null").await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{path} null: {body}");
        assert_eq!(
            body["detail"][0]["type"], "model_attributes_type",
            "{path} null: {body}"
        );
        assert_eq!(
            body["detail"][0]["loc"],
            json!(["body"]),
            "{path} null: {body}"
        );

        let (st, body) = send_raw(path, b"").await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{path} empty: {body}");
        assert_eq!(body["detail"][0]["type"], "missing", "{path} empty: {body}");
        assert_eq!(
            body["detail"][0]["loc"],
            json!(["body"]),
            "{path} empty: {body}"
        );
    }

    // Optional model body: null and empty both remain valid (reach the handler).
    for raw in [b"null".as_slice(), b"".as_slice()] {
        let (st, body) = send_raw("/api/update", raw).await;
        assert_ne!(
            st,
            StatusCode::UNPROCESSABLE_ENTITY,
            "/api/update {:?} must not fail validation: {body}",
            std::str::from_utf8(raw)
        );
    }
}

#[tokio::test]
async fn proxy_patch_accepts_3x_numeric_spellings() {
    // Expected values recorded from real 3.x app/proxies.py:clean_definition.
    let (env, _seen) = setup().await;
    seed_proxy(&env, false);

    let (st, body) = call(
        &env,
        Method::PATCH,
        "/api/proxies/1",
        json!({"cap_gb": "1_000"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "cap_gb 1_000: {body}");
    assert_eq!(body["cap"]["cap_bytes"], json!(1_000_000_000_000i64));

    let (st, body) = call(
        &env,
        Method::PATCH,
        "/api/proxies/1",
        json!({"cap_gb": true}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "cap_gb true: {body}");
    assert_eq!(body["cap"]["cap_bytes"], json!(1_000_000_000i64));

    let (st, body) = call(
        &env,
        Method::PATCH,
        "/api/proxies/1",
        json!({"port": "80_80"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "port 80_80: {body}");
    assert_eq!(body["port"], json!(8080));

    let (st, body) = call(
        &env,
        Method::PATCH,
        "/api/proxies/1",
        json!({"reset_day": "1_0"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "reset_day 1_0: {body}");
    assert_eq!(body["cap"]["reset_day"], json!(10));

    let (st, body) = call(
        &env,
        Method::PATCH,
        "/api/proxies/1",
        json!({"cap_threshold_pct": "5_0"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "cap_threshold_pct 5_0: {body}");
    assert_eq!(body["cap"]["threshold_pct"], json!(50));

    // Empty list must return 400 (never clear cap_gb or reset_day).
    for patch in [json!({"cap_gb": []}), json!({"reset_day": []})] {
        let (st, body) = call(&env, Method::PATCH, "/api/proxies/1", patch.clone()).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "PATCH {patch}: {body}");
    }

    // WireGuard MTU and PersistentKeepalive accept 3.x underscore integer spellings.
    let key = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    let wg_cfg = format!(
        "[Interface]\nPrivateKey = {key}\nAddress = 10.66.0.2/32\nMTU = 1_420\n\
         [Peer]\nPublicKey = {key}\nEndpoint = 198.51.100.10:51820\nAllowedIPs = 0.0.0.0/0\nPersistentKeepalive = 2_5\n"
    );
    let (st, body) = call(
        &env,
        Method::PATCH,
        "/api/proxies/1",
        json!({"kind": "wireguard", "wg_config": wg_cfg}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "wireguard underscore spellings: {body}");
    assert_eq!(body["wg"]["mtu"], json!(1420));

    // RequiredInteger accepts underscore strings and rejects oversized numbers with int_parsing_size.
    let (st, body) = call(
        &env,
        Method::POST,
        "/api/proxies/99/copies",
        json!({"worker_id": "1_0", "slug": "honeygain"}),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "RequiredInteger '1_0': {body}");

    let (st, body) = call(
        &env,
        Method::POST,
        "/api/proxies/1/copies",
        json!({"worker_id": 1e30, "slug": "honeygain"}),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "RequiredInteger 1e30: {body}"
    );
    assert_eq!(
        body,
        json!({"detail":[{"type":"int_parsing_size","loc":["body","worker_id"],"msg":"Unable to parse input string as an integer, exceeded maximum size"}]})
    );
}

#[tokio::test]
async fn validation_422_strips_input_and_ctx_on_secret_prefixes() {
    // Expected shapes recorded from real 3.x app/main.py:_validation_error_handler.
    let (env, _seen) = setup().await;
    let marker = "SECRET_MARKER_VALUE_98765";

    for (method, path, payload) in [
        (
            Method::POST,
            "/api/workers/abc/isolation-check",
            Value::Null,
        ),
        (
            Method::GET,
            "/api/services/sia-hostd/producer-state?worker_id=abc",
            Value::Null,
        ),
        (
            Method::POST,
            "/api/proxies/1/test?worker_id=abc",
            Value::Null,
        ),
        (
            Method::POST,
            "/api/services/sia-hostd/wallet-seed/reveal",
            json!({"step_up_password": [marker]}),
        ),
    ] {
        let (st, body) = call(&env, method.clone(), path, payload).await;
        assert_eq!(
            st,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{method} {path}: {body}"
        );
        let text = body.to_string();
        assert!(
            !text.contains(marker),
            "{method} {path} must never echo marker secret: {text}"
        );
        for item in body["detail"].as_array().unwrap() {
            assert!(
                item.get("input").is_none(),
                "{method} {path} must strip input: {body}"
            );
            assert!(
                item.get("ctx").is_none(),
                "{method} {path} must strip ctx: {body}"
            );
        }
    }

    // Deploy route collects query + body errors, never quotes secrets, and replaces env keys.
    let (st, body) = call(
        &env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=abc",
        json!({"env": {"MY_SECRET_KEY": 123}}),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body,
        json!({"detail":[
            {"type":"int_parsing","loc":["query","worker_id"],"msg":"Input should be a valid integer, unable to parse string as an integer"},
            {"type":"string_type","loc":["body","env","<environment key>"],"msg":"Input should be a valid string"}
        ]})
    );

    let (st, body) = call(
        &env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=abc",
        json!({"env": marker}),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(!body.to_string().contains(marker), "must not echo marker");
    assert_eq!(
        body,
        json!({"detail":[
            {"type":"int_parsing","loc":["query","worker_id"],"msg":"Input should be a valid integer, unable to parse string as an integer"},
            {"type":"dict_type","loc":["body","env"],"msg":"Input should be a valid dictionary"}
        ]})
    );

    // Proxy copy routes collect path + body / path + path errors together.
    let (st, body) = call(&env, Method::POST, "/api/proxies/x/copies", Value::Null).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body,
        json!({"detail":[
            {"type":"int_parsing","loc":["path","proxy_id"],"msg":"Input should be a valid integer, unable to parse string as an integer"},
            {"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from"}
        ]})
    );

    let (st, body) = call(
        &env,
        Method::DELETE,
        "/api/proxies/x/copies/abc/honeygain",
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body,
        json!({"detail":[
            {"type":"int_parsing","loc":["path","proxy_id"],"msg":"Input should be a valid integer, unable to parse string as an integer"},
            {"type":"int_parsing","loc":["path","worker_id"],"msg":"Input should be a valid integer, unable to parse string as an integer"}
        ]})
    );
}

#[tokio::test]
async fn routed_start_and_restart_refuse_pending_removal() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    let mut spec = honey();
    spec["route"] = json!({"proxy_id": 1});
    let enc = env.store.fernet().encrypt_value(&spec.to_string()).unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE deployment_specs SET spec_encrypted=? WHERE worker_id=1 AND slug='honeygain'",
            [enc],
        )
        .unwrap();
        c.execute(
            "INSERT OR REPLACE INTO proxied_copies(proxy_id,worker_id,slug,removing_since) VALUES(1,1,'honeygain','2026-01-01 00:00:00')",
            [],
        )
        .unwrap();
    });
    for cmd in ["start", "restart"] {
        let (code, body) = call(
            &env,
            Method::POST,
            &format!("/api/services/honeygain/{cmd}?worker_id=1"),
            Value::Null,
        )
        .await;
        assert_eq!(code, StatusCode::CONFLICT, "{cmd}: {body}");
        assert_eq!(
            body["detail"],
            json!("it was removed meanwhile"),
            "{cmd}: {body}"
        );
        seen.take(Method::POST, &format!("/api/containers/honeygain/{cmd}"));
    }
    seen.empty();
}

#[tokio::test]
async fn copy_add_preserves_record_on_502_unknown_outcome() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies(id,definition_encrypted,state) SELECT 4,definition_encrypted,state FROM proxies WHERE id=1",
            [],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/proxies/4/copies",
        json!({"worker_id":1,"slug":"honeygain","acknowledged":["account_risk"]}),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_GATEWAY, "{body}");
    seen.take(Method::GET, "/api/proxied/honeygain/4/deploy");
    seen.take(Method::POST, "/api/proxied/honeygain/4/deploy");
    assert_eq!(
        count(&env, "SELECT count(*) FROM proxied_copies WHERE proxy_id=4"),
        1,
        "HTTP 502 has outcome_unknown=true and must preserve the new copy row"
    );
    seen.empty();
}

#[tokio::test]
async fn custom_service_added_command_blocks_auto_update_while_commandless_passes() {
    // Part 1: custom service deployed without command, definition now has one -> skipped.
    {
        let (env, seen) = setup().await;
        env.store
            .set_config("image_updates", r#"{"mode":"auto"}"#)
            .unwrap();
        let rec = env
            .store
            .fernet()
            .encrypt_value(&json!({"image":"nginx:1.27","env":{}}).to_string())
            .unwrap();
        let def_cmd = env
            .store
            .fernet()
            .encrypt_value(
                &json!({"name":"Custom Cmd","image":"nginx:1.27","command":"nginx -g 'daemon off;'","env":[]})
                    .to_string(),
            )
            .unwrap();
        env.store.with_connection(|c| {
            c.execute(
                "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-cmd',?)",
                rusqlite::params![def_cmd],
            )
            .unwrap();
            c.execute(
                "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'custom-cmd',?)",
                rusqlite::params![rec],
            )
            .unwrap();
            c.execute(
                "UPDATE workers SET containers=?,system_info=?",
                rusqlite::params![
                    json!([
                        {"slug":"custom-cmd","deployed_by":"worker","container_id":"a".repeat(12),"shape":{"image":"nginx:1.27"}}
                    ])
                    .to_string(),
                    json!({"features":["image_updates"]}).to_string()
                ],
            )
            .unwrap();
        });
        assert_eq!(
            call(&env, Method::POST, "/api/image-updates/run", json!({}))
                .await
                .0,
            StatusCode::OK
        );
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            while count(
                &env,
                "SELECT COUNT(*) FROM image_updates WHERE worker_id=1 AND slug='custom-cmd'",
            ) == 0
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let cmd_result: String = env.store.with_connection(|c| {
            c.query_row(
                "SELECT result FROM image_updates WHERE worker_id=1 AND slug='custom-cmd'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            cmd_result, "skipped",
            "custom service with newly added command must be skipped and ask for redeploy"
        );
        seen.take(Method::POST, "/api/containers/custom-cmd/image-check");
        seen.empty();
    }

    // Part 2: unchanged commandless custom service -> still auto-updates.
    {
        let (env, seen) = setup().await;
        env.store
            .set_config("image_updates", r#"{"mode":"auto"}"#)
            .unwrap();
        let rec = env
            .store
            .fernet()
            .encrypt_value(&json!({"image":"nginx:1.27","env":{}}).to_string())
            .unwrap();
        let def_nocmd = env
            .store
            .fernet()
            .encrypt_value(
                &json!({"name":"Custom NoCmd","image":"nginx:1.27","env":[]}).to_string(),
            )
            .unwrap();
        env.store.with_connection(|c| {
            c.execute(
                "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-nocmd',?)",
                rusqlite::params![def_nocmd],
            )
            .unwrap();
            c.execute(
                "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'custom-nocmd',?)",
                rusqlite::params![rec],
            )
            .unwrap();
            c.execute(
                "UPDATE workers SET containers=?,system_info=?",
                rusqlite::params![
                    json!([
                        {"slug":"custom-nocmd","deployed_by":"worker","container_id":"a".repeat(12),"shape":{"image":"nginx:1.27"}}
                    ])
                    .to_string(),
                    json!({"features":["image_updates"]}).to_string()
                ],
            )
            .unwrap();
        });
        assert_eq!(
            call(&env, Method::POST, "/api/image-updates/run", json!({}))
                .await
                .0,
            StatusCode::OK
        );
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            while count(
                &env,
                "SELECT COUNT(*) FROM image_updates WHERE worker_id=1 AND slug='custom-nocmd'",
            ) == 0
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let nocmd_result: String = env.store.with_connection(|c| {
            c.query_row(
                "SELECT result FROM image_updates WHERE worker_id=1 AND slug='custom-nocmd'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            nocmd_result, "updated",
            "unchanged commandless custom service must still auto-update"
        );
        seen.take(Method::POST, "/api/containers/custom-nocmd/image-check");
        seen.take(
            Method::GET,
            "/api/containers/custom-nocmd/deploy-checked?instance=1",
        );
        seen.take(Method::POST, "/api/containers/custom-nocmd/deploy-checked");
        seen.empty();
    }
}

#[tokio::test]
async fn worker_dropped_2xx_body_returns_504_unknown_outcome_and_keeps_copy_record() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let lan_ip = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("192.0.2.1:80")?;
            s.local_addr()
        })
        .map(|a| a.ip())
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));

    for (label, raw_post_reply) in [
        (
            "content-length-truncated",
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"ok\":tr",
        ),
        (
            "chunked-truncated",
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n10\r\n{\"ok\":true",
        ),
    ] {
        let listener = tokio::net::TcpListener::bind((lan_ip, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let reply = raw_post_reply.to_owned();
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let reply = reply.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    let req_head = String::from_utf8_lossy(&buf[..n]);
                    if req_head.starts_with("GET ") {
                        let body = r#"{"expected_container":"none"}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else {
                        let _ = sock.write_all(reply.as_bytes()).await;
                    }
                    let _ = sock.shutdown().await;
                });
            }
        });

        let (env, _seen) = setup().await;
        copy_fixture(&env);
        env.store.with_connection(|c| {
            c.execute(
                "UPDATE workers SET url=? WHERE id=1",
                [format!("http://{addr}")],
            )
            .unwrap();
            c.execute(
                "INSERT INTO proxies(id,definition_encrypted,state) SELECT 5,definition_encrypted,state FROM proxies WHERE id=1",
                [],
            )
            .unwrap();
        });
        let (code, body) = call(
            &env,
            Method::POST,
            "/api/proxies/5/copies",
            json!({"worker_id":1,"slug":"honeygain","acknowledged":["account_risk"]}),
        )
        .await;
        server_task.abort();
        assert_eq!(code, StatusCode::GATEWAY_TIMEOUT, "{label}: {body}");
        assert_eq!(
            count(&env, "SELECT count(*) FROM proxied_copies WHERE proxy_id=5"),
            1,
            "{label}: dropped 2xx body must preserve the new copy row"
        );
    }
}

#[tokio::test]
async fn reveal_and_backup_refuse_public_http_worker_url_before_sending() {
    let (env, seen) = setup().await;
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET url='http://198.51.100.10:8081' WHERE id=1",
            [],
        )
        .unwrap();
    });
    let pw = runtime_pw();
    let (rev_code, rev_body) = call(
        &env,
        Method::POST,
        "/api/services/sia-hostd/wallet-seed/reveal?worker_id=1",
        json!({"step_up_password": pw}),
    )
    .await;
    assert_eq!(rev_code, StatusCode::BAD_REQUEST, "{rev_body}");
    assert!(
        rev_body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("198.51.100.10"),
        "{rev_body}"
    );

    let (bak_code, bak_body) = call(
        &env,
        Method::POST,
        "/api/payout-registry/mysterium/backup-export",
        json!({"worker_id": 1, "passphrase": pw, "passphrase_repeat": pw}),
    )
    .await;
    assert_eq!(bak_code, StatusCode::BAD_REQUEST, "{bak_body}");
    assert!(
        bak_body["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("198.51.100.10"),
        "{bak_body}"
    );
    seen.empty();
}

#[tokio::test]
async fn copy_add_preserves_record_on_200_broken_json() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies(id,definition_encrypted,state) SELECT 6,definition_encrypted,state FROM proxies WHERE id=1",
            [],
        )
        .unwrap();
        c.execute(
            r#"UPDATE workers SET system_info='{"docker_available":true,"features":["proxy_tunnel","route_at_deploy","proxied_isolation"]}' WHERE id=1"#,
            [],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/proxies/6/copies",
        json!({"worker_id":1,"slug":"honeygain","acknowledged":["account_risk"]}),
    )
    .await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["detail"], json!("Internal Server Error"));
    seen.take(Method::GET, "/api/proxied/honeygain/6/deploy");
    seen.take(Method::POST, "/api/proxied/honeygain/6/deploy");
    assert_eq!(
        count(&env, "SELECT count(*) FROM proxied_copies WHERE proxy_id=6"),
        1,
        "200 broken JSON must preserve the new copy row"
    );
    seen.empty();
}

#[tokio::test]
async fn routed_deploy_preserves_record_on_200_broken_json() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    env.store.with_connection(|c| {
        c.execute(
            "DELETE FROM deployment_specs WHERE worker_id=1 AND slug='honeygain'",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO proxies(id,definition_encrypted,state) SELECT 6,definition_encrypted,state FROM proxies WHERE id=1",
            [],
        )
        .unwrap();
        c.execute(
            r#"UPDATE workers SET system_info='{"docker_available":true,"features":["proxy_tunnel","route_at_deploy","proxied_isolation"]}' WHERE id=1"#,
            [],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/deploy/honeygain?worker_id=1",
        json!({
            "env": {"HONEYGAIN_EMAIL": "a@b.invalid", "HONEYGAIN_PASSWORD": "pw"},
            "route": 6,
            "route_acknowledged": ["account_risk", "reduced_isolation"]
        }),
    )
    .await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["detail"], json!("Internal Server Error"));
    seen.take(Method::GET, "/api/proxied/honeygain/6/deploy");
    seen.take(Method::POST, "/api/proxied/honeygain/6/deploy");
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM proxied_copies WHERE proxy_id=6 AND worker_id=1 AND slug='honeygain'"
        ),
        1,
        "200 broken JSON on routed deploy must preserve the copy row"
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM deployments WHERE slug='honeygain' AND container_id='remote'"
        ),
        1,
        "200 broken JSON on new routed deploy must save the remote deployment record"
    );
    seen.empty();
}

#[tokio::test]
async fn deploy_command_preserves_unquoted_hash_before_token() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    let def = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "name": "Custom Hash",
                "image": "nginx:1.27",
                "command": "run --tag #1 --token ${TOKEN}",
                "env": [{"key": "TOKEN", "value": "abc", "secret": false}]
            })
            .to_string(),
        )
        .unwrap();
    let rec = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "image": "nginx:1.27",
                "command": "run --tag '#1' --token abc",
                "env": {"TOKEN": "abc"}
            })
            .to_string(),
        )
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-hash',?)",
            [def],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'custom-hash',?)",
            [rec],
        )
        .unwrap();
        c.execute(
            r#"UPDATE workers SET system_info='{"docker_available":true,"features":["proxy_tunnel","route_at_deploy","proxied_isolation"]}' WHERE id=1"#,
            [],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/proxies/1/copies",
        json!({"worker_id":1,"slug":"custom-hash","acknowledged":["account_risk"]}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    seen.take(Method::GET, "/api/proxied/custom-hash/1/deploy");
    let sent = seen
        .take(Method::POST, "/api/proxied/custom-hash/1/deploy")
        .body;
    assert_eq!(
        sent["earner"]["command"],
        json!("run --tag '#1' --token abc"),
        "unquoted # must not truncate the remaining command tokens"
    );
    seen.empty();
}

#[tokio::test]
async fn copy_add_preserves_record_on_520_and_524_gateway_no_answer() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    env.store.with_connection(|c| {
        for id in [7, 8] {
            c.execute(
                "INSERT INTO proxies(id,definition_encrypted,state) SELECT ?,definition_encrypted,state FROM proxies WHERE id=1",
                [id],
            )
            .unwrap();
        }
    });
    for (pid, expected_status) in [(7, 520u16), (8, 524u16)] {
        let (code, body) = call(
            &env,
            Method::POST,
            &format!("/api/proxies/{pid}/copies"),
            json!({"worker_id":1,"slug":"honeygain","acknowledged":["account_risk"]}),
        )
        .await;
        assert_eq!(code.as_u16(), expected_status, "{body}");
        seen.take(Method::GET, &format!("/api/proxied/honeygain/{pid}/deploy"));
        seen.take(
            Method::POST,
            &format!("/api/proxied/honeygain/{pid}/deploy"),
        );
        assert_eq!(
            count(
                &env,
                &format!("SELECT count(*) FROM proxied_copies WHERE proxy_id={pid}")
            ),
            1,
            "HTTP {expected_status} is gateway no-answer and must preserve the new copy row"
        );
    }
    seen.empty();
}

#[tokio::test]
async fn proxies_page_start_refuses_pending_removal() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    env.store.with_connection(|c| {
        c.execute(
            "INSERT OR REPLACE INTO proxied_copies(proxy_id,worker_id,slug,removing_since) VALUES(1,1,'honeygain','2026-01-01 00:00:00')",
            [],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/proxies/1/copies/1/honeygain/start",
        Value::Null,
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["detail"], json!("it was removed meanwhile"));
    seen.empty();
}

#[tokio::test]
async fn auto_image_update_records_updated_even_when_server_bookkeeping_fails() {
    let (env, seen) = setup().await;
    env.store
        .set_config("image_updates", r#"{"mode":"auto"}"#)
        .unwrap();
    let rec = env
        .store
        .fernet()
        .encrypt_value(&json!({"image":"nginx:1.27","env":{}}).to_string())
        .unwrap();
    let def_nocmd = env
        .store
        .fernet()
        .encrypt_value(&json!({"name":"Custom NoCmd","image":"nginx:1.27","env":[]}).to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-nocmd',?)",
            [def_nocmd],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'custom-nocmd',?)",
            [rec],
        )
        .unwrap();
        c.execute(
            "UPDATE workers SET containers=?,system_info=?",
            rusqlite::params![
                json!([
                    {"slug":"custom-nocmd","deployed_by":"worker","container_id":"a".repeat(12),"shape":{"image":"nginx:1.27"}}
                ])
                .to_string(),
                json!({"features":["image_updates"]}).to_string()
            ],
        )
        .unwrap();
        // Force server-side bookkeeping write after worker 200 to fail.
        c.execute(
            "CREATE TRIGGER fail_dep_write BEFORE INSERT ON deployments BEGIN SELECT RAISE(ABORT, 'disk'); END",
            [],
        )
        .unwrap();
    });
    assert_eq!(
        call(&env, Method::POST, "/api/image-updates/run", json!({}))
            .await
            .0,
        StatusCode::OK
    );
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        while count(
            &env,
            "SELECT COUNT(*) FROM image_updates WHERE worker_id=1 AND slug='custom-nocmd'",
        ) == 0
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let result: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT result FROM image_updates WHERE worker_id=1 AND slug='custom-nocmd'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        result, "updated",
        "worker replaced the container and answered 200; history must record updated as in 3.x"
    );
    seen.take(Method::POST, "/api/containers/custom-nocmd/image-check");
    seen.take(
        Method::GET,
        "/api/containers/custom-nocmd/deploy-checked?instance=1",
    );
    seen.take(Method::POST, "/api/containers/custom-nocmd/deploy-checked");
    seen.empty();
}

#[tokio::test]
async fn deploy_rejects_unclosed_quote_command_with_400_before_sending() {
    let (env, seen) = setup().await;
    let def = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "name": "Bad Quote",
                "image": "nginx:1.27",
                "command": "run \"unclosed ${TOKEN}",
                "env": [{"key": "TOKEN", "value": "abc", "secret": false}]
            })
            .to_string(),
        )
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-badquote',?)",
            [def],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/deploy/custom-badquote?worker_id=1",
        json!({}),
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .contains("command"),
        "expected invalid command error, got: {body}"
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM deployment_specs WHERE slug='custom-badquote'"
        ),
        0
    );
    seen.empty();
}

#[tokio::test]
async fn auto_image_update_broken_2xx_json_returns_error_without_history_or_bell() {
    let (env, seen) = setup().await;
    env.store
        .set_config("image_updates", r#"{"mode":"auto"}"#)
        .unwrap();
    let rec = env
        .store
        .fernet()
        .encrypt_value(&json!({"image":"nginx:1.27","env":{}}).to_string())
        .unwrap();
    let def = env
        .store
        .fernet()
        .encrypt_value(&json!({"name":"Bad Json","image":"nginx:1.27","env":[]}).to_string())
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-badjson',?)",
            [def],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'custom-badjson',?)",
            [rec],
        )
        .unwrap();
        c.execute(
            "UPDATE workers SET containers=?,system_info=?",
            rusqlite::params![
                json!([{"slug":"custom-badjson","deployed_by":"worker","container_id":"a".repeat(12),"shape":{"image":"nginx:1.27"}}]).to_string(),
                json!({"features":["image_updates"]}).to_string()
            ],
        )
        .unwrap();
    });
    assert_eq!(
        call(&env, Method::POST, "/api/image-updates/run", json!({}))
            .await
            .0,
        StatusCode::OK
    );
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let (_, st) = call(&env, Method::GET, "/api/image-updates", Value::Null).await;
            if st["running"] == json!(false) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM image_updates WHERE worker_id=1 AND slug='custom-badjson'"
        ),
        0,
        "broken 2xx JSON on image update must not write a history row"
    );
    assert_eq!(
        count(
            &env,
            "SELECT count(*) FROM alerts WHERE kind='image_update'"
        ),
        0,
        "broken 2xx JSON on image update must not write a bell alert"
    );
    seen.take(Method::POST, "/api/containers/custom-badjson/image-check");
    seen.take(
        Method::GET,
        "/api/containers/custom-badjson/deploy-checked?instance=1",
    );
    seen.take(
        Method::POST,
        "/api/containers/custom-badjson/deploy-checked",
    );
    seen.empty();
}

#[tokio::test]
async fn worker_dropped_error_body_returns_504_and_keeps_copy_record() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let lan_ip = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("192.0.2.1:80")?;
            s.local_addr()
        })
        .map(|a| a.ip())
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));

    let listener = tokio::net::TcpListener::bind((lan_ip, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                let req_head = String::from_utf8_lossy(&buf[..n]);
                if req_head.starts_with("GET ") {
                    let body = r#"{"expected_container":"none"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let broken_err = "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"detail\":\"tr";
                    let _ = sock.write_all(broken_err.as_bytes()).await;
                }
                let _ = sock.shutdown().await;
            });
        }
    });

    let (env, _seen) = setup().await;
    copy_fixture(&env);
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET url=? WHERE id=1",
            [format!("http://{addr}")],
        )
        .unwrap();
        c.execute(
            "INSERT INTO proxies(id,definition_encrypted,state) SELECT 5,definition_encrypted,state FROM proxies WHERE id=1",
            [],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/proxies/5/copies",
        json!({"worker_id":1,"slug":"honeygain","acknowledged":["account_risk"]}),
    )
    .await;
    server_task.abort();
    assert_eq!(code, StatusCode::GATEWAY_TIMEOUT, "{body}");
    assert_eq!(
        count(&env, "SELECT count(*) FROM proxied_copies WHERE proxy_id=5"),
        1,
        "dropped error body must count as no answer and preserve the new copy row"
    );
}

#[tokio::test]
async fn custom_service_legacy_hostname_default_passes_auto_update() {
    let (env, seen) = setup().await;
    env.store
        .set_config("image_updates", r#"{"mode":"auto"}"#)
        .unwrap();
    let rec = env
        .store
        .fernet()
        .encrypt_value(&json!({"image":"nginx:1.27","env":{"DEV":"cashpilot"}}).to_string())
        .unwrap();
    let def = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "name": "Custom HN",
                "image": "nginx:1.27",
                "env": [{"key": "DEV", "value": "{hostname}", "secret": false}]
            })
            .to_string(),
        )
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-hn',?)",
            [def],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'custom-hn',?)",
            [rec],
        )
        .unwrap();
        c.execute(
            "UPDATE workers SET containers=?,system_info=?",
            rusqlite::params![
                json!([{"slug":"custom-hn","deployed_by":"worker","container_id":"a".repeat(12),"shape":{"image":"nginx:1.27","env_keys":["DEV"]}}]).to_string(),
                json!({"features":["image_updates"]}).to_string()
            ],
        )
        .unwrap();
    });
    assert_eq!(
        call(&env, Method::POST, "/api/image-updates/run", json!({}))
            .await
            .0,
        StatusCode::OK
    );
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        while count(
            &env,
            "SELECT COUNT(*) FROM image_updates WHERE worker_id=1 AND slug='custom-hn'",
        ) == 0
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let result: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT result FROM image_updates WHERE worker_id=1 AND slug='custom-hn'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        result, "updated",
        "legacy shared hostname prefix must be accepted for custom {{hostname}} defaults"
    );
    seen.take(Method::POST, "/api/containers/custom-hn/image-check");
    seen.take(
        Method::GET,
        "/api/containers/custom-hn/deploy-checked?instance=1",
    );
    let sent = seen
        .take(Method::POST, "/api/containers/custom-hn/deploy-checked")
        .body;
    assert_eq!(
        sent["env"]["DEV"],
        json!("cashpilot"),
        "auto image update must keep legacy device name in worker POST"
    );
    let saved_enc: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT spec_encrypted FROM deployment_specs WHERE worker_id=1 AND slug='custom-hn'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    let saved: Value =
        serde_json::from_str(&env.store.fernet().decrypt_value(&saved_enc).unwrap()).unwrap();
    assert_eq!(
        saved["env"]["DEV"],
        json!("cashpilot"),
        "auto image update must keep legacy device name in saved record"
    );
    seen.empty();
}

#[tokio::test]
async fn copy_add_allows_shared_derived_device_id() {
    let (env, seen) = setup().await;
    copy_fixture(&env);
    let enc = env.store.fernet().encrypt_value("new-box-p1").unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO workers(id,name,url,client_id,api_key_enc,key_confirmed,status,system_info) VALUES(2,'Box2','http://10.0.0.2:8081','box-2',?,1,'online','{}')",
            [&enc],
        )
        .unwrap();
        c.execute(
            "INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source,status) VALUES('honeygain',2,'1','env','HONEYGAIN_DEVICE_NAME',?,'deploy','active')",
            [&enc],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/proxies/1/copies",
        json!({"worker_id":1,"slug":"honeygain","acknowledged":["account_risk"],"expected_containers":{"p1":"a".repeat(64)}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    seen.take(Method::GET, "/api/proxied/honeygain/1/deploy");
    seen.take(Method::POST, "/api/proxied/honeygain/1/deploy");
    seen.empty();
}

#[tokio::test]
async fn broken_2xx_json_keeps_identity_hold_on_direct_and_raw_deploy() {
    // Direct deploy (first copy) keeps pending identity hold (instance='u1') on 200 broken JSON.
    {
        let (env, seen) = setup().await;
        set_worker_mode(&seen, WorkerMode::MalformedJson);
        let (code, body) = call(
            &env,
            Method::POST,
            "/api/deploy/honeygain?worker_id=1",
            json!({
                "env": {
                    "HONEYGAIN_EMAIL": "a@b.invalid",
                    "HONEYGAIN_PASSWORD": "pw",
                    "HONEYGAIN_DEVICE_NAME": "held-direct"
                },
                "expected_containers": {"1": "none"}
            }),
        )
        .await;
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(
            count(
                &env,
                "SELECT count(*) FROM device_identities WHERE slug='honeygain' AND instance='u1' AND status='active'"
            ),
            1,
            "direct deploy must keep pending identity hold on 200 broken JSON"
        );
    }

    // Raw worker command deploy keeps pending identity hold (instance='u1') on 200 broken JSON.
    {
        let (env, seen) = setup().await;
        set_worker_mode(&seen, WorkerMode::MalformedJson);
        let (code, body) = call(
            &env,
            Method::POST,
            "/api/workers/1/command",
            json!({
                "command": "deploy",
                "slug": "honeygain",
                "spec": {
                    "image": "honeygain/honeygain:0.9.0",
                    "expected_container": "none",
                    "env": {
                        "HONEYGAIN_EMAIL": "a@b.invalid",
                        "HONEYGAIN_PASSWORD": "pw",
                        "HONEYGAIN_DEVICE_NAME": "held-raw"
                    }
                }
            }),
        )
        .await;
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert_eq!(
            count(
                &env,
                "SELECT count(*) FROM device_identities WHERE slug='honeygain' AND instance='u1' AND status='active'"
            ),
            1,
            "raw command deploy must keep pending identity hold on 200 broken JSON"
        );
    }
}

fn saved_spec(env: &TestEnv, slug: &str) -> Value {
    let enc: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT spec_encrypted FROM deployment_specs WHERE worker_id=1 AND slug=?",
            [slug],
            |r| r.get(0),
        )
        .unwrap()
    });
    serde_json::from_str(&env.store.fernet().decrypt_value(&enc).unwrap()).unwrap()
}

#[tokio::test]
async fn auto_image_update_keeps_literal_hostname_template_from_record() {
    let (env, seen) = setup().await;
    env.store
        .set_config("image_updates", r#"{"mode":"auto"}"#)
        .unwrap();
    let rec = env
        .store
        .fernet()
        .encrypt_value(&json!({"image":"nginx:1.27","env":{"DEV":"{hostname}"}}).to_string())
        .unwrap();
    let def = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "name": "Custom HN",
                "image": "nginx:1.27",
                "env": [{"key": "DEV", "value": "{hostname}", "secret": false}]
            })
            .to_string(),
        )
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-hn',?)",
            [def],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'custom-hn',?)",
            [rec],
        )
        .unwrap();
        c.execute(
            "UPDATE workers SET containers=?,system_info=?",
            rusqlite::params![
                json!([{"slug":"custom-hn","deployed_by":"worker","container_id":"a".repeat(12),"shape":{"image":"nginx:1.27","env_keys":["DEV"]}}]).to_string(),
                json!({"features":["image_updates"]}).to_string()
            ],
        )
        .unwrap();
    });
    assert_eq!(
        call(&env, Method::POST, "/api/image-updates/run", json!({}))
            .await
            .0,
        StatusCode::OK
    );
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        while count(
            &env,
            "SELECT COUNT(*) FROM image_updates WHERE worker_id=1 AND slug='custom-hn'",
        ) == 0
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    seen.take(Method::POST, "/api/containers/custom-hn/image-check");
    seen.take(
        Method::GET,
        "/api/containers/custom-hn/deploy-checked?instance=1",
    );
    let sent = seen
        .take(Method::POST, "/api/containers/custom-hn/deploy-checked")
        .body;
    assert_eq!(
        sent["env"]["DEV"],
        json!("{hostname}"),
        "auto image update must keep literal {{hostname}} in worker POST"
    );
    assert_eq!(
        saved_spec(&env, "custom-hn")["env"]["DEV"],
        json!("{hostname}"),
        "auto image update must keep literal {{hostname}} in saved record"
    );
    seen.empty();
}

#[tokio::test]
async fn blank_redeploy_of_custom_service_keeps_legacy_hostname_and_command() {
    let (env, seen) = setup().await;
    let rec = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "image": "nginx:1.27",
                "command": "run --device cashpilot",
                "env": {"DEV": "cashpilot"}
            })
            .to_string(),
        )
        .unwrap();
    let def = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "name": "Custom HN",
                "image": "nginx:1.27",
                "command": "run --device ${DEV}",
                "env": [{"key": "DEV", "value": "{hostname}", "secret": false}]
            })
            .to_string(),
        )
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-hn',?)",
            [def],
        )
        .unwrap();
        c.execute(
            "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'custom-hn',?)",
            [rec],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/deploy/custom-hn?worker_id=1",
        json!({"expected_containers": {"1": "none"}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    seen.take(
        Method::GET,
        "/api/containers/custom-hn/deploy-checked?instance=1",
    );
    let sent = seen
        .take(Method::POST, "/api/containers/custom-hn/deploy-checked")
        .body;
    assert_eq!(
        sent["env"]["DEV"],
        json!("cashpilot"),
        "blank redeploy of custom service must keep cashpilot in worker POST"
    );
    assert_eq!(
        sent["command"],
        json!("run --device cashpilot"),
        "filled command in worker POST must use kept legacy name"
    );
    let saved = saved_spec(&env, "custom-hn");
    assert_eq!(
        saved["env"]["DEV"],
        json!("cashpilot"),
        "blank redeploy of custom service must keep cashpilot in saved record"
    );
    assert_eq!(
        saved["command"],
        json!("run --device cashpilot"),
        "filled command in saved record must use kept legacy name"
    );
    seen.empty();
}

#[tokio::test]
async fn running_unrecorded_service_keeps_legacy_shared_hostname_on_deploy() {
    let (env, seen) = setup().await;
    let def = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "name": "Custom HN",
                "image": "nginx:1.27",
                "env": [{"key": "DEV", "value": "{hostname}", "secret": false}]
            })
            .to_string(),
        )
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-hn',?)",
            [def],
        )
        .unwrap();
        c.execute(
            "UPDATE workers SET containers=? WHERE id=1",
            [json!([{"slug": "custom-hn", "status": "running"}]).to_string()],
        )
        .unwrap();
    });
    let (code, body) = call(
        &env,
        Method::POST,
        "/api/deploy/custom-hn?worker_id=1",
        json!({"expected_containers": {"1": "none"}}),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    seen.take(
        Method::GET,
        "/api/containers/custom-hn/deploy-checked?instance=1",
    );
    let sent = seen
        .take(Method::POST, "/api/containers/custom-hn/deploy-checked")
        .body;
    assert_eq!(
        sent["env"]["DEV"],
        json!("cashpilot"),
        "running unrecorded service must keep legacy shared name in worker POST"
    );
    assert_eq!(
        saved_spec(&env, "custom-hn")["env"]["DEV"],
        json!("cashpilot"),
        "running unrecorded service must keep legacy shared name in saved record"
    );
    seen.empty();
}

#[tokio::test]
async fn hostname_controls_new_typed_secret_and_catalog_behave_as_expected() {
    // 1. New custom deployment (no record, not running) gets per-worker name cashpilot-<8hex>;
    //    secret variable with {hostname} is never renamed to legacy cashpilot.
    {
        let (env, seen) = setup().await;
        let def = env
            .store
            .fernet()
            .encrypt_value(
                &json!({
                    "name": "Custom HN",
                    "image": "nginx:1.27",
                    "env": [
                        {"key": "DEV", "value": "{hostname}", "secret": false},
                        {"key": "SEC_DEV", "value": "{hostname}", "secret": true}
                    ]
                })
                .to_string(),
            )
            .unwrap();
        env.store.with_connection(|c| {
            c.execute(
                "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-hn',?)",
                [def],
            )
            .unwrap();
        });
        let (code, body) = call(
            &env,
            Method::POST,
            "/api/deploy/custom-hn?worker_id=1",
            json!({"expected_containers": {"1": "none"}}),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{body}");
        seen.take(
            Method::GET,
            "/api/containers/custom-hn/deploy-checked?instance=1",
        );
        let sent = seen
            .take(Method::POST, "/api/containers/custom-hn/deploy-checked")
            .body;
        let own = sent["env"]["DEV"].as_str().unwrap();
        assert!(
            own.starts_with("cashpilot-") && own.len() == "cashpilot-".len() + 8,
            "new deployment must get per-worker name, got {own:?}"
        );
        assert_eq!(sent["env"]["SEC_DEV"], json!(own));
        let saved = saved_spec(&env, "custom-hn");
        assert_eq!(saved["env"]["DEV"], json!(own));
        assert_eq!(saved["env"]["SEC_DEV"], json!(own));
        seen.empty();
    }

    // 2. Secret variable with {hostname} on a recorded legacy deploy is NOT kept as cashpilot.
    {
        let (env, seen) = setup().await;
        let rec = env
            .store
            .fernet()
            .encrypt_value(&json!({"image":"nginx:1.27","env":{"SEC_DEV":"cashpilot"}}).to_string())
            .unwrap();
        let def = env
            .store
            .fernet()
            .encrypt_value(
                &json!({
                    "name": "Custom HN",
                    "image": "nginx:1.27",
                    "env": [{"key": "SEC_DEV", "value": "{hostname}", "secret": true}]
                })
                .to_string(),
            )
            .unwrap();
        env.store.with_connection(|c| {
            c.execute(
                "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-hn',?)",
                [def],
            )
            .unwrap();
            c.execute(
                "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'custom-hn',?)",
                [rec],
            )
            .unwrap();
        });
        let (code, body) = call(
            &env,
            Method::POST,
            "/api/deploy/custom-hn?worker_id=1",
            json!({"expected_containers": {"1": "none"}}),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{body}");
        seen.take(
            Method::GET,
            "/api/containers/custom-hn/deploy-checked?instance=1",
        );
        let sent = seen
            .take(Method::POST, "/api/containers/custom-hn/deploy-checked")
            .body;
        let sec_val = sent["env"]["SEC_DEV"].as_str().unwrap();
        assert!(
            sec_val.starts_with("cashpilot-"),
            "secret variable must not be in renames list, got {sec_val:?}"
        );
        assert_eq!(
            saved_spec(&env, "custom-hn")["env"]["SEC_DEV"],
            json!(sec_val)
        );
        seen.empty();
    }

    // 3. Typed hostname wins over legacy record.
    {
        let (env, seen) = setup().await;
        let rec = env
            .store
            .fernet()
            .encrypt_value(&json!({"image":"nginx:1.27","env":{"DEV":"cashpilot"}}).to_string())
            .unwrap();
        let def = env
            .store
            .fernet()
            .encrypt_value(
                &json!({
                    "name": "Custom HN",
                    "image": "nginx:1.27",
                    "env": [{"key": "DEV", "value": "{hostname}", "secret": false}]
                })
                .to_string(),
            )
            .unwrap();
        env.store.with_connection(|c| {
            c.execute(
                "INSERT INTO custom_services(slug,definition_encrypted) VALUES('custom-hn',?)",
                [def],
            )
            .unwrap();
            c.execute(
                "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'custom-hn',?)",
                [rec],
            )
            .unwrap();
        });
        let (code, body) = call(
            &env,
            Method::POST,
            "/api/deploy/custom-hn?worker_id=1",
            json!({"hostname": "my-box", "expected_containers": {"1": "none"}}),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{body}");
        seen.take(
            Method::GET,
            "/api/containers/custom-hn/deploy-checked?instance=1",
        );
        let sent = seen
            .take(Method::POST, "/api/containers/custom-hn/deploy-checked")
            .body;
        assert_eq!(sent["env"]["DEV"], json!("my-box"));
        assert_eq!(saved_spec(&env, "custom-hn")["env"]["DEV"], json!("my-box"));
        seen.empty();
    }

    // 4. Typed value wins on catalog service; catalog service with record "cashpilot" keeps it.
    {
        let (env, seen) = setup().await;
        let mut rec = honey();
        rec["env"]["HONEYGAIN_DEVICE_NAME"] = json!("cashpilot");
        let enc = env.store.fernet().encrypt_value(&rec.to_string()).unwrap();
        env.store.with_connection(|c| {
            c.execute(
                "INSERT INTO deployment_specs(worker_id,slug,spec_encrypted) VALUES(1,'honeygain',?)",
                [enc],
            )
            .unwrap();
        });
        // Blank redeploy keeps "cashpilot".
        let (code, body) = call(
            &env,
            Method::POST,
            "/api/deploy/honeygain?worker_id=1",
            json!({"expected_containers": {"1": "none"}}),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{body}");
        seen.take(
            Method::GET,
            "/api/containers/honeygain/deploy-checked?instance=1",
        );
        let sent = seen
            .take(Method::POST, "/api/containers/honeygain/deploy-checked")
            .body;
        assert_eq!(sent["env"]["HONEYGAIN_DEVICE_NAME"], json!("cashpilot"));
        assert_eq!(
            saved_spec(&env, "honeygain")["env"]["HONEYGAIN_DEVICE_NAME"],
            json!("cashpilot")
        );

        // Typed value wins.
        let (code2, body2) = call(
            &env,
            Method::POST,
            "/api/deploy/honeygain?worker_id=1",
            json!({
                "env": {"HONEYGAIN_DEVICE_NAME": "typed-dev"},
                "expected_containers": {"1": "none"}
            }),
        )
        .await;
        assert_eq!(code2, StatusCode::OK, "{body2}");
        seen.take(
            Method::GET,
            "/api/containers/honeygain/deploy-checked?instance=1",
        );
        let sent2 = seen
            .take(Method::POST, "/api/containers/honeygain/deploy-checked")
            .body;
        assert_eq!(sent2["env"]["HONEYGAIN_DEVICE_NAME"], json!("typed-dev"));
        assert_eq!(
            saved_spec(&env, "honeygain")["env"]["HONEYGAIN_DEVICE_NAME"],
            json!("typed-dev")
        );
        seen.empty();
    }
}

fn traffmonetizer() -> Value {
    let svc: Value = serde_norway::from_str(include_str!(
        "../../../../../services/bandwidth/traffmonetizer.yml"
    ))
    .unwrap();
    svc["docker"].clone()
}

#[tokio::test]
async fn automatic_updates_leave_an_arm_worker_on_the_old_image_until_redeploy() {
    let (env, seen) = setup().await;
    env.store
        .set_config("image_updates", r#"{"mode":"auto"}"#)
        .unwrap();
    let docker = traffmonetizer();
    common::record(
        &env,
        1,
        "traffmonetizer",
        json!({"image":docker["image"],"env":{}}),
    );
    env.store.with_connection(|c| {
        c.execute("UPDATE workers SET containers=?, system_info=?",rusqlite::params![
            json!([{"slug":"traffmonetizer","deployed_by":"worker","status":"running","container_id":"a".repeat(64),"image_id":"old","shape":{}}]).to_string(),
            json!({"features":["image_updates"],"arch":"aarch64"}).to_string()
        ]).unwrap();
    });

    // A digest pin ends the check immediately. A legacy floating tag can
    // report an update but must fail the drift check before any deploy.
    for mode in [WorkerMode::Normal, WorkerMode::FloatingImage] {
        *seen.mode().lock().unwrap() = mode;
        assert_eq!(
            call(&env, Method::POST, "/api/image-updates/run", json!({}))
                .await
                .0,
            StatusCode::OK
        );
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            while env.image_updates.running() {
                tokio::task::yield_now().await
            }
        })
        .await
        .unwrap();
        seen.take(Method::POST, "/api/containers/traffmonetizer/image-check");
        seen.empty();
        if mode == WorkerMode::Normal {
            assert_eq!(count(&env, "SELECT count(*) FROM image_updates"), 0);
        } else {
            let detail:String=env.store.with_connection(|c|c.query_row("SELECT detail FROM image_updates WHERE slug='traffmonetizer' AND result='skipped'",[],|r|r.get(0)).unwrap());
            assert!(
                detail.contains(docker["image_by_arch"]["arm64"].as_str().unwrap()),
                "{detail}"
            );
        }
    }
}
