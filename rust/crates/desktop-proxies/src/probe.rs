//! Tests a proxy through a Docker tunnel that is removed afterwards.
use crate::{
    bindings::{Counters, ProxyTestResult},
    ledger::{Definition, public_ip},
    live::{
        engine::{self, UNRESERVED, hex_id, refused, request, send},
        read::{self, Part},
        tunnel,
    },
    scrub::scrub,
    tunnel_image,
};
use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_native::i18n::ts;
use cashpilot_docker_engine::{DockerEngine, EngineRef, EngineSession, api};
use http::Method;
use percent_encoding::utf8_percent_encode;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};
use tokio::time::{Instant, sleep, timeout, timeout_at};

pub trait ProbeHost: Send + Sync {
    fn engine(&self) -> &DockerEngine;
    /// Run the deployment fence check on this engine, both before create
    /// and after the tunnel has a network address. Empty means default bridge.
    /// The answer is for this engine and this moment, so it is never kept from before.
    fn sidecar_network<'a>(
        &'a self,
        session: &'a EngineSession,
    ) -> BoxFuture<'a, Result<String, String>>;
}

/// A test tunnel's name is this and the first [`TAG`] digits of its test's ID.
const NAME: &str = "cashpilot-tunnel-test-";
const TAG: usize = 10;
/// The ID of the one test a tunnel belongs to.
const LABEL_TEST: &str = "cashpilot.proxy-test-id";
const SERVICE: &str = "proxy-test";

/// How long a test may take from its start, and removing its tunnel after that.
pub(crate) const TEST_LIFE: Duration = Duration::from_secs(120);
pub(crate) const CLEANUP: Duration = Duration::from_secs(60);
/// How long a caller waits for a test: its own IP lookup (6 s), the test and the removal,
/// with some room, so that a removal that failed is always reported.
pub(crate) const WHOLE_TEST: Duration = Duration::from_secs(190);
/// How long a sweep watches a test tunnel before it takes it for a leftover. Longer than
/// any test, of any process, can last (`TEST_LIFE` and `CLEANUP`).
pub(crate) const LEFTOVER: Duration = Duration::from_secs(300);
/// Failed removals after which a sweep leaves the rest for the next one.
const SWEEP_FAILURES: usize = 3;

/// The settings of a test tunnel.
async fn settings(d: &Definition, own: &str) -> Result<Vec<u8>, String> {
    Ok(tunnel::archive(&tunnel::files(d, own, SERVICE).await?))
}

fn create(image: &str, test: &str, network: &str) -> Result<Value, String> {
    let role = tunnel::Role {
        name: &format!("{NAME}{}", &test[..TAG]),
        service: SERVICE,
        proxy: None,
    };
    let mut body = tunnel::body(&role, image, network)?;
    body["Labels"][LABEL_TEST] = json!(test);
    Ok(body)
}

/// Whether a container with these labels and this name is a test tunnel of this app. One
/// from an earlier version has no test ID.
fn is_test_tunnel(labels: &Value, name: &str) -> bool {
    let has = |key: &str, want: &str| labels[key] == want;
    let tag = name.trim_start_matches('/').strip_prefix(NAME);
    has(api::LABEL_MANAGED, "true")
        && has(api::LABEL_RUNTIME, api::DESKTOP_RUNTIME_LABEL)
        && has(api::LABEL_ROLE, api::ROLE_TUNNEL)
        && has(api::LABEL_SERVICE, SERVICE)
        && labels[api::LABEL_PROXY].as_str().is_none_or(str::is_empty)
        && tag.is_some_and(|tag| {
            tag.len() == TAG
                && tag.bytes().all(|b| b.is_ascii_hexdigit())
                && labels[LABEL_TEST]
                    .as_str()
                    .is_none_or(|test| test.starts_with(tag))
        })
}

/// The throwaway tunnel of one test, from just before Docker is asked to create it.
struct Temporary {
    session: Arc<EngineSession>,
    test: String,
    /// Empty until Docker answers the create.
    id: String,
    /// Whether it may exist.
    exists: bool,
}
impl Temporary {
    fn name(&self) -> String {
        format!("{NAME}{}", &self.test[..TAG])
    }

    fn removal(&self) -> impl Future<Output = Result<(), String>> + Send + 'static {
        let (session, name) = (self.session.clone(), self.name());
        let (test, id) = (self.test.clone(), self.id.clone());
        async move {
            timeout(CLEANUP, remove(&session, &name, &test, id))
                .await
                .unwrap_or_else(|_| Err("Docker did not answer in time".into()))
        }
    }
}

