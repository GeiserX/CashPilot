//! Live Docker & Catalog adapter integration tests for `desktop-health` (D10, Findings 4 & 8).

use bytes::Bytes;
use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::{
    BoxFuture, DesktopApp, DirectStart, Engines, FakeCatalogProvider, FakeContainerRuntime,
    FakeFirewall, FakeKeychain, FakeLanFence, FakePairingEnroller, FakeSchedulerProvider,
    FakeServiceRegistrar, FakeUpstreamProvider, FilteredNetwork, RecordingEventSink, RouteError,
    SlugLocker, StartupOptions,
};
use cashpilot_desktop_health::{
    CatalogServiceLookup, CopyRestarter, CopyWindowReader, DirectCopy, DockerHealthAdapter,
    EVENT_RESTART_ERROR, LogReader, MAX_LAST_RUN_LOG_BYTES, RESTART_EVERY, RestartPolicy,
    Restarted, Restarter, RunFacts, RunLogReader, RunWindowReader, ServiceLookup, WINDOW_EVERY,
    WindowReader, list_runtime_events,
};
use cashpilot_docker_engine::{
    DockerEngine, EndpointTarget, ResolveEnv, ResolvedEndpoint, TlsPaths,
};
use http_body_util::Full;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use regex::Regex;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct MockHealthDocker {
    state_status: String,
    tunnel_status: String,
    earner_network_mode: String,
    started_at: String,
    finished_at: String,
    last_logs_query: String,
    log_payload: Vec<u8>,
    restarted: Vec<String>,
    restart_queries: Vec<String>,
    /// The status a restart gets. Empty: the connection closes without one.
    restart_answer: String,
    stop_timeout: Option<i64>,
    /// Labels the earner has instead of its own; an empty value takes the label away.
    labels: BTreeMap<String, String>,
    /// The daemon new connections reach.
    daemon: String,
    /// The daemon behind the connection each restart came over.
    restarted_on: Vec<String>,
    /// The containers whose logs were read, as the request named them.
    logs_of: Vec<String>,
    /// The earner was removed, and another container has its name.
    replaced: bool,
    /// Name and ID of the networks the earner is on.
    networks: Vec<(String, String)>,
    /// What happens while the container is read by its ID, or the earner of a pair is read.
    meanwhile: Option<Box<dyn FnOnce() + Send>>,
    /// The container after whose answer the engine closes the connection.
    closes_after: String,
    /// The containers that were asked for by name; the engine lists them.
    asked: std::collections::BTreeSet<String>,
    /// Beside them the engine lists the previous container of this one.
    left_beside: String,
    /// The list has this name for the one that was asked for: somebody changed it meanwhile.
    renamed: String,
    /// What happens once the engine has closed it and is reached again.
    reached_again: Option<Box<dyn FnOnce() + Send>>,
    /// Docker does not answer the list of all containers, and cancels this when it is asked.
    list_hangs: Option<CancellationToken>,
    /// How often Docker started the earner again.
    restart_count: i64,
    /// The start of the run each look at the earner finds, first to last, then `started_at`.
    starts: std::collections::VecDeque<String>,
    /// No look at a container is answered before this many wait for their answer.
    together: Option<Arc<tokio::sync::Barrier>>,
    /// How many looks wait for their answer, and the most that ever did.
    looks: (usize, usize),
    /// How many more connections get an answer. `None`: each one.
    serves: Option<usize>,
}

struct TestRestartPolicy {
    /// The ID of the network with the filter, which a copy marked for it must be on.
    filtered: Mutex<Option<String>>,
    /// What the filtered network is after the next answer about the direct start.
    moves_to: Mutex<Option<String>>,
    direct_err: Mutex<Option<String>>,
    proxied_err: Mutex<Option<String>>,
    asked: Mutex<usize>,
}

impl TestRestartPolicy {
    fn allow_all() -> Self {
        Self {
            filtered: Mutex::new(None),
            moves_to: Mutex::new(None),
            direct_err: Mutex::new(None),
            proxied_err: Mutex::new(None),
            asked: Mutex::new(0),
        }
    }
}

impl DirectStart for TestRestartPolicy {
    fn direct_start_allowed(&self, _: &str, _: Option<i64>) -> Result<(), RouteError> {
        *self.asked.lock().unwrap() += 1;
        if let Some(id) = self.moves_to.lock().unwrap().take() {
            *self.filtered.lock().unwrap() = Some(id);
        }
        match self.direct_err.lock().unwrap().clone() {
            Some(message) => Err(RouteError {
                code: "proxied_only",
                message,
            }),
            None => Ok(()),
        }
    }
}

