use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{WorkerAuthConfig, WorkerState, build_worker_router_with_state};
use cashpilot_worker_runtime::DockerClient;
use serde_json::Value;
use tower::ServiceExt;

mod common;
use common::{FakeDockerState, spawn_fake_docker};

struct Fixture {
    dir: tempfile::TempDir,
    docker: Arc<Mutex<FakeDockerState>>,
    client: DockerClient,
}

impl Fixture {
    async fn new() -> Self {
        let docker = Arc::new(Mutex::new(FakeDockerState::default()));
        Self {
            dir: tempfile::tempdir().unwrap(),
            client: spawn_fake_docker(docker.clone()).await,
            docker,
        }
    }

    fn router(&self, auth: WorkerAuthConfig) -> Router {
        let mut state = WorkerState::new(auth, self.client.clone());
        state.data_dir = self.dir.path().to_path_buf();
        state.raw_socket = self.dir.path().join("docker.sock");
        state.secure_vm_ask_dir = self.dir.path().join("vm-ask");
        state.proxy_digest_path = self.dir.path().join("proxy-digest");
        build_worker_router_with_state(Arc::new(state))
    }
}

fn load_worker_routes_from_compat() -> Vec<(Method, String)> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/http/routes.jsonl");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let mut routes = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let val: Value = serde_json::from_str(line).expect("valid JSONL line");
        let obj = val.as_object().expect("JSON object");
        for key in obj.keys() {
            if let Some(rest) = key.strip_prefix("worker ") {
                let mut parts = rest.splitn(2, ' ');
                let method = Method::from_bytes(parts.next().unwrap().as_bytes()).unwrap();
                let tmpl = parts.next().unwrap();
                let concrete = tmpl
                    .replace("{slug}", "honeygain")
                    .replace("{instance}", "1")
                    .replace("{proxy_id}", "1");
                routes.push((method, concrete));
            }
        }
    }
    assert_eq!(
        routes.len(),
        45,
        "expected 45 worker routes in routes.jsonl"
    );
    routes
}

fn is_public(method: &Method, path: &str) -> bool {
    (*method == Method::GET && path == "/api/health")
        || (matches!(*method, Method::GET | Method::HEAD)
            && matches!(
                path,
                "/docs" | "/docs/oauth2-redirect" | "/openapi.json" | "/redoc"
            ))
}

