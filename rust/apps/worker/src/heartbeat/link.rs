//! The worker's end of the pinned link to its server (docs/fleet-transport.md sections 7 and 8).
//!
//! `CASHPILOT_UI_KEY` makes this worker present its own identity on the server's fleet port and
//! ask to be paired. Once the server confirmed that, `/data/.ui_pin` holds the server's id, and
//! from then on nothing but pinned TLS carries a key or a command, in either direction.

use std::{
    fs,
    io::{self, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use cashpilot_config::{Env, WorkerSettings};
use cashpilot_fleet_tls::{
    UI_PIN_FILE,
    connections::{Closable, Connections, Registered},
    endpoint_id,
    identity::{Identity, load_identity},
    parse_endpoint_id,
    pinned::{self, Clients, LinkFailure, link_failure},
};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinSet,
};
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

use super::{HEARTBEAT_TIMEOUT, ui_url_refusal, write_secret_file_atomic};
use crate::state::WorkerState;

/// How long a caller may take to send its first byte, and to finish the TLS handshake.
const OPENING_TIMEOUT: Duration = Duration::from_secs(10);
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(60);
const ACCEPT_BACKOFF: Duration = Duration::from_millis(200);
/// How soon a running worker notices that `cashpilot unpair` removed its pin.
const PIN_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// Owners of an upgraded connection in [`FleetLink::streams`].
const PLAIN_STREAM: &str = "plain stream";
const TLS_STREAM: &str = "tls stream";

fn log(line: &str) {
    let _ = writeln!(io::stderr(), "{line}");
}

/// Who sent a request to port 8081. A request without this extension did not come through
/// [`serve`] and must be refused by a route that needs to know.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkPeer {
    /// The pinned server, proven in the TLS handshake.
    PinnedUi,
    Plain(SocketAddr),
    /// TLS, but the caller sent no certificate.
    TlsNoCert,
}

/// This worker's side of the link. Without `CASHPILOT_UI_KEY` and without a pin it is off, and
/// the worker behaves as it did in 4.0.
#[derive(Default)]
pub struct FleetLink {
    pin_file: PathBuf,
    /// `CASHPILOT_UI_KEY` is set: ask that server to pair.
    wanted: bool,
    /// The server has confirmed the pairing: `.ui_pin` exists.
    paired: AtomicBool,
    server_id: String,
    own_id: String,
    /// The server's fleet port, `CASHPILOT_UI_FLEET_URL`.
    fleet_url: Option<String>,
    /// `CASHPILOT_UI_URL`.
    plain_url: String,
    client: Option<reqwest::Client>,
    acceptor: Option<TlsAcceptor>,
    /// Why there is no usable key pair or pin.
    broken: Option<String>,
    /// Names this process, so the server can tell a restart from a copy of `/data`.
    run_id: String,
    streams: Connections,
    last_note: Mutex<String>,
    plain_command_logged: AtomicBool,
}

/// Where the next heartbeat goes.
pub enum Route {
    Plain {
        url: String,
        /// Why a worker that wants to pair reports over plain HTTP, for the Fleet page.
        because: Option<&'static str>,
    },
    Fleet {
        url: String,
        client: reqwest::Client,
        /// The plain address to use when the fleet port cannot be reached.
        fallback: Option<String>,
    },
    /// Send nothing, and say why.
    Refused(String),
}

/// What `system_info.fleet_link` says when this worker had to use plain HTTP.
pub const CLOSED: &str = "closed";
const NO_KEY_PAIR: &str = "no_key_pair";
const NO_FLEET_URL: &str = "no_fleet_url";