impl RestartPolicy for TestRestartPolicy {
    fn network_for_start<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        labels: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, Result<Option<FilteredNetwork>, String>> {
        let filtered = self.filtered.lock().unwrap().clone();
        let gated = labels.get("cashpilot.fence-gated");
        let filtered = filtered.filter(|_| gated.is_some_and(|v| v == "true"));
        Box::pin(async move { Ok(filtered.map(FilteredNetwork::applied)) })
    }
    fn still_behind(&self, copy: &DirectCopy<'_>, net: &FilteredNetwork) -> Result<(), String> {
        let now = self.filtered.lock().unwrap().clone().unwrap();
        let only: Vec<_> = copy.networks.iter().collect();
        if now != net.id() || only != [(&"cashpilot-fenced".to_owned(), &now)] {
            return Err("not on the filtered network".to_owned());
        }
        Ok(())
    }
    fn proxied_restart_allowed(&self, _slug: &str, _proxy_id: i64) -> Result<(), String> {
        *self.asked.lock().unwrap() += 1;
        match self.proxied_err.lock().unwrap().clone() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

fn docker_mux_frame(stream_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.push(stream_type);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

async fn read_full_http_request(stream: &mut tokio::net::TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut content_len = 0usize;
    for line in header_str.lines() {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse().unwrap_or(0);
        }
    }
    while buf.len() < header_end + content_len {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let first_line = header_str.lines().next()?;
    let mut parts = first_line.split_whitespace();
    Some((parts.next()?.to_owned(), parts.next()?.to_owned()))
}

/// The labels of the container `name`, with `more`.
fn labels_of(name: &str, more: &BTreeMap<String, String>) -> serde_json::Value {
    let mut labels = serde_json::json!({
        "cashpilot.managed": "true",
        "cashpilot.runtime": "existing-docker",
        "cashpilot.service":
            if name.contains("storj") { "storj" } else { "proxybase" }
    });
    if name.ends_with("-p7") {
        labels["cashpilot.proxy"] = serde_json::json!("7");
    }
    if name.ends_with("-2") {
        labels["cashpilot.instance"] = serde_json::json!("2");
    }
    for (key, value) in more {
        labels[key.as_str()] = serde_json::json!(value);
    }
    labels
}

async fn start_mock_docker() -> (
    Arc<DockerEngine>,
    Arc<Mutex<MockHealthDocker>>,
    tokio::task::JoinHandle<()>,
) {
    let default_logs = docker_mux_frame(
        1,
        b"2026-12-20T18:00:01Z ok line\n2026-12-20T18:00:02Z relay dead 1\n2026-12-20T18:00:03Z relay dead 2\n2026-12-20T18:00:04Z relay dead 3\n",
    );
    let state = Arc::new(Mutex::new(MockHealthDocker {
        state_status: "running".to_owned(),
        tunnel_status: "running".to_owned(),
        earner_network_mode: "container:tunnel-cid-7".to_owned(),
        started_at: "2026-12-20T18:00:00Z".to_owned(),
        finished_at: "2026-12-20T17:59:55Z".to_owned(),
        last_logs_query: String::new(),
        log_payload: default_logs,
        restarted: Vec::new(),
        restart_queries: Vec::new(),
        restart_answer: "204 No Content".to_owned(),
        stop_timeout: None,
        labels: BTreeMap::new(),
        daemon: "MOCK-HEALTH-1".to_owned(),
        restarted_on: Vec::new(),
        logs_of: Vec::new(),
        replaced: false,
        networks: Vec::new(),
        meanwhile: None,
        closes_after: String::new(),
        asked: std::collections::BTreeSet::new(),
        left_beside: String::new(),
        renamed: String::new(),
        reached_again: None,
        list_hangs: None,
        restart_count: 0,
        starts: std::collections::VecDeque::new(),
        together: None,
        looks: (0, 0),
        serves: None,
    }));
    let state_srv = Arc::clone(&state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        let mut silent = Vec::new();
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&state_srv);
            let served = {
                let mut g = st.lock().unwrap();
                let left = g.serves;
                g.serves = left.map(|n| n.saturating_sub(1));
                left != Some(0)
            };
            if !served {
                silent.push(stream);
                continue;
            }
            let (daemon, again) = {
                let mut g = st.lock().unwrap();
                let closed = g.closes_after == "closed";
                (
                    g.daemon.clone(),
                    if closed { g.reached_again.take() } else { None },
                )
            };
            if let Some(happens) = again {
                happens();
            }
            tokio::spawn(async move {
                while let Some((method, target)) = read_full_http_request(&mut stream).await {
                    let (path_only, query) = target.split_once('?').unwrap_or((&target, ""));
                    let stripped = path_only.strip_prefix("/v1.45").unwrap_or(path_only);
                    if (stripped.starts_with("/containers/id-") && stripped.ends_with("/json"))
                        || stripped == "/containers/cashpilot-proxybase-p7/json"
                    {
                        let happens = st.lock().unwrap().meanwhile.take();
                        if let Some(happens) = happens {
                            happens();
                        }
                        let together = {
                            let mut g = st.lock().unwrap();
                            g.looks.0 += 1;
                            g.looks.1 = g.looks.1.max(g.looks.0);
                            g.together.clone()
                        };
                        if let Some(together) = together {
                            together.wait().await;
                        }
                        st.lock().unwrap().looks.0 -= 1;
                    }

                    if stripped == "/containers/json" {
                        let hangs = st.lock().unwrap().list_hangs.clone();
                        if let Some(asked) = hangs {
                            asked.cancel();
                            std::future::pending::<()>().await;
                        }
                    }

                    let restart_answer = st.lock().unwrap().restart_answer.clone();
                    let (status, extra_headers, body): (&str, &str, Vec<u8>) = match (
                        method.as_str(),
                        stripped,
                    ) {
                        ("GET", "/_ping") => ("200 OK", "API-Version: 1.45\r\n", b"OK".to_vec()),
                        ("GET", "/info") => (
                            "200 OK",
                            "Content-Type: application/json\r\n",
                            serde_json::json!({ "ID": daemon }).to_string().into_bytes(),
                        ),
                        ("GET", "/containers/json") => {
                            let g = st.lock().unwrap();
                            let one = |name: &String| {
                                let called = if g.renamed.is_empty() {
                                    name
                                } else {
                                    &g.renamed
                                };
                                serde_json::json!({
                                    "Id": format!("id-{name}"), "Names": [format!("/{called}")],
                                    "Labels": labels_of(name, &g.labels), "State": g.state_status
                                })
                            };
                            let mut all: Vec<_> = g.asked.iter().map(one).collect();
                            if !g.left_beside.is_empty() {
                                let service = g.left_beside.trim_start_matches("cashpilot-");
                                all.push(serde_json::json!({
                                    "Id": "left", "Names": [format!("/{}-replaced", g.left_beside)],
                                    "Labels": {
                                        "cashpilot.managed": "true",
                                        "cashpilot.runtime": "existing-docker",
                                        "cashpilot.service": service
                                    },
                                    "State": "exited"
                                }));
                            }
                            (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                serde_json::json!(all).to_string().into_bytes(),
                            )
                        }
                        ("GET", p) if p.starts_with("/containers/") && p.ends_with("/json") => {
                            let name = p
                                .trim_start_matches("/containers/")
                                .trim_end_matches("/json");
                            let mut g = st.lock().unwrap();
                            // By name, or by the ID an earlier answer gave.
                            let by_id = name.strip_prefix("id-");
                            if by_id.is_none() {
                                g.asked.insert(name.to_owned());
                            }
                            let name = by_id.unwrap_or(name);
                            if g.replaced && by_id.is_some() {
                                (
                                    "404 Not Found",
                                    "Content-Type: application/json\r\n",
                                    br#"{"message":"no such container"}"#.to_vec(),
                                )
                            } else if name.contains("-tunnel-") {
                                (
                                    "200 OK",
                                    "Content-Type: application/json\r\n",
                                    serde_json::json!({
                                        "Id": "tunnel-cid-7",
                                        "Config": {
                                            "Labels": {
                                                "cashpilot.managed": "true",
                                                "cashpilot.runtime": "existing-docker",
                                                "cashpilot.service": "proxybase",
                                                "cashpilot.proxy": "7",
                                                "cashpilot.role": "tunnel"
                                            }
                                        },
                                        "State": {
                                            "Status": g.tunnel_status,
                                            "StartedAt": g.started_at,
                                            "FinishedAt": g.finished_at
                                        }
                                    })
                                    .to_string()
                                    .into_bytes(),
                                )
                            } else {
                                let labels = labels_of(name, &g.labels);
                                let started = g.starts.pop_front();
                                let started = started.unwrap_or(g.started_at.clone());
                                (
                                        "200 OK",
                                        "Content-Type: application/json\r\n",
                                        serde_json::json!({
                                            "Id": format!("id-{name}"),
                                            "Config": { "Labels": labels, "StopTimeout": g.stop_timeout },
                                            "HostConfig": { "NetworkMode": g.earner_network_mode },
                                            "NetworkSettings": { "Networks": g
                                                .networks
                                                .iter()
                                                .map(|(name, id)| {
                                                    (name.clone(), serde_json::json!({ "NetworkID": id }))
                                                })
                                                .collect::<serde_json::Map<_, _>>() },
                                            "State": {
                                                "Status": g.state_status,
                                                "StartedAt": started,
                                                "FinishedAt": g.finished_at
                                            },
                                            "RestartCount": g.restart_count
                                        })
                                        .to_string()
                                        .into_bytes(),
                                    )
                            }
                        }
                        ("GET", p) if p.starts_with("/containers/") && p.ends_with("/logs") => {
                            let mut g = st.lock().unwrap();
                            g.last_logs_query = query.to_owned();
                            let of = p.trim_start_matches("/containers/");
                            g.logs_of.push(of.trim_end_matches("/logs").to_owned());
                            if g.replaced && of.starts_with("id-") {
                                (
                                    "404 Not Found",
                                    "Content-Type: application/json\r\n",
                                    br#"{"message":"no such container"}"#.to_vec(),
                                )
                            } else {
                                (
                                    "200 OK",
                                    "Content-Type: application/octet-stream\r\n",
                                    g.log_payload.clone(),
                                )
                            }
                        }
                        ("POST", p) if p.starts_with("/containers/") && p.ends_with("/restart") => {
                            let name = p
                                .trim_start_matches("/containers/")
                                .trim_end_matches("/restart");
                            let mut g = st.lock().unwrap();
                            g.restarted.push(name.to_owned());
                            g.restart_queries.push(query.to_owned());
                            g.restarted_on.push(daemon.clone());
                            (restart_answer.as_str(), "", Vec::new())
                        }
                        _ => (
                            "404 Not Found",
                            "Content-Type: application/json\r\n",
                            br#"{"message":"not found"}"#.to_vec(),
                        ),
                    };

                    if status.is_empty() {
                        break;
                    }
                    let closes = {
                        let mut g = st.lock().unwrap();
                        let last = stripped == format!("/containers/{}/json", g.closes_after);
                        if last {
                            g.closes_after = "closed".to_owned();
                        }
                        last
                    };
                    let connection = if closes { "close" } else { "keep-alive" };
                    let header = format!(
                        "HTTP/1.1 {status}\r\n{extra_headers}Content-Length: {}\r\nConnection: {connection}\r\n\r\n",
                        body.len()
                    );
                    if stream.write_all(header.as_bytes()).await.is_err()
                        || stream.write_all(&body).await.is_err()
                        || closes
                    {
                        break;
                    }
                }
            });
        }
    });

    let endpoint = ResolvedEndpoint {
        target: EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: None,
        },
        context: "test-ctx".to_owned(),
        api_version: "1.45".to_owned(),
        named: true,
        given: format!("tcp://127.0.0.1:{}", addr.port()),
    };
    (
        Arc::new(DockerEngine::with_endpoint(endpoint, ResolveEnv::default())),
        state,
        handle,
    )
}

