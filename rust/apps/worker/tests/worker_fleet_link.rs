//! docs/fleet-transport.md sections 7, 8 and 12, from the worker's side: a real worker port and
//! real heartbeats against the real server on its 8080 and 8443 listeners.
#![cfg(unix)]

use std::{
    collections::HashMap,
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{Json, Router, body::Body, extract::Query, http::Request, routing::get};
use cashpilot_config::secrets::Secret;
use cashpilot_fleet_tls::{
    UI_PIN_FILE,
    identity::{Identity, load_identity},
    listener::FleetListener,
    parse_endpoint_id,
    pinned::{Clients, client_config, server_config},
};
use cashpilot_health::HeartbeatError;
use cashpilot_server::{
    router::{ServerRouterConfig, build_routers},
    worker_proxy::{WorkerStream, open_worker_stream, proxy_to_worker},
};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state,
    heartbeat::{
        self, HeartbeatOutcome,
        link::{self, FleetLink, LinkPeer},
    },
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

#[path = "worker_fleet_link/viewer.rs"]
mod viewer;

const SHARED: &str = "shared-fleet-key-0123456789abcdef";
const SOON: Duration = Duration::from_secs(10);

/// An address of this machine that the server's worker address rules allow.
fn lan_ip() -> IpAddr {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("192.0.2.1:9").unwrap();
    let ip = socket.local_addr().unwrap().ip();
    assert!(!ip.is_loopback() && !ip.is_unspecified(), "{ip}");
    ip
}

/// A Docker that runs one earner and counts every request that could change something.
async fn docker() -> (SocketAddr, Arc<AtomicUsize>) {
    let changes = Arc::new(AtomicUsize::new(0));
    let count = changes.clone();
    let earner = json!([{
        "Id": "a".repeat(64),
        "Names": ["/cashpilot-honeygain"],
        "Image": "honeygain/honeygain:1",
        "State": "running",
        "Status": "Up 3 hours",
        "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"},
    }]);
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/containers/json",
            get(|Query(query): Query<HashMap<String, String>>| async move {
                let wanted: Value = query
                    .get("filters")
                    .map_or(Value::Null, |text| serde_json::from_str(text).unwrap());
                let has = |label: &Value| {
                    let name = label.as_str().unwrap().split('=').next().unwrap();
                    earner[0]["Labels"].get(name).is_some()
                };
                let labels = wanted["label"].as_array();
                Json(if labels.is_none_or(|all| all.iter().all(has)) {
                    earner
                } else {
                    json!([])
                })
            }),
        )
        .route(
            "/containers/{id}/json",
            get(|| async {
                Json(json!({
                    "Id": "a".repeat(64),
                    "Name": "/cashpilot-honeygain",
                    "State": {"Status": "running", "Running": true},
                    "Config": {
                        "Image": "honeygain/honeygain:1",
                        "Labels": {"cashpilot.managed": "true", "cashpilot.service": "honeygain"},
                    },
                }))
            }),
        )
        .route(
            "/info",
            get(|| async { Json(json!({"DefaultRuntime": "runc", "Runtimes": {"runc": {}}})) }),
        )
        .layer(axum::middleware::from_fn(
            move |request: Request<Body>, next: axum::middleware::Next| {
                if request.method() != Method::GET && request.method() != Method::HEAD {
                    count.fetch_add(1, Ordering::SeqCst);
                }
                next.run(request)
            },
        ));
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(tcp, app).await });
    (addr, changes)
}

struct Server {
    dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    plain: SocketAddr,
    listener: FleetListener,
    /// Heartbeats that arrived on port 8080.
    plain_beats: Arc<AtomicUsize>,
    session: String,
}

impl Server {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let store = Arc::new(store);
        let routers = build_routers(ServerRouterConfig {
            store: store.clone(),
            secret_key: Secret::new("fleet-link-session-secret-0123456789"),
            bearer: BearerKeys {
                readonly: None,
                admin: None,
                fleet: Some(Secret::new(SHARED)),
                metrics: None,
            },
            session_epoch: 0.0,
            secure_cookie: SecureCookiePolicy::Never,
            base_path_proxies: Vec::new(),
            metrics_enabled: false,
            fleet_tls_enabled: true,
            collect_interval_minutes: 60,
            trusted_proxy: false,
            scheduler: None,
            rates: None,
            fixed_now: None,
        })
        .unwrap();
        let session = routers.auth.sessions.create_token(1, "alice", Role::Owner);
        let localhost = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let listener =
            FleetListener::start(dir.path(), localhost, Some(0), Some(8080), routers.fleet).await;
        let plain_beats = Arc::new(AtomicUsize::new(0));
        let count = plain_beats.clone();
        let ui = routers.ui.layer(axum::middleware::from_fn(
            move |request: Request<Body>, next: axum::middleware::Next| {
                if request.uri().path() == "/api/workers/heartbeat" {
                    count.fetch_add(1, Ordering::SeqCst);
                }
                next.run(request)
            },
        ));
        let tcp = TcpListener::bind((localhost, 0)).await.unwrap();
        let plain = tcp.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(tcp, ui).await });
        Self {
            dir,
            store,
            plain,
            listener,
            plain_beats,
            session,
        }
    }

    fn key(&self) -> String {
        self.listener.status().endpoint_id.unwrap()
    }

    fn fleet_url(&self) -> String {
        format!("https://{}", self.listener.bound_addr().unwrap())
    }

    fn plain_url(&self) -> String {
        format!("http://{}", self.plain)
    }

    async fn owner(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let base = self.plain_url();
        let answer = plain_client()
            .request(method, format!("{base}{path}"))
            .header("cookie", format!("cashpilot_session={}", self.session))
            .header("origin", &base)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or(Value::Null))
    }

    /// The only worker of this server.
    async fn worker(&self) -> Value {
        let (status, all) = self.owner(Method::GET, "/api/workers", Value::Null).await;
        assert_eq!((status, all.as_array().unwrap().len()), (200, 1), "{all}");
        all[0].clone()
    }

    async fn post(&self, action: &str, body: Value) {
        let id = &self.worker().await["id"];
        let path = format!("/api/workers/{id}/{action}");
        let (status, reply) = self.owner(Method::POST, &path, body).await;
        assert_eq!(status, 200, "{reply}");
    }

    /// Press Pair with the id the page shows.
    async fn pair(&self, id: &str) {
        let link = &self.worker().await["link"];
        assert_eq!(link["presented_id"], id);
        self.post("pair", json!({"endpoint_id": link["presented_id"]}))
            .await;
    }

    async fn ask(&self, path: &str) -> Result<Value, u16> {
        let id = self.worker().await["id"].as_i64().unwrap();
        proxy_to_worker(
            &self.store,
            None,
            id,
            Method::GET,
            path,
            None,
            None,
            None,
            "en",
            SOON,
        )
        .await
        .map_err(|err| err.status.as_u16())
    }

    async fn stream(&self, plain_ok: bool) -> WorkerStream {
        let id = self.worker().await["id"].as_i64().unwrap();
        open_worker_stream(&self.store, id, "/test/echo", "echo", &[], "en", |_| {
            plain_ok
        })
        .await
        .unwrap()
    }
}

