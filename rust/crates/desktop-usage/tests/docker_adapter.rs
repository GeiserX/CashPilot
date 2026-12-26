//! Live Docker adapter integration tests for `desktop-usage` (D02/D03).

use cashpilot_desktop_app::{
    DesktopApp, Engines, FakeCatalogProvider, FakeKeychain, NoopEventSink, NoopSchedulerProvider,
    NoopUpstreamProvider, StartupOptions, UnavailableFirewall, UnavailableLanFence,
    UnavailablePairingEnroller, UnavailableServiceRegistrar,
};
use cashpilot_desktop_usage::{
    StallHook, docker_proxied_units_reader, get_usage_at, read_proxied_units, sample_usage_once,
};
use cashpilot_docker_engine::{DockerEngine, EndpointTarget, ResolveEnv, ResolvedEndpoint};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct MockState {
    fail_list: bool,
    /// List a direct copy of the same service too.
    direct: bool,
    tunnel_rx: u64,
    tunnel_tx: u64,
    requests: Vec<String>,
    /// Cancelled when the counters of the tunnel are asked for.
    cancel_on_stats: Option<CancellationToken>,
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
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    Some((method, path))
}

async fn start_mock_docker() -> (
    Arc<DockerEngine>,
    Arc<Mutex<MockState>>,
    tokio::task::JoinHandle<()>,
) {
    let state = Arc::new(Mutex::new(MockState {
        fail_list: false,
        direct: false,
        tunnel_rx: 120_000,
        tunnel_tx: 45_000,
        requests: Vec::new(),
        cancel_on_stats: None,
    }));
    let state_srv = Arc::clone(&state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&state_srv);
            tokio::spawn(async move {
                while let Some((method, target)) = read_full_http_request(&mut stream).await {
                    let path_only = target.split('?').next().unwrap_or(&target);
                    let stripped = path_only.strip_prefix("/v1.45").unwrap_or(path_only);
                    st.lock()
                        .unwrap()
                        .requests
                        .push(format!("{method} {stripped}"));

                    let (status, extra_headers, body) = match (method.as_str(), stripped) {
                        ("GET", "/_ping") => ("200 OK", "API-Version: 1.45\r\n", "OK".to_owned()),
                        ("GET", "/info") => (
                            "200 OK",
                            "Content-Type: application/json\r\n",
                            r#"{"ID":"MOCK-USAGE-1","Name":"mock-host"}"#.to_owned(),
                        ),
                        ("GET", "/containers/json") => {
                            if st.lock().unwrap().fail_list {
                                (
                                    "500 Internal Server Error",
                                    "Content-Type: application/json\r\n",
                                    r#"{"message":"daemon error"}"#.to_owned(),
                                )
                            } else {
                                let mut listed = serde_json::json!([
                                    {
                                        "Id": "earner-proxied-1",
                                        "Names": ["/cashpilot-honeygain-p7"],
                                        "State": "running",
                                        "Labels": {
                                            "cashpilot.managed": "true",
                                            "cashpilot.runtime": "existing-docker",
                                            "cashpilot.service": "honeygain",
                                            "cashpilot.proxy": "7"
                                        }
                                    },
                                    {
                                        "Id": "tunnel-id-7",
                                        "Names": ["/cashpilot-tunnel-honeygain-p7"],
                                        "State": "running",
                                        "Labels": {
                                            "cashpilot.managed": "true",
                                            "cashpilot.runtime": "existing-docker",
                                            "cashpilot.service": "honeygain",
                                            "cashpilot.proxy": "7",
                                            "cashpilot.role": "tunnel"
                                        }
                                    }
                                ]);
                                if st.lock().unwrap().direct {
                                    listed.as_array_mut().unwrap().push(serde_json::json!({
                                        "Id": "earner-direct",
                                        "Names": ["/cashpilot-honeygain"],
                                        "State": "running",
                                        "Labels": {
                                            "cashpilot.managed": "true",
                                            "cashpilot.runtime": "existing-docker",
                                            "cashpilot.service": "honeygain"
                                        }
                                    }));
                                }
                                (
                                    "200 OK",
                                    "Content-Type: application/json\r\n",
                                    listed.to_string(),
                                )
                            }
                        }
                        ("GET", "/containers/tunnel-id-7/stats") => {
                            let (rx, tx) = {
                                let g = st.lock().unwrap();
                                if let Some(cancel) = &g.cancel_on_stats {
                                    cancel.cancel();
                                }
                                (g.tunnel_rx, g.tunnel_tx)
                            };
                            (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                serde_json::json!({
                                    "networks": {
                                        "lo": { "rx_bytes": 9999, "tx_bytes": 9999 },
                                        "eth0": { "rx_bytes": rx, "tx_bytes": tx }
                                    }
                                })
                                .to_string(),
                            )
                        }
                        _ => (
                            "404 Not Found",
                            "Content-Type: application/json\r\n",
                            r#"{"message":"not found"}"#.to_owned(),
                        ),
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\n{extra_headers}Content-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                        body.len()
                    );
                    if stream.write_all(resp.as_bytes()).await.is_err() {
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

/// The live DockerEngine as the runtime of a DesktopApp.
fn app_on(engine: &Arc<DockerEngine>, dir: &std::path::Path) -> Arc<DesktopApp> {
    let engines = Engines {
        runtime: Arc::clone(engine) as Arc<dyn cashpilot_desktop_app::ContainerRuntime>,
        lan_fence: Arc::new(UnavailableLanFence),
        keychain: Arc::new(FakeKeychain::default()),
        registrar: Arc::new(UnavailableServiceRegistrar),
        firewall: Arc::new(UnavailableFirewall),
        pairing: Arc::new(UnavailablePairingEnroller),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(NoopSchedulerProvider),
        upstream: Arc::new(NoopUpstreamProvider),
    };
    let app = DesktopApp::new(engines, Arc::new(NoopEventSink));
    app.startup(StartupOptions::new(dir)).unwrap();
    Arc::new(app)
}

/// The stall check can tell a direct copy from one that runs through a proxy.
#[tokio::test]
async fn the_stall_hook_gets_the_proxy_of_each_copy() {
    let (engine, state, handle) = start_mock_docker().await;
    state.lock().unwrap().direct = true;
    let dir = tempfile::tempdir().unwrap();
    let app = app_on(&engine, dir.path());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_by_hook = Arc::clone(&seen);
    let hook: StallHook = Arc::new(move |infos, _| {
        seen_by_hook.lock().unwrap().extend_from_slice(infos);
    });
    let extra = docker_proxied_units_reader(Arc::clone(&engine));
    let cancel = CancellationToken::new();
    sample_usage_once(&app, Some(&extra), Some(&hook), cancel, 1_760_000_400.0).await;
    let seen = seen.lock().unwrap();
    let copies: Vec<(&str, i64)> = seen.iter().map(|c| (c.name.as_str(), c.proxy_id)).collect();
    assert_eq!(
        copies,
        [("cashpilot-honeygain", 0), ("cashpilot-honeygain-p7", 7)]
    );
    // It stays inside the app.
    let sent = serde_json::to_value(&seen[1]).unwrap();
    assert!(sent.get("proxyId").is_none() && sent.get("proxy_id").is_none());
    handle.abort();
}

#[tokio::test]
async fn docker_proxied_units_reads_tunnel_stats_and_folds_into_usage() {
    let (engine, state, handle) = start_mock_docker().await;
    let cancel = CancellationToken::new();

    let units = read_proxied_units(&engine, cancel.clone()).await.unwrap();
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].slug, "honeygain");
    assert_eq!(units[0].name, "cashpilot-honeygain-p7");
    assert_eq!(units[0].container_id, "tunnel-id-7");
    assert_eq!(units[0].net_rx_bytes, Some(120_000));
    assert_eq!(units[0].net_tx_bytes, Some(45_000));
    assert!(!units[0].cpu_known);
    assert!(!units[0].memory_known);

    let dir = tempfile::tempdir().unwrap();
    let app = app_on(&engine, dir.path());

    let extra = docker_proxied_units_reader(Arc::clone(&engine));
    let t0 = 1_760_000_400.0;
    sample_usage_once(&app, Some(&extra), None, cancel.clone(), t0).await;
    {
        let mut g = state.lock().unwrap();
        g.tunnel_rx = 180_000;
        g.tunnel_tx = 65_000;
    }
    sample_usage_once(&app, Some(&extra), None, cancel.clone(), t0 + 300.0).await;

    let view = get_usage_at(&app, 7, "cashpilot-honeygain-p7", (t0 + 300.0) as i64).unwrap();
    assert_eq!(view.containers.len(), 1);
    assert_eq!(view.containers[0].name, "cashpilot-honeygain-p7");
    let total_rx: i64 = view.rx_bytes.iter().flatten().sum();
    let total_tx: i64 = view.tx_bytes.iter().flatten().sum();
    assert_eq!(total_rx, 60_000);
    assert_eq!(total_tx, 20_000);

    // Fail-closed: if Docker listing fails, read_proxied_units returns Err.
    state.lock().unwrap().fail_list = true;
    assert!(read_proxied_units(&engine, cancel).await.is_err());

    handle.abort();
}

/// A reading that is cancelled during its last request is not a reading.
#[tokio::test]
async fn a_cancelled_last_read_is_an_error() {
    let (engine, state, handle) = start_mock_docker().await;
    let cancel = CancellationToken::new();
    state.lock().unwrap().cancel_on_stats = Some(cancel.clone());
    let answer = read_proxied_units(&engine, cancel).await;
    assert_eq!(answer.map(|units| units.len()), Err("cancelled".to_owned()));
    let requests = state.lock().unwrap().requests.clone();
    assert!(requests.contains(&"GET /containers/tunnel-id-7/stats".to_owned()));
    handle.abort();
}

#[tokio::test]
async fn d02_finding9_excludes_staged_next_tunnels_in_both_orders_and_emits_tunnel_only_copy() {
    for staged_last in [true, false] {
        let live_tunnel = serde_json::json!({
            "Id": "tunnel-live-7",
            "Names": ["/cashpilot-tunnel-honeygain-p7"],
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.runtime": "existing-docker",
                "cashpilot.service": "honeygain",
                "cashpilot.proxy": "7",
                "cashpilot.role": "tunnel"
            }
        });
        let staged_tunnel = serde_json::json!({
            "Id": "tunnel-staged-7",
            "Names": ["/cashpilot-tunnel-honeygain-p7-next"],
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.runtime": "existing-docker",
                "cashpilot.service": "honeygain",
                "cashpilot.proxy": "7",
                "cashpilot.role": "tunnel"
            }
        });
        let earner = serde_json::json!({
            "Id": "earner-7",
            "Names": ["/cashpilot-honeygain-p7"],
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.runtime": "existing-docker",
                "cashpilot.service": "honeygain",
                "cashpilot.proxy": "7"
            }
        });
        let orphan_tunnel = serde_json::json!({
            "Id": "tunnel-only-9",
            "Names": ["/cashpilot-tunnel-earnapp-p9"],
            "State": "running",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.runtime": "existing-docker",
                "cashpilot.service": "earnapp",
                "cashpilot.proxy": "9",
                "cashpilot.role": "tunnel"
            }
        });

        let list_payload = if staged_last {
            serde_json::json!([earner, live_tunnel, staged_tunnel, orphan_tunnel]).to_string()
        } else {
            serde_json::json!([staged_tunnel, live_tunnel, earner, orphan_tunnel]).to_string()
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let lp = list_payload.clone();
                tokio::spawn(async move {
                    while let Some((method, target)) = read_full_http_request(&mut stream).await {
                        let path_only = target.split('?').next().unwrap_or(&target);
                        let stripped = path_only.strip_prefix("/v1.45").unwrap_or(path_only);
                        let (status, extra_headers, body) = match (method.as_str(), stripped) {
                            ("GET", "/_ping") => {
                                ("200 OK", "API-Version: 1.45\r\n", "OK".to_owned())
                            }
                            ("GET", "/info") => (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                r#"{"ID":"MOCK-USAGE-9"}"#.to_owned(),
                            ),
                            ("GET", "/containers/json") => {
                                ("200 OK", "Content-Type: application/json\r\n", lp.clone())
                            }
                            ("GET", "/containers/tunnel-live-7/stats") => (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                r#"{"networks":{"eth0":{"rx_bytes":5000,"tx_bytes":1000}}}"#
                                    .to_owned(),
                            ),
                            ("GET", "/containers/tunnel-staged-7/stats") => (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                r#"{"networks":{"eth0":{"rx_bytes":999999,"tx_bytes":999999}}}"#
                                    .to_owned(),
                            ),
                            ("GET", "/containers/tunnel-only-9/stats") => (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                r#"{"networks":{"eth0":{"rx_bytes":777,"tx_bytes":333}}}"#
                                    .to_owned(),
                            ),
                            _ => (
                                "404 Not Found",
                                "Content-Type: application/json\r\n",
                                "{}".to_owned(),
                            ),
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\n{extra_headers}Content-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                            body.len()
                        );
                        if stream.write_all(resp.as_bytes()).await.is_err() {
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
        let engine = DockerEngine::with_endpoint(endpoint, ResolveEnv::default());
        let units = read_proxied_units(&engine, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(units.len(), 2, "staged_last={staged_last}: {units:?}");

        let hg = units.iter().find(|u| u.slug == "honeygain").unwrap();
        assert_eq!(hg.container_id, "tunnel-live-7");
        assert_eq!(hg.net_rx_bytes, Some(5000));
        assert_eq!(hg.net_tx_bytes, Some(1000));

        let ea = units.iter().find(|u| u.slug == "earnapp").unwrap();
        assert_eq!(ea.name, "cashpilot-earnapp-p9");
        assert_eq!(ea.status, "missing");
        assert_eq!(ea.container_id, "tunnel-only-9");
        assert_eq!(ea.net_rx_bytes, Some(777));
        assert_eq!(ea.net_tx_bytes, Some(333));

        srv.abort();
    }
}

/// A Docker that takes the connection and never answers keeps no reading for longer than the app
/// wants it: the background helper has to give way to the window at once.
#[tokio::test]
async fn a_docker_that_hangs_does_not_hold_up_the_end_of_a_reading() {
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let (tell, mut connected) = tokio::sync::mpsc::unbounded_channel();
    let handle = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            open.push(stream);
            let _ = tell.send(());
        }
    });
    let endpoint = ResolvedEndpoint {
        given: format!("tcp://127.0.0.1:{port}"),
        target: EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port,
            base_path: String::new(),
            tls: None,
        },
        context: String::new(),
        api_version: String::new(),
        named: true,
    };
    let engine = Arc::new(DockerEngine::with_endpoint(endpoint, ResolveEnv::default()));
    for what in ["the list", "the readings", "the copies behind a proxy"] {
        let (engine, cancel) = (Arc::clone(&engine), CancellationToken::new());
        let stop = cancel.clone();
        let read = tokio::spawn(async move {
            use cashpilot_desktop_app::ContainerRuntime;
            match what {
                "the list" => engine.list(stop).await.is_err(),
                "the readings" => engine.stats(stop).await.is_err(),
                _ => read_proxied_units(&engine, stop).await.is_err(),
            }
        });
        connected.recv().await.unwrap();
        cancel.cancel();
        let ended = tokio::time::timeout(std::time::Duration::from_secs(2), read).await;
        assert!(ended.expect(what).unwrap(), "{what}");
    }
    handle.abort();
}