impl FleetLink {
    /// Read the pin, load this worker's key pair and prepare both directions.
    pub fn load(
        data_dir: &Path,
        ui_key: Option<&str>,
        fleet_url: Option<&str>,
        plain_url: &str,
    ) -> Self {
        let mut link = Self {
            pin_file: data_dir.join(UI_PIN_FILE),
            wanted: ui_key.is_some(),
            fleet_url: fleet_url.map(|url| url.trim_end_matches('/').to_owned()),
            plain_url: plain_url.to_owned(),
            run_id: uuid::Uuid::new_v4().simple().to_string(),
            ..Self::default()
        };
        let mut pin = ui_key.and_then(|key| parse_endpoint_id(key).ok());
        match fs::read_to_string(&link.pin_file) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => link.break_pin(&format!("cannot be read ({err})")),
            Ok(text) => match parse_endpoint_id(&text) {
                Err(_) => link.break_pin("does not hold a server id"),
                Ok(stored) if pin.is_none_or(|wanted| wanted == stored) => {
                    pin = Some(stored);
                    link.paired = true.into();
                }
                // The owner moved this worker to another server.
                Ok(_) => match fs::remove_file(&link.pin_file) {
                    Ok(()) => log(
                        "INFO: CASHPILOT_UI_KEY names another server than the one this worker was \
                         paired with. It waits until that server pairs it.",
                    ),
                    Err(err) => link.break_pin(&format!("cannot be removed ({err})")),
                },
            },
        }
        let Some(pin) = pin else { return link };
        link.server_id = endpoint_id(&pin);
        match load_identity(data_dir)
            .map_err(|err| err.to_string())
            .and_then(|identity| link.prepare(&identity, pin).map_err(|err| err.to_string()))
        {
            Ok(()) => log(&format!(
                "INFO: This worker's id is {}. Before you press Pair on the Fleet page, check that \
                 the page shows the same id.",
                link.own_id
            )),
            Err(err) => {
                let err = format!("This worker's key pair cannot be used: {err}");
                log(&format!("ERROR: {err}"));
                link.broken.get_or_insert(err);
            }
        }
        link
    }

    fn break_pin(&mut self, what: &str) {
        let why = format!(
            "{} {what}, so this worker sends nothing and accepts no command. Run `cashpilot \
             unpair` in this container, restart it, then pair it again on the Fleet page.",
            self.pin_file.display()
        );
        log(&format!("ERROR: {why}"));
        self.broken = Some(why);
        self.paired = true.into();
    }

    fn prepare(&mut self, identity: &Identity, pin: [u8; 32]) -> io::Result<()> {
        self.client = Some(pinned_client(identity, pin, HEARTBEAT_TIMEOUT)?);
        let server = pinned::server_config(identity, Clients::Only(pin))?;
        self.acceptor = Some(TlsAcceptor::from(Arc::new(server)));
        self.own_id = identity.endpoint_id();
        Ok(())
    }

    pub fn is_paired(&self) -> bool {
        self.paired.load(Ordering::Acquire)
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    /// Where a heartbeat may go now. `has_own_key`: this worker already has a key of its own.
    pub fn route(&self, has_own_key: bool) -> Route {
        let paired = self.is_paired();
        if !paired && !self.wanted {
            return Route::Plain {
                url: self.plain_url.clone(),
                because: None,
            };
        }
        let why = match (&self.broken, &self.client, &self.fleet_url) {
            (None, Some(client), Some(url)) => {
                // An existing worker keeps reporting while the port is closed. A new one never
                // sends the shared key or a token in the clear, and a paired one sends nothing.
                let plain = !paired
                    && has_own_key
                    && !self.plain_url.is_empty()
                    && ui_url_refusal(&self.plain_url, false).is_none();
                return Route::Fleet {
                    url: url.clone(),
                    client: client.clone(),
                    fallback: plain.then(|| self.plain_url.clone()),
                };
            }
            (Some(broken), _, _) => broken.clone(),
            // Its owner took the settings out: the pin alone keeps it paired.
            _ if !self.wanted => "This worker is paired with its server, but \
                  CASHPILOT_UI_FLEET_URL is not an https:// address. Copy the CASHPILOT_UI_KEY and \
                  CASHPILOT_UI_FLEET_URL lines from the Fleet page and recreate this container. To \
                  use plain HTTP instead, press Back to Legacy on the Fleet page, then run \
                  `cashpilot unpair` in this container."
                .to_owned(),
            _ => "CASHPILOT_UI_KEY is set, but CASHPILOT_UI_FLEET_URL is not an https:// address. \
                  Copy both lines from the Fleet page and recreate this container."
                .to_owned(),
        };
        if paired || !has_own_key {
            return Route::Refused(why);
        }
        self.note(&format!(
            "WARNING: {why} This worker reports unpaired, as before."
        ));
        Route::Plain {
            url: self.plain_url.clone(),
            because: Some(if self.broken.is_some() {
                NO_KEY_PAIR
            } else {
                NO_FLEET_URL
            }),
        }
    }

    /// Print `line` unless it was the last thing printed.
    fn note(&self, line: &str) {
        let mut last = self.last_note.lock().unwrap_or_else(|e| e.into_inner());
        if *last != line {
            log(line);
            line.clone_into(&mut last);
        }
    }

    /// The `fleet_link` word of an accepted heartbeat that went over pinned TLS.
    pub fn accepted(&self, word: Option<&str>) {
        match word {
            Some("pinned") if self.is_paired() => {}
            Some("pinned") => match write_secret_file_atomic(&self.pin_file, &self.server_id) {
                Ok(()) => {
                    self.paired.store(true, Ordering::Release);
                    self.streams.close(PLAIN_STREAM);
                    self.note(
                        "INFO: Paired. This worker and its server now talk over pinned TLS only.",
                    );
                }
                // Still unpaired on this side. The next heartbeat gets the same answer.
                Err(err) => self.note(&format!(
                    "ERROR: The server paired this worker, but {} cannot be written: {err}",
                    self.pin_file.display()
                )),
            },
            Some("waiting") if self.is_paired() => self.note(&format!(
                "WARNING: This worker is paired, but its server does not know that. Its data may \
                 come from an older backup. On the Fleet page, compare the id {} and press Pair \
                 on this worker.",
                self.own_id
            )),
            Some("waiting") => self.note(&self.press_pair("waits to be paired")),
            _ => {}
        }
    }

    fn press_pair(&self, what: &str) -> String {
        format!(
            "INFO: This worker {what}. On the Fleet page, compare the id {} and press Pair on this \
             worker.",
            self.own_id
        )
    }

    /// Why the server refused a heartbeat, from the `fleet_link` word of its answer.
    pub fn refused(&self, word: Option<&str>) -> Option<String> {
        Some(match word? {
            "unapproved" => self
                .press_pair("has a key pair the server does not accept yet")
                .replacen("INFO: ", "", 1),
            "held" => "Another process of this worker reported moments ago from another address. \
                       This one waits until that one stops."
                .to_owned(),
            "copy" => {
                "Another worker already uses this worker's identity. This /data folder looks \
                       like a copy. Give this worker an empty data folder, so it joins as a worker \
                       of its own."
                    .to_owned()
            }
            "pinned_only" => "The server has this worker as paired and refuses plain HTTP. Set \
                              CASHPILOT_UI_KEY and CASHPILOT_UI_FLEET_URL again, or press Back to \
                              Legacy on the Fleet page."
                .to_owned(),
            _ => return None,
        })
    }

    /// Why a request over pinned TLS got no answer, when the reason is the pairing.
    pub fn failed(&self, err: &reqwest::Error) -> Option<String> {
        (link_failure(err) == LinkFailure::WrongKey).then(|| {
            format!(
                "The server at {} answered with another key than CASHPILOT_UI_KEY. If you rebuilt \
                 the server, set CASHPILOT_UI_KEY to the id on its Fleet page and recreate this \
                 worker.",
                super::ui_host(self.fleet_url.as_deref().unwrap_or_default())
            )
        })
    }

    /// Notice that `cashpilot unpair` removed the pin while this worker runs.
    fn check_pin_file(&self) {
        if self.is_paired()
            && matches!(fs::symlink_metadata(&self.pin_file), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            self.paired.store(false, Ordering::Release);
            self.streams.close_all();
            self.note("INFO: Unpaired. This worker accepts plain HTTP again.");
        }
    }

    /// Whether the server may use pinned TLS now.
    fn takes_pinned(&self) -> bool {
        self.is_paired() || self.wanted
    }

    /// Whether a stream that began before the last pairing or unpairing must end.
    fn outlived(&self, stream: &str) -> bool {
        if stream == PLAIN_STREAM {
            self.is_paired()
        } else {
            !self.takes_pinned()
        }
    }

    /// The answer to a request this port must not serve, or `None` to let it through.
    fn refusal(
        &self,
        peer: LinkPeer,
        method: &Method,
        path: &str,
    ) -> Option<(StatusCode, &'static str)> {
        if method == Method::GET && path == "/api/health" {
            return None;
        }
        let paired = self.is_paired();
        match peer {
            // `paired` and `broken` together: the pin file is damaged, and nobody is the server.
            LinkPeer::PinnedUi if self.takes_pinned() && self.broken.is_none() => None,
            LinkPeer::PinnedUi | LinkPeer::TlsNoCert => Some((
                StatusCode::UNAUTHORIZED,
                "This worker answers only the server it is paired with",
            )),
            LinkPeer::Plain(_) if paired => Some((
                StatusCode::UPGRADE_REQUIRED,
                "This worker is paired and accepts commands over pinned TLS only",
            )),
            LinkPeer::Plain(_) => None,
        }
    }

    fn log_plain_command(&self, state: &WorkerState, headers: &HeaderMap) {
        let known = state
            .auth
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .authenticate(headers)
            .is_ok();
        // Only the server has this key: it went back to a version or a state without the pin.
        if known && !self.plain_command_logged.swap(true, Ordering::AcqRel) {
            log(
                "WARNING: Refused a command over plain HTTP, because this worker is paired. If you \
                 took the server back to 4.0 yourself, run `docker exec <your worker container> \
                 cashpilot unpair`.",
            );
        }
    }
}

