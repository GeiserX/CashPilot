//! Real production HTTP (8080) and Fleet TLS 1.3 (8443) listeners for `cashpilot-server`.
use std::{
    fs::OpenOptions,
    future::Future,
    io::Write,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use axum::extract::ConnectInfo;
use cashpilot_config::{
    Env, InvalidSetting, ServerSettings,
    secrets::{PLACEHOLDERS, Secret, read_key_file},
};
use cashpilot_fleet_tls::listener::FleetListener;
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::{ServerJobs, WorkerCaller, WorkerJsonFuture, WorkerRestartFuture};
use cashpilot_store_server::ServerStore;
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};
use tower::ServiceExt;

use crate::router::{ServerRouterConfig, build_routers_with_jobs_health};

pub const DEFAULT_UI_PORT: u16 = 8080;
/// Timeout for receiving complete HTTP/1.1 request headers on the UI listener.
pub const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum shared time to wait for in-flight UI requests and detached tasks during graceful shutdown
/// (below Docker's 10 s stop grace period, matching 3.x `app/fleet_tls.py:98-108`).
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(8);

/// Read a secret from `<NAME>_FILE` (trimmed) or `<NAME>` (nonblank), returning which variable
/// supplied it.
fn read_env_secret_with_source(
    env: &Env,
    name: &'static str,
    file_name: &'static str,
) -> Option<(&'static str, Secret)> {
    use cashpilot_updates_api::trim_py_whitespace;
    if let Some(path_str) = env.raw(file_name) {
        let trimmed_path = trim_py_whitespace(path_str);
        if !trimmed_path.is_empty()
            && let Ok(content) = read_key_file(std::path::Path::new(trimmed_path))
        {
            let v = trim_py_whitespace(&content);
            if !v.is_empty() {
                return Some((file_name, Secret::new(v.to_owned())));
            }
        }
    }
    env.raw(name)
        .map(trim_py_whitespace)
        .filter(|v| !v.is_empty())
        .map(|v| (name, Secret::new(v.to_owned())))
}

/// Read a secret from `<NAME>_FILE` (trimmed) or `<NAME>` (nonblank).
fn read_env_secret(env: &Env, name: &str) -> Option<Secret> {
    use cashpilot_updates_api::trim_py_whitespace;
    let file_key = format!("{name}_FILE");
    if let Some(path_str) = env.raw(&file_key) {
        let trimmed_path = trim_py_whitespace(path_str);
        if !trimmed_path.is_empty()
            && let Ok(content) = read_key_file(std::path::Path::new(trimmed_path))
        {
            let v = trim_py_whitespace(&content);
            if !v.is_empty() {
                return Some(Secret::new(v.to_owned()));
            }
        }
    }
    env.raw(name)
        .map(trim_py_whitespace)
        .filter(|v| !v.is_empty())
        .map(|v| Secret::new(v.to_owned()))
}

/// Return the environment variable (`CASHPILOT_SECRET_KEY_FILE` or `CASHPILOT_SECRET_KEY`) and
/// secret value when the server would use it instead of `<data_dir>/.secret_key`.
/// Placeholders and blanks are ignored, matching `resolve_or_create_secret_key`.
pub(crate) fn env_session_secret_key(env: &Env) -> Option<(&'static str, Secret)> {
    let (source, secret) =
        read_env_secret_with_source(env, "CASHPILOT_SECRET_KEY", "CASHPILOT_SECRET_KEY_FILE")?;
    (!PLACEHOLDERS.contains(&secret.expose())).then_some((source, secret))
}

fn open_new_key(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn persist_new_key_io(path: &std::path::Path, value: &str) -> std::io::Result<()> {
    let mut file = open_new_key(path)?;
    file.write_all(value.as_bytes())
}

/// Persist a generated key, refusing to replace an existing file.
#[cfg(test)]
fn persist_new_key(path: &std::path::Path, value: &str) -> Result<(), String> {
    persist_new_key_io(path, value)
        .map_err(|e| format!("create or write key file {}: {e}", path.display()))
}

/// Replace an empty or placeholder session key, matching app/auth.py.
fn overwrite_key(path: &std::path::Path, value: &str) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| format!("create or write key file {}: {e}", path.display()))?;
    // `mode` applies only on create; a placeholder file may already be 0644. Tighten it
    // before the real key is written, as 3.x chmods it to 0600.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("set key file permissions {}: {e}", path.display()))?;
    }
    file.write_all(value.as_bytes())
        .map_err(|e| format!("write key file {}: {e}", path.display()))
}

fn resolve_or_create_secret_key(env: &Env, data_dir: &std::path::Path) -> Result<Secret, String> {
    if let Some((_, secret)) = env_session_secret_key(env) {
        return Ok(secret);
    }
    let key_path = data_dir.join(".secret_key");
    if let Ok(content) = read_key_file(&key_path) {
        let v = content.trim();
        if !v.is_empty() && !PLACEHOLDERS.contains(&v) {
            return Ok(Secret::new(v.to_owned()));
        }
    }
    let mut bytes = [0u8; 48];
    SystemRandom::new().fill(&mut bytes).expect("CSPRNG failed");
    let generated = hex::encode(bytes);
    std::fs::create_dir_all(data_dir).map_err(|e| format!("create secret-key directory: {e}"))?;
    overwrite_key(&key_path, &generated)?;
    Ok(Secret::new(generated))
}

