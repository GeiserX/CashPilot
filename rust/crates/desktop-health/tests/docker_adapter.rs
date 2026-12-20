//! Live Docker & Catalog adapter integration tests for `desktop-health` (D10).

use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::SlugLocker;
use cashpilot_desktop_health::{
    CatalogServiceLookup, CopyRestarter, CopyWindowReader, DockerHealthAdapter, LogReader,
    Restarter, RunLogReader, ServiceLookup, WindowReader,
};
use cashpilot_docker_engine::{DockerEngine, EndpointTarget, ResolveEnv, ResolvedEndpoint};
use regex::Regex;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct MockHealthDocker {
    state_status: String,
    started_at: String,
    finished_at: String,
    last_logs_query: String,
    restarted: Vec<String>,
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

async fn start_mock_docker() -> (
    Arc<DockerEngine>,
    Arc<Mutex<MockHealthDocker>>,
    tokio::task::JoinHandle<()>,
) {
    let state = Arc::new(Mutex::new(MockHealthDocker {
        state_status: "running".to_owned(),
        started_at: "2026-12-20T18:00:00Z".to_owned(),
        finished_at: "2026-12-20T17:59:55Z".to_owned(),
        last_logs_query: String::new(),
        restarted: Vec::new(),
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
                    let (path_only, query) = target.split_once('?').unwrap_or((&target, ""));
                    let stripped = path_only.strip_prefix("/v1.45").unwrap_or(path_only);

                    let (status, extra_headers, body): (&str, &str, Vec<u8>) = match (
                        method.as_str(),
                        stripped,
                    ) {
                        ("GET", "/_ping") => ("200 OK", "API-Version: 1.45\r\n", b"OK".to_vec()),
                        ("GET", "/info") => (
                            "200 OK",
                            "Content-Type: application/json\r\n",
                            br#"{"ID":"MOCK-HEALTH-1"}"#.to_vec(),
                        ),
                        ("GET", p) if p.starts_with("/containers/") && p.ends_with("/json") => {
                            let g = st.lock().unwrap();
                            (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                serde_json::json!({
                                    "Config": {
                                        "Labels": {
                                            "cashpilot.managed": "true",
                                            "cashpilot.runtime": "existing-docker",
                                            "cashpilot.service": "proxybase"
                                        }
                                    },
                                    "State": {
                                        "Status": g.state_status,
                                        "StartedAt": g.started_at,
                                        "FinishedAt": g.finished_at
                                    }
                                })
                                .to_string()
                                .into_bytes(),
                            )
                        }
                        ("GET", p) if p.starts_with("/containers/") && p.ends_with("/logs") => {
                            st.lock().unwrap().last_logs_query = query.to_owned();
                            let logs = docker_mux_frame(
                                    1,
                                    b"2026-12-20T18:00:01Z ok line\n2026-12-20T18:00:02Z relay dead 1\n2026-12-20T18:00:03Z relay dead 2\n2026-12-20T18:00:04Z relay dead 3\n",
                                );
                            ("200 OK", "Content-Type: application/octet-stream\r\n", logs)
                        }
                        ("POST", p) if p.starts_with("/containers/") && p.ends_with("/restart") => {
                            let name = p
                                .trim_start_matches("/containers/")
                                .trim_end_matches("/restart");
                            st.lock().unwrap().restarted.push(name.to_owned());
                            ("204 No Content", "", Vec::new())
                        }
                        _ => (
                            "404 Not Found",
                            "Content-Type: application/json\r\n",
                            br#"{"message":"not found"}"#.to_vec(),
                        ),
                    };

                    let header = format!(
                        "HTTP/1.1 {status}\r\n{extra_headers}Content-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        body.len()
                    );
                    if stream.write_all(header.as_bytes()).await.is_err()
                        || stream.write_all(&body).await.is_err()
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

    // Load the real CashPilot catalog (proxybase declares windowed restart health_signals).
    let services_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let catalog = Arc::new(Catalog::load(&services_dir).unwrap());

    let lookup = CatalogServiceLookup::new(Arc::clone(&catalog));
    let sigs = lookup.signals("proxybase").unwrap();
    assert!(!sigs.is_empty());

    // Clock = 2026-12-20T18:01:00Z (1 minute after StartedAt -> running < 2 min -> uses until=StartedAt).
    let t_one_min_up = UNIX_EPOCH + Duration::from_secs(1_797_789_660);
    let adapter = DockerHealthAdapter::new(
        Arc::clone(&engine),
        Arc::new(SlugLocker::new()),
        Some(Arc::clone(&catalog)),
        None,
    )
    .with_clock(Arc::new(move || t_one_min_up));

    // 1. LogReader
    let tail = adapter.logs("proxybase", 20, cancel.clone()).await.unwrap();
    assert!(tail.contains("relay dead 3"));

    // 2. RunLogReader (running < 2 min -> until=StartedAt)
    let last_run = adapter
        .last_run_logs("proxybase", 20, cancel.clone())
        .await
        .unwrap();
    assert!(last_run.contains("relay dead"));
    assert!(state.lock().unwrap().last_logs_query.contains("until="));

    // Running >= 2 min -> returns "" (nothing to judge)
    let t_five_min_up = t_one_min_up + Duration::from_secs(300);
    let adapter_proven = DockerHealthAdapter::new(
        Arc::clone(&engine),
        Arc::new(SlugLocker::new()),
        Some(Arc::clone(&catalog)),
        None,
    )
    .with_clock(Arc::new(move || t_five_min_up));
    assert_eq!(
        adapter_proven
            .last_run_logs("proxybase", 20, cancel.clone())
            .await
            .unwrap(),
        ""
    );

    // 3. WindowReader (filters and keeps newest `lines` matches + signal_vars)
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
    let _vars = WindowReader::signal_vars(&adapter, "proxybase");

    // 4. Restarter (restarts primary copy, skips if owner stopped at/after listed_at)
    let listed_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_789_600);
    adapter
        .restart_stuck("proxybase", listed_at, "stuck", cancel.clone())
        .await
        .unwrap();
    assert_eq!(state.lock().unwrap().restarted, vec!["cashpilot-proxybase"]);

    adapter.note_owner_stop("proxybase", 1, 0, listed_at + Duration::from_secs(5));
    adapter
        .restart_stuck("proxybase", listed_at, "stuck", cancel.clone())
        .await
        .unwrap();
    // Still only 1 restart because owner stopped after listed_at!
    assert_eq!(state.lock().unwrap().restarted.len(), 1);

    // 5. CopyWindowReader + 6. CopyRestarter (instance 2 and proxied copy 7)
    let copy_logs = adapter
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
    assert_eq!(copy_logs.lines().count(), 1);
    assert!(copy_logs.contains("relay dead 3"));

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
            "cashpilot-proxybase",
            "cashpilot-proxybase-2",
            "cashpilot-proxybase-p7",
        ]
    );

    handle.abort();
}