/// One running worker process.
struct Worker {
    state: Arc<WorkerState>,
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    served: tokio::task::JoinHandle<Result<(), String>>,
}

struct Links<'a> {
    key: Option<&'a str>,
    fleet_url: Option<&'a str>,
    plain_url: &'a str,
}

impl Worker {
    async fn start(dir: &Path, docker: SocketAddr, links: Links<'_>) -> Self {
        // A restarted worker keeps its address.
        let port_file = dir.join("test-port");
        let port = fs::read_to_string(&port_file)
            .map_or_else(|_| free_port(), |port| port.parse().unwrap());
        // Another test may be starting a program right now. Until that child runs its own code, it
        // holds a copy of every open socket, also of the listener that was just closed here.
        let started = Instant::now();
        let tcp = loop {
            match TcpListener::bind((lan_ip(), port)).await {
                Ok(tcp) => break tcp,
                Err(err) => assert!(started.elapsed() < Duration::from_secs(5), "{err}"),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let addr = tcp.local_addr().unwrap();
        fs::write(&port_file, addr.port().to_string()).unwrap();
        let key = fs::read_to_string(dir.join(".worker_key")).ok();
        let auth = WorkerAuthConfig {
            worker_key: key.map(Secret::new),
            fleet_key: Some(Secret::new(SHARED)),
            key_pending: false,
            worker_name: "box-1".to_owned(),
            worker_url: format!("http://{addr}"),
        };
        let docker = DockerClient::new(DockerEndpoint::Tcp {
            host: docker.ip().to_string(),
            port: docker.port(),
        });
        let mut state = WorkerState::new(auth, docker);
        state.data_dir = dir.to_path_buf();
        state.client_id = "cid-box-1".to_owned();
        state.ui_url = links.plain_url.to_owned();
        state.egress_detect_off = true;
        let state = Arc::new(state);
        link::set(
            &state,
            FleetLink::load(dir, links.key, links.fleet_url, links.plain_url),
        );
        let router =
            build_worker_router_with_state(state.clone()).route("/test/echo", get(echo_route));
        let (stop, stopped) = oneshot::channel();
        let served = tokio::spawn(link::serve(tcp, router, state.clone(), async {
            let _ = stopped.await;
        }));
        Self {
            state,
            addr,
            stop: Some(stop),
            served,
        }
    }

    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        tokio::time::timeout(SOON, self.served)
            .await
            .expect("the worker must stop")
            .unwrap()
            .unwrap();
    }

    async fn beat(&self) -> HeartbeatOutcome {
        heartbeat::send_heartbeat(&self.state).await
    }

    fn error(&self) -> String {
        self.state.health.lock().unwrap().last_error_text.clone()
    }

    fn bearer(&self) -> String {
        self.state.own_worker_key().unwrap().expose().to_owned()
    }

    /// Ask this worker with its own valid key.
    async fn ask(&self, client: &reqwest::Client, scheme: &str, path: &str) -> Option<u16> {
        let answer = client
            .get(format!("{scheme}://{}{path}", self.addr))
            .bearer_auth(self.bearer())
            .send()
            .await
            .ok()?;
        Some(answer.status().as_u16())
    }
}

/// An upgraded route of the worker. It answers with who the connection proved to be.
async fn echo_route(mut request: Request<Body>) -> axum::response::Response {
    let peer = request.extensions().get::<LinkPeer>().copied();
    let upgrade = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        let mut io = hyper_util::rt::TokioIo::new(upgrade.await.unwrap());
        let who = match peer {
            Some(LinkPeer::PinnedUi) => b"ui",
            Some(LinkPeer::Plain(_)) => b"ip",
            _ => b"??",
        };
        io.write_all(who).await.unwrap();
        let mut frame = [0; 4];
        while io.read_exact(&mut frame).await.is_ok() {
            frame.reverse();
            io.write_all(&frame).await.unwrap();
        }
    });
    axum::http::Response::builder()
        .status(101)
        .header("connection", "upgrade")
        .header("upgrade", "echo")
        .body(Body::empty())
        .unwrap()
}

async fn hello(io: &mut WorkerStream, who: &[u8; 2]) {
    let mut got = [0; 2];
    tokio::time::timeout(SOON, io.read_exact(&mut got))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&got, who);
    echo(io).await;
}

async fn echo(io: &mut WorkerStream) {
    let mut frame = [0; 4];
    for _ in 0..3 {
        io.write_all(b"abcd").await.unwrap();
        tokio::time::timeout(SOON, io.read_exact(&mut frame))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&frame, b"dcba");
    }
}

async fn ends(io: &mut WorkerStream) {
    let mut rest = Vec::new();
    tokio::time::timeout(SOON, io.read_to_end(&mut rest))
        .await
        .expect("the stream must end")
        .ok();
}

fn plain_client() -> reqwest::Client {
    reqwest::Client::builder()
        .tls_backend_preconfigured(anonymous())
        .no_proxy()
        .timeout(SOON)
        .build()
        .unwrap()
}

fn client_as(identity: &Identity, pin: &str) -> reqwest::Client {
    let pin = parse_endpoint_id(pin).unwrap();
    reqwest::Client::builder()
        .tls_backend_preconfigured(client_config(identity, pin).unwrap())
        .no_proxy()
        .timeout(SOON)
        .build()
        .unwrap()
}

#[derive(Debug)]
struct AnyServer;

impl rustls::client::danger::ServerCertVerifier for AnyServer {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![rustls::SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

/// TLS without a certificate, that accepts any server.
#[allow(deprecated)]
fn anonymous() -> rustls::ClientConfig {
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyServer))
        .with_no_client_auth()
}

/// A worker that joined over plain HTTP, as 4.0 does.
async fn joined(server: &Server, dir: &Path, docker: SocketAddr) {
    let plain_url = server.plain_url();
    let links = Links {
        key: None,
        fleet_url: None,
        plain_url: &plain_url,
    };
    let worker = Worker::start(dir, docker, links).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Enrolled);
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert_eq!(server.worker().await["link"]["state"], "legacy");
    assert!(!link::is_pinned(&worker.state));
    // Nothing on its port speaks TLS.
    assert_eq!(
        worker.ask(&plain_client(), "https", "/api/health").await,
        None
    );
    worker.stop().await;
    assert!(!dir.join(UI_PIN_FILE).exists());
}

