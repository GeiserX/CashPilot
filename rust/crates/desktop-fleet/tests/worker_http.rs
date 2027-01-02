//! The lead's worker HTTP client and the LAN miner reader over real sockets.
//!
//! Expected texts are Go's own (`internal/workerapi/client.go:335-367`); expected
//! timeouts are Go's `DeployTimeout` (go_timeouts.json).

use cashpilot_desktop_fleet::{
    HEARTBEAT_MAX_REPLY, HeartbeatPayload, HttpUpstreamTransport, HttpWorkerCommandTransport,
    MinerProbe, MinerTarget, NetworkMinerProbe, RemoteDeploySpec, TransportError,
    UpstreamTransport, WorkerCommandTransport, deploy_timeout, miner_addr_allowed,
    other_process_serves, worker_api_identity,
};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// A private LAN address of this machine: the worker client refuses loopback, and the
/// miner reader reads only private addresses. `None` on a host without one (an
/// IPv6-only or loopback-only CI runner).
fn private_ipv4() -> Option<IpAddr> {
    if_addrs::get_if_addrs()
        .unwrap()
        .into_iter()
        .map(|i| i.ip())
        .find(|ip| ip.is_ipv4() && !ip.is_loopback() && miner_addr_allowed(*ip))
}

/// [`private_ipv4`] for the socket helpers; every test that reaches one starts with
/// [`need_lan!`].
fn lan_ip() -> IpAddr {
    private_ipv4().expect("need_lan! guards every socket test")
}

/// Skip a socket test, with the reason, on a host without a private IPv4 address.
macro_rules! need_lan {
    () => {
        if private_ipv4().is_none() {
            eprintln!("this host has no private IPv4 address on any interface (IPv6-only or loopback-only); skipped");
            return;
        }
    };
}

/// Read one HTTP request (headers and a Content-Length body).
async fn read_request(sock: &mut tokio::net::TcpStream) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = sock.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map_or(0, |v| v.trim().parse::<usize>().unwrap());
            if buf.len() >= end + 4 + len {
                return;
            }
        }
    }
}

/// Serve one HTTP answer after `delay`.
async fn serve_once(status: &'static str, body: Vec<u8>, delay: Duration) -> SocketAddr {
    let listener = TcpListener::bind((lan_ip(), 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        read_request(&mut sock).await;
        tokio::time::sleep(delay).await;
        let head = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock.write_all(&body).await;
    });
    addr
}

fn deployed() -> Vec<u8> {
    br#"{"status":"deployed","container_id":"abc123","kept_mounts":[]}"#.to_vec()
}

