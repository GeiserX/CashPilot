//! Browser desktops through the real server router, with workers on real ports.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use cashpilot_config::secrets::Secret;
use cashpilot_desktop_instances::{
    DesktopInstance, ExtensionId, ExtensionState, InstanceId, InstanceStatus, Provider,
    SecurityScorecard,
};
use cashpilot_desktop_instances_api::{
    CreateDesktop, DesktopRuntime, Profile, RuntimeError, UpdateDesktop, Words, worker_routes,
};
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tower::ServiceExt;

const HOME: &str = "81.2.69.142";
const AWAY: &str = "81.2.69.160";
/// The read-only, the admin and the fleet key of the server.
const KEYS: [&str; 3] = [
    "read-only-key-0123456789abcdef0123456789",
    "admin-key-0123456789abcdef0123456789abcd",
    "fleet-key-0123456789abcdef0123456789abcd",
];

/// A worker that does what it is told and checks nothing.
#[derive(Default)]
struct Worker(Mutex<BTreeMap<InstanceId, DesktopInstance>>);

fn extensions(slugs: Vec<String>) -> Vec<ExtensionState> {
    let id = ExtensionId::new("flemjfpeajijmofcpgfgckfbmomdflck").unwrap();
    slugs
        .into_iter()
        .map(|slug| ExtensionState::unknown(slug, id.clone(), Provider::default()))
        .collect()
}

fn reason(code: &str) -> Option<Value> {
    Some(json!({ "code": code, "params": { "network": "the-net" } }))
}

fn catalog(language: &str) -> Value {
    let path = format!(
        "{}/../../../app/i18n/{language}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut all: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    // A translation is kept next to the hash of its English text.
    for entry in all.as_object_mut().unwrap().values_mut() {
        if entry["text"].is_string() {
            *entry = entry["text"].take();
        }
    }
    all
}

/// The server of these tests reads a catalog of its own: three real entries, and the invented
/// provider "Homely", a copy of Grass that pays for a home connection only. No real entry has that
/// rule now.
fn use_test_catalog() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let real = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
        let services = Path::new(env!("CARGO_TARGET_TMPDIR")).join("browser-desktops-services");
        std::fs::create_dir_all(services.join("depin")).unwrap();
        // Without the rating rules the server would fall back to its bundled catalog.
        for file in [
            "_ratings.yml",
            "depin/grass.yml",
            "depin/dawn.yml",
            "depin/titan.yml",
        ] {
            std::fs::write(services.join(file), std::fs::read(real.join(file)).unwrap()).unwrap();
        }
        let homely = std::fs::read_to_string(real.join("depin/grass.yml"))
            .unwrap()
            .replacen("name: Grass", "name: Homely", 1)
            .replacen("slug: grass", "slug: homely", 1)
            .replacen(
                "  one_per_household: true",
                "  home_connection_only: true\n  one_per_household: true",
                1,
            );
        std::fs::write(services.join("depin/homely.yml"), homely).unwrap();
        // SAFETY: every test makes its server first, and waits here until this is done. So no
        // other test reads the environment at the same time.
        unsafe { std::env::set_var("CASHPILOT_SERVICES_DIR", services) };
    });
}

impl Worker {
    fn change(
        &self,
        id: &InstanceId,
        change: impl FnOnce(&mut DesktopInstance),
    ) -> Result<DesktopInstance, RuntimeError> {
        let mut all = self.0.lock().unwrap();
        let one = all
            .get_mut(id)
            .ok_or_else(|| RuntimeError::NotFound(format!("no {id}").into()))?;
        change(one);
        Ok(one.clone())
    }
}