#[tokio::test]
async fn docker_health_adapter_covers_all_six_traits_and_catalog_lookup() {
    let (engine, state, handle) = start_mock_docker().await;
    let cancel = CancellationToken::new();

    let services_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let catalog = Arc::new(Catalog::load(&services_dir).unwrap());
    let lookup = CatalogServiceLookup::new(Arc::clone(&catalog));
    let sigs = lookup.signals("proxybase").unwrap();
    assert!(!sigs.is_empty());

    let policy = Arc::new(TestRestartPolicy::allow_all());
    let t_one_min_up = UNIX_EPOCH + Duration::from_secs(1_797_789_660);
    let adapter = DockerHealthAdapter::new(
        Arc::clone(&engine),
        Arc::new(SlugLocker::new()),
        Some(Arc::clone(&catalog)),
        None,
    )
    .with_policy(Arc::clone(&policy) as Arc<dyn RestartPolicy>)
    .with_clock(Arc::new(move || t_one_min_up));

    // 1. LogReader
    let tail = adapter.logs("proxybase", 20, cancel.clone()).await.unwrap();
    assert!(tail.contains("relay dead 3"));

    // 2. RunLogReader (running < 2 min -> until=StartedAt; also verify >256 KiB refusal is read!)
    let mut big_payload = docker_mux_frame(1, &"x".repeat(300_000).into_bytes());
    big_payload.extend_from_slice(&docker_mux_frame(1, b"\naccount disabled by provider\n"));
    state.lock().unwrap().log_payload = big_payload;
    let last_run = adapter
        .last_run_logs("proxybase", 20, cancel.clone())
        .await
        .unwrap();
    assert!(
        last_run.contains("account disabled by provider"),
        "8 MiB last_run_logs must retain refusal past 256 KiB"
    );
    // Seconds since 1970: Docker refuses a date there.
    let asked = state.lock().unwrap().last_logs_query.clone();
    assert!(asked.contains("until=1797789600.000000000"), "{asked}");

    state.lock().unwrap().log_payload =
        docker_mux_frame(1, &vec![b'x'; MAX_LAST_RUN_LOG_BYTES + 4096]);
    let capped = adapter
        .last_run_logs("proxybase", 20, cancel.clone())
        .await
        .unwrap();
    // One line longer than the cap: its end stays.
    assert_eq!(capped.len(), MAX_LAST_RUN_LOG_BYTES);
    assert!(capped.bytes().all(|b| b == b'x'));

    // The frames are longer than the cap, their text is not.
    let mut cut = docker_mux_frame(1, &vec![b'x'; MAX_LAST_RUN_LOG_BYTES - 12]);
    cut.extend_from_slice(&docker_mux_frame(1, b"second"));
    // Without frames, also when it is shorter than a header.
    let plain: [(&[u8], &str); 3] = [
        (b"plain text of a terminal\n", "plain text of a terminal\n"),
        (b"short", "short"),
        (b"", ""),
    ];
    for (payload, want) in plain {
        state.lock().unwrap().log_payload = payload.to_vec();
        let text = adapter.last_run_logs("proxybase", 20, cancel.clone()).await;
        assert_eq!(text.as_deref(), Ok(want));
    }
    state.lock().unwrap().log_payload = cut;
    let text = adapter
        .last_run_logs("proxybase", 20, cancel.clone())
        .await
        .unwrap();
    assert_eq!(text.len(), MAX_LAST_RUN_LOG_BYTES - 12 + "second".len());
    assert!(text.ends_with("xsecond"));

    let large_lines = (0..200_000)
        .map(|i| format!("2026-12-20T18:00:00Z match-{i}\n"))
        .collect::<String>();
    state.lock().unwrap().log_payload = docker_mux_frame(1, large_lines.as_bytes());
    let large_matched = adapter
        .logs_matching(
            "proxybase",
            Duration::from_secs(3600),
            &Regex::new("match-").unwrap(),
            3,
            cancel.clone(),
        )
        .await
        .unwrap();
    assert_eq!(large_matched.lines().count(), 3);

    // Restore small logs for windowed filter check
    state.lock().unwrap().log_payload = docker_mux_frame(
        1,
        b"2026-12-20T18:00:01Z ok line\n2026-12-20T18:00:02Z relay dead 1\n2026-12-20T18:00:03Z relay dead 2\n2026-12-20T18:00:04Z relay dead 3\n",
    );

    // 3. WindowReader + CopyWindowReader (streaming filter keeps newest `lines` matches)
    let filter = Regex::new("relay dead").unwrap();
    let matched = adapter
        .logs_matching(
            "proxybase",
            Duration::from_secs(3600),
            &filter,
            2,
            cancel.clone(),
        )
        .await
        .unwrap();
    assert_eq!(matched.lines().count(), 2);
    assert!(matched.contains("relay dead 2"));
    assert!(matched.contains("relay dead 3"));
    let copy_matched = adapter
        .copy_logs_matching(
            "proxybase",
            2,
            0,
            Duration::from_secs(3600),
            &filter,
            1,
            cancel.clone(),
        )
        .await
        .unwrap();
    assert_eq!(copy_matched.lines().count(), 1);
    assert!(copy_matched.contains("relay dead 3"));

    // 4. Restarter + CopyRestarter when policy allows and tunnel/earner pair is ready
    let listed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_789_600);
    adapter
        .restart_stuck("proxybase", listed_at, "stuck", cancel.clone())
        .await
        .unwrap();
    adapter
        .restart_stuck_copy("proxybase", 2, 0, listed_at, "copy stuck", cancel.clone())
        .await
        .unwrap();
    adapter
        .restart_stuck_copy("proxybase", 0, 7, listed_at, "proxy stuck", cancel)
        .await
        .unwrap();
    assert_eq!(
        state.lock().unwrap().restarted,
        vec![
            "id-cashpilot-proxybase",
            "id-cashpilot-proxybase-2",
            "id-cashpilot-proxybase-p7",
        ]
    );

    handle.abort();
}

#[tokio::test]
async fn d10_finding8_ssh_logs_are_refused_before_dial() {
    let endpoint = ResolvedEndpoint {
        target: EndpointTarget::Ssh {
            user: None,
            host: "example.invalid".to_owned(),
            port: None,
            raw: "ssh://example.invalid".to_owned(),
        },
        context: "ssh-test".to_owned(),
        api_version: "1.45".to_owned(),
        named: true,
        given: "ssh://example.invalid".to_owned(),
    };
    let engine = Arc::new(DockerEngine::with_endpoint(endpoint, ResolveEnv::default()));
    let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None);
    let error = adapter
        .logs_matching(
            "proxybase",
            Duration::from_secs(3600),
            &Regex::new("match").unwrap(),
            2,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(error.contains("SSH"));
}