/// Resolve or generate the shared fleet key (`_FILE` > env > `<fleet_dir>/.fleet_key` > generate).
/// The error says what is wrong with the file, and never holds its content.
fn resolve_or_create_fleet_key(env: &Env, fleet_dir: &std::path::Path) -> Result<Secret, String> {
    if let Some(secret) = read_env_secret(env, "CASHPILOT_API_KEY") {
        return Ok(secret);
    }
    let key_path = fleet_dir.join(".fleet_key");
    if let Ok(content) = read_key_file(&key_path) {
        let v = content.trim();
        if !v.is_empty() {
            return Ok(Secret::new(v.to_owned()));
        }
    }
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).expect("CSPRNG failed");
    let generated = hex::encode(bytes);
    let path = key_path.display();
    std::fs::create_dir_all(fleet_dir).map_err(|error| {
        let folder = fleet_dir.display();
        if fleet_dir.exists() {
            format!("{folder} is not a folder")
        } else {
            format!("the folder {folder} cannot be created ({error})")
        }
    })?;
    match persist_new_key_io(&key_path, &generated) {
        Ok(()) => Ok(Secret::new(generated)),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            // Another container won the create race. Poll exactly as app/fleet_key.py does,
            // because the winner may have created the file before writing its contents.
            for _ in 0..20 {
                let content = read_key_file(&key_path)
                    .map_err(|why| format!("{path} exists but cannot be read ({why})"))?;
                let value = content.trim();
                if !value.is_empty() {
                    return Ok(Secret::new(value.to_owned()));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(format!("{path} exists but is empty, so delete it"))
        }
        Err(error) => Err(format!("{path} cannot be read or created ({error})")),
    }
}

/// Say once per cause why there is no shared fleet key: the start resolves the keys twice.
fn report_missing_fleet_key(cause: &str) {
    static REPORTED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let mut reported = REPORTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if reported.as_deref() != Some(cause) {
        eprintln!(
            "ERROR: No shared fleet key: {cause}. The dashboard works, and servers that already \
             have their own key stay connected, but no new server can join. Give the user of this \
             container access to the fleet folder, or set CASHPILOT_API_KEY. Then restart this \
             container, because the key is read only at the start."
        );
        *reported = Some(cause.to_owned());
    }
}

/// Resolve all server Bearer keys from environment/secret files. Without a shared fleet key
/// the server still starts, as 3.x did, and no worker can use that key.
pub fn resolve_bearer_keys(env: &Env, fleet_dir: &std::path::Path) -> BearerKeys {
    BearerKeys {
        readonly: read_env_secret(env, "CASHPILOT_READONLY_API_KEY"),
        admin: read_env_secret(env, "CASHPILOT_ADMIN_API_KEY"),
        fleet: resolve_or_create_fleet_key(env, fleet_dir)
            .map_err(|cause| report_missing_fleet_key(&cause))
            .ok(),
        metrics: read_metrics_token(env),
    }
}

/// `CASHPILOT_METRICS_TOKEN` as 3.x reads it (`app/metrics.py:35`): any non-empty value is
/// the token, whitespace kept. Trimming turned a whitespace-only value into "no token", which
/// served `/metrics` unauthenticated; 3.x requires that value as the token
/// (`app/metrics.py:345`, `app/bearer.py` `matches`). The documented Rust-only
/// `CASHPILOT_METRICS_TOKEN_FILE` form keeps its file rules and is read first.
fn read_metrics_token(env: &Env) -> Option<Secret> {
    let name = "CASHPILOT_METRICS_TOKEN";
    if env
        .raw(&format!("{name}_FILE"))
        .is_some_and(|p| !p.trim().is_empty())
        && let Some(secret) = read_env_secret(env, name)
    {
        return Some(secret);
    }
    env.raw(name)
        .filter(|v| !v.is_empty())
        .map(|v| Secret::new(v.to_owned()))
}

struct InFlightGuard(Arc<AtomicUsize>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Keeps `in_flight` incremented until the full response body finishes streaming or is dropped.
struct GuardedBody {
    inner: axum::body::Body,
    _guard: InFlightGuard,
}

impl hyper::body::Body for GuardedBody {
    type Data = hyper::body::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

/// A UI connection that the listener can still close after an upgrade (a WebSocket) moved it
/// into a handler's own task. Closing ends the reads and fails the writes, so the handler sees
/// the browser leave, also while it waits to write to a browser that stopped reading.
struct UiStream {
    tcp: TcpStream,
    /// One signal for each direction: a signal wakes only the task that polled it last, and a
    /// handler may read and write in two tasks.
    close_read: CloseSignal,
    close_write: CloseSignal,
    /// Dropped with the stream, which tells the listener that it is gone.
    _open: oneshot::Sender<()>,
}

/// Set once the listener closes the stream.
struct CloseSignal {
    signal: oneshot::Receiver<()>,
    closed: bool,
}

impl CloseSignal {
    fn pair() -> (oneshot::Sender<()>, Self) {
        let (close, signal) = oneshot::channel();
        let closed = false;
        (close, Self { signal, closed })
    }

    /// Whether the stream is closed. If not, closing it wakes the task of `cx`.
    fn poll_closed(&mut self, cx: &mut Context<'_>) -> bool {
        self.closed = self.closed || Pin::new(&mut self.signal).poll(cx).is_ready();
        self.closed
    }
}

impl AsyncRead for UiStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.close_read.poll_closed(cx) {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.tcp).poll_read(cx, buf)
    }
}