/// Remove the tunnel of `test` by its ID. Without one, the container `name` is asked for
/// its ID, and is left alone unless its labels say that it is this very test's.
async fn remove(
    session: &EngineSession,
    name: &str,
    test: &str,
    mut id: String,
) -> Result<(), String> {
    let mut stopped = false;
    let mut last = Ok(());
    // More than once: a create that was cut off can still be on its way in Docker.
    for attempt in 0..6 {
        if attempt > 0 {
            sleep(Duration::from_millis(500)).await;
        }
        if id.is_empty() {
            let path = format!("/containers/{name}/json");
            let found = match send(session, Method::GET, &path, None).await {
                Ok(a) if a.status.as_u16() == 404 => {
                    last = Ok(());
                    continue;
                }
                Ok(a) if a.status.is_success() => {
                    serde_json::from_slice::<Value>(&a.body).map_err(|e| e.to_string())
                }
                Ok(a) => Err(refused(&a)),
                Err(e) => Err(e),
            };
            let found = match found {
                Ok(found) => found,
                Err(e) => {
                    last = Err(e);
                    continue;
                }
            };
            let labels = &found["Config"]["Labels"];
            if !is_test_tunnel(labels, name) || labels[LABEL_TEST] != test {
                // The name is someone else's, so Docker did not create ours.
                return Ok(());
            }
            let Some(found) = hex_id(&found) else {
                last = Err("invalid Docker container ID".into());
                continue;
            };
            id = found.to_owned();
        }
        if !stopped {
            stopped = engine::stop(session, &id, engine::TUNNEL_STOP)
                .await
                .is_ok();
        }
        last = engine::delete(session, &id, true).await;
        if last.is_ok() {
            break;
        }
    }
    last
}

impl Drop for Temporary {
    fn drop(&mut self) {
        // A dropped timer future must not strand the secret volume. A process that ends
        // first leaves it to `sweep`.
        if self.exists
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(self.removal());
        }
    }
}

/// The test tunnels a sweep saw, by container ID, and since when.
pub type SeenTests = BTreeMap<String, Instant>;

/// Remove the test tunnels, with the login in their volumes, that an app which ended
/// during a test left behind. `seen` lives as long as the caller sweeps: a tunnel goes
/// once this process has seen it for longer than any test lasts, so the test of another
/// process is never cut off and no clock is compared with the engine's. An engine that
/// does not answer is left for the next sweep; the error names tunnels that stay. Says
/// whether the engine listed its containers.
pub async fn sweep(host: &dyn ProbeHost, seen: &mut SeenTests) -> Result<bool, String> {
    let Ok(session) = host.engine().open_engine_session().await else {
        return Ok(false);
    };
    let label = |key: &str, value: &str| format!("{key}={value}");
    let filters = json!({"label":[
        label(api::LABEL_MANAGED, "true"),
        label(api::LABEL_RUNTIME, api::DESKTOP_RUNTIME_LABEL),
        label(api::LABEL_ROLE, api::ROLE_TUNNEL),
        label(api::LABEL_SERVICE, SERVICE),
    ]})
    .to_string();
    let filters = utf8_percent_encode(&filters, UNRESERVED);
    let path = format!("/containers/json?all=1&filters={filters}");
    let Ok(raw) = request(&session, Method::GET, &path, None).await else {
        return Ok(false);
    };
    let Ok(list) = serde_json::from_slice::<Vec<Value>>(&raw) else {
        return Ok(false);
    };
    let found: BTreeSet<&str> = list
        .iter()
        .filter(|c| is_test_tunnel(&c["Labels"], c["Names"][0].as_str().unwrap_or_default()))
        .filter_map(hex_id)
        .collect();
    seen.retain(|id, _| found.contains(id.as_str()));
    let mut stay = vec![];
    for id in found {
        let since = seen.entry(id.to_owned()).or_insert_with(Instant::now);
        if since.elapsed() < LEFTOVER || stay.len() == SWEEP_FAILURES {
            continue;
        }
        if let Err(e) = engine::delete(&session, id, true).await {
            // Its next turn comes after the others had theirs.
            *since = Instant::now();
            stay.push(format!("{} ({e})", &id[..id.len().min(12)]));
        }
    }
    if stay.is_empty() {
        return Ok(true);
    }
    Err(format!(
        "Old proxy test tunnels could not be removed and may still hold a proxy login: {}",
        stay.join(", ")
    ))
}

/// Takes the login of every proxy out of a text.
pub type Clean<'a> = &'a (dyn Fn(&str) -> String + Sync);
/// Told whether the engine of a test gave the counters of its tunnel.
pub type Noted<'a> = &'a (dyn Fn(&EngineRef, Counters) + Sync);