#[tokio::test]
async fn d10_finding8_tls_logs_matching_streams() {
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let cert_pem = cert.cert.pem();
    let key_pem = cert.key_pair.serialize_pem();
    let tmp = tempfile::tempdir().unwrap();
    let ca_path = tmp.path().join("ca.pem");
    std::fs::write(&ca_path, &cert_pem).unwrap();
    let mut cert_reader = std::io::Cursor::new(cert_pem.as_bytes());
    let server_certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_reader)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let mut key_reader = std::io::Cursor::new(key_pem.as_bytes());
    let server_key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_reader)
        .unwrap()
        .unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(server_certs, server_key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let tls_stream = acceptor.accept(stream).await.unwrap();
        let io = TokioIo::new(tls_stream);
        hyper::server::conn::http1::Builder::new()
            .serve_connection(
                io,
                service_fn(|req| async move {
                    let path = req.uri().path();
                    let (status, body) = if path == "/_ping" {
                        (http::StatusCode::OK, Bytes::from_static(b"OK"))
                    } else if path.ends_with("/info") {
                        (
                            http::StatusCode::OK,
                            Bytes::from_static(br#"{"ID":"TLS-HEALTH"}"#),
                        )
                    } else if path.ends_with("/json") {
                        (
                            http::StatusCode::OK,
                            Bytes::from_static(
                                br#"{"Id":"earner-cid-1","Config":{"Labels":{"cashpilot.managed":"true","cashpilot.runtime":"existing-docker","cashpilot.service":"proxybase"}},"State":{"Status":"running","StartedAt":"2026-12-20T18:00:00Z","FinishedAt":"2026-12-20T17:59:55Z"}}"#,
                            ),
                        )
                    } else if path.ends_with("/logs") {
                        (
                            http::StatusCode::OK,
                            Bytes::from(docker_mux_frame(1, b"2026-12-20T18:00:00Z tls-match\n")),
                        )
                    } else {
                        (http::StatusCode::NOT_FOUND, Bytes::new())
                    };
                    Ok::<_, hyper::Error>(
                        hyper::Response::builder()
                            .status(status)
                            .body(Full::new(body))
                            .unwrap(),
                    )
                }),
            )
            .await
            .unwrap();
    });
    let endpoint = ResolvedEndpoint {
        target: EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: Some(TlsPaths {
                ca: Some(ca_path),
                cert: None,
                key: None,
                skip_verify: false,
            }),
        },
        context: "tls-health".to_owned(),
        api_version: "1.45".to_owned(),
        named: true,
        given: format!("tcp://127.0.0.1:{}", addr.port()),
    };
    let engine = Arc::new(DockerEngine::with_endpoint(endpoint, ResolveEnv::default()));
    let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None);
    let output = adapter
        .logs_matching(
            "proxybase",
            Duration::from_secs(3600),
            &Regex::new("tls-match").unwrap(),
            1,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(output.contains("tls-match"));
    server.abort();
}

#[tokio::test]
async fn d10_finding4_enforces_policy_cap_tunnel_readiness_pair_and_running_state() {
    let (engine, state, handle) = start_mock_docker().await;
    let cancel = CancellationToken::new();
    let listed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_789_600);

    // 1. Default fail-closed adapter (no policy wired): ZERO restarts for primary, copy, or proxy.
    let fail_closed =
        DockerHealthAdapter::new(Arc::clone(&engine), Arc::new(SlugLocker::new()), None, None);
    assert!(
        fail_closed
            .restart_stuck("proxybase", listed_at, "stuck", cancel.clone())
            .await
            .is_err()
    );
    assert!(
        fail_closed
            .restart_stuck_copy("proxybase", 2, 0, listed_at, "stuck", cancel.clone())
            .await
            .is_err()
    );
    assert!(
        fail_closed
            .restart_stuck_copy("proxybase", 0, 7, listed_at, "stuck", cancel.clone())
            .await
            .is_err()
    );
    assert!(state.lock().unwrap().restarted.is_empty());

    let policy = Arc::new(TestRestartPolicy::allow_all());
    let adapter =
        DockerHealthAdapter::new(Arc::clone(&engine), Arc::new(SlugLocker::new()), None, None)
            .with_policy(Arc::clone(&policy) as Arc<dyn RestartPolicy>);

    // 2. Direct copy held / routed -> ZERO restarts.
    *policy.direct_err.lock().unwrap() = Some("held by CASHPILOT_PROXIED_ONLY".to_owned());
    assert!(
        adapter
            .restart_stuck("proxybase", listed_at, "stuck", cancel.clone())
            .await
            .is_err()
    );
    assert!(
        adapter
            .restart_stuck_copy("proxybase", 2, 0, listed_at, "stuck", cancel.clone())
            .await
            .is_err()
    );
    assert!(state.lock().unwrap().restarted.is_empty());
    *policy.direct_err.lock().unwrap() = None;

    // 3. Capped proxy (or unproven exit) -> ZERO restarts.
    *policy.proxied_err.lock().unwrap() = Some("proxy 7 reached monthly traffic cap".to_owned());
    assert!(
        adapter
            .restart_stuck_copy("proxybase", 0, 7, listed_at, "stuck", cancel.clone())
            .await
            .is_err()
    );
    assert!(state.lock().unwrap().restarted.is_empty());
    *policy.proxied_err.lock().unwrap() = None;

    // 4. Tunnel stopped -> ZERO restarts.
    state.lock().unwrap().tunnel_status = "exited".to_owned();
    adapter
        .restart_stuck_copy("proxybase", 0, 7, listed_at, "stuck", cancel.clone())
        .await
        .unwrap();
    assert!(state.lock().unwrap().restarted.is_empty());
    state.lock().unwrap().tunnel_status = "running".to_owned();

    // 5. Earner restarting (not running) -> ZERO restarts.
    state.lock().unwrap().state_status = "restarting".to_owned();
    adapter
        .restart_stuck_copy("proxybase", 0, 7, listed_at, "stuck", cancel.clone())
        .await
        .unwrap();
    assert!(state.lock().unwrap().restarted.is_empty());
    state.lock().unwrap().state_status = "running".to_owned();

    // 6. Earner NetworkMode does not match tunnel -> ZERO restarts.
    state.lock().unwrap().earner_network_mode = "container:wrong-tunnel-id".to_owned();
    adapter
        .restart_stuck_copy("proxybase", 0, 7, listed_at, "stuck", cancel.clone())
        .await
        .unwrap();
    assert!(state.lock().unwrap().restarted.is_empty());
    state.lock().unwrap().earner_network_mode = "container:tunnel-cid-7".to_owned();

    // 7. Once all invariants hold, proxied restart executes cleanly.
    adapter
        .restart_stuck_copy("proxybase", 0, 7, listed_at, "stuck", cancel)
        .await
        .unwrap();
    assert_eq!(
        state.lock().unwrap().restarted,
        vec!["id-cashpilot-proxybase-p7"]
    );

    handle.abort();
}

/// Storj asks for 300 seconds to flush its data. An automatic restart that gave it less
/// would have Docker kill it halfway.
#[tokio::test]
async fn an_automatic_restart_gives_the_earner_its_own_grace_period() {
    let (engine, state, handle) = start_mock_docker().await;
    let listed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_789_600);
    let services_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let catalog = Arc::new(Catalog::load(&services_dir).unwrap());
    let adapter = |catalog| {
        DockerHealthAdapter::new(
            Arc::clone(&engine),
            Arc::new(SlugLocker::new()),
            catalog,
            None,
        )
        .with_policy(Arc::new(TestRestartPolicy::allow_all()) as Arc<dyn RestartPolicy>)
    };
    let known = adapter(Some(catalog));
    let cancel = CancellationToken::new();
    known
        .restart_stuck("storj", listed_at, "stuck", cancel.clone())
        .await
        .unwrap();
    known
        .restart_stuck_copy("storj", 2, 0, listed_at, "stuck", cancel.clone())
        .await
        .unwrap();
    known
        .restart_stuck_copy("proxybase", 0, 7, listed_at, "stuck", cancel.clone())
        .await
        .unwrap();
    // A service the catalog no longer has keeps what its container was made with.
    let unknown = adapter(None);
    for own in [Some(120), None] {
        state.lock().unwrap().stop_timeout = own;
        unknown
            .restart_stuck("proxybase", listed_at, "stuck", cancel.clone())
            .await
            .unwrap();
    }
    assert_eq!(
        state.lock().unwrap().restart_queries,
        ["t=300", "t=300", "t=30", "t=120", "t=30"]
    );
    handle.abort();
}

/// Docker does not answer the list of all containers. A restart that is cancelled then ends at
/// once and lets go of the service.
#[tokio::test]
async fn a_cancelled_restart_does_not_wait_for_the_list() {
    let (engine, state, handle) = start_mock_docker().await;
    let listed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_789_600);
    let locker = Arc::new(SlugLocker::new());
    let adapter = DockerHealthAdapter::new(engine, Arc::clone(&locker), None, None)
        .with_policy(Arc::new(TestRestartPolicy::allow_all()) as Arc<dyn RestartPolicy>);
    for (instance, proxy) in [(1, 0), (2, 0), (0, 7)] {
        let cancel = CancellationToken::new();
        state.lock().unwrap().list_hangs = Some(cancel.clone());
        let restart = async {
            if instance == 1 {
                let done = adapter.restart_stuck("proxybase", listed_at, "stuck", cancel.clone());
                done.await
            } else {
                let cancel = cancel.clone();
                let done = adapter.restart_stuck_copy(
                    "proxybase",
                    instance,
                    proxy,
                    listed_at,
                    "stuck",
                    cancel,
                );
                done.await
            }
        };
        // Docker gets 30 seconds for a list.
        let done = tokio::time::timeout(Duration::from_secs(15), restart).await;
        let err = done.expect("it waits for the list").unwrap_err().why;
        assert_eq!(err, "the restart took longer than 5 minutes");
        assert!(cancel.is_cancelled());
        assert!(locker.try_lock("proxybase").is_ok());
    }
    assert!(state.lock().unwrap().restarted.is_empty());
    handle.abort();
}