impl AsyncWrite for UiStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if self.close_write.poll_closed(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.tcp).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        if self.close_write.poll_closed(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.tcp).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.tcp.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}

/// Bound HTTP UI (8080) and Fleet TLS 1.3 (8443) listeners ready to serve requests.
pub struct PreparedServer {
    tcp: TcpListener,
    ui: axum::Router,
    fleet_listener: FleetListener,
    local_addr: SocketAddr,
    header_read_timeout: Duration,
    drain_timeout: Duration,
}

impl PreparedServer {
    /// The actual local socket address bound by the UI TCP listener.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Drive the UI listener until `shutdown` resolves: close idle/partial connections immediately,
    /// drain in-flight requests up to `drain_timeout` (then abort), close upgraded connections
    /// and wait for their handlers within the same limit, and stop the Fleet TLS listener.
    pub async fn run<F>(mut self, shutdown: F) -> Result<(), String>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let (conn_shutdown_tx, conn_shutdown_rx) = tokio::sync::watch::channel(false);
        let mut connections = tokio::task::JoinSet::new();
        let mut shutdown = std::pin::pin!(shutdown);
        let mut accept_backoff = Duration::from_millis(50);

        loop {
            while connections.try_join_next().is_some() {}

            tokio::select! {
                biased;
                _ = &mut shutdown => {
                    break;
                }
                accept = self.tcp.accept() => {
                    let (stream, peer_addr) = match accept {
                        Ok(pair) => {
                            accept_backoff = Duration::from_millis(50);
                            pair
                        }
                        Err(_) => {
                            tokio::select! {
                                _ = &mut shutdown => break,
                                _ = tokio::time::sleep(accept_backoff) => {}
                            }
                            accept_backoff = (accept_backoff * 2).min(Duration::from_secs(1));
                            continue;
                        }
                    };
                    let app = self.ui.clone();
                    let mut rx = conn_shutdown_rx.clone();
                    let header_timeout = self.header_read_timeout;
                    connections.spawn(async move {
                        let (close_reads, close_read) = CloseSignal::pair();
                        let (close_writes, close_write) = CloseSignal::pair();
                        let (open_tx, mut gone) = oneshot::channel::<()>();
                        let io = TokioIo::new(UiStream {
                            tcp: stream,
                            close_read,
                            close_write,
                            _open: open_tx,
                        });
                        let in_flight = Arc::new(AtomicUsize::new(0));
                        let svc_in_flight = Arc::clone(&in_flight);
                        let svc = service_fn(
                            move |mut req: axum::http::Request<hyper::body::Incoming>| {
                                let app = app.clone();
                                let in_flight = Arc::clone(&svc_in_flight);
                                in_flight.fetch_add(1, Ordering::AcqRel);
                                let guard = InFlightGuard(in_flight);
                                async move {
                                    req.extensions_mut().insert(ConnectInfo(peer_addr));
                                    let req = req.map(axum::body::Body::new);
                                    let resp = match app.oneshot(req).await {
                                        Ok(resp) => resp,
                                        Err(never) => match never {},
                                    };
                                    let resp = resp.map(|body| GuardedBody {
                                        inner: body,
                                        _guard: guard,
                                    });
                                    Ok::<_, std::convert::Infallible>(resp)
                                }
                            },
                        );
                        let conn = http1::Builder::new()
                            .timer(TokioTimer::new())
                            .header_read_timeout(header_timeout)
                            .serve_connection(io, svc)
                            .with_upgrades();
                        {
                            let mut conn = std::pin::pin!(conn);
                            let drain_conn = tokio::select! {
                                biased;
                                _ = &mut conn => false,
                                _ = async {
                                    let _ = rx.wait_for(|&stopped| stopped).await;
                                } => in_flight.load(Ordering::Acquire) > 0,
                            };
                            // Idle or partial-header connections have no request in flight:
                            // drop them immediately. In-flight requests get a bounded drain.
                            if drain_conn {
                                conn.as_mut().graceful_shutdown();
                                let _ = conn.await;
                            }
                        }
                        // Only an upgraded stream outlives its connection. Stay with it, so
                        // that shutdown closes it and waits for its handler.
                        tokio::select! {
                            biased;
                            _ = &mut gone => {}
                            _ = async {
                                let _ = rx.wait_for(|&stopped| stopped).await;
                            } => {
                                let _ = close_reads.send(());
                                let _ = close_writes.send(());
                                let _ = gone.await;
                            }
                        }
                    });
                }
            }
        }

        let _ = conn_shutdown_tx.send(true);
        eprintln!("shutdown: draining");
        let drain_start = std::time::Instant::now();
        let drain_ui = async {
            let drain = async { while connections.join_next().await.is_some() {} };
            if tokio::time::timeout(self.drain_timeout, drain)
                .await
                .is_err()
            {
                connections.abort_all();
                while connections.join_next().await.is_some() {}
            }
        };
        tokio::join!(self.fleet_listener.stop(), drain_ui);
        let remaining = self.drain_timeout.saturating_sub(drain_start.elapsed());
        crate::detached::drain(remaining).await;