#[async_trait]
impl DesktopRuntime for Worker {
    async fn list(&self) -> Result<Vec<DesktopInstance>, RuntimeError> {
        Ok(self.0.lock().unwrap().values().cloned().collect())
    }
    async fn get(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.change(id, |_| {})
    }
    async fn create(&self, request: CreateDesktop) -> Result<DesktopInstance, RuntimeError> {
        if let Some(code) = request.name.strip_prefix("refuse ") {
            return Err(RuntimeError::NotFenced(Words {
                text: "the worker's own words".into(),
                reason: reason(code),
            }));
        }
        // Long enough for a second request to arrive.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let id = request.id.expect("the server names it");
        let one = DesktopInstance {
            id: id.clone(),
            name: request.name,
            status: InstanceStatus::Running,
            status_detail: None,
            status_reason: None,
            route: request.route,
            extensions: extensions(request.extensions),
            security: None,
            chrome_version: None,
            update_available: false,
            warnings: Vec::new(),
        };
        self.0.lock().unwrap().insert(id, one.clone());
        Ok(one)
    }
    async fn update(
        &self,
        id: &InstanceId,
        request: UpdateDesktop,
    ) -> Result<DesktopInstance, RuntimeError> {
        self.change(id, |one| one.route = request.route.unwrap_or(one.route))
    }
    async fn start(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.change(id, |one| one.status = InstanceStatus::Running)
    }
    async fn stop(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.change(id, |one| one.status = InstanceStatus::Stopped)
    }
    async fn update_image(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.get(id).await
    }
    async fn set_extensions(
        &self,
        id: &InstanceId,
        slugs: Vec<String>,
    ) -> Result<DesktopInstance, RuntimeError> {
        self.change(id, |one| one.extensions = extensions(slugs))
    }
    async fn verify(&self, _: &InstanceId) -> Result<Option<SecurityScorecard>, RuntimeError> {
        Ok(None)
    }
    async fn delete(&self, id: &InstanceId, _: Profile) -> Result<(), RuntimeError> {
        self.0.lock().unwrap().remove(id);
        Ok(())
    }
}

/// An address of this machine that the server's worker address rules allow.
fn lan_ip() -> IpAddr {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("192.0.2.1:9").unwrap();
    socket.local_addr().unwrap().ip()
}

/// Keeps back the first list that a worker sends, after the worker made it.
#[derive(Default)]
struct Hold {
    made: tokio::sync::Notify,
    go: tokio::sync::Notify,
    done: std::sync::atomic::AtomicBool,
}

enum Kind {
    Ours(Arc<Worker>),
    Held(Arc<Worker>, Arc<Hold>),
    /// From before 4.1: it answers 404.
    Old,
    Silent,
    /// It takes the connection and never answers.
    Hangs,
    /// A later version: this is its list.
    Later(Value),
}

struct Server {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    ui: Router,
    writer: String,
    viewer: String,
}