/// M-D: a deploy that takes 31 s finishes, because the call gets Go's
/// `DeployTimeout(0)` = 210 s, not a client-wide 30 s.
#[tokio::test]
async fn md_deploy_gets_go_deploy_timeout() {
    need_lan!();
    let addr = serve_once("200 OK", deployed(), Duration::from_secs(31)).await;
    let t = HttpWorkerCommandTransport::new().unwrap();
    let r = t
        .deploy(
            &format!("http://{addr}"),
            "k",
            "svc",
            &RemoteDeploySpec::default(),
            false,
            deploy_timeout(0),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(r.unwrap().container_id, "abc123");
}

/// M-D: a deploy that runs past its timeout is "outcome unknown", never "could not
/// reach" (Go `transportError` + `Deploy`'s prefix).
#[tokio::test]
async fn md_deploy_timeout_is_outcome_unknown() {
    need_lan!();
    let addr = serve_once("200 OK", deployed(), Duration::from_secs(5)).await;
    let t = HttpWorkerCommandTransport::new().unwrap();
    let err = t
        .deploy(
            &format!("http://{addr}"),
            "k",
            "svc",
            &RemoteDeploySpec::default(),
            true,
            Duration::from_secs(1),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(err.unknown);
    assert_eq!(err.status, 504);
    assert_eq!(
        err.message,
        "The worker deploy outcome is unknown. The worker did not answer within 1 s. It may still be working on it; check the worker."
    );
}

/// m-c: a 2 MiB success reply is not a reply this app trusts (Go `do` reads at most
/// 1 MiB + 1 byte, then `unknownDeployReply`).
#[tokio::test]
async fn mc_oversized_deploy_reply_is_outcome_unknown() {
    need_lan!();
    let mut body = b"{\"status\":\"deployed\",\"container_id\":\"abc\",\"pad\":\"".to_vec();
    body.extend(std::iter::repeat_n(b'x', 2 << 20));
    body.extend_from_slice(b"\"}");
    let addr = serve_once("200 OK", body, Duration::ZERO).await;
    let t = HttpWorkerCommandTransport::new().unwrap();
    let err = t
        .deploy(
            &format!("http://{addr}"),
            "k",
            "svc",
            &RemoteDeploySpec::default(),
            true,
            Duration::from_secs(10),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(err.unknown);
    assert_eq!(
        err.message,
        "The worker deploy outcome is unknown. CashPilot Club did not get a complete success reply. Check the worker before trying again."
    );
}

/// m-c: a peer that streams a reply without end is cut at the cap at once (Go
/// `io.LimitReader(body, maxReplyBytes+1)`, `client.go:298-305`), not buffered until
/// the call's timeout.
#[tokio::test]
async fn mc_endless_reply_stops_at_the_cap() {
    need_lan!();
    let listener = TcpListener::bind((lan_ip(), 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        read_request(&mut sock).await;
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{\"pad\":\"")
            .await;
        let chunk = vec![b'x'; 65536];
        while sock.write_all(&chunk).await.is_ok() {}
    });
    let t = HttpWorkerCommandTransport::new().unwrap();
    let started = Instant::now();
    let err = t
        .deploy(
            &format!("http://{addr}"),
            "k",
            "svc",
            &RemoteDeploySpec::default(),
            true,
            Duration::from_secs(30),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(err.unknown);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

/// A worker that says the whole request back does not show the user the key.
#[tokio::test]
async fn a_refusal_that_repeats_the_key_is_shown_without_it() {
    need_lan!();
    let body = br#"{"detail":"no access with Bearer a-long-worker-key"}"#.to_vec();
    let addr = serve_once("403 Forbidden", body, Duration::ZERO).await;
    let t = HttpWorkerCommandTransport::new().unwrap();
    let at = format!("http://{addr}");
    let cancel = CancellationToken::new();
    let asked = t.deploy_state(&at, "a-long-worker-key", "svc", cancel);
    let err = asked.await.unwrap_err();
    assert_eq!(err.message, "no access with Bearer ***");
}

/// The same for a value that the user typed for the deploy.
#[tokio::test]
async fn a_refusal_that_repeats_a_value_of_the_deploy_is_shown_without_it() {
    need_lan!();
    let body = br#"{"detail":"cannot start with a-typed-value"}"#.to_vec();
    let addr = serve_once("409 Conflict", body, Duration::ZERO).await;
    let t = HttpWorkerCommandTransport::new().unwrap();
    let mut spec = RemoteDeploySpec::default();
    let value = "a-typed-value".to_owned();
    spec.env.insert("NAME".to_owned(), value);
    let at = format!("http://{addr}");
    let (limit, cancel) = (Duration::from_secs(10), CancellationToken::new());
    let asked = t.deploy(&at, "a-long-worker-key", "svc", &spec, true, limit, cancel);
    let err = asked.await.unwrap_err();
    assert_eq!(err.message, "cannot start with ***");
}

/// m-h: a structured refusal keeps its code, text and the container the worker names
/// now (Go `refusal`, `client.go:409-445`); FastAPI's own 404 means an old worker.
#[tokio::test]
async fn mh_refusal_and_missing_endpoint_follow_go() {
    need_lan!();
    let current = "a".repeat(64);
    let body = format!(
        r#"{{"detail":{{"error":"deploy_target_changed","message":"the container changed","current_container":"{current}"}}}}"#
    );
    let addr = serve_once("409 Conflict", body.into_bytes(), Duration::ZERO).await;
    let t = HttpWorkerCommandTransport::new().unwrap();
    let err = t
        .deploy(
            &format!("http://{addr}"),
            "k",
            "svc",
            &RemoteDeploySpec::default(),
            true,
            Duration::from_secs(10),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "deploy_target_changed");
    assert_eq!(err.message, "the container changed");
    assert_eq!(err.current_container, current);
    assert!(!err.unknown);

    let addr = serve_once(
        "404 Not Found",
        br#"{"detail":"Not Found"}"#.to_vec(),
        Duration::ZERO,
    )
    .await;
    let state = t
        .deploy_state(
            &format!("http://{addr}"),
            "k",
            "svc",
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!state.checked, "an old worker cannot check: {state:?}");
}

/// A command answered with a redirect did not run: redirects are not followed, so the
/// worker never handled the remove, and the call must not report it done.
#[tokio::test]
async fn a_redirected_command_is_not_a_success() {
    need_lan!();
    let addr = serve_once("307 Temporary Redirect", Vec::new(), Duration::ZERO).await;
    let t = HttpWorkerCommandTransport::new().unwrap();
    let err = t
        .command(
            &format!("http://{addr}"),
            "k",
            "svc",
            "remove",
            1,
            Duration::from_secs(10),
            CancellationToken::new(),
        )
        .await
        .expect_err("a 307 reply was recorded as a removed copy");
    assert_eq!(err.status, 307);
    assert!(!err.unknown);
}

/// Serve one cgminer API exchange per connection after `delay`, ending with a NUL.
async fn cgminer_server(delay: Duration) -> u16 {
    let listener = TcpListener::bind((lan_ip(), 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                // One whole JSON request, however the bytes arrive, up to 256 bytes.
                let mut req = Vec::new();
                let mut buf = [0u8; 256];
                let command = loop {
                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&req) {
                        break v["command"].as_str().unwrap_or("").to_owned();
                    }
                    match sock.read(&mut buf).await {
                        Ok(n) if n > 0 && req.len() + n <= 256 => req.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                };
                tokio::time::sleep(delay).await;
                let answer = if command == "summary" {
                    r#"{"STATUS":[{"Description":"cgminer 4.11.1"}],"SUMMARY":[{"MHS 1m":13500000,"Elapsed":60}]}"#
                } else {
                    r#"{"POOLS":[]}"#
                };
                let _ = sock.write_all(answer.as_bytes()).await;
                let _ = sock.write_all(&[0]).await;
            });
        }
    });
    port
}

/// m-d: the reader reads every miner at once (Go `ReadAll` starts one goroutine per
/// target): three miners that each take 2 x 1 s finish in about 2 s, not 6 s.
#[tokio::test]
async fn md_miners_are_read_at_once() {
    need_lan!();
    let ip = lan_ip();
    let mut targets = Vec::new();
    for _ in 0..3 {
        let port = cgminer_server(Duration::from_secs(1)).await;
        targets.push(MinerTarget {
            url: format!("cgminer://{ip}:{port}"),
            protocol: "cgminer".to_owned(),
            host: ip.to_string(),
            port,
        });
    }
    let probe = NetworkMinerProbe::new().unwrap();
    let started = Instant::now();
    let snap = probe.read_all(&targets, CancellationToken::new()).await;
    let took = started.elapsed();
    assert_eq!(snap.devices.len(), 3, "{snap:?}");
    for d in &snap.devices {
        assert!(d.ok, "{d:?}");
        assert_eq!(d.hashrate_ghs, Some(13500.0));
        assert_eq!(d.firmware.as_deref(), Some("cgminer 4.11.1"));
    }
    assert!(took < Duration::from_millis(4500), "took {took:?}");
}

/// Serve one reply whose body starts with `head` and then never ends.
async fn serve_endless(status: &'static str, head: Vec<u8>) -> SocketAddr {
    let listener = TcpListener::bind((lan_ip(), 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        read_request(&mut sock).await;
        let start = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n"
        );
        let _ = sock.write_all(start.as_bytes()).await;
        let _ = sock.write_all(&head).await;
        let chunk = vec![b' '; 65536];
        while sock.write_all(&chunk).await.is_ok() {}
    });
    addr
}

fn go_r4_limits() -> serde_json::Value {
    serde_json::from_str(include_str!("vectors/go_r4_limits.json")).unwrap()
}

/// N-1: the health probe reads at most 4096 bytes (Go `io.LimitReader(resp.Body, 4096)`,
/// worker_api.go:313). Go's decoder stops at the end of the first value, so a reply
/// that names the key identity and then never ends still answers at once.
#[tokio::test]
async fn n1_probe_reads_an_endless_health_reply_only_to_its_cap() {
    need_lan!();
    let id = worker_api_identity("wk-1");
    let addr = serve_endless("200 OK", format!(r#"{{"id":"{id}"}}"#).into_bytes()).await;
    let started = Instant::now();
    assert!(other_process_serves(addr, "wk-1").await);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
}

/// N-1: Go's decoder returns once the first JSON value is complete. A reply that sends
/// the identity and then neither sends more nor ends answers at once, not after the
/// probe's 2 s limit.
#[tokio::test]
async fn n1_probe_answers_once_the_value_is_complete_without_eof() {
    need_lan!();
    let id = worker_api_identity("wk-1");
    let listener = TcpListener::bind((lan_ip(), 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        read_request(&mut sock).await;
        let head =
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 4000\r\n\r\n";
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock
            .write_all(format!(r#"{{"id":"{id}"}}"#).as_bytes())
            .await;
        // Stall with the declared body unfinished.
        tokio::time::sleep(Duration::from_secs(10)).await;
    });
    let started = Instant::now();
    assert!(other_process_serves(addr, "wk-1").await);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the probe waited for the body to end: {:?}",
        started.elapsed()
    );
    server.abort();
}

/// N-1: an identity that only ends past byte 4096 is not read (go_r4_limits.json
/// `id_first_4097`), and Go decodes the reply whatever its status (worker_api.go:305-316).
#[tokio::test]
async fn n1_probe_keeps_go_cap_and_ignores_the_status() {
    need_lan!();
    let id = worker_api_identity("wk-1");
    let fixed = format!(r#"{{"id":"{id}","pad":""}}"#);
    for (size, status, expected) in [
        (4096, "200 OK", true),
        (4097, "200 OK", false),
        (64, "503 Service Unavailable", true),
    ] {
        let fill = "a".repeat(size.max(fixed.len()) - fixed.len());
        let body = format!(r#"{{"id":"{id}","pad":"{fill}"}}"#);
        let addr = serve_once(status, body.into_bytes(), Duration::ZERO).await;
        assert_eq!(
            other_process_serves(addr, "wk-1").await,
            expected,
            "{size} bytes, {status}"
        );
    }
    let v = go_r4_limits();
    let by_name = |n: &str| {
        v["health"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == n)
            .unwrap()["accepted"]
            .as_bool()
            .unwrap()
    };
    assert!(by_name("id_first_4096"));
    assert!(!by_name("id_first_4097"));
}

fn status_line(code: u64) -> &'static str {
    match code {
        200 => "200 OK",
        401 => "401 Unauthorized",
        500 => "500 Internal Server Error",
        other => panic!("no status line for {other}"),
    }
}

/// N-3: a heartbeat reply is read to 1 MiB at most (Go `Client.Send`,
/// internal/upstream/upstream.go:385). Go's results for replies of 1 MiB and more come
/// from go_r4_limits.json: a 200 past the cap no longer decodes, and an error keeps
/// exactly 1 MiB of the body.
#[tokio::test]
async fn n3_heartbeat_reply_limits_match_go() {
    need_lan!();
    assert_eq!(HEARTBEAT_MAX_REPLY, 1 << 20);
    let v = go_r4_limits();
    let t = HttpUpstreamTransport::new();
    for case in v["heartbeat"].as_array().unwrap() {
        let size = case["size"].as_u64().unwrap() as usize;
        let status = case["status"].as_u64().unwrap();
        let (head, tail) = (r#"{"status":"ok","worker_id":7,"pad":""#, r#""}"#);
        let body = format!("{head}{}{tail}", "a".repeat(size - head.len() - tail.len()));
        assert_eq!(body.len(), size);
        let addr = serve_once(status_line(status), body.into_bytes(), Duration::ZERO).await;
        let got = t
            .send_heartbeat(
                &format!("http://{addr}"),
                "token",
                &HeartbeatPayload::default(),
                CancellationToken::new(),
            )
            .await;
        let name = &case["name"];
        assert_eq!(
            got.is_ok(),
            case["decoded"].as_bool().unwrap(),
            "{name}: {:?}",
            got.as_ref()
                .map(|r| r.worker_id)
                .map_err(ToString::to_string)
        );
        match got {
            Ok(r) => assert_eq!(r.worker_id, 7, "{name}"),
            Err(TransportError::Status { body, code, .. }) => {
                assert_eq!(u64::from(code), status, "{name}");
                assert_eq!(
                    body.len() as u64,
                    case["error_body_len"].as_u64().unwrap(),
                    "{name}"
                );
            }
            Err(TransportError::NotCashPilot) => assert_eq!(status, 200, "{name}"),
            Err(other) => panic!("{name}: {other:?}"),
        }
    }
}

/// N-3: a hub that streams its heartbeat reply without end is cut at 1 MiB at once,
/// not read until the 30 s client timeout.
#[tokio::test]
async fn n3_endless_heartbeat_reply_stops_at_the_cap() {
    need_lan!();
    let addr = serve_endless("200 OK", br#"{"status":"ok","pad":""#.to_vec()).await;
    let started = Instant::now();
    let got = HttpUpstreamTransport::new()
        .send_heartbeat(
            &format!("http://{addr}"),
            "token",
            &HeartbeatPayload::default(),
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(got, Err(TransportError::NotCashPilot)),
        "{:?}",
        got.as_ref()
            .map(|r| r.worker_id)
            .map_err(ToString::to_string)
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}