/// An HTTP client that talks to the server with `pin` only, as `identity`.
fn pinned_client(
    identity: &Identity,
    pin: [u8; 32],
    timeout: Duration,
) -> io::Result<reqwest::Client> {
    reqwest::Client::builder()
        .tls_backend_preconfigured(pinned::client_config(identity, pin)?)
        .https_only(true)
        .connect_timeout(Duration::from_secs(10).min(timeout))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(io::Error::other)
}

/// The client a paired worker must use outside its heartbeat (`retire`), or `None` when it was
/// never paired.
pub fn client_if_paired(
    data_dir: &Path,
    timeout: Duration,
) -> Result<Option<reqwest::Client>, String> {
    let path = data_dir.join(UI_PIN_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("{} cannot be read: {err}", path.display())),
    };
    let pin = parse_endpoint_id(&text)
        .map_err(|_| format!("{} does not hold a server id", path.display()))?;
    let identity = load_identity(data_dir).map_err(|err| err.to_string())?;
    pinned_client(&identity, pin, timeout)
        .map(Some)
        .map_err(|err| err.to_string())
}

/// Set up the link from the settings, before the worker's state is shared.
pub fn configure(state: &mut WorkerState, env: &Env, settings: &WorkerSettings) {
    let link = FleetLink::load(
        &state.data_dir,
        settings.ui_key.as_deref(),
        settings.ui_fleet_url.as_deref(),
        &state.ui_url,
    );
    // The health answer and the loops ask this address whether the worker reports at all, and
    // the plain one may be missing or refused by the plain-HTTP rule.
    if (link.is_paired() || link.wanted)
        && let Some(url) = &link.fleet_url
        && (link.is_paired() || !cashpilot_enrollment_api::cleartext::bearer_allowed(&state.ui_url))
    {
        state.ui_url.clone_from(url);
    }
    // Not known until the server answers, and never known when the settings for it are wrong. An
    // empty list would open the fence to the owner's other lines.
    let named = [
        "CASHPILOT_UI_URL",
        "CASHPILOT_UI_KEY",
        "CASHPILOT_UI_FLEET_URL",
    ];
    let has_server = |name| env.raw(name).is_some_and(|value| !value.trim().is_empty());
    if link.is_paired() || named.into_iter().any(has_server) {
        *state
            .fence
            .fleet_exits
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
    set(state, link);
}

/// Replace the link of `state`.
pub fn set(state: &WorkerState, link: FleetLink) {
    state
        .heartbeat_state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .link = Some(Arc::new(link));
}

/// The link of this worker. One that [`configure`] never saw is off.
pub fn of(state: &WorkerState) -> Arc<FleetLink> {
    state
        .heartbeat_state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .link
        .get_or_insert_with(|| {
            Arc::new(FleetLink {
                plain_url: state.ui_url.clone(),
                ..FleetLink::default()
            })
        })
        .clone()
}

/// Whether this worker is paired: it takes commands from its pinned server only.
pub fn is_pinned(state: &WorkerState) -> bool {
    of(state).is_paired()
}

/// `cashpilot-worker unpair`: forget the pinned server. Works while the server is unreachable.
pub fn unpair(data_dir: &Path) -> io::Result<bool> {
    match fs::remove_file(data_dir.join(UI_PIN_FILE)) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Serve port 8081 until `shutdown` resolves, then let the requests in flight finish.
///
/// One listener speaks TLS and plain HTTP: a TLS record starts with 0x16, and no HTTP method
/// does. Both carry upgraded connections.
pub async fn serve<S>(
    tcp: TcpListener,
    router: Router,
    state: Arc<WorkerState>,
    shutdown: S,
) -> Result<(), String>
where
    S: std::future::Future<Output = ()> + Send + 'static,
{
    let link = of(&state);
    let (stop, stopping) = watch::channel(false);
    let mut connections = JoinSet::new();
    let mut pin_check = tokio::time::interval(PIN_CHECK_INTERVAL);
    pin_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            _ = pin_check.tick() => link.check_pin_file(),
            accepted = tcp.accept() => match accepted {
                Ok((stream, addr)) => {
                    let connection = Connection {
                        link: link.clone(),
                        state: state.clone(),
                        router: router.clone(),
                        stopping: stopping.clone(),
                    };
                    connections.spawn(connection.run(stream, addr));
                }
                // Out of file descriptors, or a caller that went away: never a reason to stop.
                Err(_) => tokio::time::sleep(ACCEPT_BACKOFF).await,
            }
        }
    }
    drop(tcp);
    stop.send_replace(true);
    link.streams.close_all();
    while connections.join_next().await.is_some() {}
    Ok(())
}