/// A copy whose last deploy is not over is left to whoever settles that: there is a note, or the
/// previous container is still there.
#[tokio::test]
async fn a_copy_whose_last_deploy_is_not_over_is_not_restarted() {
    let (engine, state, handle) = start_mock_docker().await;
    let listed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_789_600);
    let adapter =
        DockerHealthAdapter::new(Arc::clone(&engine), Arc::new(SlugLocker::new()), None, None)
            .with_policy(Arc::new(TestRestartPolicy::allow_all()) as Arc<dyn RestartPolicy>);
    let restarts = async || {
        let cancel = CancellationToken::new();
        let _ = adapter
            .restart_stuck("storj", listed_at, "stuck", cancel)
            .await;
        std::mem::take(&mut state.lock().unwrap().restarted).len()
    };
    let name = "cashpilot-storj";
    let note = cashpilot_desktop_app::OpenDeploy {
        service: "storj".to_owned(),
        old: "old".to_owned(),
        attempt: "a".to_owned(),
        ..Default::default()
    };
    engine.open_deploys().write(name, &note).unwrap();
    assert_eq!(restarts().await, 0, "noted");
    engine.open_deploys().over(name, false).unwrap();
    state.lock().unwrap().left_beside = name.to_owned();
    assert_eq!(restarts().await, 0, "left beside it");
    state.lock().unwrap().left_beside.clear();
    // One that has another name now can be the previous one, with a note or without.
    for renamed in ["0123456789ab_cashpilot-storj-replaced", "kept-by-me"] {
        state.lock().unwrap().renamed = renamed.to_owned();
        assert_eq!(restarts().await, 0, "{renamed}");
        engine.open_deploys().write(name, &note).unwrap();
        assert_eq!(restarts().await, 0, "{renamed}, noted");
        engine.open_deploys().over(name, false).unwrap();
    }
    state.lock().unwrap().renamed.clear();
    assert_eq!(restarts().await, 1);
    handle.abort();
}

/// A deploy or a start had the service while the restart waited for it. What runs since then was
/// never looked at, so it is left alone. Without a wait, a run that is newer than the look is one of
/// Docker's own tries, and the restart is for that.
#[tokio::test]
async fn a_run_that_began_during_the_wait_is_not_restarted() {
    let (engine, state, handle) = start_mock_docker().await;
    let listed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_789_600);
    let locker = Arc::new(SlugLocker::new());
    let adapter = DockerHealthAdapter::new(engine, Arc::clone(&locker), None, None)
        .with_policy(Arc::new(TestRestartPolicy::allow_all()) as Arc<dyn RestartPolicy>);
    let at = |seconds: i64| {
        let at = chrono::DateTime::from_timestamp(1_797_789_600 + seconds, 0).unwrap();
        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    };
    for (instance, proxy) in [(1, 0), (2, 0), (0, 7)] {
        for (waits, began, restarts) in [
            (false, -60, 1),
            (false, 60, 1),
            (true, -60, 1),
            (true, 60, 0),
        ] {
            state.lock().unwrap().started_at = at(began);
            let held = waits.then(|| locker.try_lock("proxybase").unwrap());
            let cancel = CancellationToken::new();
            let restart = async {
                if instance == 1 {
                    let done = adapter.restart_stuck("proxybase", listed_at, "stuck", cancel);
                    done.await.unwrap();
                } else {
                    let done = adapter.restart_stuck_copy(
                        "proxybase",
                        instance,
                        proxy,
                        listed_at,
                        "stuck",
                        cancel,
                    );
                    done.await.unwrap();
                }
            };
            let let_go = async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                drop(held);
            };
            tokio::join!(restart, let_go);
            let done = std::mem::take(&mut state.lock().unwrap().restarted).len();
            assert_eq!(done, restarts, "{instance} {proxy} {waits} {began}");
        }
    }
    handle.abort();
}

/// The owner's stopped service is left alone, and no failed restart is told about it.
#[tokio::test]
async fn a_stopped_earner_is_left_alone_before_the_policy_is_asked() {
    let (engine, state, handle) = start_mock_docker().await;
    state.lock().unwrap().state_status = "exited".to_owned();
    let listed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_789_600);
    let refuses = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None);
    let cancel = CancellationToken::new();
    refuses
        .restart_stuck("proxybase", listed_at, "stuck", cancel.clone())
        .await
        .unwrap();
    refuses
        .restart_stuck_copy("proxybase", 2, 0, listed_at, "stuck", cancel)
        .await
        .unwrap();
    assert!(state.lock().unwrap().restarted.is_empty());
    handle.abort();
}

/// A log stream that stops making sense is an error, not a window with no matches.
#[tokio::test]
async fn a_broken_log_stream_is_an_error() {
    let (engine, state, handle) = start_mock_docker().await;
    let mut broken = docker_mux_frame(1, b"relay dead 1\n");
    broken.extend_from_slice(b"\x09garbage that starts no frame\n");
    broken.extend_from_slice(&docker_mux_frame(1, b"relay dead 2\n"));
    state.lock().unwrap().log_payload = broken;
    let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None);
    let err = adapter
        .logs_matching(
            "proxybase",
            Duration::from_secs(3600),
            &Regex::new("relay dead").unwrap(),
            5,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("unreadable"), "{err}");
    handle.abort();
}

/// The daemon reports a log it cannot read in a frame of its own, which may be
/// the first one. That is no window without matches, and no log of a run.
#[tokio::test]
async fn a_log_the_daemon_cannot_read_is_an_error() {
    let (engine, state, handle) = start_mock_docker().await;
    let broken = docker_mux_frame(3, b"error from daemon in stream: no such file\n");
    let mut later = docker_mux_frame(1, b"relay dead 1\n");
    later.extend_from_slice(&broken);
    // The run before this start is what `last_run_logs` reads.
    let now = UNIX_EPOCH + Duration::from_secs(1_797_789_660);
    let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None)
        .with_clock(Arc::new(move || now));
    let dead = Regex::new("relay dead").unwrap();
    for payload in [broken, later] {
        state.lock().unwrap().log_payload = payload;
        let window = adapter
            .logs_matching(
                "proxybase",
                Duration::from_secs(3600),
                &dead,
                5,
                CancellationToken::new(),
            )
            .await;
        let run = adapter
            .last_run_logs("proxybase", 20, CancellationToken::new())
            .await;
        for answer in [window, run] {
            let error = answer.unwrap_err();
            assert!(error.contains("unreadable"), "{error}");
        }
    }
    handle.abort();
}

/// Labels of another container that has the name of the one that is meant.
const FOREIGN: [(&str, &str); 6] = [
    ("cashpilot.managed", ""),
    ("cashpilot.runtime", "other"),
    ("cashpilot.service", "honeygain"),
    ("cashpilot.instance", "3"),
    ("cashpilot.proxy", "9"),
    ("cashpilot.role", "tunnel"),
];

/// Only the container whose labels say it is that service, copy or proxy is restarted.
#[tokio::test]
async fn an_automatic_restart_leaves_another_container_of_that_name_alone() {
    let (engine, state, handle) = start_mock_docker().await;
    let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None)
        .with_policy(Arc::new(TestRestartPolicy::allow_all()) as Arc<dyn RestartPolicy>);
    let listed_at = UNIX_EPOCH + Duration::from_secs(1_797_789_600);
    let cancel = CancellationToken::new();
    for (key, value) in FOREIGN {
        state.lock().unwrap().labels = [(key.to_owned(), value.to_owned())].into();
        adapter
            .restart_stuck("proxybase", listed_at, "stuck", cancel.clone())
            .await
            .unwrap();
        adapter
            .restart_stuck_copy("proxybase", 2, 0, listed_at, "stuck", cancel.clone())
            .await
            .unwrap();
        // The earner behind a proxy carries no copy number.
        if key != "cashpilot.instance" {
            adapter
                .restart_stuck_copy("proxybase", 0, 7, listed_at, "stuck", cancel.clone())
                .await
                .unwrap();
        }
        let restarted = state.lock().unwrap().restarted.clone();
        assert!(restarted.is_empty(), "{key}={value}: {restarted:?}");
    }
    handle.abort();
}