        Ok(())
    }
}

/// Bind `jobs.worker_caller` before the scheduler starts so the initial startup
/// `WindowedSignals` background run has a live worker caller (`app/main.py:4155`).
pub fn bind_worker_caller(
    env: &Env,
    settings: &ServerSettings,
    store: Arc<ServerStore>,
    jobs: &ServerJobs,
) -> Result<(), String> {
    let bearer = resolve_bearer_keys(env, &settings.common.fleet_dir);
    if let Some(secret) = bearer.fleet.as_ref()
        && !secret.expose().is_empty()
    {
        let _ = jobs.fleet_key.set(secret.expose().to_owned());
    }
    let _ = jobs.worker_caller.set(Arc::new(ServerWorkerCaller {
        store,
        fleet_key: bearer.fleet,
    }));
    Ok(())
}

/// Build routers on an already-opened shared `ServerStore`, start the 8443 Fleet TLS 1.3
/// listener, and bind the UI TCP socket without starting the accept loop yet.
pub async fn prepare_with_store(
    env: &Env,
    settings: &ServerSettings,
    store: Arc<ServerStore>,
    bind_ip: IpAddr,
    ui_port: u16,
    scheduler: cashpilot_scheduler_runtime::Handle,
    jobs: &ServerJobs,
) -> Result<PreparedServer, String> {
    let data_dir: PathBuf = settings.common.data_dir.clone();
    let fleet_dir: PathBuf = settings.common.fleet_dir.clone();
    std::fs::create_dir_all(&data_dir).map_err(|e| format!("create data_dir: {e}"))?;

    let secret_key = resolve_or_create_secret_key(env, &data_dir)?;
    let bearer = resolve_bearer_keys(env, &fleet_dir);

    let secure_cookie = secure_cookie_policy(settings);

    let fleet_key_for_jobs = bearer.fleet.clone();
    let store_for_jobs = store.clone();
    let routers = build_routers_with_jobs_health(
        ServerRouterConfig {
            store,
            secret_key,
            bearer,
            session_epoch: settings.session_epoch,
            secure_cookie,
            base_path_proxies: settings.base_path_proxies.clone(),
            metrics_enabled: settings.metrics_enabled,
            fleet_tls_enabled: matches!(settings.fleet_port, Ok(Some(_))),
            // Same normalisation as the scheduler in main.rs: an unusable value means 60.
            collect_interval_minutes: u32::try_from(settings.collect_interval_minutes)
                .ok()
                .filter(|m| *m > 0)
                .unwrap_or(60),
            trusted_proxy: settings.trusted_proxy,
            scheduler: Some(scheduler),
            rates: Some(jobs.rates.clone()),
            fixed_now: None,
        },
        false,
        Some(jobs.fleet.clone()),
        Some(jobs.network_stats.clone()),
        Some(jobs.health.clone()),
    )?;

    jobs.image_tick
        .set(routers.image_tick)
        .map_err(|_| "image runner already bound".to_owned())?;
    if let Some(secret) = fleet_key_for_jobs.as_ref()
        && !secret.expose().is_empty()
    {
        let _ = jobs.fleet_key.set(secret.expose().to_owned());
    }
    let _ = jobs.worker_caller.set(Arc::new(ServerWorkerCaller {
        store: store_for_jobs,
        fleet_key: fleet_key_for_jobs,
    }));
    jobs.restore_sweep
        .set(routers.restore_sweep)
        .map_err(|_| "restore sweep already bound".to_owned())?;

    // Start the 8443 Fleet TLS 1.3 listener beside the UI listener.
    // Never takes down the dashboard if the fleet port fails (app/fleet_tls.py contract).
    let mut fleet_listener = open_fleet_port(
        &settings.fleet_port,
        &data_dir,
        bind_ip,
        ui_port,
        routers.fleet.layer(axum::Extension(jobs.fleet.clone())),
    )
    .await;

    let addr = SocketAddr::new(bind_ip, ui_port);
    let tcp = match TcpListener::bind(addr).await {
        Ok(tcp) => tcp,
        Err(e) => {
            fleet_listener.stop().await;
            return Err(format!("bind {addr}: {e}"));
        }
    };
    let local_addr = tcp.local_addr().unwrap_or(addr);

    Ok(PreparedServer {
        tcp,
        // Publish the actual bind/identity result (including failures) to the Fleet page,
        // and share live fleet health state (`windowed_hints`) with `/api/services/deployed`.
        ui: routers
            .ui
            .layer(axum::Extension(fleet_listener.status()))
            .layer(axum::Extension(jobs.fleet.clone()))
            .layer(axum::Extension(jobs.updates.clone())),
        fleet_listener,
        local_addr,
        header_read_timeout: HEADER_READ_TIMEOUT,
        drain_timeout: DRAIN_TIMEOUT,
    })
}