async fn run_sidecar(
    host: &dyn ProbeHost,
    tmp: &Temporary,
    archive: Vec<u8>,
    clean: Clean<'_>,
    network: &str,
    noted: Noted<'_>,
) -> Result<ProxyTestResult, String> {
    let session = &tmp.session;
    let start_failed = |e: String| ts("go.runtime.proxy.tunnelStartFailed", &[("error", &e)]);
    engine::hand(session, &tmp.id, archive)
        .await
        .map_err(|e| format!("{}: {e}", ts("go.runtime.proxy.handSettingsFailed", &[])))
        .map_err(start_failed)?;
    if let Some((e, _)) = tunnel::fenced_off(host, session, Some(network)).await {
        return Err(tunnel::fence_failed(&e));
    }
    engine::start(session, &tmp.id)
        .await
        .map_err(start_failed)?;
    let exit = tunnel::wait_ready(host, session, &tmp.id, Some(network), clean).await?;
    if let Ok(Some(ins)) = engine::inspect(session, &tmp.id).await {
        let (_, counters) = read::counted(session, &Part { ins, known: true }).await;
        noted(session.engine_ref(), counters)
    }
    Ok(exit)
}

/// Ask Docker for the tunnel of `tmp`. It may exist after every error but a refusal.
async fn create_tunnel(tmp: &mut Temporary, body: &Value) -> Result<(), String> {
    let made = engine::create(&tmp.session, &tmp.name(), body).await;
    tmp.id = made.map_err(|e| {
        tmp.exists = matches!(e, engine::NotMade::Unknown(_));
        ts(
            "go.runtime.proxy.tunnelCreateFailed",
            &[("error", e.text())],
        )
    })?;
    Ok(())
}

/// Test proxy `d` through a throwaway tunnel. No error carries its login, and what is
/// shortened went through `clean` before.
pub async fn run(
    host: &dyn ProbeHost,
    d: &Definition,
    own: &str,
    clean: Clean<'_>,
    noted: Noted<'_>,
) -> Result<ProxyTestResult, String> {
    test(host, d, own, clean, noted)
        .await
        .map_err(|e| scrub(d, &e))
}