/// Docker may take its time. The restart stays on the engine that was checked, and what the
/// owner, a deploy or a new setting changed until the last answer is seen.
#[tokio::test]
async fn an_automatic_restart_sees_what_changed_while_docker_was_asked() {
    for (case, restarts) in [
        ("another engine answers", 1),
        ("stopped", 0),
        ("replaced", 0),
        ("the owner pressed stop", 0),
        ("only through a proxy now", 0),
        ("moved to another network", 0),
    ] {
        for instance in [1, 2] {
            let (engine, state, handle) = start_mock_docker().await;
            let policy = Arc::new(TestRestartPolicy::allow_all());
            *policy.filtered.lock().unwrap() = Some("net-a".to_owned());
            {
                let mut g = state.lock().unwrap();
                g.labels = [("cashpilot.fence-gated".to_owned(), "true".to_owned())].into();
                g.networks = vec![("cashpilot-fenced".to_owned(), "net-a".to_owned())];
            }
            let adapter = Arc::new(
                DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None)
                    .with_policy(Arc::clone(&policy) as Arc<dyn RestartPolicy>),
            );
            let listed_at = UNIX_EPOCH + Duration::from_secs(1_797_789_600);
            let (st, owner) = (Arc::clone(&state), Arc::clone(&adapter));
            let setting = Arc::clone(&policy);
            state.lock().unwrap().meanwhile = Some(Box::new(move || match case {
                "another engine answers" => st.lock().unwrap().daemon = "MOCK-OTHER".to_owned(),
                "stopped" => st.lock().unwrap().state_status = "exited".to_owned(),
                "replaced" => st.lock().unwrap().replaced = true,
                "the owner pressed stop" => {
                    owner.note_owner_stop("proxybase", instance, 0, listed_at);
                }
                "only through a proxy now" => {
                    *setting.direct_err.lock().unwrap() = Some("proxies only".to_owned());
                }
                _ => st.lock().unwrap().networks[0].1 = "net-b".to_owned(),
            }));
            let cancel = CancellationToken::new();
            let done = if instance == 1 {
                adapter.restart_stuck("proxybase", listed_at, "stuck", cancel)
            } else {
                adapter.restart_stuck_copy("proxybase", 2, 0, listed_at, "stuck", cancel)
            }
            .await;
            let refused = match case {
                "only through a proxy now" => Err("proxies only".to_owned()),
                "moved to another network" => Err("not on the filtered network".to_owned()),
                _ => Ok(()),
            };
            assert_eq!(plain(done), refused, "{case}, copy {instance}");
            assert!(state.lock().unwrap().meanwhile.is_none(), "{case}");
            assert_eq!(
                state.lock().unwrap().restarted_on,
                vec!["MOCK-HEALTH-1"; restarts],
                "{case}, copy {instance}"
            );
            handle.abort();
        }
    }
}

/// A restart is allowed for the connection and the container it was decided on. When the
/// engine closes that connection, nothing is sent over another one, and a later
/// restart is decided anew.
#[tokio::test]
async fn an_automatic_restart_is_dropped_when_its_connection_closes() {
    let mut sent = Vec::new();
    for (instance, proxy_id, last) in [
        (1, 0, "id-cashpilot-proxybase"),
        (2, 0, "id-cashpilot-proxybase-2"),
        (0, 7, "cashpilot-proxybase-p7"),
        (0, 7, "cashpilot-tunnel-proxybase-p7"),
    ] {
        let (engine, state, handle) = start_mock_docker().await;
        let policy = Arc::new(TestRestartPolicy::allow_all());
        let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None)
            .with_policy(Arc::clone(&policy) as Arc<dyn RestartPolicy>);
        let restart = || restart_copy(&adapter, instance, proxy_id);
        let setting = Arc::clone(&policy);
        {
            let mut g = state.lock().unwrap();
            g.closes_after = last.to_owned();
            g.reached_again = Some(Box::new(move || {
                *setting.direct_err.lock().unwrap() = Some("proxies only".to_owned());
                *setting.proxied_err.lock().unwrap() = Some("at its cap".to_owned());
            }));
        }
        let done = restart().await;
        assert_eq!(state.lock().unwrap().closes_after, "closed", "{last}");
        if !state.lock().unwrap().restarted.is_empty() {
            sent.push(last);
            continue;
        }
        // Nobody is asked before a connection can take the restart.
        assert_eq!(*policy.asked.lock().unwrap(), 0, "{last}");
        // A restart that was not sent is told; a pair that could not be read is left alone.
        assert!(done.is_err() || last.contains("-tunnel-"), "{last}");
        let refused = if proxy_id == 0 {
            "proxies only"
        } else {
            "at its cap"
        };
        assert_eq!(restart().await, Err(refused.to_owned()), "{last}");
        *policy.direct_err.lock().unwrap() = None;
        *policy.proxied_err.lock().unwrap() = None;
        assert_eq!(restart().await, Ok(()), "{last}");
        assert_eq!(state.lock().unwrap().restarted.len(), 1, "{last}");
        handle.abort();
    }
    assert!(sent.is_empty(), "restarted over a new connection: {sent:?}");
}

/// On an engine that is not in order yet, one could run that the user stopped.
#[tokio::test]
async fn nothing_is_restarted_before_the_engine_is_in_order() {
    for (instance, proxy_id) in [(1, 0), (2, 0), (0, 7)] {
        let (engine, state, handle) = start_mock_docker().await;
        engine.need_first_pass();
        let policy = Arc::new(TestRestartPolicy::allow_all());
        let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None)
            .with_policy(policy as Arc<dyn RestartPolicy>);
        restart_copy(&adapter, instance, proxy_id)
            .await
            .unwrap_err();
        assert!(state.lock().unwrap().restarted.is_empty());
        handle.abort();
    }
}

/// Only when Docker certainly did not get the restart does its answer say so.
#[tokio::test]
async fn a_restart_says_whether_docker_was_asked() {
    let mut said = Vec::new();
    for case in [
        "not in order yet",
        "refused by the policy",
        "not readable",
        "fails",
        "closes without an answer",
        "restarts",
    ] {
        for (instance, proxy_id) in [(1, 0), (2, 0), (0, 7)] {
            let (engine, state, handle) = start_mock_docker().await;
            let policy = Arc::new(TestRestartPolicy::allow_all());
            match case {
                "not in order yet" => engine.need_first_pass(),
                "refused by the policy" => {
                    *policy.direct_err.lock().unwrap() = Some("no".to_owned());
                    *policy.proxied_err.lock().unwrap() = Some("no".to_owned());
                }
                "not readable" => handle.abort(),
                "fails" => {
                    state.lock().unwrap().restart_answer = "500 Internal Server Error".to_owned();
                }
                "closes without an answer" => state.lock().unwrap().restart_answer.clear(),
                _ => {}
            }
            let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None)
                .with_policy(policy as Arc<dyn RestartPolicy>);
            let cancel = CancellationToken::new();
            let done = if instance == 1 {
                adapter.restart_stuck("proxybase", UNIX_EPOCH, "stuck", cancel)
            } else {
                adapter.restart_stuck_copy(
                    "proxybase",
                    instance,
                    proxy_id,
                    UNIX_EPOCH,
                    "stuck",
                    cancel,
                )
            }
            .await;
            let asked = done.unwrap_or_else(|e| e.asked);
            let got = state.lock().unwrap().restarted.len();
            assert_eq!(asked, got == 1, "{case}, {instance} {proxy_id}");
            said.push((case, asked));
            handle.abort();
        }
    }
    let asked: Vec<_> = said.iter().filter(|s| s.1).map(|s| s.0).collect();
    let three = |case| [case; 3];
    let want = ["fails", "closes without an answer", "restarts"].map(three);
    assert_eq!(asked, want.concat());
}