struct Connection {
    link: Arc<FleetLink>,
    state: Arc<WorkerState>,
    router: Router,
    stopping: watch::Receiver<bool>,
}

impl Connection {
    /// Wait for the other side to finish one step of opening this connection. Nothing was asked
    /// yet, so a stop does not wait for it: a port scanner must not hold the worker.
    async fn opening<T>(&self, step: impl Future<Output = io::Result<T>>) -> Option<T> {
        let mut stopping = self.stopping.clone();
        tokio::select! {
            biased;
            done = tokio::time::timeout(OPENING_TIMEOUT, step) => done.ok()?.ok(),
            _ = stopping.wait_for(|stop| *stop) => None,
        }
    }

    async fn run(self, tcp: TcpStream, addr: SocketAddr) {
        // A viewer sends many small frames.
        let _ = tcp.set_nodelay(true);
        let mut first = [0u8; 1];
        if self.opening(tcp.peek(&mut first)).await != Some(1) {
            return;
        }
        if first[0] != 0x16 {
            return self.http(tcp, LinkPeer::Plain(addr), PLAIN_STREAM).await;
        }
        let Some(acceptor) = self.link.acceptor.clone() else {
            return;
        };
        let Some(tls) = self.opening(acceptor.accept(tcp)).await else {
            return;
        };
        let peer = match pinned::peer_endpoint_id(tls.get_ref().1.peer_certificates()) {
            Some(id) if id == self.link.server_id => LinkPeer::PinnedUi,
            Some(_) => return,
            None => LinkPeer::TlsNoCert,
        };
        self.http(tls, peer, TLS_STREAM).await;
    }