/// A `CASHPILOT_FLEET_PORT` that is no port is a failure the owner must see, not an "off".
async fn open_fleet_port(
    setting: &Result<Option<u16>, InvalidSetting>,
    data_dir: &std::path::Path,
    bind_ip: IpAddr,
    ui_port: u16,
    app: axum::Router,
) -> FleetListener {
    match setting {
        Ok(port) => FleetListener::start(data_dir, bind_ip, *port, Some(ui_port), app).await,
        Err(invalid) => {
            // Without the value: the Fleet page shows this text, and a secret may have been
            // typed into the wrong setting.
            let reason = InvalidSetting {
                got: None,
                ..invalid.clone()
            };
            FleetListener::failed(reason.to_string())
        }
    }
}

struct ServerWorkerCaller {
    store: Arc<ServerStore>,
    fleet_key: Option<Secret>,
}

impl WorkerCaller for ServerWorkerCaller {
    fn get_json(
        &self,
        worker_id: i64,
        path: String,
        query: Vec<(String, String)>,
        timeout: Duration,
    ) -> WorkerJsonFuture {
        let store = self.store.clone();
        let fleet_key = self.fleet_key.clone();
        Box::pin(async move {
            let params = if query.is_empty() {
                None
            } else {
                Some(query.as_slice())
            };
            crate::worker_proxy::proxy_to_worker(
                &store,
                fleet_key.as_ref(),
                worker_id,
                reqwest::Method::GET,
                &path,
                params,
                None,
                None,
                "en",
                timeout,
            )
            .await
            .map_err(|e| format!("worker HTTP {}", e.status.as_u16()))
        })
    }

    fn restart_copy(
        &self,
        worker_id: i64,
        slug: String,
        instance: i64,
        proxy_id: Option<i64>,
    ) -> WorkerRestartFuture {
        let store = self.store.clone();
        let fleet_key = self.fleet_key.clone();
        Box::pin(async move {
            // For a routed copy (instance < PROXIED_COPY_KEY with proxy_id), also take the
            // routed copy lock so auto-restart serializes with Stop/Start/move/remove.
            // Proxied copies (instance == PROXIED_COPY_KEY + pid) already hold this exact lock
            // via `jobs.fleet.copy_lock` in `auto_restart`.
            let _routed_guard = match proxy_id {
                Some(pid)
                    if instance
                        < cashpilot_server_jobs::jobs::windowed_signals::PROXIED_COPY_KEY =>
                {
                    Some(crate::action_routes::routed::copy_lock(pid, worker_id, &slug).await)
                }
                _ => None,
            };
            let (path, query, timeout) = if let Some(pid) = proxy_id {
                (
                    format!("/api/proxied/{slug}/{pid}/restart"),
                    Vec::new(),
                    Duration::from_secs(90),
                )
            } else {
                let mut q = vec![("only_if_running".to_owned(), "1".to_owned())];
                if instance > 1 {
                    q.push(("instance".to_owned(), instance.to_string()));
                }
                let timeout =
                    crate::worker_proxy::command_timeout(&store, &slug, worker_id, "restart");
                (format!("/api/containers/{slug}/restart"), q, timeout)
            };
            let params = if query.is_empty() {
                None
            } else {
                Some(query.as_slice())
            };
            crate::worker_proxy::proxy_to_worker(
                &store,
                fleet_key.as_ref(),
                worker_id,
                reqwest::Method::POST,
                &path,
                params,
                None,
                None,
                "en",
                timeout,
            )
            .await
            .map(|_| ())
            .map_err(|e| e.status.as_u16())
        })
    }

    fn start_proxied_copy(
        &self,
        worker_id: i64,
        slug: String,
        proxy_id: i64,
        proxy_definition: serde_json::Value,
    ) -> cashpilot_server_jobs::WorkerProxiedStartFuture {
        let store = self.store.clone();
        let fleet_key = self.fleet_key.clone();
        Box::pin(async move {
            use cashpilot_server_jobs::ProxiedStartError;
            if proxy_definition["kind"].as_str() == Some("wireguard") {
                let supports_wg = store
                    .with_connection(|c| -> rusqlite::Result<bool> {
                        let raw: String = c.query_row(
                            "SELECT COALESCE(system_info, '{}') FROM workers WHERE id = ?1",
                            [worker_id],
                            |r| r.get(0),
                        )?;
                        let info = serde_json::from_str::<serde_json::Value>(&raw)
                            .unwrap_or(serde_json::Value::Null);
                        Ok(info["features"].as_array().is_some_and(|a| {
                            a.iter().any(|f| f.as_str() == Some("proxy_wireguard"))
                        }))
                    })
                    .unwrap_or(false);
                if !supports_wg {
                    return Err(ProxiedStartError::Other(409));
                }
            }
            let worker_spec = serde_json::json!({
                "kind": proxy_definition["kind"],
                "host": proxy_definition["host"].as_str().unwrap_or(""),
                "port": proxy_definition["port"].as_i64().unwrap_or(0),
                "username": proxy_definition["username"].as_str().filter(|s| !s.is_empty()),
                "password": proxy_definition["password"].as_str().filter(|s| !s.is_empty()),
                "auth_key": proxy_definition["auth_key"].as_str().filter(|s| !s.is_empty()),
                "exit_node": proxy_definition["exit_node"].as_str().unwrap_or(""),
                "login_server": proxy_definition["login_server"].as_str().unwrap_or(""),
                "wg_config": proxy_definition["wg_config"].as_str().filter(|s| !s.is_empty()),
            });
            let checked_body = serde_json::json!({
                "proxy": worker_spec,
                "expected_container": serde_json::Value::Null,
                "unless_tripped": true,
            });
            let path = format!("/api/proxied/{slug}/{proxy_id}/start");
            let res = crate::worker_proxy::proxy_to_worker(
                &store,
                fleet_key.as_ref(),
                worker_id,
                reqwest::Method::POST,
                &format!("{path}-checked"),
                None,
                Some(&checked_body),
                None,
                "en",
                Duration::from_secs(90),
            )
            .await;
            let res = match res {
                Err(e)
                    if e.status == axum::http::StatusCode::METHOD_NOT_ALLOWED
                        || (e.status == axum::http::StatusCode::NOT_FOUND
                            && e.detail == crate::worker_proxy::worker_failure_text(404)) =>
                {
                    let plain_body = serde_json::json!({"proxy": checked_body["proxy"]});
                    crate::worker_proxy::proxy_to_worker(
                        &store,
                        fleet_key.as_ref(),
                        worker_id,
                        reqwest::Method::POST,
                        &path,
                        None,
                        Some(&plain_body),
                        None,
                        "en",
                        Duration::from_secs(90),
                    )
                    .await
                }
                other => other,
            };
            match res {
                Ok(_) => Ok(()),
                Err(e) if e.status == axum::http::StatusCode::CONFLICT => match e.error_code() {
                    Some("tunnel_tripped") => Err(ProxiedStartError::TunnelTripped),
                    Some("deploy_target_changed" | "confirm_proxy_start_targets") => {
                        Err(ProxiedStartError::NeedsApproval)
                    }
                    _ => Err(ProxiedStartError::Other(409)),
                },
                Err(e) => Err(ProxiedStartError::Other(e.status.as_u16())),
            }
        })
    }
}

