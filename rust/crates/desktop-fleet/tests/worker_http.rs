//! The lead's worker HTTP client and the LAN miner reader over real sockets.
//!
//! Expected texts are Go's own (`internal/workerapi/client.go:335-367`); expected
//! timeouts are Go's `DeployTimeout` (go_timeouts.json).

use cashpilot_desktop_fleet::{
    HttpWorkerCommandTransport, MinerProbe, MinerTarget, NetworkMinerProbe, RemoteDeploySpec,
    WorkerCommandTransport, deploy_timeout, miner_addr_allowed,
};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// A private LAN address of this machine: the worker client refuses loopback, and the
/// miner reader reads only private addresses.
fn lan_ip() -> IpAddr {
    if_addrs::get_if_addrs()
        .unwrap()
        .into_iter()
        .map(|i| i.ip())
        .find(|ip| ip.is_ipv4() && !ip.is_loopback() && miner_addr_allowed(*ip))
        .expect("this test needs a private IPv4 address on some interface")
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
        "The worker deploy outcome is unknown. CashPilotClub did not get a complete success reply. Check the worker before trying again."
    );
}

/// m-c: a peer that streams a reply without end is cut at the cap at once (Go
/// `io.LimitReader(body, maxReplyBytes+1)`, `client.go:298-305`), not buffered until
/// the call's timeout.
#[tokio::test]
async fn mc_endless_reply_stops_at_the_cap() {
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

/// m-h: a structured refusal keeps its code, text and the container the worker names
/// now (Go `refusal`, `client.go:409-445`); FastAPI's own 404 means an old worker.
#[tokio::test]
async fn mh_refusal_and_missing_endpoint_follow_go() {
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
                let mut buf = [0u8; 256];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                tokio::time::sleep(delay).await;
                let answer = if req.contains("summary") {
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