/// A refusal that comes back at every look is told once in six hours, another reason at once.
#[tokio::test]
async fn a_refusal_that_repeats_is_told_once() {
    let (engine, state, handle) = start_mock_docker().await;
    let dir = tempfile::tempdir().unwrap();
    let engines = Engines {
        runtime: Arc::new(FakeContainerRuntime::default()),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain: Arc::new(FakeKeychain::default()),
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    };
    let app = Arc::new(DesktopApp::new(
        engines,
        Arc::new(RecordingEventSink::new()),
    ));
    let mut opts = StartupOptions::new(dir.path());
    opts.allow_mint_master_key = true;
    app.startup(opts).unwrap();
    let time = Arc::new(Mutex::new(UNIX_EPOCH + Duration::from_secs(1_797_789_600)));
    let clock = Arc::clone(&time);
    let policy = Arc::new(TestRestartPolicy::allow_all());
    let locker = Arc::new(SlugLocker::new());
    let adapter = DockerHealthAdapter::new(engine, locker, None, Some(Arc::clone(&app)))
        .with_policy(Arc::clone(&policy) as Arc<dyn RestartPolicy>)
        .with_clock(Arc::new(move || *clock.lock().unwrap()));
    let told = || {
        let rows = app.with_store(|store| list_runtime_events(store, "proxybase", 100));
        let rows = rows.unwrap().unwrap();
        rows.iter()
            .filter(|r| r.event == EVENT_RESTART_ERROR)
            .count()
    };
    let refuse = |why: &str| {
        *policy.direct_err.lock().unwrap() = Some(why.to_owned());
        *policy.proxied_err.lock().unwrap() = Some(why.to_owned());
    };
    let mut want = 0;
    for (instance, proxy_id) in [(1, 0), (2, 0), (0, 7)] {
        let mut look = async |new: usize, what: &str| {
            restart_copy(&adapter, instance, proxy_id)
                .await
                .unwrap_err();
            want += new;
            assert_eq!(told(), want, "{what}, {instance} {proxy_id}");
            *time.lock().unwrap() += WINDOW_EVERY;
        };
        refuse("no");
        // One that could not be written was told to nobody.
        let rename = |from: &str, to: &str| {
            let sql = format!("ALTER TABLE {from} RENAME TO {to}");
            app.with_store_mut(|store| store.connection().execute(&sql, []).unwrap())
                .unwrap();
        };
        rename("runtime_events", "events_away");
        restart_copy(&adapter, instance, proxy_id)
            .await
            .unwrap_err();
        rename("events_away", "runtime_events");
        look(1, "the first").await;
        for _ in 1..RESTART_EVERY.as_secs() / WINDOW_EVERY.as_secs() {
            look(0, "the same").await;
        }
        look(1, "six hours later").await;
        refuse("another");
        look(1, "another reason").await;
        look(0, "the other reason again").await;
        // Docker was asked: each failure is told, and the next refusal is a new one.
        *policy.direct_err.lock().unwrap() = None;
        *policy.proxied_err.lock().unwrap() = None;
        state.lock().unwrap().restart_answer = "500 Internal Server Error".to_owned();
        look(1, "asked").await;
        look(1, "asked again").await;
        refuse("another");
        look(1, "refused after that").await;
    }
    handle.abort();
}

/// The earner of a proxied copy is restarted on what holds after both of its containers
/// were read.
#[tokio::test]
async fn a_proxied_restart_sees_what_changed_while_docker_was_asked() {
    let mut restarts = Vec::new();
    for case in ["nothing changed", "at its cap", "the owner pressed stop"] {
        let (engine, state, handle) = start_mock_docker().await;
        let policy = Arc::new(TestRestartPolicy::allow_all());
        let adapter = Arc::new(
            DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None)
                .with_policy(Arc::clone(&policy) as Arc<dyn RestartPolicy>),
        );
        let (setting, owner) = (Arc::clone(&policy), Arc::clone(&adapter));
        state.lock().unwrap().meanwhile = Some(Box::new(move || match case {
            "at its cap" => *setting.proxied_err.lock().unwrap() = Some(case.to_owned()),
            "the owner pressed stop" => owner.note_owner_stop("proxybase", 0, 7, UNIX_EPOCH),
            _ => {}
        }));
        let done = restart_copy(&adapter, 0, 7).await;
        assert!(state.lock().unwrap().meanwhile.is_none(), "{case}");
        restarts.push((case, done, state.lock().unwrap().restarted.len()));
        handle.abort();
    }
    assert_eq!(
        restarts,
        [
            ("nothing changed", Ok(()), 1),
            ("at its cap", Err("at its cap".to_owned()), 0),
            ("the owner pressed stop", Ok(()), 0),
        ]
    );
}

async fn restart_copy(
    adapter: &DockerHealthAdapter,
    instance: u32,
    proxy_id: i64,
) -> Result<(), String> {
    let cancel = CancellationToken::new();
    plain(
        if instance == 1 {
            adapter.restart_stuck("proxybase", UNIX_EPOCH, "stuck", cancel)
        } else {
            adapter.restart_stuck_copy("proxybase", instance, proxy_id, UNIX_EPOCH, "stuck", cancel)
        }
        .await,
    )
}

fn plain(done: Restarted) -> Result<(), String> {
    done.map(drop).map_err(|e| e.why)
}

/// A copy that needs the network filter is judged by the ID of each network it is on.
#[tokio::test]
async fn a_filtered_copy_is_restarted_only_on_the_filtered_network() {
    let (engine, state, handle) = start_mock_docker().await;
    let policy = Arc::new(TestRestartPolicy::allow_all());
    *policy.filtered.lock().unwrap() = Some("net-a".to_owned());
    let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None)
        .with_policy(Arc::clone(&policy) as Arc<dyn RestartPolicy>);
    let listed_at = UNIX_EPOCH + Duration::from_secs(1_797_789_600);
    state.lock().unwrap().labels = [("cashpilot.fence-gated".to_owned(), "true".to_owned())].into();
    let fenced = "cashpilot-fenced";
    for (networks, allowed) in [
        (vec![(fenced, "net-a")], true),
        (vec![(fenced, "net-b")], false),
        (vec![(fenced, "")], false),
        (vec![], false),
        (vec![(fenced, "net-a"), ("bridge", "net-c")], false),
    ] {
        {
            let mut g = state.lock().unwrap();
            g.restarted.clear();
            g.networks = networks
                .iter()
                .map(|(name, id)| ((*name).to_owned(), (*id).to_owned()))
                .collect();
        }
        let done = adapter
            .restart_stuck("proxybase", listed_at, "stuck", CancellationToken::new())
            .await;
        assert_eq!(done.is_ok(), allowed, "{networks:?}: {done:?}");
        let restarts = state.lock().unwrap().restarted.len();
        assert_eq!(restarts, usize::from(allowed), "{networks:?}");
    }
    // The filter goes to another network while the other question waits for its answer.
    {
        let mut g = state.lock().unwrap();
        g.restarted.clear();
        g.networks = vec![(fenced.to_owned(), "net-a".to_owned())];
    }
    *policy.moves_to.lock().unwrap() = Some("net-b".to_owned());
    let done = adapter
        .restart_stuck("proxybase", listed_at, "stuck", CancellationToken::new())
        .await;
    assert_eq!(plain(done), Err("not on the filtered network".to_owned()));
    assert!(state.lock().unwrap().restarted.is_empty());
    handle.abort();
}