pub fn default_bind_ip() -> IpAddr {
    IpAddr::V4(Ipv4Addr::UNSPECIFIED)
}

fn secure_cookie_policy(settings: &ServerSettings) -> SecureCookiePolicy {
    match settings.secure_cookie {
        Some(true) => SecureCookiePolicy::Always,
        Some(false) => SecureCookiePolicy::Never,
        None => SecureCookiePolicy::Auto {
            base_url_https: settings
                .base_url
                .as_deref()
                .is_some_and(|u| u.starts_with("https")),
            trusted_proxy: settings.trusted_proxy,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DRAIN_TIMEOUT, FleetListener, HEADER_READ_TIMEOUT, PreparedServer, persist_new_key,
        read_metrics_token, resolve_or_create_fleet_key,
    };
    use axum::{
        Router,
        extract::ws::{Message, WebSocketUpgrade},
        routing::get,
    };
    use cashpilot_config::Env;
    use std::{
        net::{IpAddr, Ipv4Addr},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        sync::oneshot,
        task::JoinHandle,
    };

    /// The real accept loop around a router with an echo WebSocket at `/ws` and one at `/flood`
    /// that only writes. The returned flag is set when a handler ends.
    async fn echo_server() -> (
        TcpStream,
        oneshot::Sender<()>,
        JoinHandle<Result<(), String>>,
        Arc<AtomicBool>,
    ) {
        let ended = Arc::new(AtomicBool::new(false));
        let handler_ended = ended.clone();
        let flood_ended = ended.clone();
        let ui = Router::new()
            .route(
                "/ws",
                get(move |ws: WebSocketUpgrade| async move {
                    ws.on_upgrade(move |mut socket| async move {
                        while let Some(Ok(message)) = socket.recv().await {
                            if socket.send(message).await.is_err() {
                                break;
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        handler_ended.store(true, Ordering::SeqCst);
                    })
                }),
            )
            .route(
                "/flood",
                get(move |ws: WebSocketUpgrade| async move {
                    ws.on_upgrade(move |mut socket| async move {
                        let picture = Message::Binary(vec![0; 1 << 20].into());
                        while socket.send(picture.clone()).await.is_ok() {}
                        flood_ended.store(true, Ordering::SeqCst);
                    })
                }),
            );
        let dir = tempfile::tempdir().unwrap();
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let tcp = TcpListener::bind((ip, 0)).await.unwrap();
        let local_addr = tcp.local_addr().unwrap();
        let server = PreparedServer {
            tcp,
            ui,
            fleet_listener: FleetListener::start(dir.path(), ip, None, None, Router::new()).await,
            local_addr,
            header_read_timeout: HEADER_READ_TIMEOUT,
            drain_timeout: DRAIN_TIMEOUT,
        };
        let (stop, stopped) = oneshot::channel::<()>();
        let run = tokio::spawn(server.run(async {
            let _ = stopped.await;
        }));
        let client = TcpStream::connect(local_addr).await.unwrap();
        (client, stop, run, ended)
    }

    /// Open the WebSocket at `path` and read the answer's head.
    async fn upgrade(client: &mut TcpStream, path: &str) {
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\n\
             Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        );
        client.write_all(request.as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(client.read_u8().await.unwrap());
        }
        assert!(head.starts_with(b"HTTP/1.1 101 "));
    }

    /// Upgrade `client`, then send one masked text frame and read its echo.
    async fn upgrade_and_echo(client: &mut TcpStream) {
        upgrade(client, "/ws").await;
        // FIN + text, masked, 5 bytes, and a zero mask that leaves the bytes readable.
        client.write_all(b"\x81\x85\0\0\0\0hello").await.unwrap();
        let mut echo = [0; 7];
        client.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, b"\x81\x05hello");
    }

    #[tokio::test]
    async fn upgraded_connection_carries_frames_after_the_101() {
        let (mut client, _stop, _run, _ended) = echo_server().await;
        tokio::time::timeout(Duration::from_secs(5), upgrade_and_echo(&mut client))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn shutdown_closes_an_open_viewer_and_waits_for_its_handler() {
        let (mut client, stop, run, ended) = echo_server().await;
        upgrade_and_echo(&mut client).await;

        let start = Instant::now();
        stop.send(()).unwrap();
        run.await.unwrap().unwrap();
        assert!(ended.load(Ordering::SeqCst), "the handler was left behind");
        assert!(
            start.elapsed() < DRAIN_TIMEOUT,
            "waited for the drain limit"
        );

        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut rest))
            .await
            .expect("the viewer is still open")
            .unwrap();
        assert!(rest.is_empty());
    }

    #[tokio::test]
    async fn shutdown_ends_a_handler_that_waits_for_a_browser_that_stopped_reading() {
        let (mut client, stop, run, ended) = echo_server().await;
        upgrade(&mut client, "/flood").await;
        // The first byte shows that the handler writes. Then nobody reads, and the socket's
        // buffers fill up.
        client.read_u8().await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!ended.load(Ordering::SeqCst));

        let start = Instant::now();
        stop.send(()).unwrap();
        run.await.unwrap().unwrap();
        assert!(ended.load(Ordering::SeqCst), "the handler was left behind");
        assert!(
            start.elapsed() < DRAIN_TIMEOUT,
            "waited for the drain limit"
        );
    }

    /// From the variables of `docs/configuration.md` to the `Secure` flag of the cookie.
    #[test]
    fn the_settings_decide_if_the_session_cookie_is_secure() {
        const SECURE: &str = "CASHPILOT_SECURE_COOKIE";
        const BASE: &str = "CASHPILOT_BASE_URL";
        const PROXY: &str = "CASHPILOT_TRUSTED_PROXY";
        let mut https = axum::http::HeaderMap::new();
        https.insert("x-forwarded-proto", "https".parse().unwrap());
        let plain = axum::http::HeaderMap::new();
        /// The variables, then `Secure` without and with X-Forwarded-Proto: https.
        type Case = (&'static [(&'static str, &'static str)], bool, bool);
        let cases: [Case; 9] = [
            (&[], false, false),
            (&[(SECURE, "true")], true, true),
            (&[(SECURE, "on"), (BASE, "http://cash.example")], true, true),
            (
                &[(SECURE, "false"), (BASE, "https://cash.example")],
                false,
                false,
            ),
            (&[(SECURE, "0"), (PROXY, "1")], false, false),
            (
                &[(SECURE, "auto"), (BASE, "https://cash.example")],
                true,
                true,
            ),
            (&[(BASE, "https://cash.example")], true, true),
            (&[(BASE, "http://cash.example")], false, false),
            (&[(PROXY, "1")], false, true),
        ];
        for (vars, direct, forwarded) in cases {
            let settings = cashpilot_config::ServerSettings::parse(|key| {
                vars.iter().find(|(name, _)| *name == key).map(|(_, v)| *v)
            })
            .unwrap();
            let policy = super::secure_cookie_policy(&settings);
            assert_eq!(policy.should_set_secure(&plain), direct, "{vars:?}");
            assert_eq!(policy.should_set_secure(&https), forwarded, "{vars:?}");
        }
    }

    #[test]
    fn new_key_file_is_owner_only_and_create_new() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        persist_new_key(&path, "test-key").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "test-key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(persist_new_key(&path, "replacement").is_err());
    }

    #[test]
    fn fleet_key_empty_file_is_loaded_after_writer_finishes() {
        let dir = tempfile::tempdir().unwrap();
        // The file the resolver reads, so the create race (AlreadyExists, empty) really happens.
        let path = dir.path().join(".fleet_key");
        std::fs::write(&path, b"").unwrap();
        let value = format!("runtime-{}", std::process::id());
        let writer_path = path.clone();
        let writer_value = value.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            std::fs::write(writer_path, writer_value).unwrap();
        });

        let resolved = resolve_or_create_fleet_key(&Env::default(), dir.path()).unwrap();
        writer.join().unwrap();
        assert_eq!(resolved.expose(), value);
    }

    #[test]
    fn empty_or_placeholder_secret_key_is_replaced() {
        for initial in ["", cashpilot_config::secrets::PLACEHOLDERS[1]] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(".secret_key"), initial).unwrap();
            let resolved =
                super::resolve_or_create_secret_key(&Env::default(), dir.path()).unwrap();
            assert!(!resolved.expose().is_empty());
            assert_eq!(
                std::fs::read_to_string(dir.path().join(".secret_key")).unwrap(),
                resolved.expose()
            );
        }
    }

    // A new key at every start would sign everyone out.
    #[test]
    fn the_session_key_is_the_set_one_or_stays_the_same_between_starts() {
        let dir = tempfile::tempdir().unwrap();
        let none = Env::default();
        let first = super::resolve_or_create_secret_key(&none, dir.path()).unwrap();
        let second = super::resolve_or_create_secret_key(&none, dir.path()).unwrap();
        assert!(first.expose() == second.expose());

        let example = cashpilot_config::secrets::PLACEHOLDERS[1];
        let set = ["a", "key", "of", "the", "owner"].join("-");
        for (value, expected) in [(example, first.expose()), (&set, &set)] {
            let env = Env::from_pairs([("CASHPILOT_SECRET_KEY", value.to_owned())]);
            let resolved = super::resolve_or_create_secret_key(&env, dir.path()).unwrap();
            assert!(resolved.expose() == expected);
        }
    }

    #[test]
    fn a_generated_fleet_key_is_kept_for_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let fleet_dir = dir.path().join("fleet");
        let first = resolve_or_create_fleet_key(&Env::default(), &fleet_dir).unwrap();
        assert!(first.expose().len() > 20);
        let again = resolve_or_create_fleet_key(&Env::default(), &fleet_dir).unwrap();
        assert_eq!(again.expose(), first.expose());
    }

    #[test]
    fn a_fleet_key_that_cannot_be_used_leaves_the_server_without_one() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("fleet-file");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        std::fs::write(empty.join(".fleet_key"), b" \n").unwrap();
        let mut cases = vec![
            (blocked.join("fleet"), "cannot be created"),
            (blocked, "is not a folder"),
            (empty, "exists but is empty, so delete it"),
        ];
        // A folder in place of the file fails to read for every user, root included.
        if cfg!(unix) {
            let unreadable = dir.path().join("unreadable");
            std::fs::create_dir_all(unreadable.join(".fleet_key")).unwrap();
            cases.push((unreadable, "exists but cannot be read (not a regular file)"));
        }
        for (fleet_dir, cause) in cases {
            let error = resolve_or_create_fleet_key(&Env::default(), &fleet_dir).unwrap_err();
            assert!(error.contains(cause), "{error}");
            assert!(!error.contains("File exists"), "{error}");

            let admin = Env::from_pairs([("CASHPILOT_ADMIN_API_KEY", "fixture-admin")]);
            let keys = super::resolve_bearer_keys(&admin, &fleet_dir);
            assert!(keys.fleet.is_none(), "{cause}");
            assert!(keys.admin.is_some(), "the other keys still work");

            let set = Env::from_pairs([("CASHPILOT_API_KEY", "fixture-fleet")]);
            let keys = super::resolve_bearer_keys(&set, &fleet_dir);
            assert_eq!(keys.fleet.unwrap().expose(), "fixture-fleet");
        }
    }

    #[test]
    fn whitespace_only_metrics_token_still_requires_a_token() {
        let blank = " ".repeat(3);
        let env = Env::from_pairs([("CASHPILOT_METRICS_TOKEN", blank.clone())]);
        let token = read_metrics_token(&env).expect("a set metrics token is never dropped");
        assert_eq!(token.expose(), blank);

        let padded = format!(" {}-{} ", "metrics", 7);
        let env = Env::from_pairs([("CASHPILOT_METRICS_TOKEN", padded.clone())]);
        assert_eq!(read_metrics_token(&env).unwrap().expose(), padded);

        let env = Env::from_pairs([("CASHPILOT_METRICS_TOKEN", String::new())]);
        assert!(read_metrics_token(&env).is_none());
        assert!(read_metrics_token(&Env::default()).is_none());
    }

    #[test]
    fn tpzw_py_control_whitespace_key_is_blank_on_both_paths() {
        let env = Env::from_pairs([("CASHPILOT_API_KEY", "\u{001f}")]);
        assert!(
            super::read_env_secret(&env, "CASHPILOT_API_KEY").is_none(),
            "U+001F-only CASHPILOT_API_KEY must be treated as unset like Python str.strip()"
        );
        let info = cashpilot_updates_api::env_info_live(
            |k| env.raw(k).map(str::to_owned),
            &cashpilot_updates_api::EnvLabels::default(),
        );
        let entry = info
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["key"] == "CASHPILOT_API_KEY")
            .unwrap();
        assert_eq!(entry["set_via_env"], false);
    }

    #[tokio::test]
    async fn an_invalid_fleet_port_is_a_failure_not_off() {
        use cashpilot_fleet_tls::StatusState;
        let dir = tempfile::tempdir().unwrap();
        for (raw, state) in [
            ("hunter2", StatusState::ListenerFailed),
            ("70000", StatusState::ListenerFailed),
            ("off", StatusState::Off),
        ] {
            let env = Env::from_pairs([
                ("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap()),
                ("CASHPILOT_FLEET_PORT", raw),
            ]);
            let setting = cashpilot_config::ServerSettings::read(&env)
                .into_result()
                .unwrap()
                .fleet_port;
            let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
            let port =
                super::open_fleet_port(&setting, dir.path(), ip, 1, axum::Router::new()).await;
            let status = port.status();
            assert_eq!(status.state, state, "{raw}");
            if state == StatusState::ListenerFailed {
                let error = status.error.unwrap();
                assert!(
                    error.contains("CASHPILOT_FLEET_PORT: expected a port")
                        && !error.contains(raw)
                        && !error.ends_with('.'),
                    "{error}"
                );
            }
        }
    }
}