    async fn http<I>(self, io: I, peer: LinkPeer, stream: &'static str)
    where
        I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let Self {
            link,
            state,
            router,
            mut stopping,
        } = self;
        let (io, mut closer) = Closable::new(io);
        let service = {
            let link = link.clone();
            service_fn(move |mut req: Request<Incoming>| {
                let (link, state, router) = (link.clone(), state.clone(), router.clone());
                async move {
                    if let Some((status, detail)) =
                        link.refusal(peer, req.method(), req.uri().path())
                    {
                        if matches!(peer, LinkPeer::Plain(_)) {
                            link.log_plain_command(&state, req.headers());
                        }
                        let body = Json(json!({ "detail": detail }));
                        return Ok::<Response, std::convert::Infallible>(
                            (status, body).into_response(),
                        );
                    }
                    req.extensions_mut().insert(peer);
                    router.oneshot(req.map(Body::new)).await
                }
            })
        };
        let mut http = http1::Builder::new();
        http.timer(TokioTimer::new())
            .header_read_timeout(HEADER_READ_TIMEOUT);
        {
            let connection = http
                .serve_connection(TokioIo::new(io), service)
                .with_upgrades();
            tokio::pin!(connection);
            tokio::select! {
                _ = connection.as_mut() => {}
                () = async { let _ = stopping.wait_for(|stop| *stop).await; } => {
                    connection.as_mut().graceful_shutdown();
                    let _ = connection.as_mut().await;
                }
            }
        }
        // The connection is over, or an upgrade moved it into the task that uses it now.
        let registered = link.streams.register(stream);
        // Paired, unpaired or stopping between the answer to the upgrade and the line above.
        let late = *stopping.borrow() || link.outlived(stream);
        tokio::select! {
            biased;
            () = std::future::ready(()), if late => {}
            () = closer.gone() => return,
            () = Registered::wait(registered.watch()) => {}
        }
        closer.close();
    }
}