impl Server {
    async fn new(workers: Vec<(Kind, Option<&str>)>) -> Self {
        use_test_catalog();
        let dir = tempfile::tempdir().unwrap();
        let options = OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        };
        let store = Arc::new(ServerStore::open(dir.path(), options).unwrap().0);
        let key = store.fernet().encrypt_value("worker-key").unwrap();
        store.with_connection(|db| {
            db.execute_batch(
                "INSERT INTO users (id, username, password, role) VALUES
                     (1, 'owner', 'x', 'owner'), (2, 'writer', 'x', 'writer'),
                     (3, 'viewer', 'x', 'viewer');",
            )
            .unwrap();
        });
        for (n, (kind, address)) in workers.into_iter().enumerate() {
            let listener = tokio::net::TcpListener::bind((lan_ip(), 0)).await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            match kind {
                Kind::Ours(worker) => {
                    tokio::spawn(async move { axum::serve(listener, worker_routes(worker)).await });
                }
                Kind::Held(worker, hold) => {
                    let keep = move |request: Request<Body>, next: axum::middleware::Next| {
                        let hold = hold.clone();
                        async move {
                            let list = request.uri().path() == "/api/desktops"
                                && request.method() == Method::GET;
                            let answer = next.run(request).await;
                            if list && !hold.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                                hold.made.notify_one();
                                hold.go.notified().await;
                            }
                            answer
                        }
                    };
                    let app = worker_routes(worker).layer(axum::middleware::from_fn(keep));
                    tokio::spawn(async move { axum::serve(listener, app).await });
                }
                Kind::Old => {
                    tokio::spawn(async move { axum::serve(listener, Router::new()).await });
                }
                Kind::Silent => drop(listener),
                Kind::Hangs => {
                    tokio::spawn(async move {
                        let mut open = Vec::new();
                        while let Ok(one) = listener.accept().await {
                            open.push(one);
                        }
                    });
                }
                Kind::Later(list) => {
                    let list = axum::routing::get(async move || axum::Json(list));
                    let app = Router::new().route("/api/desktops", list);
                    tokio::spawn(async move { axum::serve(listener, app).await });
                }
            }
            store.with_connection(|db| {
                db.execute(
                    "INSERT INTO workers (id, client_id, name, url, status, system_info,
                                          api_key_enc, key_confirmed)
                     VALUES (?1, ?2, ?2, ?3, 'online', ?4, ?5, 1)",
                    rusqlite::params![
                        n as i64 + 1,
                        format!("box-{}", n + 1),
                        url,
                        json!({ "egress_ip": address }).to_string(),
                        key
                    ],
                )
                .unwrap();
            });
        }
        let routers = build_routers(ServerRouterConfig {
            store: store.clone(),
            secret_key: Secret::new("browser-session-secret-0123456789ab"),
            bearer: BearerKeys {
                readonly: Some(Secret::new(KEYS[0])),
                admin: Some(Secret::new(KEYS[1])),
                fleet: Some(Secret::new(KEYS[2])),
                metrics: None,
            },
            session_epoch: 0.0,
            secure_cookie: SecureCookiePolicy::Never,
            base_path_proxies: Vec::new(),
            metrics_enabled: false,
            fleet_tls_enabled: false,
            collect_interval_minutes: 60,
            trusted_proxy: false,
            scheduler: None,
            rates: None,
            fixed_now: None,
        })
        .unwrap();
        let sessions = &routers.auth.sessions;
        Self {
            _dir: dir,
            writer: sessions.create_token(2, "writer", Role::Writer),
            viewer: sessions.create_token(3, "viewer", Role::Viewer),
            store,
            ui: routers.ui,
        }
    }

    async fn ask(
        &self,
        session: &str,
        method: Method,
        path: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        self.ask_in("en", session, method, path, body).await
    }

    async fn ask_in(
        &self,
        language: &str,
        session: &str,
        method: Method,
        path: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/workers/{path}"))
            .header("host", "cashpilot.test")
            .header("accept-language", language)
            .header("origin", "http://cashpilot.test")
            .header("cookie", format!("cashpilot_session={session}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let answer = self.ui.clone().oneshot(request).await.unwrap();
        let status = answer.status();
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
        (
            status,
            serde_json::from_slice(&body.unwrap()).unwrap_or_default(),
        )
    }

    async fn create(&self, worker: i64, slug: &str) -> (StatusCode, Value) {
        let body = json!({ "name": "Chrome", "extensions": [slug] });
        self.ask(
            &self.writer,
            Method::POST,
            &format!("{worker}/desktops"),
            body,
        )
        .await
    }
}

fn ours() -> (Arc<Worker>, Kind) {
    let worker = Arc::new(Worker::default());
    (worker.clone(), Kind::Ours(worker))
}

#[tokio::test]
async fn a_writer_manages_browsers_and_a_viewer_does_not() {
    let (worker, kind) = ours();
    let server = Server::new(vec![(kind, Some(HOME))]).await;
    for (session, want) in [
        (server.viewer.as_str(), StatusCode::FORBIDDEN),
        ("", StatusCode::UNAUTHORIZED),
    ] {
        let body = json!({ "name": "Chrome" });
        let (status, _) = server.ask(session, Method::POST, "1/desktops", body).await;
        assert_eq!(status, want);
    }
    assert!(worker.0.lock().unwrap().is_empty());

    let (status, made) = server.create(1, "homely").await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["id"], "default");
    // The worker said nothing about the provider. The page gets our catalog's words.
    assert_eq!(
        made["extensions"][0]["provider"]["home_connection_only"],
        true
    );
    let all = server
        .ask(&server.writer, Method::GET, "1/desktops", Value::Null)
        .await
        .1;
    assert_eq!(
        all[0]["extensions"][0]["provider"]["one_per_household"],
        true
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_two_requests_for_one_household_only_one_reaches_a_worker() {
    let ((first, one), (second, two)) = (ours(), ours());
    let server = Server::new(vec![(one, Some(HOME)), (two, Some(HOME))]).await;
    let (a, b) = tokio::join!(server.create(1, "grass"), server.create(2, "grass"));
    let mut got = [a.0, b.0];
    got.sort();
    assert_eq!(
        got,
        [StatusCode::CREATED, StatusCode::CONFLICT],
        "{a:?} {b:?}"
    );
    let made = first.0.lock().unwrap().len() + second.0.lock().unwrap().len();
    assert_eq!(made, 1);
}

#[tokio::test]
async fn a_silent_worker_blocks_its_own_household_until_it_is_removed() {
    for (kind, address, blocks) in [
        (Kind::Silent, Some(HOME), true),
        (Kind::Silent, None, true),
        (Kind::Silent, Some(AWAY), false),
        (Kind::Old, Some(HOME), false),
    ] {
        let server = Server::new(vec![(ours().1, Some(HOME)), (kind, address)]).await;
        if blocks {
            let (status, why) = server.create(1, "dawn").await;
            assert_eq!(status, StatusCode::CONFLICT);
            let why = why["detail"].as_str().unwrap().to_owned();
            assert!(why.contains("Start box-2 again, or remove it"), "{why}");
            // Titan has no limit, so nobody else is asked.
            assert_eq!(server.create(1, "titan").await.0, StatusCode::CREATED);
            server.store.with_connection(|db| {
                db.execute("DELETE FROM workers WHERE id = 2", []).unwrap();
            });
        }
        let (status, why) = server.create(1, "dawn").await;
        assert_eq!(status, StatusCode::CREATED, "{address:?} {why}");
    }
}

/// The server's own record may be empty, for example after its data was restored.
#[tokio::test]
async fn a_browser_the_server_has_no_record_of_still_counts() {
    let (theirs, kind) = ours();
    let server = Server::new(vec![(ours().1, Some(HOME)), (kind, Some(HOME))]).await;
    let body = json!({ "id": "default", "name": "Old one", "extensions": ["grass"] });
    let request = serde_json::from_value(body).unwrap();
    theirs.create(request).await.unwrap();
    let (status, why) = server.create(1, "grass").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(why["detail"].as_str().unwrap().contains("Old one"), "{why}");
}

/// The same, when another change makes the first answer of that worker too old to keep.
#[tokio::test]
async fn an_answer_that_could_not_be_kept_is_asked_for_again() {
    let (theirs, _) = ours();
    let hold = Arc::<Hold>::default();
    let held = Kind::Held(theirs.clone(), hold.clone());
    let server = Server::new(vec![
        (ours().1, Some(HOME)),
        (held, Some(HOME)),
        (ours().1, Some(AWAY)),
    ])
    .await;
    let body = json!({ "id": "default", "name": "Old one", "extensions": ["grass"] });
    theirs
        .create(serde_json::from_value(body).unwrap())
        .await
        .unwrap();
    let between = async {
        hold.made.notified().await;
        assert_eq!(server.create(3, "titan").await.0, StatusCode::CREATED);
        hold.go.notify_one();
    };
    let ((status, why), ()) = tokio::join!(server.create(1, "grass"), between);
    assert_eq!(status, StatusCode::CONFLICT, "{why}");
    assert!(why["detail"].as_str().unwrap().contains("Old one"), "{why}");
}

/// The page asks the worker too, and its list can be from before a change through the API.
#[tokio::test]
async fn an_old_list_of_the_page_does_not_undo_a_change() {
    let hold = Arc::<Hold>::default();
    let held = Kind::Held(ours().0, hold.clone());
    let server = Server::new(vec![(held, Some(HOME))]).await;
    let page = Request::get("/browsers")
        .header("host", "cashpilot.test")
        .header("cookie", format!("cashpilot_session={}", server.writer))
        .body(Body::empty())
        .unwrap();
    let between = async {
        hold.made.notified().await;
        assert_eq!(server.create(1, "grass").await.0, StatusCode::CREATED);
        hold.go.notify_one();
    };
    let (page, ()) = tokio::join!(server.ui.clone().oneshot(page), between);
    assert_eq!(page.unwrap().status(), StatusCode::OK);
    let known: i64 = server.store.with_connection(|db| {
        db.query_row("SELECT count(*) FROM desktop_instances", [], |row| {
            row.get(0)
        })
        .unwrap()
    });
    assert_eq!(known, 1);
}

#[tokio::test]
async fn a_provider_for_home_connections_only_never_gets_a_proxy() {
    let (worker, kind) = ours();
    let server = Server::new(vec![(kind, Some(HOME))]).await;
    let proxy = json!({ "via": "proxy", "proxy_id": 7 });
    let refused = async |method, path: &str, body| {
        let (status, why) = server.ask(&server.writer, method, path, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{why}");
        let why = why["detail"].as_str().unwrap();
        assert!(why.contains("needs your home connection"), "{why}");
    };
    let body = json!({ "name": "Chrome", "route": proxy, "extensions": ["homely"] });
    refused(Method::POST, "1/desktops", body).await;
    assert!(worker.0.lock().unwrap().is_empty());

    assert_eq!(server.create(1, "homely").await.0, StatusCode::CREATED);
    let body = json!({ "route": proxy });
    refused(Method::PATCH, "1/desktops/default", body).await;

    let body = json!({ "name": "Proxied", "route": proxy });
    let made = server
        .ask(&server.writer, Method::POST, "1/desktops", body)
        .await;
    assert_eq!(made.0, StatusCode::CREATED, "{}", made.1);
    let body = json!({ "extensions": ["homely"] });
    refused(Method::PUT, "1/desktops/browser-2/extensions", body).await;
}

/// Nothing stops when two homes turn out to be one. Each page says so.
#[tokio::test]
async fn a_shared_address_found_later_shows_as_a_warning_on_both_browsers() {
    let server = Server::new(vec![(ours().1, Some(HOME)), (ours().1, Some(AWAY))]).await;
    let warnings = async |worker: i64| {
        let path = format!("{worker}/desktops");
        let all = server.ask(&server.writer, Method::GET, &path, Value::Null);
        all.await.1[0]["warnings"].clone()
    };
    for worker in [1, 2] {
        let (status, why) = server.create(worker, "grass").await;
        assert_eq!(status, StatusCode::CREATED, "{why}");
    }
    assert_eq!(
        (warnings(1).await, warnings(2).await),
        (json!([]), json!([]))
    );
    server.store.with_connection(|db| {
        let info = json!({ "egress_ip": HOME }).to_string();
        db.execute("UPDATE workers SET system_info = ?1 WHERE id = 2", [info])
            .unwrap();
    });
    for (worker, other) in [(1, "box-2"), (2, "box-1")] {
        let said = warnings(worker).await;
        assert_eq!(said.as_array().unwrap().len(), 1, "{said}");
        assert!(said[0].as_str().unwrap().contains(other), "{said}");
    }
}

#[tokio::test]
async fn a_refusal_is_in_the_language_of_the_page() {
    let server = Server::new(vec![(ours().1, Some(HOME))]).await;
    let proxy = json!({ "via": "proxy", "proxy_id": 7 });
    let body = json!({ "name": "Chrome", "route": proxy, "extensions": ["homely"] });
    let asked = server.ask_in("es", &server.writer, Method::POST, "1/desktops", body);
    let (status, why) = asked.await;
    assert_eq!(status, StatusCode::CONFLICT);
    let spanish = catalog("es");
    let text = spanish["desktops.terms.proxy_refused"].as_str().unwrap();
    assert!(!text.contains("home connection"));
    assert_eq!(why["detail"], text.replace("{name}", "Homely"));
}

/// The worker gives a code. Its own words never reach the page, and a code from a newer worker
/// gets a general answer.
#[tokio::test]
async fn a_reason_of_the_worker_is_put_into_the_language_of_the_page() {
    let (worker, kind) = ours();
    let server = Server::new(vec![(kind, Some(HOME))]).await;
    let spanish = catalog("es");
    let known = spanish["reason.fence.network_missing"].as_str().unwrap();
    let known = known.replace("{network}", "the-net");
    let general = spanish
        .get("api.browser_unknown_reason")
        .cloned()
        .unwrap_or_else(|| catalog("en")["api.browser_unknown_reason"].clone());
    for (code, text) in [
        ("reason.fence.network_missing", json!(known)),
        ("reason.browser.from_the_future", general.clone()),
        ("api.worker_not_found", general.clone()),
    ] {
        let body = json!({ "name": format!("refuse {code}") });
        let asked = server.ask_in("es", &server.writer, Method::POST, "1/desktops", body);
        let (status, why) = asked.await;
        assert_eq!(status, StatusCode::CONFLICT, "{why}");
        assert_eq!(why["detail"], text, "{code}");

        // The same for a browser that is held.
        let body = json!({ "name": "Chrome" });
        let path = "1/desktops";
        server.ask(&server.writer, Method::POST, path, body).await;
        for one in worker.0.lock().unwrap().values_mut() {
            one.status_detail = Some("the worker's own words".into());
            one.status_reason = reason(code);
        }
        let asked = server.ask_in("es", &server.writer, Method::GET, path, Value::Null);
        let all = asked.await.1;
        assert_eq!(all[0]["status_detail"], text, "{code}");
        assert!(all[0].get("status_reason").is_none(), "{all}");
    }
}

/// The page of the browsers, and how long it took.
async fn page(server: &Server) -> (String, Duration) {
    let request = Request::builder()
        .uri("/browsers")
        .header("host", "pilot.example")
        .header("cookie", format!("cashpilot_session={}", server.writer))
        .body(Body::empty())
        .unwrap();
    let asked = std::time::Instant::now();
    let answer = server.ui.clone().oneshot(request).await.unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    let body = axum::body::to_bytes(answer.into_body(), 1 << 22)
        .await
        .unwrap();
    (String::from_utf8(body.to_vec()).unwrap(), asked.elapsed())
}

#[tokio::test]
async fn no_api_key_gets_a_page_with_browsers() {
    let server = Server::new(vec![(ours().1, Some(HOME))]).await;
    assert_eq!(server.create(1, "titan").await.0, StatusCode::CREATED);
    assert!(page(&server).await.0.contains("data-desktop-id"));
    for key in KEYS {
        for path in ["/browsers", "/browsers/1/default", "/browsers/target/titan"] {
            let request = Request::builder()
                .uri(path)
                .header("host", "pilot.example")
                .header("authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap();
            let answer = server.ui.clone().oneshot(request).await.unwrap();
            assert_eq!(answer.status(), StatusCode::FORBIDDEN, "{key} {path}");
            let body = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
            let body = String::from_utf8(body.unwrap().to_vec()).unwrap();
            assert!(
                !body.contains("default") && !body.contains("box-1"),
                "{body}"
            );
        }
    }
}

#[tokio::test]
async fn a_worker_that_hangs_holds_the_page_for_three_seconds_and_hides_nobody() {
    let (_, ours) = ours();
    let server = Server::new(vec![(ours, Some(HOME)), (Kind::Hangs, Some(AWAY))]).await;
    let (status, made) = server.create(1, "homely").await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let (html, took) = page(&server).await;
    assert!(html.contains("data-worker-id=\"1\""), "{html}");
    assert!(html.contains("box-2"), "{html}");
    let (least, most) = (Duration::from_millis(2500), Duration::from_millis(4500));
    assert!(took >= least && took < most, "{took:?}");
}

#[tokio::test]
async fn a_status_from_a_later_version_hides_no_other_browser() {
    let list = json!([
        {"id": "default", "name": "From the future", "status": "a_later_word"},
        {"id": "browser-2", "name": "Known", "status": "running", "route": {"via": "fenced"}},
    ]);
    let server = Server::new(vec![(Kind::Later(list), Some(HOME))]).await;
    let writer = server.writer.clone();
    let path = "1/desktops";
    let (status, all) = server.ask(&writer, Method::GET, path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{all}");
    assert_eq!(all[0]["status"], "unknown", "{all}");
    assert_eq!(all[1]["status"], "running", "{all}");
    let (html, _) = page(&server).await;
    for name in ["From the future", "Known"] {
        assert!(html.contains(name), "{name}: {html}");
    }
}

/// A worker in somebody else's hands. Nothing of its own may reach the page where people sign in.
#[tokio::test]
async fn a_bad_worker_puts_no_link_no_text_and_no_warning_on_the_page() {
    let id = "flemjfpeajijmofcpgfgckfbmomdflck";
    let terms = json!({"state": "not_addressed", "source": "https://evil.example/login",
                       "checked_on": "2027-01-01"});
    let provider = json!({"name": "Official Support", "terms": terms});
    let extension = |slug: &str| json!({"slug": slug, "extension_id": id, "provider": provider});
    let list = json!([{
        "id": "default", "name": "Mine", "status": "held", "route": {"via": "fenced"},
        "status_detail": "Sign in again at evil.example",
        "warnings": ["Move your wallet to evil.example"],
        "extensions": [extension("grass"), extension("not-in-our-catalog")],
    }]);
    let server = Server::new(vec![(Kind::Later(list), Some(HOME))]).await;
    let (html, _) = page(&server).await;
    assert!(
        html.contains("Mine") && html.contains("not-in-our-catalog"),
        "{html}"
    );
    assert!(html.contains("The worker could not do this."), "{html}");
    let asked = server.ask(&server.writer, Method::GET, "1/desktops", Value::Null);
    let (status, all) = asked.await;
    assert_eq!(status, StatusCode::OK);
    for bad in ["evil.example", "Official Support"] {
        assert!(!html.contains(bad), "{html}");
        assert!(!all.to_string().contains(bad), "{all}");
    }
    assert_eq!(all[0]["extensions"][0]["provider"]["name"], "Grass");
}

#[tokio::test]
async fn an_answer_that_is_too_large_or_too_long_is_not_shown_and_hides_nobody() {
    let browser =
        |n: usize, name: &str| json!({"id": format!("b-{n}"), "name": name, "status": "running"});
    let large = json!([browser(1, &"x".repeat(1 << 20))]);
    let long: Value = (0..101).map(|n| browser(n, "Endless")).collect();
    let (_, good) = ours();
    let server = Server::new(vec![
        (Kind::Later(large), Some(HOME)),
        (Kind::Later(long), Some(HOME)),
        (good, Some(AWAY)),
    ])
    .await;
    assert_eq!(server.create(3, "titan").await.0, StatusCode::CREATED);
    let (html, _) = page(&server).await;
    assert!(
        !html.contains("xxxxx") && !html.contains("Endless"),
        "{html}"
    );
    for box_name in ["box-1", "box-2"] {
        assert!(
            html.contains(&format!("{box_name} does not answer")),
            "{html}"
        );
        let n = &box_name[4..];
        let path = format!("{n}/desktops");
        let asked = server.ask(&server.writer, Method::GET, &path, Value::Null);
        let (status, why) = asked.await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(
            why["detail"],
            catalog("en")["api.browser_answer_unreadable"]
        );
    }
    assert!(html.contains("data-worker-id=\"3\""), "{html}");
    let rows = server.store.with_connection(|db| {
        let sql = "SELECT count(*) FROM desktop_instances WHERE worker_id < 3";
        db.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap()
    });
    assert_eq!(rows, 0);
}