/// The same worker after its owner added the two lines.
async fn restarted(server: &Server, dir: &Path, docker: SocketAddr) -> Worker {
    let (key, fleet_url, plain_url) = (server.key(), server.fleet_url(), server.plain_url());
    let links = Links {
        key: Some(&key),
        fleet_url: Some(&fleet_url),
        plain_url: &plain_url,
    };
    Worker::start(dir, docker, links).await
}

async fn paired(server: &Server, dir: &Path, docker: SocketAddr) -> Worker {
    joined(server, dir, docker).await;
    let worker = restarted(server, dir, docker).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    server
        .pair(&load_identity(dir).unwrap().endpoint_id())
        .await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert!(link::is_pinned(&worker.state));
    worker
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_4_0_worker_pairs_without_touching_its_earners_and_never_uses_http_again() {
    let server = Server::new().await;
    let (docker, changes) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    joined(&server, dir.path(), docker).await;
    let key = fs::read_to_string(dir.path().join(".worker_key")).unwrap();

    let worker = restarted(&server, dir.path(), docker).await;
    let own_id = load_identity(dir.path()).unwrap().endpoint_id();
    for _ in 0..2 {
        assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
        assert_eq!(server.worker().await["link"]["state"], "waiting");
    }
    assert!(!link::is_pinned(&worker.state));
    // Until the owner presses Pair, both sides work as before.
    assert!(server.ask("/api/status").await.is_ok());
    let mut plain = server.stream(true).await;
    hello(&mut plain, b"ip").await;

    server.pair(&own_id).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert!(link::is_pinned(&worker.state));
    assert_eq!(server.worker().await["link"]["state"], "pinned");
    assert_eq!(server.worker().await["link"]["id"], own_id);
    let pin = dir.path().join(UI_PIN_FILE);
    assert_eq!(fs::read_to_string(&pin).unwrap().trim(), server.key());
    let mode = std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&pin).unwrap().permissions());
    assert_eq!(mode & 0o777, 0o600);
    // The stream from before the pairing ends, and a new one is pinned.
    ends(&mut plain).await;
    let mut io = server.stream(false).await;
    hello(&mut io, b"ui").await;
    assert!(server.ask("/api/status").await.is_ok());

    // The same key, the same row, and not one more heartbeat on port 8080.
    assert_eq!(worker.bearer(), key);
    let before = server.plain_beats.load(Ordering::SeqCst);
    for _ in 0..3 {
        assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    }
    assert_eq!(server.plain_beats.load(Ordering::SeqCst), before);
    let row = server.worker().await;
    assert_eq!(row["containers"][0]["name"], "cashpilot-honeygain");

    // A restart keeps the pairing, and the stream ends with the process.
    worker.stop().await;
    ends(&mut io).await;
    let worker = restarted(&server, dir.path(), docker).await;
    assert!(link::is_pinned(&worker.state));
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert!(server.ask("/api/status").await.is_ok());
    assert_eq!(server.plain_beats.load(Ordering::SeqCst), before);
    // Nothing in all of this created, stopped or removed a container.
    assert_eq!(changes.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_worker_obeys_only_its_server_s_key_pair() {
    let server = Server::new().await;
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    let worker = paired(&server, dir.path(), docker).await;
    let own_id = load_identity(dir.path()).unwrap().endpoint_id();
    let stranger_dir = tempfile::tempdir().unwrap();
    let stranger = load_identity(stranger_dir.path()).unwrap();
    let anonymous = plain_client();
    let as_stranger = client_as(&stranger, &own_id);
    let as_itself = client_as(&load_identity(dir.path()).unwrap(), &own_id);
    let as_server = client_as(&load_identity(server.dir.path()).unwrap(), &own_id);

    // Every request below carries the worker's own valid key.
    for path in [
        "/api/status",
        "/api/containers",
        "/api/no-such-route",
        "/test/echo",
        "/",
    ] {
        assert_eq!(
            worker.ask(&anonymous, "http", path).await,
            Some(426),
            "{path}"
        );
        assert_eq!(
            worker.ask(&anonymous, "https", path).await,
            Some(401),
            "{path}"
        );
        assert_eq!(
            worker.ask(&as_stranger, "https", path).await,
            None,
            "{path}"
        );
        assert_eq!(worker.ask(&as_itself, "https", path).await, None, "{path}");
    }
    assert_eq!(
        worker.ask(&as_server, "https", "/api/status").await,
        Some(200)
    );
    // Two checks refuse another certificate: the handshake, and the look at the proven id after
    // it. The handshake refuses first, and the caller sees its alert. So the second check never
    // acts alone, and no request can show that it is missing: the loop above fails only when
    // both are gone. It stays for the day somebody loosens the first.
    for id in [&stranger, &load_identity(dir.path()).unwrap()] {
        let tls = client_config(id, parse_endpoint_id(&own_id).unwrap()).unwrap();
        let tcp = TcpStream::connect(worker.addr).await.unwrap();
        let mut io = tokio_rustls::TlsConnector::from(Arc::new(tls))
            .connect(worker.addr.ip().into(), tcp)
            .await
            .unwrap();
        let err = tokio::time::timeout(SOON, io.read_u8()).await.unwrap();
        let err = err.unwrap_err().to_string();
        assert!(err.contains("received fatal alert"), "{err}");
    }
    // The certificate alone is not enough.
    let url = format!("https://{}/api/status", worker.addr);
    let answer = as_server.get(&url).send().await.unwrap();
    assert_eq!(answer.status(), 401);

    // Only the health answer stays open, and it says nothing secret.
    for scheme in ["http", "https"] {
        let url = format!("{scheme}://{}/api/health", worker.addr);
        let answer = anonymous.get(&url).send().await.unwrap();
        assert_eq!(answer.status(), 200);
        let text = answer.text().await.unwrap();
        let (key, server_id, fleet_url) = (worker.bearer(), server.key(), server.fleet_url());
        for secret in [&key, &own_id, &server_id, &fleet_url] {
            assert!(!text.contains(secret.as_str()), "{text}");
        }
        let post = anonymous.post(&url).send().await.unwrap();
        assert_ne!(post.status(), 200);
    }
    let runtime = worker.state.heartbeat_state.lock().unwrap();
    let text = format!("{:?}", *runtime);
    assert!(!text.contains(&worker.bearer()) && !text.contains("PRIVATE KEY"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_fleet_port_never_makes_a_new_or_paired_worker_use_http() {
    let server = Server::new().await;
    let (docker, _) = docker().await;
    let (key, plain_url) = (server.key(), server.plain_url());
    let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed = format!("https://{}", nobody.local_addr().unwrap());
    drop(nobody);
    let links = || Links {
        key: Some(&key),
        fleet_url: Some(&closed),
        plain_url: &plain_url,
    };
    let beats = || server.plain_beats.load(Ordering::SeqCst);

    // A new worker sends the shared key nowhere.
    let new = tempfile::tempdir().unwrap();
    let worker = Worker::start(new.path(), docker, links()).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Failed);
    assert_eq!(beats(), 0);
    worker.stop().await;

    // An existing one keeps reporting as before, and says why.
    let dir = tempfile::tempdir().unwrap();
    joined(&server, dir.path(), docker).await;
    let worker = Worker::start(dir.path(), docker, links()).await;
    let before = beats();
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert_eq!(beats(), before + 1);
    assert_eq!(server.worker().await["link"]["state"], "closed");
    worker.stop().await;

    // Without the address of the fleet port it does the same, for another reason.
    let no_url = Links {
        key: Some(&key),
        fleet_url: None,
        plain_url: &plain_url,
    };
    let worker = Worker::start(dir.path(), docker, no_url).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert_eq!(server.worker().await["link"]["state"], "no_fleet_url");
    worker.stop().await;

    // Another key on the fleet port is not a closed port: nothing goes out.
    let other = Server::new().await;
    let imposter_url = other.fleet_url();
    let imposter = || Links {
        key: Some(&key),
        fleet_url: Some(&imposter_url),
        plain_url: &plain_url,
    };
    let worker = Worker::start(dir.path(), docker, imposter()).await;
    let before = beats();
    assert_eq!(worker.beat().await, HeartbeatOutcome::Failed);
    assert_eq!(beats(), before);
    assert!(worker.error().contains("another key"), "{}", worker.error());
    worker.stop().await;

    // A paired one sends nothing either way, and still takes no plain command.
    let worker = restarted(&server, dir.path(), docker).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    server
        .pair(&load_identity(dir.path()).unwrap().endpoint_id())
        .await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    worker.stop().await;
    for links in [links(), imposter()] {
        let worker = Worker::start(dir.path(), docker, links).await;
        let before = beats();
        assert_eq!(worker.beat().await, HeartbeatOutcome::Failed);
        assert_eq!(beats(), before);
        assert!(worker.state.own_worker_key().is_some());
        let status = worker.ask(&plain_client(), "http", "/api/status").await;
        assert_eq!(status, Some(426));
        worker.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_stream_ends_on_the_worker_too_when_it_is_paired() {
    let server = Server::new().await;
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    joined(&server, dir.path(), docker).await;
    let worker = restarted(&server, dir.path(), docker).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    // A caller of its own, so nothing but the worker can end it.
    let url = format!("http://{}/test/echo", worker.addr);
    let answer = plain_client()
        .get(url)
        .header("connection", "upgrade")
        .header("upgrade", "echo")
        .send()
        .await
        .unwrap();
    let mut io = answer.upgrade().await.unwrap();
    let mut hello = [0; 2];
    io.read_exact(&mut hello).await.unwrap();
    assert_eq!(&hello, b"ip");
    server
        .pair(&load_identity(dir.path()).unwrap().endpoint_id())
        .await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    let mut rest = Vec::new();
    tokio::time::timeout(SOON, io.read_to_end(&mut rest))
        .await
        .expect("the stream must end")
        .ok();
}

/// Anybody on the network can write an answer into a plain connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_over_plain_http_never_pairs_a_worker() {
    let app = Router::new().route(
        "/api/workers/heartbeat",
        axum::routing::post(|| async {
            Json(json!({"status": "ok", "worker_id": 1, "fleet_link": "pinned"}))
        }),
    );
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plain_url = format!("http://{}", tcp.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(tcp, app).await });
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".worker_key"), "own-key-0123456789abcdef").unwrap();
    let closed = format!("https://127.0.0.1:{}", free_port());
    let links = Links {
        key: Some(&"a".repeat(64)),
        fleet_url: Some(&closed),
        plain_url: &plain_url,
    };
    let worker = Worker::start(dir.path(), docker, links).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert!(!link::is_pinned(&worker.state));
    assert!(!dir.path().join(UI_PIN_FILE).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_worker_joins_over_the_fleet_port_and_is_pinned_from_the_start() {
    let server = Server::new().await;
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    let worker = restarted(&server, dir.path(), docker).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Enrolled);
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert!(link::is_pinned(&worker.state));
    assert_eq!(server.worker().await["link"]["state"], "pinned");
    assert_eq!(server.plain_beats.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unpair_works_without_the_server_and_ends_the_open_streams() {
    let mut server = Server::new().await;
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    let worker = paired(&server, dir.path(), docker).await;
    let mut io = server.stream(false).await;
    hello(&mut io, b"ui").await;
    server.listener.stop().await;

    assert!(link::unpair(dir.path()).unwrap());
    assert!(!link::unpair(dir.path()).unwrap());
    ends(&mut io).await;
    assert!(!link::is_pinned(&worker.state));
    let status = worker.ask(&plain_client(), "http", "/api/status").await;
    assert_eq!(status, Some(200));
    // The server still has the pin, and tells the worker what the owner can do.
    assert_eq!(worker.beat().await, HeartbeatOutcome::Failed);
    assert!(
        worker.error().contains("Back to Legacy"),
        "{}",
        worker.error()
    );
    server.post("unpair", Value::Null).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert_eq!(server.worker().await["link"]["state"], "closed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_forgot_the_pin_gets_it_back_with_pair_alone() {
    let server = Server::new().await;
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    let worker = paired(&server, dir.path(), docker).await;
    let own_id = load_identity(dir.path()).unwrap().endpoint_id();
    // A restored backup, or Back to Legacy pressed while the worker keeps its pin.
    server.post("unpair", Value::Null).await;
    let before = server.plain_beats.load(Ordering::SeqCst);
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert_eq!(server.plain_beats.load(Ordering::SeqCst), before);
    assert_eq!(server.worker().await["link"]["state"], "unknown");
    // The server's plain commands are refused: no way down.
    assert!(server.ask("/api/status").await.is_err());
    server.pair(&own_id).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert_eq!(server.worker().await["link"]["state"], "pinned");
    assert!(server.ask("/api/status").await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_server_key_unpairs_and_a_damaged_pin_stops_everything() {
    let server = Server::new().await;
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    paired(&server, dir.path(), docker).await.stop().await;
    let pin = dir.path().join(UI_PIN_FILE);
    let (key, fleet_url, plain_url) = (server.key(), server.fleet_url(), server.plain_url());
    let own_id = load_identity(dir.path()).unwrap().endpoint_id();
    let as_server = client_as(&load_identity(server.dir.path()).unwrap(), &own_id);

    let short = "f".repeat(63);
    for damage in ["", "not an id", short.as_str()] {
        fs::write(&pin, damage).unwrap();
        let links = Links {
            key: Some(&key),
            fleet_url: Some(&fleet_url),
            plain_url: &plain_url,
        };
        let worker = Worker::start(dir.path(), docker, links).await;
        let before = server.plain_beats.load(Ordering::SeqCst);
        assert_eq!(worker.beat().await, HeartbeatOutcome::Refused);
        assert_eq!(server.plain_beats.load(Ordering::SeqCst), before);
        assert!(
            worker.error().contains("cashpilot unpair"),
            "{}",
            worker.error()
        );
        let status = worker.ask(&plain_client(), "http", "/api/status").await;
        assert_eq!(status, Some(426), "{damage:?}");
        let status = worker.ask(&plain_client(), "http", "/api/health").await;
        assert_eq!(status, Some(200), "{damage:?}");
        // Also not from the server that the setting still names.
        for (path, answer) in [("/api/status", 401), ("/api/health", 200)] {
            let status = worker.ask(&as_server, "https", path).await;
            assert_eq!(status, Some(answer), "{damage:?} {path}");
        }
        worker.stop().await;
    }

    // The owner rebuilt the server and set its new key.
    fs::write(&pin, &key).unwrap();
    let other = Server::new().await;
    let worker = restarted(&other, dir.path(), docker).await;
    assert!(!pin.exists());
    assert!(!link::is_pinned(&worker.state));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn taking_the_settings_out_does_not_unpair_a_worker() {
    let server = Server::new().await;
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    paired(&server, dir.path(), docker).await.stop().await;
    let (fleet_url, plain_url) = (server.fleet_url(), server.plain_url());
    for (fleet_url, outcome) in [
        (Some(fleet_url.as_str()), HeartbeatOutcome::Ok),
        (None, HeartbeatOutcome::Refused),
    ] {
        let links = Links {
            key: None,
            fleet_url,
            plain_url: &plain_url,
        };
        let worker = Worker::start(dir.path(), docker, links).await;
        let before = server.plain_beats.load(Ordering::SeqCst);
        assert!(link::is_pinned(&worker.state));
        assert_eq!(worker.beat().await, outcome);
        if outcome == HeartbeatOutcome::Refused {
            // It names what is missing, and not a setting that is not there.
            let error = worker.error();
            assert!(!error.contains("CASHPILOT_UI_KEY is set"), "{error}");
            assert!(error.contains("This worker is paired"), "{error}");
            assert!(error.contains("CASHPILOT_UI_FLEET_URL"), "{error}");
            assert!(error.contains("cashpilot unpair"), "{error}");
        }
        assert_eq!(server.plain_beats.load(Ordering::SeqCst), before);
        let status = worker.ask(&plain_client(), "http", "/api/status").await;
        assert_eq!(status, Some(426));
        worker.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restoring_the_pre_4_1_backup_makes_a_paired_worker_legacy_again() {
    use cashpilot_backup::{PRE_4_1_BACKUP_NAME, restore_worker_backup};
    use cashpilot_store_worker::WorkerStore;

    let server = Server::new().await;
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    joined(&server, dir.path(), docker).await;
    let key = fs::read_to_string(dir.path().join(".worker_key")).unwrap();
    // The first start of 4.1 takes the snapshot. Then the owner pairs the worker.
    drop(WorkerStore::open(dir.path(), "box-1", false).unwrap());
    let worker = restarted(&server, dir.path(), docker).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    server
        .pair(&load_identity(dir.path()).unwrap().endpoint_id())
        .await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert!(link::is_pinned(&worker.state));
    worker.stop().await;

    restore_worker_backup(dir.path(), PRE_4_1_BACKUP_NAME).unwrap();
    assert!(!dir.path().join(UI_PIN_FILE).exists());

    // 4.1 again, with the settings of 4.0.
    drop(WorkerStore::open(dir.path(), "box-1", false).unwrap());
    let plain_url = server.plain_url();
    let links = Links {
        key: None,
        fleet_url: None,
        plain_url: &plain_url,
    };
    let worker = Worker::start(dir.path(), docker, links).await;
    assert!(!link::is_pinned(&worker.state));
    assert_eq!(worker.bearer(), key);
    let status = worker.ask(&plain_client(), "http", "/api/status").await;
    assert_eq!(status, Some(200));
    // The server was not restored, so it still has the pin until the owner takes it back.
    assert_eq!(worker.beat().await, HeartbeatOutcome::Failed);
    assert_eq!(server.worker().await["link"]["state"], "plain_again");
    server.post("unpair", Value::Null).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert_eq!(server.worker().await["link"]["state"], "legacy");
    assert!(server.ask("/api/status").await.is_ok());
}

/// A connection on which nothing was asked yet never holds a stop: Docker kills a container after
/// ten seconds, and a port scanner opens such connections.
#[tokio::test]
async fn a_silent_connection_does_not_hold_the_stop() {
    let (docker, _) = docker().await;
    // What each connection did before the stop: nothing, half a TLS handshake, or all of it.
    for opened in [
        &["silent"][..],
        &["half a handshake"],
        &["a handshake"],
        &[
            "silent",
            "half a handshake",
            "a handshake",
            "silent",
            "half a handshake",
        ],
    ] {
        let server = Server::new().await;
        let dir = tempfile::tempdir().unwrap();
        joined(&server, dir.path(), docker).await;
        let worker = restarted(&server, dir.path(), docker).await;
        let mut held: Vec<Box<dyn std::any::Any>> = Vec::new();
        for what in opened {
            let mut tcp = TcpStream::connect(worker.addr).await.unwrap();
            match *what {
                "silent" => held.push(Box::new(tcp)),
                // The start of a ClientHello of 512 bytes.
                "half a handshake" => {
                    tcp.write_all(&[0x16, 3, 1, 2, 0, 1]).await.unwrap();
                    held.push(Box::new(tcp));
                }
                _ => {
                    let tls = tokio_rustls::TlsConnector::from(Arc::new(anonymous()));
                    let name = worker.addr.ip().into();
                    held.push(Box::new(tls.connect(name, tcp).await.unwrap()));
                }
            }
        }
        // The worker takes connections in order, so it has the others when it answers this one.
        let status = worker.ask(&plain_client(), "http", "/api/health").await;
        assert_eq!(status, Some(200));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let asked = Instant::now();
        worker.stop().await;
        let took = asked.elapsed();
        assert!(took < Duration::from_secs(1), "{opened:?} held it {took:?}");
        drop(held);
    }
}

#[tokio::test]
async fn the_health_probe_fails_when_the_worker_says_so() {
    for (status, exit) in [(200, 0), (503, 1), (426, 1)] {
        let app = Router::new().route(
            "/api/health",
            get(move || async move { axum::http::StatusCode::from_u16(status).unwrap() }),
        );
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = tcp.local_addr().unwrap().port().to_string();
        tokio::spawn(async move { axum::serve(tcp, app).await });
        let probe = tokio::task::spawn_blocking(move || {
            Command::new(env!("CARGO_BIN_EXE_cashpilot-worker"))
                .args(["probe-health", "--port", &port])
                .env_clear()
                .status()
                .unwrap()
        });
        assert_eq!(probe.await.unwrap().code(), Some(exit), "{status}");
    }
}

/// The real binary, with the settings in its environment as Compose gives them.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A port that stays free while a worker is stopped. The system gives ports from 32768 up to
/// every new connection and every bind to port 0, so this one is below them.
fn free_port() -> u16 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    loop {
        let next = NEXT.fetch_add(1, Ordering::Relaxed) + std::process::id() as usize * 50;
        let port = 20_000 + u16::try_from(next % 12_000).unwrap();
        if std::net::TcpListener::bind(("0.0.0.0", port)).is_ok() {
            return port;
        }
    }
}

fn command(dir: &Path, server: &Server, docker: SocketAddr, port: u16) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cashpilot-worker"));
    command
        .env_clear()
        .env("CASHPILOT_DATA_DIR", dir)
        .env("CASHPILOT_FLEET_DIR", dir)
        .env("CASHPILOT_WORKER_NAME", "box-1")
        .env(
            "CASHPILOT_WORKER_URL",
            format!("http://{}:{port}", lan_ip()),
        )
        .env("CASHPILOT_EGRESS_DETECT", "off")
        .env("CASHPILOT_UI_URL", server.plain_url())
        .env("CASHPILOT_UI_KEY", server.key())
        .env("CASHPILOT_UI_FLEET_URL", server.fleet_url())
        .env("CASHPILOT_API_KEY", SHARED)
        .env("DOCKER_HOST", format!("tcp://{docker}"));
    command
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let start = Instant::now();
    while !done().await {
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_real_binary_is_healthy_in_every_state_and_logs_its_id_but_no_key() {
    let server = Server::new().await;
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let log = dir.path().join("log");
    let probe = |port: u16| {
        Command::new(env!("CARGO_BIN_EXE_cashpilot-worker"))
            .args(["probe-health", "--port", &port.to_string()])
            .env_clear()
            .output()
            .unwrap()
            .status
            .code()
    };
    let start = || {
        let out = fs::File::options()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap();
        Process(
            command(dir.path(), &server, docker, port)
                .args(["serve", "--host", "0.0.0.0", "--port", &port.to_string()])
                .stdout(Stdio::from(out.try_clone().unwrap()))
                .stderr(out)
                .spawn()
                .unwrap(),
        )
    };
    assert_eq!(probe(port), Some(1));

    // A new worker joins over the fleet port and is paired from the start.
    let process = start();
    until("the worker must join and pair", async || {
        dir.path().join(UI_PIN_FILE).exists()
    })
    .await;
    assert_eq!(probe(port), Some(0));
    assert!(server.ask("/api/status").await.is_ok());
    drop(process);
    assert_eq!(probe(port), Some(1));
    let process = start();
    until("the restarted worker must be healthy", async || {
        probe(port) == Some(0)
    })
    .await;
    drop(process);

    // Unpaired by the command, it is healthy too.
    let unpair = || {
        command(dir.path(), &server, docker, port)
            .arg("unpair")
            .output()
            .unwrap()
    };
    let out = unpair();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(!dir.path().join(UI_PIN_FILE).exists());
    let process = start();
    until("the unpaired worker must be healthy", async || {
        probe(port) == Some(0)
    })
    .await;
    drop(process);

    let log = fs::read_to_string(&log).unwrap();
    let own_id = load_identity(dir.path()).unwrap().endpoint_id();
    assert!(log.contains(&own_id), "{log}");
    let key = fs::read_to_string(dir.path().join(".worker_key")).unwrap();
    for secret in [key.trim(), SHARED, "PRIVATE KEY"] {
        assert!(!log.contains(secret), "{log}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_worker_retires_over_the_fleet_port_only() {
    let server = Server::new().await;
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    let worker = paired(&server, dir.path(), docker).await;
    worker.stop().await;
    fs::write(dir.path().join(".worker_id"), "cid-box-1").unwrap();
    let retire = |without_fleet_url: bool, bad_port: bool| {
        let mut command = command(dir.path(), &server, docker, 8081);
        if without_fleet_url {
            command.env_remove("CASHPILOT_UI_FLEET_URL");
        }
        if bad_port {
            command.env("CASHPILOT_PORT", "bad");
        }
        let out = command.arg("retire").output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let said = retire(true, false);
    assert!(said.contains("CASHPILOT_UI_FLEET_URL is not set"), "{said}");
    // Only a Secure VM worker may retire itself: this refusal came from the server, through
    // the pinned link.
    for bad_port in [false, true] {
        let said = retire(false, bad_port);
        assert!(
            said.contains("Only a Secure VM's worker can retire itself"),
            "{said}"
        );
    }
    server.worker().await;
}

/// What a request with a wrong key looks like has not changed: ten of them in a row end the key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_pairing_never_costs_a_worker_its_key() {
    let server = Server::new().await;
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    paired(&server, dir.path(), docker).await.stop().await;
    // It lost its key pair and its pin, not its key.
    let kept = tempfile::tempdir().unwrap();
    fs::copy(
        dir.path().join(".worker_key"),
        kept.path().join(".worker_key"),
    )
    .unwrap();
    let worker = restarted(&server, kept.path(), docker).await;
    for _ in 0..heartbeat::AUTH_FAILURE_DISCARD_AFTER + 2 {
        assert_eq!(worker.beat().await, HeartbeatOutcome::Failed);
    }
    assert!(worker.state.own_worker_key().is_some());
    assert!(worker.error().contains("press Pair"), "{}", worker.error());
    assert!(matches!(
        worker.state.health.lock().unwrap().last_error,
        Some(HeartbeatError::Connection)
    ));
    let new_id = load_identity(kept.path()).unwrap().endpoint_id();
    assert_eq!(server.worker().await["link"]["state"], "new_key");
    server.pair(&new_id).await;
    assert_eq!(worker.beat().await, HeartbeatOutcome::Ok);
    assert!(link::is_pinned(&worker.state));
}

/// An HTTPS proxy on this machine.
struct Proxy {
    url: String,
    /// The head of every request it got.
    heads: Arc<Mutex<Vec<String>>>,
    /// What it could read inside the TLS connections it answered itself.
    read: Arc<Mutex<Vec<u8>>>,
}

impl Proxy {
    /// Pass every connection to `fleet` through, or answer it with the certificate of `own`.
    async fn start(fleet: SocketAddr, own: Option<&Identity>) -> Self {
        let own = own.map(|own| {
            let config = server_config(own, Clients::AnyIdentity).unwrap();
            tokio_rustls::TlsAcceptor::from(Arc::new(config))
        });
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = Self {
            url: format!("http://{}", tcp.local_addr().unwrap()),
            heads: Arc::default(),
            read: Arc::default(),
        };
        let (heads, read) = (proxy.heads.clone(), proxy.read.clone());
        tokio::spawn(async move {
            while let Ok((io, _)) = tcp.accept().await {
                tokio::spawn(one(io, fleet, own.clone(), heads.clone(), read.clone()));
            }
        });
        return proxy;

        async fn one(
            mut io: TcpStream,
            fleet: SocketAddr,
            own: Option<tokio_rustls::TlsAcceptor>,
            heads: Arc<Mutex<Vec<String>>>,
            read: Arc<Mutex<Vec<u8>>>,
        ) {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let Ok(byte) = io.read_u8().await else { return };
                head.push(byte);
            }
            let head = String::from_utf8(head).unwrap();
            let wanted = head.starts_with(&format!("CONNECT {fleet} "));
            heads.lock().unwrap().push(head);
            if !wanted {
                return;
            }
            io.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
            let Some(own) = own else {
                let mut server = TcpStream::connect(fleet).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut io, &mut server).await;
                return;
            };
            let Ok(mut tls) = own.accept(io).await else {
                return;
            };
            let mut part = [0; 4096];
            while let Ok(Ok(n @ 1..)) =
                tokio::time::timeout(Duration::from_secs(2), tls.read(&mut part)).await
            {
                read.lock().unwrap().extend(&part[..n]);
            }
        }
    }

    fn connects(&self, fleet: SocketAddr) -> usize {
        let connect = format!("CONNECT {fleet} ");
        let heads = self.heads.lock().unwrap();
        heads.iter().filter(|h| h.starts_with(&connect)).count()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_pairs_through_an_honest_proxy() {
    let server = Server::new().await;
    let fleet = server.listener.bound_addr().unwrap();
    let (docker, _) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    let proxy = Proxy::start(fleet, None).await;
    let (port, log) = (free_port(), dir.path().join("log"));
    let mut worker = command(dir.path(), &server, docker, port);
    worker.env("HTTPS_PROXY", &proxy.url);
    let _worker = run(worker, port, &log);
    until("the worker must join and pair", async || {
        dir.path().join(UI_PIN_FILE).exists()
    })
    .await;
    assert_eq!(server.worker().await["link"]["state"], "pinned");
    // It did not go around the proxy, and not over plain HTTP either.
    assert!(proxy.connects(fleet) > 0, "the proxy saw no CONNECT");
    assert_eq!(server.plain_beats.load(Ordering::SeqCst), 0);
    let key = fs::read_to_string(dir.path().join(".worker_key")).unwrap();
    for head in proxy.heads.lock().unwrap().iter() {
        assert!(!head.contains(SHARED) && !head.contains(key.trim()));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proxy_with_its_own_certificate_gets_no_secret() {
    for kind in ["new", "waiting", "paired"] {
        let server = Server::new().await;
        let fleet = server.listener.bound_addr().unwrap();
        let (docker, _) = docker().await;
        let dir = tempfile::tempdir().unwrap();
        match kind {
            "waiting" => joined(&server, dir.path(), docker).await,
            "paired" => paired(&server, dir.path(), docker).await.stop().await,
            _ => {}
        }
        if kind != "new" {
            fs::write(dir.path().join(".worker_id"), "cid-box-1").unwrap();
        }
        let plain_beats = server.plain_beats.load(Ordering::SeqCst);
        let home = tempfile::tempdir().unwrap();
        let proxy = Proxy::start(fleet, Some(&load_identity(home.path()).unwrap())).await;
        let (port, log) = (free_port(), dir.path().join("log"));
        let mut worker = command(dir.path(), &server, docker, port);
        worker.env("HTTPS_PROXY", &proxy.url);
        let _worker = run(worker, port, &log);
        let said = || fs::read_to_string(&log).unwrap();
        until("the worker must try and say what happened", async || {
            proxy.connects(fleet) > 0 && said().contains("WARNING: Heartbeat to")
        })
        .await;

        let read = String::from_utf8_lossy(&proxy.read.lock().unwrap()).into_owned();
        assert_eq!(read, "", "{kind}: the proxy could read this");
        let key = fs::read_to_string(dir.path().join(".worker_key")).ok();
        assert_eq!(key.is_none(), kind == "new");
        for head in proxy.heads.lock().unwrap().iter() {
            assert!(!head.contains(SHARED), "{kind}");
            assert!(key.as_ref().is_none_or(|key| !head.contains(key.trim())));
        }
        let said = said();
        assert!(
            said.contains("answered with another key than CASHPILOT_UI_KEY"),
            "{kind}: {said}"
        );
        // It did not turn to plain HTTP instead.
        assert_eq!(server.plain_beats.load(Ordering::SeqCst), plain_beats);
        assert_eq!(dir.path().join(UI_PIN_FILE).exists(), kind == "paired");
    }
}

/// The released binaries of 4.0.5, built from its tag: `OLD_BIN` is the folder that holds them.
fn old_binary(name: &str) -> Command {
    let dir = std::env::var("OLD_BIN").expect("set OLD_BIN to a folder with the 4.0.5 binaries");
    Command::new(Path::new(&dir).join(name))
}

/// Run `command` as a server or worker on `port`, with its output added to `log`.
fn run(mut command: Command, port: u16, log: &Path) -> Process {
    let out = fs::File::options()
        .create(true)
        .append(true)
        .open(log)
        .unwrap();
    Process(
        command
            .args(["serve", "--host", "0.0.0.0", "--port", &port.to_string()])
            .stdout(Stdio::from(out.try_clone().unwrap()))
            .stderr(out)
            .spawn()
            .unwrap(),
    )
}

/// The same settings for the 4.0.5 worker.
fn old_worker(dir: &Path, server: &Server, docker: SocketAddr, port: u16) -> Command {
    let mut old = old_binary("cashpilot-worker");
    old.env_clear();
    for (name, value) in command(dir, server, docker, port).get_envs() {
        old.env(name, value.unwrap());
    }
    old
}

/// What a command of the server gets on port 8081 over plain HTTP, with the worker's own key.
async fn plain_command(dir: &Path, port: u16) -> Option<u16> {
    let key = fs::read_to_string(dir.join(".worker_key")).ok()?;
    let answer = plain_client()
        .get(format!("http://127.0.0.1:{port}/api/status"))
        .bearer_auth(key.trim())
        .send()
        .await
        .ok()?;
    Some(answer.status().as_u16())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the 4.0.5 binaries in OLD_BIN"]
async fn a_4_0_5_worker_with_this_server() {
    let server = Server::new().await;
    let (docker, changes) = docker().await;
    let dir = tempfile::tempdir().unwrap();
    let (port, log) = (free_port(), dir.path().join("log"));
    let beats = || server.plain_beats.load(Ordering::SeqCst);

    // It joins and takes commands as before, and does not know the new settings.
    let old = run(old_worker(dir.path(), &server, docker, port), port, &log);
    until("the 4.0.5 worker must join", async || beats() >= 2).await;
    let row = server.worker().await;
    assert_eq!(
        (&row["status"], &row["link"]["state"]),
        (&json!("online"), &json!("legacy"))
    );
    until("its server must reach it", async || {
        server.ask("/api/status").await.is_ok()
    })
    .await;
    drop(old);
    let key = fs::read_to_string(dir.path().join(".worker_key")).unwrap();

    // The owner updates it to this version and pairs it.
    let new = run(command(dir.path(), &server, docker, port), port, &log);
    until("the updated worker must ask to be paired", async || {
        server.worker().await["link"]["state"] == "waiting"
    })
    .await;
    drop(new);
    server
        .pair(&load_identity(dir.path()).unwrap().endpoint_id())
        .await;
    let new = run(command(dir.path(), &server, docker, port), port, &log);
    until("it must be paired", async || {
        dir.path().join(UI_PIN_FILE).exists()
    })
    .await;
    assert!(server.ask("/api/status").await.is_ok());
    drop(new);

    // Only the worker goes back to 4.0.5: refused, and it keeps its key.
    let before = beats();
    let old = run(old_worker(dir.path(), &server, docker, port), port, &log);
    until("it must report over plain HTTP", async || beats() > before).await;
    until("the page must say so", async || {
        server.worker().await["link"]["state"] == "plain_again"
    })
    .await;
    assert!(server.ask("/api/status").await.is_err());
    assert_eq!(
        fs::read_to_string(dir.path().join(".worker_key")).unwrap(),
        key
    );
    drop(old);
    // Back to Legacy is the way out, with no file to edit.
    server.post("unpair", Value::Null).await;
    let _old = run(old_worker(dir.path(), &server, docker, port), port, &log);
    until("it must work as before", async || {
        server.worker().await["link"]["state"] == "legacy"
            && server.ask("/api/status").await.is_ok()
    })
    .await;
    assert_eq!(
        fs::read_to_string(dir.path().join(".worker_key")).unwrap(),
        key
    );
    assert_eq!(changes.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the 4.0.5 binaries in OLD_BIN"]
async fn this_worker_with_a_4_0_5_server() {
    const ADMIN: &str = "old-server-admin-key-0123456789";
    let (docker, changes) = docker().await;
    let home = tempfile::tempdir().unwrap();
    let (ui_port, fleet_port) = (free_port(), free_port());
    let mut old = old_binary("cashpilot-server");
    old.env_clear()
        .env("CASHPILOT_DATA_DIR", home.path())
        .env("CASHPILOT_FLEET_DIR", home.path())
        .env("CASHPILOT_ADMIN_API_KEY", ADMIN)
        .env("CASHPILOT_API_KEY", SHARED)
        .env("CASHPILOT_FLEET_PORT", fleet_port.to_string());
    let _server = run(old, ui_port, &home.path().join("log"));
    let plain_url = format!("http://127.0.0.1:{ui_port}");
    let workers = async || -> Value {
        let answer = plain_client()
            .get(format!("{plain_url}/api/workers"))
            .bearer_auth(ADMIN)
            .send()
            .await;
        match answer {
            Ok(answer) => answer.json().await.unwrap_or(Value::Null),
            Err(_) => Value::Null,
        }
    };
    until("the 4.0.5 server must start", async || {
        workers().await.is_array()
    })
    .await;
    let server_id = load_identity(home.path()).unwrap().endpoint_id();

    let dir = tempfile::tempdir().unwrap();
    let (port, log) = (free_port(), dir.path().join("log"));
    let worker = |pinned: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cashpilot-worker"));
        command
            .env_clear()
            .env("CASHPILOT_DATA_DIR", dir.path())
            .env("CASHPILOT_FLEET_DIR", dir.path())
            .env("CASHPILOT_WORKER_NAME", "box-1")
            .env(
                "CASHPILOT_WORKER_URL",
                format!("http://{}:{port}", lan_ip()),
            )
            .env("CASHPILOT_EGRESS_DETECT", "off")
            .env("CASHPILOT_UI_URL", &plain_url)
            .env("CASHPILOT_API_KEY", SHARED)
            .env("DOCKER_HOST", format!("tcp://{docker}"));
        if pinned {
            command.env("CASHPILOT_UI_KEY", &server_id).env(
                "CASHPILOT_UI_FLEET_URL",
                format!("https://127.0.0.1:{fleet_port}"),
            );
        }
        run(command, port, &log)
    };
    // The time of the last report the old server took, in its own words.
    let reported = async || workers().await[0]["last_heartbeat"].clone();

    // Without the new settings it is a 4.0 worker.
    let process = worker(false);
    until("it must join the 4.0.5 server", async || {
        workers().await[0]["enrollment"] != "pending" && reported().await.is_string()
    })
    .await;
    assert_eq!(plain_command(dir.path(), port).await, Some(200));
    drop(process);

    // With them it reports to the old fleet port, which knows no pairing: it stays unpaired and
    // takes the plain commands of that server.
    let last = reported().await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let process = worker(true);
    until("it must report", async || reported().await != last).await;
    assert!(!dir.path().join(UI_PIN_FILE).exists());
    assert_eq!(plain_command(dir.path(), port).await, Some(200));
    drop(process);

    // It was paired, and only the server went back to 4.0.5: it reports over the fleet port, and
    // refuses plain commands until somebody runs `unpair`. Its log says so.
    fs::write(dir.path().join(UI_PIN_FILE), &server_id).unwrap();
    let last = reported().await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let _process = worker(true);
    until("the paired worker must report", async || {
        reported().await != last
    })
    .await;
    assert_eq!(plain_command(dir.path(), port).await, Some(426));
    until("its log must name the way out", async || {
        fs::read_to_string(&log)
            .unwrap()
            .contains("cashpilot unpair")
    })
    .await;
    assert!(link::unpair(dir.path()).unwrap());
    until("it must take plain commands again", async || {
        plain_command(dir.path(), port).await == Some(200)
    })
    .await;
    assert_eq!(changes.load(Ordering::SeqCst), 0);
}

/// `cashpilot-backup` keeps its own copy of the name, because it does not depend on
/// `cashpilot-fleet-tls`.
#[test]
fn a_restore_removes_the_pin_file_under_its_real_name() {
    assert_eq!(cashpilot_backup::WORKER_PIN_FILENAME, UI_PIN_FILE);
}