/// Logs that decide a service's health are read from its own container only, by its ID.
#[tokio::test]
async fn logs_of_another_container_of_that_name_are_never_read() {
    let (engine, state, handle) = start_mock_docker().await;
    state.lock().unwrap().state_status = "exited".to_owned();
    let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None);
    let any = Regex::new("relay").unwrap();
    let hour = Duration::from_secs(3600);
    let cancel = CancellationToken::new();
    for (key, value) in FOREIGN {
        state.lock().unwrap().labels = [(key.to_owned(), value.to_owned())].into();
        let last = adapter.last_run_logs("proxybase", 20, cancel.clone()).await;
        assert!(last.is_err(), "{key}={value}: {last:?}");
        let tail = adapter.logs("proxybase", 20, cancel.clone()).await;
        assert!(tail.is_err(), "{key}={value}: {tail:?}");
        let window = adapter
            .logs_matching("proxybase", hour, &any, 5, cancel.clone())
            .await;
        assert!(window.is_err(), "{key}={value}: {window:?}");
        let copy = adapter
            .copy_logs_matching("proxybase", 2, 0, hour, &any, 5, cancel.clone())
            .await;
        assert!(copy.is_err(), "{key}={value}: {copy:?}");
        assert!(state.lock().unwrap().logs_of.is_empty(), "{key}={value}");
    }
    state.lock().unwrap().labels.clear();
    let last = adapter.last_run_logs("proxybase", 20, cancel.clone()).await;
    assert!(last.unwrap().contains("relay dead 3"));
    // No number of lines means all of them, as in the engine.
    for (lines, asked) in [(0, "tail=all"), (20, "tail=20")] {
        let tail = adapter.logs("proxybase", lines, cancel.clone()).await;
        assert!(tail.unwrap().contains("relay dead 3"));
        let query = state.lock().unwrap().last_logs_query.clone();
        assert!(query.split('&').any(|p| p == asked), "{query}");
    }
    adapter
        .copy_logs_matching("proxybase", 0, 7, hour, &any, 5, cancel)
        .await
        .unwrap();
    assert_eq!(
        state.lock().unwrap().logs_of,
        [
            "id-cashpilot-proxybase",
            "id-cashpilot-proxybase",
            "id-cashpilot-proxybase",
            "id-cashpilot-proxybase-p7"
        ]
    );

    // Replaced between the check and the read: the other one's logs are not taken.
    state.lock().unwrap().replaced = true;
    let tail = adapter
        .logs("proxybase", 20, CancellationToken::new())
        .await;
    assert!(tail.is_err(), "{tail:?}");
    handle.abort();
}

/// The first copy that is up is looked at, one that is stopped is not, and copies 2 and up, a copy
/// through a proxy and one that a deploy set aside are not the container of the row.
#[tokio::test]
async fn the_run_of_the_first_copy_is_read_now() {
    let (engine, state, handle) = start_mock_docker().await;
    let at = |secs| UNIX_EPOCH + Duration::from_secs(secs);
    let begin = 1_797_789_600;
    let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None)
        .with_clock(Arc::new(move || at(begin + 60)));
    let cancel = CancellationToken::new();
    {
        let mut g = state.lock().unwrap();
        g.restart_count = 9;
        let names = ["", "-2", "-p7"].map(|end| format!("cashpilot-proxybase{end}"));
        g.asked = names.into_iter().collect();
        g.left_beside = "cashpilot-storj".to_owned();
        // Two runs that began after the look, then the one that counts.
        let later = ["2026-12-20T18:01:30Z", "2026-12-20T18:01:31Z"];
        g.starts = later.map(str::to_owned).into();
    }
    let want = RunFacts {
        slug: "proxybase".to_owned(),
        container_id: "id-cashpilot-proxybase".to_owned(),
        status: "running".to_owned(),
        restart_count: 9,
        started_at: Some(at(begin)),
        finished_at: Some(at(begin - 5)),
        read_at: Some(at(begin + 60)),
    };
    assert_eq!(adapter.run_facts(&cancel).await, Ok(vec![want.clone()]));

    // Stopped: the word of the list is all there is to say.
    state.lock().unwrap().state_status = "exited".to_owned();
    let stopped = RunFacts {
        slug: want.slug.clone(),
        container_id: want.container_id.clone(),
        status: "exited".to_owned(),
        ..RunFacts::default()
    };
    assert_eq!(adapter.run_facts(&cancel).await, Ok(vec![stopped]));

    // Gone since the list: not known, and never "no restarts".
    {
        let mut g = state.lock().unwrap();
        g.state_status = "running".to_owned();
        g.replaced = true;
    }
    assert_eq!(adapter.run_facts(&cancel).await, Ok(Vec::new()));
    handle.abort();
    let _ = handle.await;
}

/// Many containers on a slow Docker would not be read in time one after the other.
#[tokio::test]
async fn four_runs_are_read_at_the_same_time() {
    let (engine, state, handle) = start_mock_docker().await;
    let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None);
    let names: Vec<_> = (0..8)
        .map(|n| format!("cashpilot-proxybase-c{n}"))
        .collect();
    {
        let mut g = state.lock().unwrap();
        g.asked = names.iter().cloned().collect();
        g.together = Some(Arc::new(tokio::sync::Barrier::new(4)));
    }
    let cancel = CancellationToken::new();
    let read = tokio::time::timeout(Duration::from_secs(20), adapter.run_facts(&cancel)).await;
    let read = read.expect("they are read one after the other").unwrap();
    // In the order of the list, whoever answered first.
    let read: Vec<_> = read.into_iter().map(|f| f.container_id).collect();
    let want: Vec<_> = names.iter().map(|name| format!("id-{name}")).collect();
    assert_eq!(read, want);
    assert_eq!(state.lock().unwrap().looks, (0, 4));
    handle.abort();
}

/// An engine that takes one connection only is slower, and still says everything.
#[tokio::test]
async fn runs_are_read_over_one_connection_when_no_other_one_opens() {
    let (engine, state, handle) = start_mock_docker().await;
    let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None);
    {
        let mut g = state.lock().unwrap();
        g.asked = (0..6)
            .map(|n| format!("cashpilot-proxybase-c{n}"))
            .collect();
        g.serves = Some(1);
    }
    let cancel = CancellationToken::new();
    let begun = std::time::Instant::now();
    assert_eq!(adapter.run_facts(&cancel).await.unwrap().len(), 6);
    let took = begun.elapsed();
    assert!(took < Duration::from_secs(4), "{took:?}");
    handle.abort();
}

/// The log of one run: from its start to its end, without `tail`, by the ID, its last lines only.
#[tokio::test]
async fn the_log_of_one_run_is_read_between_its_two_times() {
    let (engine, state, handle) = start_mock_docker().await;
    let adapter = DockerHealthAdapter::new(engine, Arc::new(SlugLocker::new()), None, None);
    let since = UNIX_EPOCH + Duration::new(1_797_789_600, 5_000_000);
    let until = since + Duration::from_secs(2);
    let read = |since, until, lines| {
        adapter.run_window_logs(
            "proxybase",
            "id-run",
            since,
            until,
            lines,
            Default::default(),
        )
    };
    state.lock().unwrap().log_payload = docker_mux_frame(1, b"one\ntwo\nthree\n");
    assert_eq!(read(since, until, 2).await.as_deref(), Ok("two\nthree\n"));
    assert_eq!(
        read(since, until, 9).await.as_deref(),
        Ok("one\ntwo\nthree\n")
    );
    {
        let g = state.lock().unwrap();
        assert_eq!(g.logs_of, ["id-run", "id-run"]);
        let asked = "stdout=1&stderr=1&since=1797789600.005000000&until=1797789602.005000000";
        assert_eq!(g.last_logs_query, asked);
    }
    // Longer than what is kept: the error is the last one, not the one the run began with.
    let mut long = docker_mux_frame(1, b"login failed\n");
    for _ in 0..3 * MAX_LAST_RUN_LOG_BYTES / 65_536 {
        long.extend_from_slice(&docker_mux_frame(1, &[b'.'; 65_536]));
        long.extend_from_slice(&docker_mux_frame(2, b"\n"));
    }
    long.extend_from_slice(&docker_mux_frame(2, b"disk full\nbye\n"));
    state.lock().unwrap().log_payload = long;
    let end = read(since, until, 2).await;
    assert!(
        end.as_deref() == Ok("disk full\nbye\n"),
        "not the last lines"
    );
    let all = read(since, until, 1_000_000).await.unwrap();
    assert!(all.len() <= MAX_LAST_RUN_LOG_BYTES && !all.contains("login failed"));
    assert_eq!(state.lock().unwrap().logs_of.len(), 4);
    assert!(read(until, since, 9).await.is_err());
    assert_eq!(state.lock().unwrap().logs_of.len(), 4);
    handle.abort();
    let _ = handle.await;
}