/// The `fleet_link` word of an answer.
pub fn word(reply: &Value) -> Option<&str> {
    reply.get("fleet_link").and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkerAuthConfig;
    use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};

    /// A stream is known only after its request was answered. What changed in between counts.
    #[test]
    fn a_stream_that_registers_late_ends_when_its_way_was_closed() {
        for (paired, wanted, plain_ends, tls_ends) in [
            (true, false, true, false),
            (true, true, true, false),
            // Before the server confirms the pairing, both ways are open.
            (false, true, false, false),
            (false, false, false, true),
        ] {
            let link = FleetLink {
                paired: paired.into(),
                wanted,
                ..FleetLink::default()
            };
            let ends = (link.outlived(PLAIN_STREAM), link.outlived(TLS_STREAM));
            assert_eq!(ends, (plain_ends, tls_ends), "{paired} {wanted}");
        }
    }

    /// A worker as it is right after its start with these settings.
    fn started(data_dir: &Path, env: &[(&str, &str)]) -> WorkerState {
        let env = Env::from_pairs(env.iter().copied());
        let settings = WorkerSettings::read(&env, "box").settings.unwrap();
        let mut state = WorkerState::new(
            WorkerAuthConfig {
                worker_key: None,
                fleet_key: None,
                key_pending: false,
                worker_name: "box".to_owned(),
                worker_url: "http://127.0.0.1:1".to_owned(),
            },
            DockerClient::new(DockerEndpoint::Tcp {
                host: "127.0.0.1".to_owned(),
                port: 1,
            }),
        );
        state.data_dir = data_dir.to_owned();
        configure(&mut state, &env, &settings);
        state
    }

    /// Not complete: the helper then keeps every address that it drops already.
    #[tokio::test]
    async fn a_worker_with_only_the_fleet_address_keeps_the_fence_until_the_server_answers() {
        let dir = tempfile::tempdir().unwrap();
        let key = load_identity(dir.path()).unwrap().endpoint_id();
        let state = started(
            dir.path(),
            &[
                ("CASHPILOT_UI_KEY", &key),
                ("CASHPILOT_UI_FLEET_URL", "https://192.168.1.10:8443"),
            ],
        );
        assert_eq!(state.ui_url, "https://192.168.1.10:8443");
        assert!(!crate::lan_fence::exit_env(&state).await.complete);
        let answer = json!({"fleet_exits": ["62.4.5.6"]});
        assert!(crate::lan_fence::apply_fleet_exits_reply(&state, &answer));
        let exits = crate::lan_fence::exit_env(&state).await;
        assert!(exits.complete);
        assert_eq!(exits.others, ["62.4.5.6"]);
    }

    /// Such a worker reports nothing, so the list never comes.
    #[tokio::test]
    async fn a_worker_that_cannot_reach_its_server_keeps_the_fence() {
        let good = "https://192.168.1.10:8443";
        let key = "5a".repeat(32);
        for (pin, env) in [
            (Some("paired"), vec![]),
            (Some("paired"), vec![("CASHPILOT_UI_FLEET_URL", "nonsense")]),
            (Some("damaged"), vec![]),
            (None, vec![("CASHPILOT_UI_KEY", key.as_str())]),
            (None, vec![("CASHPILOT_UI_FLEET_URL", "nonsense")]),
            (None, vec![("CASHPILOT_UI_FLEET_URL", good)]),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let id = load_identity(dir.path()).unwrap().endpoint_id();
            if let Some(pin) = pin {
                let text = if pin == "paired" { &id } else { pin };
                fs::write(dir.path().join(UI_PIN_FILE), text).unwrap();
            }
            let state = started(dir.path(), &env);
            let complete = crate::lan_fence::exit_env(&state).await.complete;
            assert!(!complete, "{pin:?} {env:?}");
        }
        // With a typing error in the key the worker does not start, so it touches no fence.
        let env = Env::from_pairs([("CASHPILOT_UI_KEY", "a typing error")]);
        assert!(WorkerSettings::read(&env, "box").settings.is_none());
        // Without a server there are no other lines to wait for.
        let dir = tempfile::tempdir().unwrap();
        let state = started(dir.path(), &[("CASHPILOT_UI_URL", " ")]);
        assert!(crate::lan_fence::exit_env(&state).await.complete);
    }
}
