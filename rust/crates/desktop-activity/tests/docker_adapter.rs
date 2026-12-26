//! Live Docker adapter integration tests for `desktop-activity` (D09).

use cashpilot_desktop_activity::{
    ActivityEngine, ActivityRunner, Deltas, DockerActivityEngine, HELPER_IMAGE, ProbeSpec,
    should_sweep,
};
use cashpilot_docker_engine::{DockerEngine, EndpointTarget, ResolveEnv, ResolvedEndpoint};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct MockDockerState {
    image_present: bool,
    /// The pull says it failed, and goes on sending progress.
    pull_fails_endlessly: bool,
    wait_status: i64,
    fail_remove: bool,
    refuse_create: bool,
    removed_ids: Vec<String>,
    created_bodies: Vec<serde_json::Value>,
    probe_stdout: Vec<u8>,
    /// List an earner that is gone when it is looked at.
    second_earner: bool,
    /// A container, and how looking at it is answered instead.
    inspect_answer: Option<(&'static str, &'static str, &'static str)>,
}

fn docker_mux_frame(stream_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.push(stream_type);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

async fn read_full_http_request(
    stream: &mut tokio::net::TcpStream,
) -> Option<(String, String, Vec<u8>)> {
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
    let target = parts.next()?.to_owned();
    let body = buf[header_end..header_end + content_len].to_vec();
    Some((method, target, body))
}

async fn start_mock_docker() -> (
    Arc<DockerEngine>,
    Arc<Mutex<MockDockerState>>,
    tokio::task::JoinHandle<()>,
) {
    let sample_probe_json = serde_json::json!({
        "v": 1,
        "netns": "net:[4026532999]",
        "classified": true,
        "attribution": "netns",
        "reason": "",
        "snmp_end": {
            "tcp": {
                "ActiveOpens": 10,
                "PassiveOpens": 0,
                "AttemptFails": 1,
                "EstabResets": 0,
                "CurrEstab": 2
            },
            "udp": {
                "InDatagrams": 2,
                "OutDatagrams": 3
            }
        },
        "summary": {
            "est_max": 2,
            "syn_sent_max": 0,
            "udp_bound": 1,
            "remotes_total": 1,
            "truncated": false,
            "listen_ports": [],
            "out": [
                ["tcp", "1.1.1.1", 443, "public", 5, {"est": 5}]
            ],
            "in": []
        }
    })
    .to_string();

    let mut muxed = docker_mux_frame(2, b"stderr noise must be ignored\n");
    muxed.extend_from_slice(&docker_mux_frame(1, sample_probe_json.as_bytes()));

    let state = Arc::new(Mutex::new(MockDockerState {
        image_present: false,
        pull_fails_endlessly: false,
        wait_status: 0,
        fail_remove: false,
        refuse_create: false,
        removed_ids: Vec::new(),
        created_bodies: Vec::new(),
        probe_stdout: muxed,
        second_earner: false,
        inspect_answer: None,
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
                while let Some((method, target, body)) = read_full_http_request(&mut stream).await {
                    let (path_only, query) = target.split_once('?').unwrap_or((&target, ""));
                    let stripped = path_only.strip_prefix("/v1.45").unwrap_or(path_only);
                    if stripped == "/images/create" && st.lock().unwrap().pull_fails_endlessly {
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n16\r\n{\"error\":\"disk full\"}\n\r\n")
                            .await;
                        while stream.write_all(b"3\r\n{}\n\r\n").await.is_ok() {
                            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                        }
                        break;
                    }

                    let instead = st.lock().unwrap().inspect_answer;
                    let (status, extra_headers, resp_body): (&str, &str, Vec<u8>) =
                        match (method.as_str(), stripped) {
                            ("GET", p)
                                if instead.is_some_and(|(id, ..)| {
                                    p == format!("/containers/{id}/json")
                                }) =>
                            {
                                let (_, status, body) = instead.unwrap();
                                (
                                    status,
                                    "Content-Type: application/json\r\n",
                                    body.as_bytes().to_vec(),
                                )
                            }
                            ("GET", "/_ping") => {
                                ("200 OK", "API-Version: 1.45\r\n", b"OK".to_vec())
                            }
                            ("GET", "/info") => (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                serde_json::json!({
                                    "ID": "MOCK-ACT-1",
                                    "Runtimes": {
                                        "runc": { "path": "/usr/bin/runc" },
                                        "runsc": { "path": "/usr/bin/runsc" }
                                    }
                                })
                                .to_string()
                                .into_bytes(),
                            ),
                            ("GET", "/containers/json") => {
                                if query.contains("cashpilot.probe") {
                                    (
                                        "200 OK",
                                        "Content-Type: application/json\r\n",
                                        serde_json::json!([
                                            {
                                                "Id": "stale-probe-1",
                                                "Names": ["/cashpilot-activity-probe-old"],
                                                "State": "exited",
                                                "Created": 1700000000,
                                                "Labels": {
                                                    "cashpilot.probe": "activity",
                                                    "cashpilot.probe.worker": "desktop-test"
                                                }
                                            },
                                            {
                                                "Id": "same-name-unrelated",
                                                "Names": ["/cashpilot-activity-probe-old"],
                                                "State": "exited",
                                                "Created": 1700000001,
                                                "Labels": {
                                                    "cashpilot.managed": "true",
                                                    "cashpilot.runtime": "existing-docker"
                                                }
                                            }
                                        ])
                                        .to_string()
                                        .into_bytes(),
                                    )
                                } else {
                                    let mut listed = serde_json::json!([
                                        {
                                            "Id": "earner-aaa111222333",
                                            "Names": ["/cashpilot-honeygain"],
                                            "State": "running",
                                            "Labels": {
                                                "cashpilot.managed": "true",
                                                "cashpilot.runtime": "existing-docker",
                                                "cashpilot.service": "honeygain"
                                            }
                                        }
                                    ]);
                                    if st.lock().unwrap().second_earner {
                                        let mut second = listed[0].clone();
                                        second["Id"] = "earner-bbb".into();
                                        listed.as_array_mut().unwrap().push(second);
                                    }
                                    (
                                        "200 OK",
                                        "Content-Type: application/json\r\n",
                                        listed.to_string().into_bytes(),
                                    )
                                }
                            }
                            ("GET", "/containers/earner-aaa111222333/json") => (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                serde_json::json!({
                                    "Id": "earner-aaa111222333",
                                    "Name": "/cashpilot-honeygain",
                                    "Config": {
                                        "Labels": {
                                            "cashpilot.managed": "true",
                                            "cashpilot.runtime": "existing-docker",
                                            "cashpilot.service": "honeygain"
                                        }
                                    },
                                    "HostConfig": {
                                        "NetworkMode": "bridge",
                                        "Runtime": "runc",
                                        "Dns": ["1.1.1.1"]
                                    },
                                    "NetworkSettings": {
                                        "Networks": {
                                            "bridge": {
                                                "NetworkID": "net-bridge-1",
                                                "Gateway": "172.17.0.1",
                                                "IPAddress": "172.17.0.2",
                                                "IPPrefixLen": 16
                                            }
                                        }
                                    }
                                })
                                .to_string()
                                .into_bytes(),
                            ),
                            ("GET", "/containers/stale-probe-1/json") => (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                serde_json::json!({
                                    "Id": "stale-probe-1",
                                    "Name": "/cashpilot-activity-probe-old",
                                    "State": { "FinishedAt": "2026-12-01T00:00:00Z" }
                                })
                                .to_string()
                                .into_bytes(),
                            ),
                            ("GET", "/containers/same-name-unrelated/json") => (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                serde_json::json!({
                                    "Id": "same-name-unrelated",
                                    "Name": "/cashpilot-activity-probe-old",
                                    "Config": { "Labels": {
                                        "cashpilot.managed": "true",
                                        "cashpilot.runtime": "existing-docker"
                                    } }
                                })
                                .to_string()
                                .into_bytes(),
                            ),
                            ("GET", "/containers/cashpilot-activity-probe-unrelated/json") => (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                serde_json::json!({
                                    "Id": "same-name-unrelated",
                                    "Name": "/cashpilot-activity-probe-unrelated",
                                    "Config": { "Labels": {
                                        "cashpilot.managed": "true",
                                        "cashpilot.runtime": "existing-docker"
                                    } }
                                })
                                .to_string()
                                .into_bytes(),
                            ),
                            ("GET", "/networks/net-bridge-1") => (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                serde_json::json!({
                                    "Driver": "bridge",
                                    "Containers": {
                                        "earner-aaa111222333": {
                                            "Name": "cashpilot-honeygain",
                                            "IPv4Address": "172.17.0.2/16",
                                            "IPv6Address": ""
                                        }
                                    }
                                })
                                .to_string()
                                .into_bytes(),
                            ),
                            ("GET", p) if p.starts_with("/images/") && p.ends_with("/json") => {
                                if st.lock().unwrap().image_present {
                                    (
                                        "200 OK",
                                        "Content-Type: application/json\r\n",
                                        b"{}".to_vec(),
                                    )
                                } else {
                                    (
                                        "404 Not Found",
                                        "Content-Type: application/json\r\n",
                                        br#"{"message":"no such image"}"#.to_vec(),
                                    )
                                }
                            }
                            ("POST", "/images/create") => {
                                st.lock().unwrap().image_present = true;
                                (
                                    "200 OK",
                                    "Content-Type: application/json\r\n",
                                    br#"{"status":"Downloaded newer image"}"#.to_vec(),
                                )
                            }
                            ("POST", "/containers/create") if st.lock().unwrap().refuse_create => (
                                "400 Bad Request",
                                "Content-Type: application/json\r\n",
                                br#"{"message":"invalid mount"}"#.to_vec(),
                            ),
                            ("POST", "/containers/create") => {
                                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) {
                                    st.lock().unwrap().created_bodies.push(v);
                                }
                                (
                                    "201 Created",
                                    "Content-Type: application/json\r\n",
                                    br#"{"Id":"probe-cid-1"}"#.to_vec(),
                                )
                            }
                            ("POST", "/containers/probe-cid-1/start") => {
                                ("204 No Content", "", Vec::new())
                            }
                            ("POST", "/containers/probe-cid-1/wait") => {
                                let code = st.lock().unwrap().wait_status;
                                (
                                    "200 OK",
                                    "Content-Type: application/json\r\n",
                                    serde_json::json!({"StatusCode": code})
                                        .to_string()
                                        .into_bytes(),
                                )
                            }
                            ("GET", "/containers/probe-cid-1/logs") => (
                                "200 OK",
                                "Content-Type: application/octet-stream\r\n",
                                st.lock().unwrap().probe_stdout.clone(),
                            ),
                            ("DELETE", p) if p.starts_with("/containers/") => {
                                let id = p.trim_start_matches("/containers/");
                                let mut g = st.lock().unwrap();
                                if g.fail_remove && id == "probe-cid-1" {
                                    (
                                        "500 Internal Server Error",
                                        "Content-Type: application/json\r\n",
                                        br#"{"message":"remove refused"}"#.to_vec(),
                                    )
                                } else {
                                    g.removed_ids.push(id.to_owned());
                                    ("204 No Content", "", Vec::new())
                                }
                            }
                            _ => (
                                "404 Not Found",
                                "Content-Type: application/json\r\n",
                                br#"{"message":"not found"}"#.to_vec(),
                            ),
                        };

                    let header = format!(
                        "HTTP/1.1 {status}\r\n{extra_headers}Content-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        resp_body.len()
                    );
                    if stream.write_all(header.as_bytes()).await.is_err()
                        || stream.write_all(&resp_body).await.is_err()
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

/// An earner that is gone is no earner. One that Docker lists and fails to
/// describe is not "no earners", and it does not hide the ones that can be read.
#[tokio::test]
async fn earners_that_cannot_be_read_are_not_an_empty_success() {
    let (docker, state, handle) = start_mock_docker().await;
    let engine = DockerActivityEngine::new(docker);
    let count = async || {
        let earners = engine.earners(CancellationToken::new()).await;
        earners.map(|found| found.len())
    };
    let answer = |id, status, body| state.lock().unwrap().inspect_answer = Some((id, status, body));
    let first = "earner-aaa111222333";

    answer(first, "404 Not Found", "{}");
    assert_eq!(count().await, Ok(0));
    answer(first, "500 Internal Server Error", "{}");
    let error = count().await.unwrap_err();
    assert!(error.contains("500"), "{error}");
    answer(first, "200 OK", "not json");
    assert!(count().await.is_err());

    state.lock().unwrap().second_earner = true;
    for status in ["500 Internal Server Error", "404 Not Found"] {
        answer("earner-bbb", status, "{}");
        assert_eq!(count().await, Ok(1), "{status}");
    }
    handle.abort();
}

/// The owner of a helper reads its log right after it ends. While Docker does
/// not say when that was, nobody else removes the helper.
#[tokio::test]
async fn a_helper_that_cannot_be_looked_at_is_left_to_its_owner() {
    let (docker, state, handle) = start_mock_docker().await;
    let engine = DockerActivityEngine::new(docker);
    let removes = async |worker: &str| {
        let probes = engine.probes(CancellationToken::new()).await.unwrap();
        let stale = probes.iter().find(|p| p.id == "stale-probe-1");
        stale.map(|p| should_sweep(p, worker, SystemTime::now()))
    };
    assert_eq!(removes("another").await, Some(true), "it ended long ago");

    let answer = |status| {
        state.lock().unwrap().inspect_answer = Some(("stale-probe-1", status, "{}"));
    };
    answer("500 Internal Server Error");
    assert_eq!(removes("another").await, Some(false));
    assert_eq!(removes("desktop-test").await, Some(true), "its own");
    answer("404 Not Found");
    assert_eq!(removes("another").await, None, "already gone");
    handle.abort();
}

#[tokio::test]
async fn docker_activity_engine_runs_full_round_and_sweeps_stale_probes() {
    let (docker, state, handle) = start_mock_docker().await;
    let engine = Arc::new(DockerActivityEngine::new(docker));
    let cancel = CancellationToken::new();

    // Direct method checks
    let rts = engine.runtimes(cancel.clone()).await;
    assert_eq!(rts["runc"].path, "/usr/bin/runc");
    assert_eq!(rts["runsc"].path, "/usr/bin/runsc");

    let earners_set: BTreeSet<String> = ["cashpilot-honeygain".to_owned()].into_iter().collect();
    let net = engine
        .network("net-bridge-1", &earners_set, cancel.clone())
        .await;
    assert_eq!(net.driver, "bridge");
    assert_eq!(net.earner_ips, vec!["172.17.0.2"]);

    // Full ActivityRunner round end-to-end over mock Docker daemon
    let runner = ActivityRunner::new(
        engine.clone(),
        "desktop-test".to_owned(),
        Arc::new(Deltas::new()),
    );
    let window = runner.round(cancel.clone(), 1_760_000_300).await.unwrap();
    assert_eq!(window.worker_status, "ok");
    assert!(window.leftover_probes.is_empty());
    assert_eq!(window.samples.len(), 1);
    assert_eq!(window.samples[0].container, "cashpilot-honeygain");
    assert_eq!(window.samples[0].status, "ok");
    assert_eq!(window.samples[0].out.len(), 1);
    assert_eq!(window.samples[0].out[0].ip, "1.1.1.1");

    // Verify hardened container config and cleanup
    {
        let st = state.lock().unwrap();
        assert!(st.removed_ids.iter().any(|id| id == "stale-probe-1"));
        assert!(!st.removed_ids.iter().any(|id| id == "same-name-unrelated"));
        assert!(st.removed_ids.iter().any(|id| id == "probe-cid-1"));
        assert_eq!(st.created_bodies.len(), 1);
        assert_eq!(st.created_bodies[0]["Image"], HELPER_IMAGE);
        // A running helper must not look like an earner to the passes that list them.
        assert_eq!(
            st.created_bodies[0]["Labels"],
            serde_json::json!({
                "cashpilot.probe": "activity",
                "cashpilot.probe.worker": "desktop-test"
            })
        );
        assert_eq!(st.created_bodies[0]["User"], "65534:65534");
        assert_eq!(st.created_bodies[0]["HostConfig"]["ReadonlyRootfs"], true);
        assert_eq!(st.created_bodies[0]["HostConfig"]["Privileged"], false);
    }

    // Non-zero exit and failed cleanup report exit_nonzero + leftover = true
    {
        let mut g = state.lock().unwrap();
        g.wait_status = 1;
        g.fail_remove = true;
    }
    let spec = ProbeSpec {
        name: "cashpilot-activity-probe-test".to_owned(),
        owner_id: "earner-aaa111222333".to_owned(),
        kind: "netns".to_owned(),
        worker: "desktop-test".to_owned(),
        context: Default::default(),
    };
    let (_out, leftover, err) = engine.run_probe(&spec, cancel).await;
    assert!(leftover);
    assert_eq!(err.unwrap().reason, "exit_nonzero");

    handle.abort();
}

#[tokio::test]
async fn d09_finding8_large_probe_stream_is_bounded_and_cleanup_reconnects() {
    let (docker, state, handle) = start_mock_docker().await;
    state.lock().unwrap().probe_stdout = docker_mux_frame(1, &vec![b'x'; (1 << 20) + 4096]);
    let engine = DockerActivityEngine::new(docker);
    let spec = ProbeSpec {
        name: "cashpilot-activity-probe-large-stream".to_owned(),
        owner_id: "earner-aaa111222333".to_owned(),
        kind: "netns".to_owned(),
        worker: "desktop-test".to_owned(),
        context: Default::default(),
    };
    let (out, leftover, error) = engine.run_probe(&spec, CancellationToken::new()).await;
    assert!(!leftover, "bounded early stop must reconnect and clean up");
    assert!(
        error.is_none(),
        "partial bounded stdout should remain decodable"
    );
    assert!(out.len() <= 1 << 20);
    assert!(
        state
            .lock()
            .unwrap()
            .removed_ids
            .iter()
            .any(|id| id == "probe-cid-1")
    );
    handle.abort();
}

#[tokio::test]
async fn d09_finding7_delayed_post_cancel_visibility_still_cleans_owned_probe() {
    use tokio::sync::Notify;

    let create_received = Arc::new(Notify::new());
    let create_received_srv = Arc::clone(&create_received);
    let cleanup_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let cleanup_seen_srv = Arc::clone(&cleanup_seen);
    let fail_cleanup = Arc::new(Mutex::new(true));
    let fail_cleanup_srv = Arc::clone(&fail_cleanup);
    let inspect_attempts = Arc::new(Mutex::new(0u8));
    let inspect_attempts_srv = Arc::clone(&inspect_attempts);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let notified = Arc::clone(&create_received_srv);
            let cleaned = Arc::clone(&cleanup_seen_srv);
            let fail_rm = Arc::clone(&fail_cleanup_srv);
            let attempts = Arc::clone(&inspect_attempts_srv);
            tokio::spawn(async move {
                while let Some((method, target, _body)) = read_full_http_request(&mut stream).await
                {
                    let (path_only, _q) = target.split_once('?').unwrap_or((&target, ""));
                    let stripped = path_only.strip_prefix("/v1.45").unwrap_or(path_only);
                    let (status, extra_headers, resp_body): (&str, &str, Vec<u8>) = match (
                        method.as_str(),
                        stripped,
                    ) {
                        ("GET", "/_ping") => ("200 OK", "API-Version: 1.45\r\n", b"OK".to_vec()),
                        ("GET", "/info") => (
                            "200 OK",
                            "Content-Type: application/json\r\n",
                            br#"{"ID":"MOCK-ACT-CANCEL"}"#.to_vec(),
                        ),
                        ("GET", p) if p.starts_with("/containers/") && p.ends_with("/json") => {
                            let mut count = attempts.lock().unwrap();
                            *count += 1;
                            if *count <= 2 {
                                ("404 Not Found", "", Vec::new())
                            } else {
                                (
                                        "200 OK",
                                        "Content-Type: application/json\r\n",
                                        br#"{"Id":"probe-cid-old","Config":{"Labels":{"cashpilot.probe":"activity","cashpilot.probe.worker":"desktop-test"}}}"#.to_vec(),
                                    )
                            }
                        }
                        ("POST", "/containers/create") => {
                            // Daemon accepts create, notifies test, and holds response while caller cancels.
                            notified.notify_one();
                            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                            (
                                "201 Created",
                                "Content-Type: application/json\r\n",
                                br#"{"Id":"probe-cid-late"}"#.to_vec(),
                            )
                        }
                        ("DELETE", p) if p.starts_with("/containers/") => {
                            let id = p.trim_start_matches("/containers/").to_owned();
                            cleaned.lock().unwrap().push(id);
                            if *fail_rm.lock().unwrap() {
                                (
                                    "500 Internal Server Error",
                                    "Content-Type: application/json\r\n",
                                    br#"{"message":"remove failed"}"#.to_vec(),
                                )
                            } else {
                                ("204 No Content", "", Vec::new())
                            }
                        }
                        _ => ("404 Not Found", "", Vec::new()),
                    };
                    let header = format!(
                        "HTTP/1.1 {status}\r\n{extra_headers}Content-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        resp_body.len()
                    );
                    if stream.write_all(header.as_bytes()).await.is_err()
                        || stream.write_all(&resp_body).await.is_err()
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
    let docker = Arc::new(DockerEngine::with_endpoint(endpoint, ResolveEnv::default()));
    let engine = DockerActivityEngine::new(docker);

    let spec = ProbeSpec {
        name: "cashpilot-activity-probe-cancel".to_owned(),
        owner_id: "earner-123".to_owned(),
        kind: "netns".to_owned(),
        worker: "desktop-test".to_owned(),
        context: Default::default(),
    };
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        create_received.notified().await;
        cancel_trigger.cancel();
    });

    let (_out, leftover, err) = engine.run_probe(&spec, cancel).await;
    assert_eq!(err.unwrap().reason, "run_error");
    // Cleanup MUST have been attempted for spec.name after cancel during create, and
    // failed cleanup MUST be reported as leftover = true!
    assert!(
        leftover,
        "failed cleanup after cancel-during-create must report leftover=true"
    );
    let seen = cleanup_seen.lock().unwrap();
    assert!(
        seen.iter()
            .filter(|n| n.as_str() == "probe-cid-old")
            .count()
            >= 1,
        "expected post-cancel cleanup DELETE call, got {seen:?}"
    );
    assert!(
        *inspect_attempts.lock().unwrap() >= 3,
        "expected delayed inspect visibility before cleanup"
    );

    handle.abort();
}

#[tokio::test]
async fn d09_finding7_pre_post_cancel_does_not_delete_or_report_leftover() {
    let (docker, state, handle) = start_mock_docker().await;
    let engine = DockerActivityEngine::new(docker);
    let spec = ProbeSpec {
        name: "cashpilot-activity-probe-pre-cancel".to_owned(),
        owner_id: "earner-aaa111222333".to_owned(),
        kind: "netns".to_owned(),
        worker: "desktop-test".to_owned(),
        context: Default::default(),
    };
    let cancel = CancellationToken::new();
    cancel.cancel();

    let (_out, leftover, err) = engine.run_probe(&spec, cancel).await;
    assert!(!leftover);
    assert_eq!(err.unwrap().reason, "run_error");
    assert!(state.lock().unwrap().removed_ids.is_empty());
    handle.abort();
}

#[tokio::test]
async fn d09_finding7_same_name_unrelated_container_is_never_deleted() {
    let (docker, state, handle) = start_mock_docker().await;
    let engine = DockerActivityEngine::new(docker);
    let spec = ProbeSpec {
        name: "cashpilot-activity-probe-unrelated".to_owned(),
        owner_id: "earner-aaa111222333".to_owned(),
        kind: "netns".to_owned(),
        worker: "desktop-test".to_owned(),
        context: Default::default(),
    };
    let cancel = CancellationToken::new();

    let (_out, leftover, err) = engine.run_probe(&spec, cancel).await;
    assert!(!leftover);
    assert!(
        err.is_none(),
        "probe should run after unrelated same-name inspect"
    );
    assert!(
        !state
            .lock()
            .unwrap()
            .removed_ids
            .iter()
            .any(|id| id == "same-name-unrelated")
    );
    handle.abort();
}

#[tokio::test]
async fn a_refused_create_leaves_nothing_behind() {
    let (docker, state, handle) = start_mock_docker().await;
    state.lock().unwrap().refuse_create = true;
    let engine = DockerActivityEngine::new(docker);
    let spec = ProbeSpec {
        name: "cashpilot-activity-probe-refused".to_owned(),
        owner_id: "earner-aaa111222333".to_owned(),
        kind: "netns".to_owned(),
        worker: "desktop-test".to_owned(),
        context: Default::default(),
    };
    let (_out, leftover, err) = engine.run_probe(&spec, CancellationToken::new()).await;
    assert_eq!(err.unwrap().reason, "run_error");
    assert!(!leftover, "Docker made no container, so none was left");
    assert!(state.lock().unwrap().removed_ids.is_empty());
    handle.abort();
}

const PROBE_ON_ANOTHER_ENGINE: &str = r#"{
    "Id": "probe-on-another-engine",
    "Config": { "Labels": {
        "cashpilot.probe": "activity",
        "cashpilot.probe.worker": "desktop-test"
    } }
}"#;

#[tokio::test]
async fn d09_finding7_different_daemon_reconnect_is_refused() {
    use tokio::sync::Notify;

    let create_received = Arc::new(Notify::new());
    let create_received_srv = Arc::clone(&create_received);
    let connection_count = Arc::new(AtomicUsize::new(0));
    let connection_count_srv = Arc::clone(&connection_count);
    let requests = Arc::new(Mutex::new(Vec::<(usize, String)>::new()));
    let requests_srv = Arc::clone(&requests);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let daemon = connection_count_srv.fetch_add(1, Ordering::SeqCst) + 1;
            let notified = Arc::clone(&create_received_srv);
            let requests = Arc::clone(&requests_srv);
            tokio::spawn(async move {
                while let Some((method, target, _body)) = read_full_http_request(&mut stream).await
                {
                    let (path_only, _) = target.split_once('?').unwrap_or((&target, ""));
                    let stripped = path_only.strip_prefix("/v1.45").unwrap_or(path_only);
                    requests
                        .lock()
                        .unwrap()
                        .push((daemon, format!("{method} {stripped}")));
                    let (status, extra, body): (&str, &str, Vec<u8>) =
                        match (method.as_str(), stripped) {
                            ("GET", "/_ping") => {
                                ("200 OK", "API-Version: 1.45\r\n", b"OK".to_vec())
                            }
                            ("GET", "/info") => (
                                "200 OK",
                                "Content-Type: application/json\r\n",
                                format!(r#"{{"ID":"MOCK-ACT-DAEMON-{daemon}"}}"#).into_bytes(),
                            ),
                            ("POST", "/containers/create") => {
                                notified.notify_one();
                                tokio::time::sleep(Duration::from_secs(5)).await;
                                (
                                    "201 Created",
                                    "Content-Type: application/json\r\n",
                                    br#"{"Id":"probe-cid-late"}"#.to_vec(),
                                )
                            }
                            // The other engine has a probe of that name too, so only its
                            // identity keeps it from being taken for ours.
                            ("GET", "/containers/cashpilot-activity-probe-daemon-change/json")
                                if daemon == 2 =>
                            {
                                (
                                    "200 OK",
                                    "Content-Type: application/json\r\n",
                                    PROBE_ON_ANOTHER_ENGINE.as_bytes().to_vec(),
                                )
                            }
                            ("DELETE", p) if p.starts_with("/containers/") => {
                                ("204 No Content", "", Vec::new())
                            }
                            _ => ("404 Not Found", "", Vec::new()),
                        };
                    let header = format!(
                        "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: keep-alive\r\n\r\n",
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
        context: "different-daemon".to_owned(),
        api_version: "1.45".to_owned(),
        named: true,
        given: format!("tcp://127.0.0.1:{}", addr.port()),
    };
    let engine = DockerActivityEngine::new(Arc::new(DockerEngine::with_endpoint(
        endpoint,
        ResolveEnv::default(),
    )));
    let spec = ProbeSpec {
        name: "cashpilot-activity-probe-daemon-change".to_owned(),
        owner_id: "earner-aaa111222333".to_owned(),
        kind: "netns".to_owned(),
        worker: "desktop-test".to_owned(),
        context: Default::default(),
    };
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        create_received.notified().await;
        trigger.cancel();
    });
    let (_out, leftover, error) = engine.run_probe(&spec, cancel).await;
    assert!(
        leftover,
        "a daemon identity change must leave cleanup unproven"
    );
    assert_eq!(error.unwrap().reason, "run_error");
    let requests = requests.lock().unwrap();
    let second: Vec<&str> = requests
        .iter()
        .filter(|(daemon, _)| *daemon == 2)
        .map(|(_, request)| request.as_str())
        .collect();
    assert!(second.contains(&"GET /info"), "it was asked who it is");
    assert!(
        second.iter().all(|r| !r.contains("/containers/")),
        "nothing on another engine is read or changed: {second:?}"
    );
    handle.abort();
}

/// A pull that failed ends at the record that says so, however much Docker still sends.
#[tokio::test]
async fn a_failed_pull_does_not_read_the_rest_of_its_progress() {
    let (docker, state, handle) = start_mock_docker().await;
    state.lock().unwrap().pull_fails_endlessly = true;
    let engine = DockerActivityEngine::new(docker);
    let pull = engine.ensure_image("helper:1", CancellationToken::new());
    let pulled = tokio::time::timeout(std::time::Duration::from_secs(30), pull).await;
    assert_eq!(pulled, Ok(Err("image_unavailable".to_owned())));
    handle.abort();
}

/// A Docker that takes the connection and never answers. Whatever is asked ends with the round, so
/// the background helper gives way to the window at once.
#[tokio::test]
async fn a_docker_that_hangs_does_not_hold_up_the_end_of_a_round() {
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
        target: EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port,
            base_path: String::new(),
            tls: None,
        },
        context: String::new(),
        api_version: String::new(),
        named: true,
        given: format!("tcp://127.0.0.1:{port}"),
    };
    let docker = DockerEngine::with_endpoint(endpoint, ResolveEnv::default());
    let engine = Arc::new(DockerActivityEngine::new(Arc::new(docker)));
    for what in 0..9 {
        let (engine, cancel) = (Arc::clone(&engine), CancellationToken::new());
        let stop = cancel.clone();
        let asked = tokio::spawn(async move {
            match what {
                0 => drop(engine.earners(stop).await),
                1 => drop(engine.inspect("id", stop).await),
                2 => drop(engine.runtimes(stop).await),
                3 => drop(engine.network("id", &BTreeSet::new(), stop).await),
                4 => drop(engine.probes(stop).await),
                5 => drop(engine.remove("id", stop).await),
                6 => drop(engine.ensure_image(HELPER_IMAGE, stop).await),
                7 => {
                    let deltas = Arc::new(Deltas::new());
                    let runner = ActivityRunner::new(engine, "desktop-test".to_owned(), deltas);
                    drop(runner.round(stop, 1_790_000_100).await);
                }
                _ => {
                    let spec = ProbeSpec {
                        name: "cashpilot-activity-probe-hangs".to_owned(),
                        owner_id: "earner-aaa111222333".to_owned(),
                        kind: "netns".to_owned(),
                        worker: "desktop-test".to_owned(),
                        context: Default::default(),
                    };
                    drop(engine.run_probe(&spec, stop).await);
                }
            }
        });
        connected.recv().await.unwrap();
        cancel.cancel();
        let ended = tokio::time::timeout(Duration::from_secs(2), asked).await;
        ended.unwrap_or_else(|_| panic!("{what} goes on")).unwrap();
    }
    handle.abort();
}