#[tokio::test]
async fn worker_accepts_shared_fleet_key_for_enrollment_only_and_returns_503_when_unconfigured() {
    let fixture = Fixture::new().await;
    let own = uuid::Uuid::new_v4().to_string();
    let fleet = uuid::Uuid::new_v4().to_string();
    // 1. No key configured (including a token-only worker before enrollment) -> 503.
    let unconfigured = fixture.router(WorkerAuthConfig {
        worker_key: None,
        fleet_key: None,
        key_pending: false,
        worker_name: "box-unconfigured".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    });
    let resp = unconfigured
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/containers")
                .header(header::AUTHORIZATION, "Bearer anything")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    // 2. Enrolled & confirmed (worker_key set, key_pending = false): fleet key MUST be 401.
    let confirmed = fixture.router(WorkerAuthConfig {
        worker_key: Some(Secret::new(own.clone())),
        fleet_key: Some(Secret::new(fleet.clone())),
        key_pending: false,
        worker_name: "box-confirmed".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    });
    let fleet_resp = confirmed
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/containers")
                .header(header::AUTHORIZATION, format!("Bearer {fleet}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        fleet_resp.status(),
        StatusCode::UNAUTHORIZED,
        "confirmed worker must reject shared fleet key"
    );

    // Own key succeeds past auth.
    let own_resp = confirmed
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/payout-addresses")
                .header(header::AUTHORIZATION, format!("Bearer {own}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(own_resp.status(), StatusCode::OK);

    // 3. Enrolled & pending (key_pending = true): fleet key is 401; own key is accepted.
    let pending = fixture.router(WorkerAuthConfig {
        worker_key: Some(Secret::new(own.clone())),
        fleet_key: Some(Secret::new(fleet.clone())),
        key_pending: true,
        worker_name: "box-pending".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    });
    let pending_fleet = pending
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/payout-addresses")
                .header(header::AUTHORIZATION, format!("Bearer {fleet}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pending_fleet.status(), StatusCode::UNAUTHORIZED);
    let pending_own = pending
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/payout-addresses")
                .header(header::AUTHORIZATION, format!("Bearer {own}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pending_own.status(), StatusCode::OK);

    // 4. Pre-enrollment (worker_key = None, fleet_key = Some): fleet key is 401.
    let pre_enroll = fixture.router(WorkerAuthConfig {
        worker_key: None,
        fleet_key: Some(Secret::new(fleet.clone())),
        key_pending: false,
        worker_name: "box-pre".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    });
    for path in ["/", "/api/status", "/api/payout-addresses"] {
        let pre_resp = pre_enroll
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {fleet}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            pre_resp.status(),
            StatusCode::UNAUTHORIZED,
            "pre-enrollment worker must refuse shared fleet key on {path}"
        );
    }
    let health_resp = pre_enroll
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health_resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn all_45_worker_routes_from_compat_enforce_auth_and_are_wired_live() {
    let fixture = Fixture::new().await;
    let own = uuid::Uuid::new_v4().to_string();
    let routes = load_worker_routes_from_compat();
    let app = fixture.router(WorkerAuthConfig {
        worker_key: Some(Secret::new(own.clone())),
        fleet_key: Some(Secret::new(uuid::Uuid::new_v4().to_string())),
        key_pending: false,
        worker_name: "box-1".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    });

    for (method, path) in routes {
        let public = is_public(&method, &path);

        // Unauthenticated request
        let anon_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(&path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        if !public {
            assert_eq!(
                anon_resp.status(),
                StatusCode::UNAUTHORIZED,
                "protected worker route {method} {path} must reject anonymous caller"
            );
            assert_eq!(
                anon_resp
                    .headers()
                    .get(header::WWW_AUTHENTICATE)
                    .and_then(|v| v.to_str().ok()),
                Some("Bearer")
            );
        } else if method == Method::GET && path == "/api/health" {
            // Freshly started worker with no UI_URL and no sustained Docker outage is 200 ok.
            assert_eq!(anon_resp.status(), StatusCode::OK);
            let body = to_bytes(anon_resp.into_body(), 16 * 1024).await.unwrap();
            let json: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["status"], "ok");
            assert_eq!(json["worker"], "box-1");
        } else {
            // Public docs routes (GET + HEAD) return 200 OK.
            assert_eq!(
                anon_resp.status(),
                StatusCode::OK,
                "public docs route {method} {path} must return 200"
            );
        }

        // Authenticated with own key: every route is wired. Only the routes whose 3.x work is
        // not ported yet (rust/PLAN.md, CARRIED) answer 501, and then with the refusal envelope.
        if !(method == Method::GET && path == "/api/health") {
            let auth_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method.clone())
                        .uri(&path)
                        .header(header::AUTHORIZATION, format!("Bearer {own}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = auth_resp.status();
            assert_ne!(
                status,
                StatusCode::METHOD_NOT_ALLOWED,
                "wired worker route {method} {path} must be registered for its method"
            );
            if status == StatusCode::NOT_IMPLEMENTED {
                let fails_closed = path.starts_with("/api/proxied/")
                    && !(method == Method::GET
                        && (path.ends_with("/deploy") || path.ends_with("/logs")));
                assert!(
                    fails_closed,
                    "only the unported proxied copy routes refuse here, not {method} {path}"
                );
                let body = to_bytes(auth_resp.into_body(), 16 * 1024).await.unwrap();
                let json: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(
                    json["detail"]["error"], "not_implemented_in_rust_yet",
                    "{method} {path}"
                );
            }
        }
    }
    assert!(
        fixture
            .docker
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|request| request.starts_with("GET /containers/json")),
        "the authenticated route sweep must reach the disposable Docker Engine"
    );
}

/// F10: CASHPILOT_ENROLL_TOKEN suppresses `.fleet_key` fallback when no env key is set,
/// and `.worker_key_pending` file is not used.
#[test]
fn f10_worker_enroll_token_suppresses_fleet_key_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();
    std::fs::write(fleet_dir.join(".fleet_key"), "shared-disk-key\n").unwrap();
    std::fs::write(data_dir.join(".worker_key_pending"), "1").unwrap();

    let env = cashpilot_config::Env::from_pairs([("CASHPILOT_ENROLL_TOKEN", "cpe_testtoken123")]);
    let loaded = cashpilot_config::WorkerSettings::read(&env, "box-1");
    let settings = loaded.settings.expect("valid worker settings");
    let cfg =
        cashpilot_worker::resolve_worker_auth(&env, &settings, &data_dir, &fleet_dir).unwrap();
    assert!(
        cfg.fleet_key.is_none(),
        "CASHPILOT_ENROLL_TOKEN without env key must not fall back to .fleet_key"
    );
    assert!(
        !cfg.key_pending,
        "key_pending must not be loaded from .worker_key_pending file"
    );

    // File-backed CASHPILOT_ENROLL_TOKEN_FILE also suppresses `.fleet_key` fallback.
    let token_file = dir.path().join("enroll.tok");
    let token_val = ["cpe", "file", "tok", "123"].join("_");
    std::fs::write(&token_file, format!("{token_val}\n")).unwrap();
    let token_file_str = token_file.to_str().unwrap().to_owned();
    let env_file = cashpilot_config::Env::from_pairs([(
        "CASHPILOT_ENROLL_TOKEN_FILE",
        token_file_str.as_str(),
    )]);
    let cfg_file =
        cashpilot_worker::resolve_worker_auth(&env_file, &settings, &data_dir, &fleet_dir).unwrap();
    assert!(
        cfg_file.fleet_key.is_none(),
        "CASHPILOT_ENROLL_TOKEN_FILE without env key must not fall back to .fleet_key"
    );

    // A shared key of only spaces is no key, so the token is still used.
    let env_blank = cashpilot_config::Env::from_pairs([
        ("CASHPILOT_ENROLL_TOKEN", token_val.as_str()),
        ("CASHPILOT_API_KEY", "   "),
    ]);
    let cfg_blank =
        cashpilot_worker::resolve_worker_auth(&env_blank, &settings, &data_dir, &fleet_dir)
            .unwrap();
    assert!(cfg_blank.fleet_key.is_none());

    // Without CASHPILOT_ENROLL_TOKEN, `.fleet_key` fallback still works.
    let env_plain = cashpilot_config::Env::from_pairs([] as [(&str, &str); 0]);
    let cfg_plain =
        cashpilot_worker::resolve_worker_auth(&env_plain, &settings, &data_dir, &fleet_dir)
            .unwrap();
    assert_eq!(
        cfg_plain.fleet_key.as_ref().map(|s| s.expose()),
        Some("shared-disk-key")
    );
}

/// An explicit `CASHPILOT_API_KEY_FILE` or `CASHPILOT_ENROLL_TOKEN_FILE` that cannot be read
/// when the listener starts fails closed. Treating it as unset would serve with the stored
/// `.fleet_key` instead of the key startup validation accepted.
#[test]
fn unreadable_explicit_key_files_fail_closed_instead_of_falling_back() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();
    std::fs::write(fleet_dir.join(".fleet_key"), "shared-disk-key\n").unwrap();
    let settings = cashpilot_config::WorkerSettings::read(
        &cashpilot_config::Env::from_pairs([] as [(&str, &str); 0]),
        "box-1",
    )
    .settings
    .expect("valid worker settings");
    let missing = dir.path().join("gone.txt");
    let empty = dir.path().join("empty.txt");
    std::fs::write(&empty, "  \n").unwrap();

    for name in ["CASHPILOT_API_KEY_FILE", "CASHPILOT_ENROLL_TOKEN_FILE"] {
        for path in [&missing, &empty] {
            let env = cashpilot_config::Env::from_pairs([(name, path.to_str().unwrap())]);
            let result =
                cashpilot_worker::resolve_worker_auth(&env, &settings, &data_dir, &fleet_dir);
            let Err(error) = result else {
                panic!("{name} pointing at {} must fail closed", path.display());
            };
            assert!(error.starts_with(name), "unexpected error: {error}");
        }
    }
}

/// `.worker_key` is read only when it is a small regular file (app/worker_api.py:216-222).
/// A FIFO with no writer must not block startup, and an oversized file is not a key.
#[cfg(unix)]
#[test]
fn worker_key_fifo_or_oversized_file_never_blocks_and_is_not_a_key() {
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let key_path = data_dir.join(".worker_key");
    let made = std::process::Command::new("mkfifo")
        .arg(&key_path)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo failed");
    let env = cashpilot_config::Env::from_pairs([] as [(&str, &str); 0]);
    let settings = cashpilot_config::WorkerSettings::read(&env, "box-1")
        .settings
        .expect("valid worker settings");

    let (tx, rx) = std::sync::mpsc::channel();
    let (thread_data, thread_fleet) = (data_dir.clone(), fleet_dir.clone());
    std::thread::spawn(move || {
        let env = cashpilot_config::Env::from_pairs([] as [(&str, &str); 0]);
        let settings = cashpilot_config::WorkerSettings::read(&env, "box-1")
            .settings
            .expect("valid worker settings");
        let cfg =
            cashpilot_worker::resolve_worker_auth(&env, &settings, &thread_data, &thread_fleet);
        let _ = tx.send(cfg.map(|c| c.worker_key.is_none()));
    });
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(result) => assert_eq!(result, Ok(true), "a FIFO is not a worker key"),
        Err(_) => {
            // Unblock the stuck reader before failing.
            drop(std::fs::OpenOptions::new().write(true).open(&key_path));
            panic!("reading a FIFO .worker_key blocked startup");
        }
    }

    std::fs::remove_file(&key_path).unwrap();
    std::fs::write(&key_path, "k".repeat(65 * 1024)).unwrap();
    let cfg =
        cashpilot_worker::resolve_worker_auth(&env, &settings, &data_dir, &fleet_dir).unwrap();
    assert!(
        cfg.worker_key.is_none(),
        "an oversized file is not a worker key"
    );
}