async fn test(
    host: &dyn ProbeHost,
    d: &Definition,
    own: &str,
    clean: Clean<'_>,
    noted: Noted<'_>,
) -> Result<ProxyTestResult, String> {
    let deadline = Instant::now() + TEST_LIFE;
    let session = Arc::new(
        host.engine()
            .open_engine_session()
            .await
            .map_err(|e| e.to_string())?,
    );
    // Reading the result ends the connection. Without an identity to check a new one
    // against, the tunnel could not be removed after that.
    if !session.engine_ref().is_verifiable() {
        return Err("This Docker engine does not say which engine it is, so a test tunnel could not be removed safely. Nothing was started.".into());
    }
    let start = Instant::now();
    let archive = settings(d, own).await?;
    let image = tunnel_image(&std::env::var("CASHPILOT_TUNNEL_IMAGE").unwrap_or_default())?;
    let mut test = [0; 16];
    getrandom::fill(&mut test).map_err(|e| e.to_string())?;
    let test = hex::encode(test);
    let _ = timeout_at(deadline, api::pull_image(&session, &image)).await;
    // After the pull: isolation can be switched on while that takes its time.
    let network = host.sidecar_network(&session).await?;
    let body = create(&image, &test, &network)?;
    let late = || "context deadline exceeded".to_owned();
    if Instant::now() >= deadline {
        return Err(late());
    }
    // From here the drop removes it: a create that is cut off can still make it.
    let mut tmp = Temporary {
        session,
        test,
        id: String::new(),
        exists: true,
    };
    let result = timeout_at(deadline, async {
        create_tunnel(&mut tmp, &body).await?;
        run_sidecar(host, &tmp, archive, clean, &network, noted).await
    })
    .await
    .unwrap_or_else(|_| Err(late()));
    if tmp.exists {
        let removed = tmp.removal().await;
        tmp.exists = false;
        if let Err(e) = removed {
            let left = format!(
                "The test tunnel {} could not be removed and may still hold the proxy login: {e}. The app tries again while it runs.",
                tmp.name()
            );
            return Err(match result {
                Ok(_) => left,
                Err(first) => format!("{first} {left}"),
            });
        }
    }
    let mut exit = result?;
    exit.ms = start.elapsed().as_millis() as i64;
    if public_ip(&exit.exit_ip).is_empty() {
        return Err(ts("go.runtime.proxy.exitNotPublic", &[]));
    }
    Ok(exit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::tunnel::ready;
    use cashpilot_desktop_native::tar;
    use cashpilot_docker_engine::FENCE_NETWORK;
    #[tokio::test]
    async fn s37_go_sidecar_files_config_and_ready_line() {
        let d = Definition {
            kind: "http".into(),
            host: "192.0.2.7".into(),
            port: 1080,
            username: format!("user-{}", std::process::id()),
            password: ['/', ':', '@', ' '].into_iter().collect(),
            ..Default::default()
        };
        let entries = tar::read_all(&settings(&d, "203.0.113.1").await.unwrap()).unwrap();
        assert!(
            entries
                .iter()
                .all(|e| e.mode == 0o400 && e.uid == 0 && e.gid == 0)
        );
        let auth = entries.iter().find(|e| e.name == "proxy_auth").unwrap();
        assert_eq!(
            auth.data,
            format!("{}:%2F%3A%40%20@", d.username).as_bytes()
        );
        let config = create("local:1", &"ab".repeat(16), FENCE_NETWORK).unwrap();
        assert!(!config.to_string().contains(&d.username));
        assert_eq!(config["HostConfig"]["RestartPolicy"]["Name"], "no");
        assert_eq!(config["HostConfig"]["Dns"], json!(["1.1.1.1", "9.9.9.9"]));
        let out = "probe\n{\"ip\":\"203.0.113.7\",\"country\":\"DE\"}\n";
        assert_eq!(ready(out).unwrap().exit_ip, "203.0.113.7");
        assert!(ready("cat: can't open '/run/ready': No such file or directory\n").is_none());
    }
}

#[cfg(test)]
mod engine_test {
    use super::*;
    use crate::{
        live::tunnel::{CHANGED, log_tail},
        scrub::scrub_all,
    };
    use cashpilot_desktop_native::tar;
    use cashpilot_docker_engine::{EndpointTarget, FENCE_NETWORK, ResolveEnv, ResolvedEndpoint};
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        sync::{
            Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    /// A test with one stored proxy.
    async fn run(host: &Host, d: &Definition, own: &str) -> Result<ProxyTestResult, String> {
        super::run(host, d, own, &|text| scrub(d, text), &|_, _| ()).await
    }

    /// The third field is how long the look at the network takes.
    /// Before it, the thread of the engine, and after it whether isolation is on.
    struct Host(
        DockerEngine,
        AtomicUsize,
        Duration,
        Option<Server>,
        Arc<AtomicBool>,
    );

    /// The thread of a fixture. It ends with its host.
    struct Server {
        port: u16,
        over: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Drop for Server {
        fn drop(&mut self) {
            self.over.store(true, Ordering::SeqCst);
            // For a server that waits for the next connection.
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
    impl ProbeHost for Host {
        fn engine(&self) -> &DockerEngine {
            &self.0
        }
        fn sidecar_network<'a>(
            &'a self,
            _: &'a EngineSession,
        ) -> BoxFuture<'a, Result<String, String>> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                if !self.2.is_zero() {
                    tokio::time::pause();
                    tokio::time::advance(self.2).await;
                    tokio::time::resume();
                }
                let on = self.4.load(Ordering::SeqCst);
                Ok(if on { FENCE_NETWORK } else { "" }.into())
            })
        }
    }

    fn host(listener: &TcpListener) -> Host {
        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            base_path: String::new(),
            tls: None,
        };
        let endpoint = ResolvedEndpoint {
            target,
            context: String::new(),
            api_version: String::new(),
            named: false,
            given: String::new(),
        };
        let engine = DockerEngine::with_endpoint(endpoint, ResolveEnv::default());
        let isolated = Arc::new(AtomicBool::new(true));
        Host(engine, AtomicUsize::new(0), Duration::ZERO, None, isolated)
    }

    fn proxy() -> Definition {
        Definition {
            host: "192.0.2.27".into(),
            port: 1080,
            kind: "socks5".into(),
            ..Default::default()
        }
    }

    /// One request's first line and body, `None` once the client closed the connection.
    fn next_request(socket: &mut BufReader<TcpStream>) -> Option<(String, Vec<u8>)> {
        let mut first = String::new();
        if socket.read_line(&mut first).ok()? == 0 {
            return None;
        }
        let mut len = 0;
        loop {
            let mut line = String::new();
            assert_ne!(socket.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = v.trim().parse().unwrap()
            }
        }
        let mut body = vec![0; len];
        socket.read_exact(&mut body).unwrap();
        Some((first, body))
    }

    fn answer(socket: &mut BufReader<TcpStream>, body: &[u8]) {
        let out = socket.get_mut();
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
        out.write_all(head.as_bytes()).unwrap();
        out.write_all(body).unwrap();
    }

    fn accept(listener: &TcpListener) -> BufReader<TcpStream> {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        BufReader::new(stream)
    }

    /// The ready file is on the tunnel's tmpfs, so it is read by `cat` in the container.
    /// Docker answers that on a stream that ends with its connection.
    #[tokio::test]
    async fn s37_go_checked_engine_probes_then_removes_by_id() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let host = host(&listener);
        let server = std::thread::spawn(move || {
            let mut actions = vec![];
            loop {
                let mut socket = accept(&listener);
                while let Some((first, body)) = next_request(&mut socket) {
                    let mut response = b"{}".to_vec();
                    if first.contains("/info") {
                        response = br#"{"ID":"PROBE-ENGINE"}"#.to_vec();
                    } else if first.contains("/containers/create?") {
                        actions.push("create");
                        let config: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(config["Labels"]["cashpilot.service"], "proxy-test");
                        response = br#"{"Id":"abcd"}"#.to_vec();
                    } else if first.starts_with("PUT /containers/abcd/archive") {
                        assert!(
                            tar::read_all(&body)
                                .unwrap()
                                .iter()
                                .any(|e| e.name == "settings")
                        );
                        actions.push("settings");
                    } else if first.contains("/containers/abcd/start") {
                        actions.push("start")
                    } else if first.contains("/abcd/json") {
                        actions.push("inspect");
                        response = br#"{"State":{"Status":"running","StartedAt":"time"}}"#.to_vec();
                    } else if first.contains("/containers/abcd/exec") {
                        let exec: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(exec["Cmd"], json!(["cat", "/run/ready"]));
                        response = br#"{"Id":"beef"}"#.to_vec();
                    } else if first.contains("/exec/beef/start") {
                        actions.push("ready");
                        let line = br#"{"ip":"203.0.113.7","country":"DE"}"#;
                        let mut out = b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.docker.raw-stream\r\n\r\n\x01\0\0\0\0\0\0".to_vec();
                        out.push(line.len() as u8);
                        out.extend_from_slice(line);
                        socket.get_mut().write_all(&out).unwrap();
                        break;
                    } else if first.contains("/abcd/stop?t=10") {
                        actions.push("stop")
                    } else if first.starts_with("DELETE /containers/abcd?force=1&v=1") {
                        answer(&mut socket, &response);
                        actions.push("remove");
                        return actions;
                    }
                    answer(&mut socket, &response);
                }
            }
        });
        let exit = run(&host, &proxy(), "").await.unwrap();
        assert_eq!(exit.exit_ip, "203.0.113.7");
        // Before the create and the start, once it runs, and before the result counts.
        assert_eq!(host.1.load(Ordering::SeqCst), 4);
        assert_eq!(
            server.join().unwrap(),
            [
                "create", "settings", "start", "inspect", "ready", "inspect", "stop", "remove"
            ]
        );
    }

    /// Killed before its logout, a tunnel's device stays in the tailnet.
    #[test]
    fn a_tunnel_gets_longer_to_stop_than_its_logout_takes() {
        let script = include_str!("../../../../tunnel/cp-tunnel");
        let line = script.lines().find(|l| l.contains(" logout ")).unwrap();
        let limit = line.trim().strip_prefix("timeout ").unwrap();
        let logout: u32 = limit.split(' ').next().unwrap().parse().unwrap();
        assert!(engine::TUNNEL_STOP > logout);
    }

    enum Reply {
        Json(u16, String),
        /// The connection ends without an answer.
        Cut,
        /// No answer while the client waits.
        Silent,
    }
    fn json_reply(v: Value) -> Reply {
        Reply::Json(200, v.to_string())
    }

    /// Wait until the client sends or closes. False once the fixture is over: not every
    /// system wakes a blocked read when the socket is shut down, so none blocks for long.
    fn wait_for_request(socket: &BufReader<TcpStream>, over: &AtomicBool) -> bool {
        use std::io::ErrorKind::{TimedOut, WouldBlock};
        let stream = socket.get_ref();
        let limit = |time| stream.set_read_timeout(Some(time)).unwrap();
        limit(Duration::from_millis(50));
        while !over.load(Ordering::SeqCst) {
            let idle = socket.buffer().is_empty()
                && stream
                    .peek(&mut [0])
                    .is_err_and(|e| matches!(e.kind(), TimedOut | WouldBlock));
            if !idle {
                limit(Duration::from_secs(15));
                return true;
            }
        }
        false
    }

    /// An engine that answers from `reply`, and what it was asked after `/_ping` and `/info`.
    fn engine(
        id: Value,
        mut reply: impl FnMut(&str, &[u8]) -> Reply + Send + 'static,
    ) -> (Host, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut host = host(&listener);
        let asked = Arc::new(Mutex::new(vec![]));
        let log = asked.clone();
        let port = listener.local_addr().unwrap().port();
        let over = Arc::new(AtomicBool::new(false));
        let ends = over.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut socket = BufReader::new(stream.unwrap());
                loop {
                    if !wait_for_request(&socket, &ends) {
                        return;
                    }
                    let Some((first, body)) = next_request(&mut socket) else {
                        break;
                    };
                    let line = first.trim_end().trim_end_matches(" HTTP/1.1").to_owned();
                    let reply = if line.ends_with("/_ping") {
                        json_reply(json!({}))
                    } else if line.ends_with("/info") {
                        json_reply(json!({ "ID": id }))
                    } else {
                        log.lock().unwrap().push(line.clone());
                        reply(&line, &body)
                    };
                    match reply {
                        Reply::Json(status, body) => {
                            let head = format!(
                                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n",
                                body.len()
                            );
                            let out = socket.get_mut();
                            // The client may be gone.
                            let _ = out.write_all((head + &body).as_bytes());
                        }
                        Reply::Cut => break,
                        Reply::Silent => {}
                    }
                }
            }
        });
        host.3 = Some(Server {
            port,
            over,
            thread: Some(thread),
        });
        (host, asked)
    }

    /// A fixture leaves no thread behind, whether its client is gone, still connected or
    /// never came.
    #[tokio::test]
    async fn a_fixture_ends_with_its_host() {
        for i in 0..30 {
            let held = Arc::new(());
            let inside = held.clone();
            let (host, _) = engine(json!("PROBE-ENGINE"), move |_, _| {
                let _ = &inside;
                json_reply(json!([]))
            });
            let session = match i % 3 {
                0 => None,
                1 => Some(host.engine().open_engine_session().await.unwrap()),
                _ => {
                    assert!(sweep(&host, &mut SeenTests::new()).await.unwrap());
                    None
                }
            };
            drop(host);
            assert_eq!(Arc::strong_count(&held), 1, "{i}");
            drop(session);
        }
    }

    /// Only a list that was read says that nothing is left.
    #[tokio::test]
    async fn a_sweep_without_a_list_says_so() {
        for (status, body, checked) in [(200, "[]", true), (500, "[]", false), (200, "{", false)] {
            let (host, _) = engine(json!("PROBE-ENGINE"), move |_, _| {
                Reply::Json(status, body.into())
            });
            let swept = sweep(&host, &mut SeenTests::new()).await;
            assert_eq!(swept, Ok(checked), "{status} {body}");
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let host = host(&listener);
        drop(listener);
        assert_eq!(sweep(&host, &mut SeenTests::new()).await, Ok(false));
    }

    fn changes(asked: &Mutex<Vec<String>>) -> Vec<String> {
        let asked = asked.lock().unwrap();
        let change = |l: &&String| l.contains("/stop") || l.starts_with("DELETE");
        asked.iter().filter(change).cloned().collect()
    }

    /// After reading its result a test goes on over a new connection. An engine that
    /// cannot be recognised there could never be told to remove the tunnel.
    #[tokio::test]
    async fn an_engine_that_cannot_be_recognised_gets_no_tunnel() {
        let (host, asked) = engine(json!(""), |_, _| json_reply(json!({"Id":"abcd"})));
        let err = run(&host, &proxy(), "").await.unwrap_err();
        assert_eq!(*asked.lock().unwrap(), [""; 0]);
        assert!(err.contains("Nothing was started"), "{err}");
    }

    /// The caller waits for a test and its clean-up, counted from the start. A tunnel made
    /// after a slow start could outlast that.
    #[tokio::test]
    async fn a_test_without_time_left_makes_no_tunnel() {
        let (mut host, asked) = engine(json!("PROBE-ENGINE"), |_, _| {
            json_reply(json!({"Id":"abcd","State":{"Status":"exited"}}))
        });
        host.2 = TEST_LIFE;
        let err = run(&host, &proxy(), "").await.unwrap_err();
        let asked = asked.lock().unwrap();
        let made = |l: &String| l.contains("/containers/create?");
        assert!(!asked.iter().any(made), "{asked:?}");
        assert_eq!(err, "context deadline exceeded");
    }

    /// Isolation that is switched on during a test holds for its tunnel: one that is not
    /// made yet gets the filtered network, and one that runs outside of it is removed.
    #[tokio::test]
    async fn isolation_switched_on_during_a_test_holds_for_it() {
        for during in ["/images/create", "/abcd/archive", "/abcd/start", "/exec/"] {
            let isolated = Arc::new(AtomicBool::new(false));
            let switch = isolated.clone();
            let mode = Arc::new(Mutex::new(Value::Null));
            let made = mode.clone();
            let (mut host, asked) = engine(json!("PROBE-ENGINE"), move |line, body| {
                if line.contains(during) {
                    switch.store(true, Ordering::SeqCst);
                }
                if line.contains("/containers/create?") {
                    let config: Value = serde_json::from_slice(body).unwrap();
                    *made.lock().unwrap() = config["HostConfig"]["NetworkMode"].clone();
                }
                if line.contains("/exec/") {
                    return json_reply(json!({"ip":"203.0.113.7","country":"DE"}));
                }
                json_reply(json!({"Id":"abcd","State":{"Status":"running","StartedAt":"now"}}))
            });
            host.4 = isolated;
            let tested = run(&host, &proxy(), "").await;
            assert!(host.4.load(Ordering::SeqCst), "never switched");
            if during == "/images/create" {
                assert_eq!(*mode.lock().unwrap(), FENCE_NETWORK);
                tested.unwrap();
            } else {
                assert_eq!(*mode.lock().unwrap(), "bridge");
                let said = tested.expect_err(during);
                assert!(said.contains(CHANGED), "{said}");
                let asked = asked.lock().unwrap();
                let did = |what| asked.iter().any(|l| l.contains(what));
                assert_eq!(did("/abcd/start"), during != "/abcd/archive");
                assert_eq!(did("/exec/"), during == "/exec/");
            }
            assert_eq!(changes(&asked).len(), 2);
        }
    }

    #[tokio::test]
    async fn a_tunnel_that_stays_is_reported() {
        for exit in ["203.0.113.7", ""] {
            let (host, asked) = engine(json!("PROBE-ENGINE"), move |line, _| {
                if line.starts_with("DELETE") {
                    return Reply::Json(500, "{}".into());
                }
                if line.contains("/exec/") {
                    // Short enough to be read as plain text, not as Docker's framing.
                    return json_reply(json!({"ip":exit,"country":"DE"}));
                }
                let status = if exit.is_empty() { "exited" } else { "running" };
                json_reply(json!({"Id":"abcd","State":{"Status":status}}))
            });
            let err = run(&host, &proxy(), "").await.unwrap_err();
            assert!(err.contains(NAME), "{exit}: {err}");
            assert!(err.contains("could not be removed"), "{exit}: {err}");
            // The reason of a failed test is still there.
            assert_eq!(err.contains("did not reach"), exit.is_empty(), "{err}");
            assert!(changes(&asked).len() > 2);
        }
    }

    /// The caller's deadline can end while Docker makes the tunnel, and the answer can get
    /// lost. Docker finishes it all the same, so it is looked up by its name, recognised
    /// by its test's ID and removed by its own.
    #[tokio::test]
    async fn a_create_that_is_cut_off_leaves_no_tunnel() {
        for silent in [true, false] {
            let labels = Arc::new(Mutex::new(Value::Null));
            let made = labels.clone();
            let mut looks = 0;
            let (host, asked) = engine(json!("PROBE-ENGINE"), move |line, body| {
                if line.contains("/containers/create?") {
                    let config: Value = serde_json::from_slice(body).unwrap();
                    *made.lock().unwrap() = config["Labels"].clone();
                    return if silent { Reply::Silent } else { Reply::Cut };
                }
                if line.starts_with("GET /containers/cashpilot-tunnel-test-") {
                    looks += 1;
                    if looks == 1 {
                        // Still on its way.
                        return Reply::Json(404, "{}".into());
                    }
                    let labels = made.lock().unwrap().clone();
                    return json_reply(json!({"Id":"abcd","Config":{"Labels":labels}}));
                }
                json_reply(json!({}))
            });
            let definition = proxy();
            if silent {
                tokio::select! {
                    _ = run(&host, &definition, "") => panic!("the create is never answered"),
                    () = async { while labels.lock().unwrap().is_null() {
                        sleep(Duration::from_millis(5)).await
                    } } => {}
                }
            } else {
                run(&host, &definition, "").await.unwrap_err();
            }
            let gone = [
                "POST /containers/abcd/stop?t=10",
                "DELETE /containers/abcd?force=1&v=1",
            ];
            timeout(Duration::from_secs(20), async {
                while changes(&asked).len() < gone.len() {
                    sleep(Duration::from_millis(20)).await
                }
            })
            .await
            .expect("the tunnel was never removed");
            assert_eq!(changes(&asked), gone, "{silent}");
        }
    }

    /// A container that has the test's name but not all of its labels is someone else's.
    #[tokio::test]
    async fn a_container_that_only_has_the_name_is_never_touched() {
        let without = |key: &'static str| {
            move |labels: &mut Value| {
                labels.as_object_mut().unwrap().remove(key);
            }
        };
        type Change = Box<dyn Fn(&mut Value) + Send>;
        let cases: Vec<Change> = vec![
            Box::new(|labels| *labels = Value::Null),
            Box::new(|labels| labels[LABEL_TEST] = json!("0".repeat(32))),
            Box::new(|labels| labels[api::LABEL_PROXY] = json!("1")),
            Box::new(without(LABEL_TEST)),
            Box::new(without(api::LABEL_MANAGED)),
            Box::new(without(api::LABEL_RUNTIME)),
            Box::new(without(api::LABEL_ROLE)),
            Box::new(without(api::LABEL_SERVICE)),
        ];
        for (i, change) in cases.into_iter().enumerate() {
            let mut labels = Value::Null;
            let (host, asked) = engine(json!("PROBE-ENGINE"), move |line, body| {
                if line.contains("/containers/create?") {
                    let config: Value = serde_json::from_slice(body).unwrap();
                    labels = config["Labels"].clone();
                    change(&mut labels);
                    return Reply::Cut;
                }
                json_reply(json!({"Id":"abcd","Config":{"Labels":labels}}))
            });
            run(&host, &proxy(), "").await.unwrap_err();
            let looked = |l: &String| l.starts_with("GET /containers/cashpilot-tunnel-test-");
            assert!(asked.lock().unwrap().iter().any(looked), "case {i}");
            assert_eq!(changes(&asked), [""; 0], "case {i}");
        }
    }

    /// A sweep removes what an app that ended during a test left, and nothing else: no
    /// tunnel it has not seen for longer than a test lasts, and no container that is not
    /// a test tunnel, whatever the engine's filter lets through.
    #[tokio::test]
    async fn a_sweep_removes_only_old_test_tunnels() {
        let test = "ab12".repeat(8);
        let labels = |more: Value| {
            let mut all = create("local:1", &test, "").unwrap()["Labels"].clone();
            for (k, v) in more.as_object().unwrap() {
                all[k] = v.clone();
            }
            all
        };
        let name = format!("/{NAME}{}", &test[..TAG]);
        let list = json!([
            {"Id":"a1","Names":[name],"Labels":labels(json!({}))},
            {"Id":"a2","Names":[name],"Labels":labels(json!({(LABEL_TEST):null}))},
            {"Id":"a3","Names":[name],"Labels":labels(json!({}))},
            {"Id":"b1","Names":["/other"],"Labels":labels(json!({}))},
            {"Id":"b2","Names":[name],"Labels":labels(json!({(api::LABEL_PROXY):"1"}))},
            {"Id":"b3","Names":[name],"Labels":labels(json!({(api::LABEL_SERVICE):"sample"}))},
            {"Id":"b4","Names":[name],"Labels":labels(json!({(LABEL_TEST):"0".repeat(32)}))},
            {"Id":"b5","Names":[name],"Labels":{}},
        ]);
        // This engine has no identity: removing leftovers needs none.
        let (host, asked) = engine(json!(""), move |line, _| {
            if line.starts_with("DELETE /containers/a3") {
                return Reply::Json(500, "{}".into());
            }
            json_reply(list.clone())
        });
        let mut seen = SeenTests::new();
        sweep(&host, &mut seen).await.unwrap();
        assert_eq!(seen.keys().collect::<Vec<_>>(), ["a1", "a2", "a3"]);
        let almost = Instant::now() - (LEFTOVER - Duration::from_secs(30));
        seen.values_mut().for_each(|at| *at = almost);
        seen.insert("gone".into(), almost);
        sweep(&host, &mut seen).await.unwrap();
        assert!(!seen.contains_key("gone"));
        assert_eq!(changes(&asked), [""; 0]);

        let old = Instant::now() - LEFTOVER;
        seen.values_mut().for_each(|at| *at = old);
        let err = sweep(&host, &mut seen).await.unwrap_err();
        assert!(err.contains("a3") && !err.contains("a1"), "{err}");
        let gone = |id| format!("DELETE /containers/{id}?force=1&v=1");
        assert_eq!(changes(&asked), ["a1", "a2", "a3"].map(gone));
        assert!(LEFTOVER > TEST_LIFE + CLEANUP);
        assert!(WHOLE_TEST > Duration::from_secs(6) + TEST_LIFE + CLEANUP);
    }

    /// The end of the tunnel's log is cut to length after the login is out of it.
    #[tokio::test]
    async fn a_tunnels_log_never_carries_the_login() {
        let d = Definition {
            username: "north wind".into(),
            password: "blue sky".into(),
            ..proxy()
        };
        for pad in (0..60).map(|n| 245 + n) {
            let log = format!("up\ndial http://north+wind:blue+sky@h {}", "x".repeat(pad));
            let tail = log_tail(&|text| scrub(&d, text), &log);
            assert!(tail.len() <= 300);
            for word in ["north", "wind", "blue", "sky"] {
                assert!(!tail.contains(word), "{pad}: {tail}");
            }
        }
        let (host, _) = engine(json!("PROBE-ENGINE"), |line, _| {
            if line.contains("/logs?") {
                return Reply::Json(200, "dial http://north+wind:blue%20sky@h refused".into());
            }
            json_reply(json!({"Id":"abcd","State":{"Status":"exited"}}))
        });
        let err = run(&host, &d, "").await.unwrap_err();
        assert!(err.contains("http://***@h refused"), "{err}");
    }

    /// The same for the login of another proxy, wherever the cut falls.
    #[tokio::test]
    async fn a_tunnels_log_never_carries_the_login_of_another_proxy() {
        let (d, long) = (proxy(), "ñ".repeat(20));
        let other = Definition {
            password: long.clone(),
            ..proxy()
        };
        let clean = |text: &str| scrub_all([&d, &other], text);
        for pad in [250, 265, 275, 285, 295, 305] {
            let log = format!("{long} {}", "x".repeat(pad));
            let (host, _) = engine(json!("PROBE-ENGINE"), move |line, _| {
                if line.contains("/logs?") {
                    return Reply::Json(200, log.clone());
                }
                json_reply(json!({"Id":"abcd","State":{"Status":"exited"}}))
            });
            let err = super::run(&host, &d, "", &clean, &|_, _| ())
                .await
                .unwrap_err();
            assert!(err.contains("xxx"), "{err}");
            // The caller does this too, which is too late for a login that was cut.
            let err = clean(&err);
            assert!(!err.contains('ñ'), "{pad}: {err}");
        }
    }
}
