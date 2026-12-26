//! Races, cancellation and Go-parity cases: each test pins one behaviour of Go
//! CashPilot-Desktop `25918aa` that a narrower test let slip.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cashpilot_desktop_app::{
    BoxFuture, ContainerInfo, FakeFirewall, FakeKeychain, Firewall, FirewallError,
    FirewallRuleGuard, FirewallRuleSpec, FirewallRuleState,
};
use cashpilot_desktop_firewall::file_lock;
use cashpilot_desktop_fleet::reach::same_bind;
use cashpilot_desktop_fleet::{
    DesktopUpstreamManager, FakeUpstreamTransport, HeartbeatExtras, HeartbeatPayload,
    HeartbeatResponse, HttpUpstreamTransport, HubState, LiveReading, MinerProbe, MinerReader,
    MinerSnapshot, MinerTarget, PairingStore, TransportError, UpstreamTransport,
    acquire_heartbeat_turn, hub_router, is_loopback_host, is_wildcard_host, parse_fleet_exits,
    route_addr, set_server_commands,
};
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, CONFIG_LOCK_FILE, DesktopConfig, PAIRING_FILE, PairingCredential,
};
use cashpilot_store_desktop::Store;
use http_body_util::BodyExt;
use rusqlite::Connection;
use serde_json::Value;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const SERVER: &str = "http://192.168.1.10:8080";

fn cred(worker: &str) -> PairingCredential {
    PairingCredential {
        revision: String::new(),
        worker: worker.to_owned(),
        enrolment: "enr".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Pairing store

/// Go keeps the marker it last read and checks that copy when config.json cannot be
/// read (pairing.go:215-235). This store keeps no copy, so with config.json gone it
/// must not hand out the credential as if the marker matched.
#[test]
fn an_unreadable_marker_hands_out_no_credential() {
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);
    let store = PairingStore::new(dir.path(), &kc);
    store
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    assert!(store.read_pairing_credential(false).is_ok(), "control");

    std::fs::remove_file(dir.path().join(CONFIG_FILE)).unwrap();
    let got = store.read_pairing_credential(false);
    assert!(
        got.is_err(),
        "the credential was handed out with no marker to check: {got:?}"
    );
}

// ---------------------------------------------------------------------------
// Upstream loop

/// A transport that re-pairs this computer while the heartbeat is in flight, then
/// fails the request with `fail`.
struct RepairThenFail {
    dir: PathBuf,
    kc: Arc<FakeKeychain>,
    fail: TransportError,
    new_revision: Mutex<String>,
}

impl UpstreamTransport for RepairThenFail {
    fn send_heartbeat<'a>(
        &'a self,
        _server_url: &'a str,
        _token: &'a str,
        _payload: &'a HeartbeatPayload,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        Box::pin(async move {
            let store = PairingStore::new(&self.dir, self.kc.as_ref());
            let current = store.read_pairing().unwrap().unwrap();
            let next = store
                .publish_pairing(&current.revision, SERVER, false, cred("wk-2"))
                .unwrap();
            *self.new_revision.lock().unwrap() = next.revision;
            Err(self.fail.clone())
        })
    }
}

async fn heartbeat_during_a_repair(fail: TransportError) -> (DesktopUpstreamManager, TempDir) {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let transport = Arc::new(RepairThenFail {
        dir: dir.path().to_path_buf(),
        kc: Arc::clone(&kc),
        fail,
        new_revision: Mutex::new(String::new()),
    });
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc.clone(), transport.clone());
    let _ = mgr.send_once(SERVER, CancellationToken::new()).await;

    let now = PairingStore::new(dir.path(), kc.as_ref())
        .read_pairing()
        .unwrap()
        .unwrap();
    assert_eq!(now.revision, *transport.new_revision.lock().unwrap());
    assert!(!now.suspended, "the new pairing was suspended");
    (mgr, dir)
}

/// Go upstream_client.go:375-378: a failure belongs to the revision that sent it. A
/// heartbeat of the old pairing that fails after a re-pair shows nothing for the new one.
#[tokio::test]
async fn a_failed_heartbeat_of_a_replaced_pairing_is_not_shown() {
    let (mgr, _dir) =
        heartbeat_during_a_repair(TransportError::Unreachable("connection refused".to_owned()))
            .await;
    let health = mgr.snapshot().health;
    assert!(
        health.last_attempt.is_empty() && health.last_failure.code.is_empty(),
        "the old pairing's failure was recorded for the new one: {health:?}"
    );
}

/// Go `suspendRefusedPairing` (upstream_client.go:424-443): a 401 suspends only the
/// revision that sent it and records nothing by URL.
#[tokio::test]
async fn a_refusal_of_a_replaced_pairing_records_nothing() {
    let (mgr, _dir) = heartbeat_during_a_repair(TransportError::Status {
        code: 401,
        body: "unauthorized".to_owned(),
        is_json: true,
    })
    .await;
    let health = mgr.snapshot().health;
    assert!(
        health.last_failure.code.is_empty(),
        "a refusal of the old pairing was shown for the new one: {health:?}"
    );
}

/// Go `upstreamState.run`: two restarts at once leave one loop, and a stop after them
/// leaves none.
#[tokio::test]
async fn concurrent_restarts_leave_no_loop_behind_a_stop() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let transport = Arc::new(FakeUpstreamTransport::default());
    let mgr = Arc::new(DesktopUpstreamManager::new(
        dir.path(),
        "my-pc",
        kc,
        transport.clone(),
    ));
    let every = Some(Duration::from_millis(20));
    mgr.start_upstream(every).await;
    tokio::join!(mgr.start_upstream(every), mgr.start_upstream(every));
    mgr.stop_upstream().await;

    let after_stop = transport.sent_payloads().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        transport.sent_payloads().len(),
        after_stop,
        "a heartbeat loop kept sending after the stop"
    );
}

/// Go `withLiveUnits` (heartbeat_traffic.go:50-70) reads the counters only once it
/// holds `data/heartbeat.lock`.
#[tokio::test]
async fn traffic_counters_are_read_under_the_heartbeat_lock() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let transport = Arc::new(FakeUpstreamTransport::default());
    let lock_path = dir.path().join("data").join("heartbeat.lock");
    let readings = Arc::new(AtomicUsize::new(0));
    let unlocked = Arc::new(AtomicBool::new(false));
    let (count, open) = (Arc::clone(&readings), Arc::clone(&unlocked));
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc, transport.clone())
        .with_extras_fn(Arc::new(move || {
            let (count, open, lock_path) =
                (Arc::clone(&count), Arc::clone(&open), lock_path.clone());
            HeartbeatExtras {
                live_containers: Some(LiveReading::new(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    // Another process would get the lock now if this read ran outside it.
                    if acquire_heartbeat_turn(&lock_path, Duration::ZERO).acquired() {
                        open.store(true, Ordering::SeqCst);
                    }
                    Ok(vec![ContainerInfo {
                        slug: "honeygain".to_owned(),
                        name: "cp-hg".to_owned(),
                        ..ContainerInfo::default()
                    }])
                })),
                ..HeartbeatExtras::default()
            }
        }));
    let _ = mgr.send_once(SERVER, CancellationToken::new()).await;
    assert_eq!(readings.load(Ordering::SeqCst), 1);
    assert!(
        !unlocked.load(Ordering::SeqCst),
        "the counters were read while heartbeat.lock was free"
    );
    let sent = transport.sent_payloads();
    assert_eq!(sent[0].1.system_info.containers_listed, Some(true));
}

// ---------------------------------------------------------------------------
// Live transport

/// The live transport speaks TLS to an `https://` server: the first byte it sends is
/// a TLS handshake record (0x16), not an error before connecting.
#[tokio::test]
async fn an_https_heartbeat_opens_a_tls_connection() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, first) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut b = [0u8; 1];
        if sock.read_exact(&mut b).await.is_ok() {
            let _ = tx.send(b[0]);
        }
        // Hold the connection open so the client is still waiting when the test reads.
        tokio::time::sleep(Duration::from_secs(10)).await;
    });
    let transport = HttpUpstreamTransport::new();
    let payload = HeartbeatPayload::default();
    let url = format!("https://127.0.0.1:{port}");
    let cancel = CancellationToken::new();
    let send = transport.send_heartbeat(&url, "tok", &payload, cancel.clone());
    let got = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            biased;
            b = first => b.ok(),
            res = send => panic!("the heartbeat ended before any byte reached the server: {res:?}"),
        }
    })
    .await;
    server.abort();
    cancel.cancel();
    assert_eq!(
        got.ok().flatten(),
        Some(0x16),
        "no TLS ClientHello reached the https server"
    );
}

/// A 401 whose body breaks off is still a 401: only that status suspends the key, so
/// a lost body must not turn the refusal into "unreachable". A 200 whose body breaks
/// off is still a failure.
#[tokio::test]
async fn a_refusal_whose_body_breaks_off_keeps_its_status() {
    for status in ["401 Unauthorized", "200 OK"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let head = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n{{\"err"
        );
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 65536];
            let mut seen = Vec::new();
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).await.unwrap();
                assert!(n > 0, "client closed before sending headers");
                seen.extend_from_slice(&buf[..n]);
            }
            sock.write_all(head.as_bytes()).await.unwrap();
            // Close with 93 body bytes still owed.
            drop(sock);
        });
        let got = HttpUpstreamTransport::new()
            .send_heartbeat(
                &format!("http://127.0.0.1:{port}"),
                "tok",
                &HeartbeatPayload::default(),
                CancellationToken::new(),
            )
            .await;
        server.await.unwrap();
        match status {
            "401 Unauthorized" => assert!(
                matches!(got, Err(TransportError::Status { code: 401, .. })),
                "{got:?}"
            ),
            _ => assert!(
                matches!(got, Err(TransportError::Unreachable(_))),
                "{got:?}"
            ),
        }
    }
}

/// Go `http.NewRequestWithContext` (upstream.go:366): the context covers the reply
/// body, so a server that sends its headers and then stalls cannot hold a cancelled
/// heartbeat.
#[tokio::test]
async fn a_cancelled_heartbeat_stops_reading_a_stalled_body() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (body_started_tx, body_started_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 65536];
        let mut seen = Vec::new();
        // Read the request head and its JSON body (the body has no blank line).
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = sock.read(&mut buf).await.unwrap();
            assert!(n > 0, "client closed before sending headers");
            seen.extend_from_slice(&buf[..n]);
        }
        sock.write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n{",
        )
        .await
        .unwrap();
        let _ = body_started_tx.send(());
        // Stall with the body unfinished.
        tokio::time::sleep(Duration::from_secs(60)).await;
        drop(sock);
    });
    let transport = HttpUpstreamTransport::new();
    let payload = HeartbeatPayload::default();
    let url = format!("http://127.0.0.1:{port}");
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    // Cancel only once the headers and the first body byte were sent, so the client is
    // reading the body, not still waiting for the headers.
    tokio::spawn(async move {
        let _ = body_started_rx.await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        canceller.cancel();
    });
    let started = Instant::now();
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        transport.send_heartbeat(&url, "tok", &payload, cancel),
    )
    .await;
    server.abort();
    let res = res.expect("the cancelled heartbeat kept reading the stalled body");
    assert!(matches!(res, Err(TransportError::Cancelled)), "{res:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
}

/// Go `Client.Send` accepts only `200 OK` (`internal/upstream/upstream.go:392`); any other
/// 2xx status (such as `201 Created` or `202 Accepted`) must fail with `TransportError::Status`
/// even when the reply carries a valid JSON heartbeat body.
#[tokio::test]
async fn a_heartbeat_reply_accepts_only_status_200() {
    let body = r#"{"status":"ok","worker_id":42,"worker_key":"k"}"#;
    let statuses = ["201 Created", "202 Accepted", "200 OK"];

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        for status_line in statuses {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let mut seen = Vec::new();
            let header_end = loop {
                let n = sock.read(&mut buf).await.unwrap();
                assert!(n > 0, "client closed before sending headers");
                seen.extend_from_slice(&buf[..n]);
                if let Some(pos) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let head = String::from_utf8_lossy(&seen[..header_end]);
            let content_len = head
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while seen.len() - header_end < content_len {
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&buf[..n]);
            }
            let reply = format!(
                "HTTP/1.1 {status_line}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(reply.as_bytes()).await.unwrap();
            let _ = sock.shutdown().await;
        }
    });

    let transport = HttpUpstreamTransport::new();
    let payload = HeartbeatPayload::default();
    let url = format!("http://127.0.0.1:{port}");

    for expected_code in [201u16, 202u16] {
        let res = transport
            .send_heartbeat(&url, "tok", &payload, CancellationToken::new())
            .await;
        match res {
            Err(TransportError::Status {
                code,
                body: got_body,
                is_json,
            }) => {
                assert_eq!(code, expected_code);
                assert!(is_json);
                assert_eq!(got_body, body);
            }
            other => panic!("expected TransportError::Status({expected_code}), got {other:?}"),
        }
    }

    let ok = transport
        .send_heartbeat(&url, "tok", &payload, CancellationToken::new())
        .await
        .expect("HTTP 200 heartbeat must succeed");
    assert_eq!(ok.status, "ok");
    assert_eq!(ok.worker_id, 42);
    assert_eq!(ok.worker_key, "k");

    server.await.unwrap();
}

/// Go `json.RawMessage` keeps an explicit `null`, and `ParseFleetExits`
/// (upstream.go:208-224) reads it as sent but not a list: the server judges stalls,
/// and the exits are not known. Only a missing key reads as not sent.
#[test]
fn an_explicit_null_fleet_exits_counts_as_sent() {
    let sent: HeartbeatResponse =
        serde_json::from_str(r#"{"status":"ok","worker_id":1,"fleet_exits":null}"#).unwrap();
    assert_eq!(sent.fleet_exits, Some(Value::Null));
    let (exits, known, judged) = parse_fleet_exits(&sent.fleet_exits);
    assert!(judged, "an explicit null was read as a missing key");
    assert!(!known);
    assert!(exits.is_empty());

    let missing: HeartbeatResponse =
        serde_json::from_str(r#"{"status":"ok","worker_id":1}"#).unwrap();
    assert_eq!(missing.fleet_exits, None);
    assert!(!parse_fleet_exits(&missing.fleet_exits).2);
}

// ---------------------------------------------------------------------------
// Addresses

/// Go `net.IP` reads an IPv4-mapped address as its IPv4 form (IsLoopback,
/// IsUnspecified, Equal).
#[test]
fn ipv4_mapped_addresses_read_as_ipv4() {
    assert!(is_loopback_host("::ffff:127.0.0.1"));
    assert!(is_wildcard_host("::ffff:0.0.0.0"));
    assert!(same_bind("::ffff:192.168.1.5", "192.168.1.5"));
    assert!(!is_loopback_host("::ffff:192.168.1.5"));
    assert!(!same_bind("::ffff:192.168.1.6", "192.168.1.5"));
}

/// Go dials UDP to the destination to learn the route; an IPv6 destination needs an
/// IPv6 socket.
#[test]
fn the_route_to_an_ipv6_host_is_found() {
    assert_eq!(route_addr("127.0.0.1"), Some("127.0.0.1".parse().unwrap()));
    assert_eq!(
        route_addr("::1"),
        Some("::1".parse::<IpAddr>().unwrap()),
        "no route found to an IPv6 destination"
    );
}

// ---------------------------------------------------------------------------
// Miner reader

struct NoProbe;

impl MinerProbe for NoProbe {
    fn read_all<'a>(
        &'a self,
        _targets: &'a [MinerTarget],
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, MinerSnapshot> {
        Box::pin(async { MinerSnapshot::default() })
    }
}

/// With no miners listed, the reader waits for its interval: its own pass does not
/// wake it again. (Multi-threaded, so a reader that spins cannot also stall the test.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_miner_reader_waits_with_no_miners_listed() {
    let reader = Arc::new(MinerReader::new(Arc::new(NoProbe)));
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let cancel = CancellationToken::new();
    let job = reader.spawn(
        Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            String::new()
        }),
        Duration::from_secs(60),
        cancel.clone(),
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    cancel.cancel();
    let _ = job.await;
    let n = calls.load(Ordering::SeqCst);
    assert!(
        n <= 2,
        "the reader read {n} times in 300 ms with a 60 s interval"
    );

    // A Settings save of a new list still wakes it at once.
    let reader = Arc::new(MinerReader::new(Arc::new(NoProbe)));
    let list = Arc::new(Mutex::new(String::new()));
    let (calls2, seen) = (Arc::new(AtomicUsize::new(0)), Arc::clone(&list));
    let counted = Arc::clone(&calls2);
    let cancel = CancellationToken::new();
    let job = reader.spawn(
        Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            seen.lock().unwrap().clone()
        }),
        Duration::from_secs(60),
        cancel.clone(),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    *list.lock().unwrap() = "axeos://192.168.1.50".to_owned();
    let (_, changed) = reader.sync_list("axeos://192.168.1.50", chrono::Utc::now());
    assert!(changed);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        calls2.load(Ordering::SeqCst) >= 2,
        "a changed list did not wake the reader"
    );
    cancel.cancel();
    let _ = job.await;
}

// ---------------------------------------------------------------------------
// Hub

fn open_test_db() -> (TempDir, Connection) {
    let dir = TempDir::new().unwrap();
    drop(Store::open(dir.path()).unwrap());
    let conn = Connection::open(dir.path().join(cashpilot_store_desktop::DATABASE_NAME)).unwrap();
    (dir, conn)
}

/// Go fleet_server.go:275-278: with no fleet key the hub answers 503 before it reads
/// the body, so an oversized body gets the same answer as any other.
#[tokio::test]
async fn the_hub_without_a_key_answers_before_reading_the_body() {
    let (_dir, conn) = open_test_db();
    let state = Arc::new(
        HubState::new(Arc::new(Mutex::new(conn)), [7u8; 32], true, false, None)
            .with_test_remote_addr("192.168.1.50:51000".parse().unwrap()),
    );
    let app = hub_router(state);
    let big = vec![b'x'; (1 << 20) + 1];
    let req = Request::builder()
        .method("POST")
        .uri("/api/workers/heartbeat")
        .header("content-type", "application/json")
        .header("authorization", "Bearer k")
        .body(Body::from(big))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes())
        .unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "fleet key not configured");
}

// ---------------------------------------------------------------------------
// Server commands switch

fn write_follower(dir: &Path, off: bool) {
    let cfg = DesktopConfig {
        mode: "follower".to_owned(),
        upstream_url: "https://hub.example:8443".to_owned(),
        server_commands_off: off,
        ..DesktopConfig::default()
    };
    std::fs::write(dir.join(CONFIG_FILE), serde_json::to_vec(&cfg).unwrap()).unwrap();
}

/// A config lock held across an `.await` on the same current-thread runtime: the
/// switch must wait for it without blocking the thread the holder needs.
#[test]
fn the_switch_waits_for_the_config_lock_without_blocking_the_executor() {
    let dir = TempDir::new().unwrap();
    write_follower(dir.path(), false);
    let path = dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let res = rt.block_on(async {
            let holder = async {
                let lock = file_lock::acquire(
                    &path.join(CONFIG_LOCK_FILE),
                    Duration::from_secs(1),
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
                tokio::time::sleep(Duration::from_millis(200)).await;
                drop(lock);
            };
            let fw = FakeFirewall::new(false);
            let switch = set_server_commands(
                &path,
                &path,
                &fw,
                "/app/cp",
                false,
                true,
                "http://192.168.1.10:8086",
                false,
                CancellationToken::new(),
            );
            tokio::join!(holder, switch).1
        });
        let _ = tx.send(res.map(|s| s.on));
    });
    let res = rx
        .recv_timeout(Duration::from_secs(15))
        .expect("the switch blocked the executor while the holder had the config lock");
    assert_eq!(res, Ok(false));
}

/// A firewall whose read lets another process turn server commands off meanwhile.
struct OtherProcessTurnsOff(PathBuf);

impl Firewall for OtherProcessTurnsOff {
    fn rule_needed(&self) -> bool {
        true
    }
    fn read_rule<'a>(
        &'a self,
        _id: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<FirewallRuleState, FirewallError>> {
        Box::pin(async move {
            write_follower(&self.0, true);
            Ok(FirewallRuleState::default())
        })
    }
    fn ensure_rule<'a>(
        &'a self,
        _spec: &'a FirewallRuleSpec,
        _guard: Option<&'a FirewallRuleGuard>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        Box::pin(async { Ok(()) })
    }
    fn remove_rule<'a>(
        &'a self,
        _id: &'a str,
        _guard: Option<&'a FirewallRuleGuard>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        Box::pin(async { Ok(()) })
    }
}

/// Go `serverCommandsState` reads config.json when it builds the answer, so a change
/// that landed during the firewall read shows.
#[tokio::test]
async fn the_switch_reports_the_config_as_it_is_after_the_firewall_read() {
    let dir = TempDir::new().unwrap();
    write_follower(dir.path(), true);
    let fw = OtherProcessTurnsOff(dir.path().to_path_buf());
    let state = set_server_commands(
        dir.path(),
        dir.path(),
        &fw,
        "/app/cp",
        true,
        true,
        "http://192.168.1.10:8086",
        false,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(
        !state.on,
        "the switch reported on after another process turned it off"
    );
}

// ---------------------------------------------------------------------------
// Round 2: shared keychain entries, lock order, async waits

/// The keychain slots are shared by every data folder of the OS account. A first join
/// in this folder must neither overwrite the alternate slot nor delete the primary one:
/// either may hold another folder's only credential. The credential goes to this
/// folder's own fallback file and is read back from there.
#[test]
fn a_publication_never_changes_a_shared_keychain_entry() {
    use cashpilot_desktop_app::Keychain;
    use cashpilot_desktop_runtime::keychain::{
        ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT, FALLBACK_PAIRING_ALT, KEYRING_SERVICE, Secret,
    };
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);
    kc.set(
        KEYRING_SERVICE,
        ACCOUNT_PAIRING,
        &Secret::new("folder-b".to_owned()),
    )
    .unwrap();
    kc.set(
        KEYRING_SERVICE,
        ACCOUNT_PAIRING_ALT,
        &Secret::new("folder-c".to_owned()),
    )
    .unwrap();
    let store = PairingStore::new(dir.path(), &kc);
    let p = store
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    assert!(p.alternate);
    assert!(dir.path().join(FALLBACK_PAIRING_ALT).exists());
    let (_, got) = store.read_pairing_credential(true).unwrap();
    assert_eq!(got.worker, "wk-1");
    // A Leave retires this folder's slot.
    store
        .publish_pairing(&p.revision, "", false, cred(""))
        .unwrap();
    assert_eq!(
        kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING).unwrap().expose(),
        "folder-b"
    );
    assert_eq!(
        kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT)
            .unwrap()
            .expose(),
        "folder-c"
    );
}

/// Every pairing transaction holds this folder's config lock (after the pairing lock,
/// Go's order). The desktop app publishes while it holds the config lock alone, so a
/// transaction here that skipped it could accept the same predecessor.
#[test]
fn pairing_transactions_wait_for_the_config_lock() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let p = PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let lock_path = dir.path().join(CONFIG_LOCK_FILE);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    lock.lock().unwrap();
    let before = file_lock::contested::count(&lock_path);
    let (path, kc2, rev) = (
        dir.path().to_path_buf(),
        Arc::clone(&kc),
        p.revision.clone(),
    );
    let writer = std::thread::spawn(move || {
        PairingStore::new(&path, kc2.as_ref()).update_pairing(&rev, |p| {
            p.suspended = true;
            Ok(())
        })
    });
    let waited = Instant::now();
    while file_lock::contested::count(&lock_path) == before {
        assert!(
            waited.elapsed() < Duration::from_secs(5),
            "the pairing update never asked for config.json.lock"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let store = PairingStore::new(dir.path(), kc.as_ref());
    assert!(
        !store.read_pairing().unwrap().unwrap().suspended,
        "pairing.json changed while config.json.lock was held"
    );
    lock.unlock().unwrap();
    writer.join().unwrap().unwrap();
    assert!(store.read_pairing().unwrap().unwrap().suspended);
}

/// A pairing lock held across an `.await` on the same current-thread runtime: an
/// async credential read must wait on the async timer, or the holder never resumes to
/// let go and the read fails after the 10 s limit.
#[test]
fn an_async_credential_read_does_not_block_the_executor() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let path = dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let got = rt.block_on(async {
            let cancel = CancellationToken::new();
            let lock_path = path.join("pairing.json.lock");
            let holder = async {
                let f = file_lock::acquire(&lock_path, file_lock::LOCK_WAIT, &cancel)
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(300)).await;
                let _ = f.unlock();
            };
            let store = PairingStore::new(&path, kc.as_ref());
            let reader = async {
                tokio::task::yield_now().await;
                store.read_pairing_credential_async(false, &cancel).await
            };
            tokio::join!(holder, reader).1.map(|(_, c)| c.worker)
        });
        let _ = tx.send(got);
    });
    let got = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the read never finished");
    assert_eq!(got, Ok("wk-1".to_owned()), "the read blocked the executor");
}

/// When the server refuses a revision's key and its suspension cannot be saved, the
/// running manager sends nothing more for that revision, and saves the suspension
/// once it can. (A read-only folder makes the save fail.)
#[cfg(unix)]
#[tokio::test]
async fn a_refused_revision_sends_no_more_heartbeats() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    // Warm the client identity first, so the credential is written with this folder's
    // tag and needs no migration write once the folder is read-only.
    let _ = cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(dir.path(), None);
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let transport = Arc::new(FakeUpstreamTransport::failing(TransportError::Status {
        code: 401,
        body: String::new(),
        is_json: false,
    }));
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc.clone(), transport.clone());
    // Warm the lock files while the folder is writable.
    std::fs::write(dir.path().join("data").join("heartbeat.lock"), b"").unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(dir.path().join("probe"), b"").is_ok() {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipped: this user can write a read-only folder");
        return;
    }
    let cancel = CancellationToken::new();
    assert!(!mgr.send_once(SERVER, cancel.clone()).await);
    assert_eq!(transport.sent_payloads().len(), 1);
    assert!(!mgr.send_once(SERVER, cancel.clone()).await);
    let sent_while_refused = transport.sent_payloads().len();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(sent_while_refused, 1, "the refused key was sent again");
    // Writable again: the next turn saves the suspension and still sends nothing.
    assert!(!mgr.send_once(SERVER, cancel).await);
    assert_eq!(transport.sent_payloads().len(), 1);
    let p = PairingStore::new(dir.path(), kc.as_ref())
        .read_pairing()
        .unwrap()
        .unwrap();
    assert!(p.suspended);
}

/// A transport whose heartbeats take a while to finish once cancelled, and that counts
/// how many run at once.
#[derive(Default)]
struct SlowToStop {
    active: AtomicUsize,
    most: AtomicUsize,
    entered: tokio::sync::Notify,
}

impl UpstreamTransport for SlowToStop {
    fn send_heartbeat<'a>(
        &'a self,
        _server_url: &'a str,
        _token: &'a str,
        _payload: &'a HeartbeatPayload,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        Box::pin(async move {
            let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(now, Ordering::SeqCst);
            self.entered.notify_one();
            cancel.cancelled().await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Err(TransportError::Cancelled)
        })
    }
}

/// A stop that is itself cancelled while it waits for the loop keeps the loop's handle.
/// The next start waits for that loop to exit, so two heartbeats never run at once.
#[tokio::test]
async fn a_cancelled_stop_keeps_the_loop_until_it_exits() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let transport = Arc::new(SlowToStop::default());
    let mgr = Arc::new(DesktopUpstreamManager::new(
        dir.path(),
        "my-pc",
        kc,
        transport.clone(),
    ));
    mgr.start_upstream(Some(Duration::from_millis(20))).await;
    transport.entered.notified().await;
    // The stop is dropped while the loop finishes its cancelled heartbeat.
    let _ = tokio::time::timeout(Duration::from_millis(20), mgr.stop_upstream()).await;
    mgr.start_upstream(Some(Duration::from_millis(20))).await;
    transport.entered.notified().await;
    mgr.stop_upstream().await;
    assert_eq!(
        transport.most.load(Ordering::SeqCst),
        1,
        "a new loop sent while the old one was still stopping"
    );
}

/// The heartbeat turn is a lock file another heartbeat may hold across its reply.
/// From an async caller on a current-thread runtime the wait for it must use the async
/// timer, or the holder never finishes and the turn is never taken.
#[test]
fn the_heartbeat_turn_waits_without_blocking_the_executor() {
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join("heartbeat.lock");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let got = rt.block_on(async {
            let cancel = CancellationToken::new();
            let holder = async {
                let turn = cashpilot_desktop_fleet::acquire_heartbeat_turn_async(
                    &lock_path,
                    Duration::from_secs(1),
                    &cancel,
                )
                .await;
                assert!(turn.acquired());
                tokio::time::sleep(Duration::from_millis(200)).await;
                drop(turn);
            };
            let waiter = async {
                tokio::task::yield_now().await;
                let mut payload = HeartbeatPayload::default();
                cashpilot_desktop_fleet::apply_live_units_async(
                    &lock_path,
                    Duration::from_secs(2),
                    &cancel,
                    &mut payload,
                    async { Ok(Vec::new()) },
                    async { Ok(Vec::new()) },
                )
                .await
                .acquired()
            };
            tokio::join!(holder, waiter).1
        });
        let _ = tx.send(got);
    });
    let got = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the wait never finished");
    assert!(
        got,
        "the waiting heartbeat blocked the thread the holder needed"
    );
}

/// Two data folders creating the shared fleet key at the same time end with one key:
/// the read, the mint and the write run under the account-wide keychain lock.
#[test]
fn the_fleet_key_is_created_once_under_the_account_lock() {
    use cashpilot_desktop_app::Keychain;
    use cashpilot_desktop_runtime::keychain::{ACCOUNT_FLEET_KEY, KEYRING_SERVICE, Secret};
    let account = TempDir::new().unwrap();
    let lock_path = account.path().join("keychain.lock");
    let kc = Arc::new(FakeKeychain::new(true));
    kc.set_account_lock_path(Some(lock_path.clone()));
    let held = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    held.lock().unwrap();
    let before = file_lock::contested::count(&lock_path);
    let folder = TempDir::new().unwrap();
    let (path, kc2) = (folder.path().to_path_buf(), Arc::clone(&kc));
    let creator = std::thread::spawn(move || {
        cashpilot_desktop_fleet::ensure_fleet_api_key(&path, kc2.as_ref())
            .map(|k| k.expose().to_owned())
    });
    let waited = Instant::now();
    while file_lock::contested::count(&lock_path) == before {
        assert!(
            waited.elapsed() < Duration::from_secs(5),
            "the key creation never asked for the account lock"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // The other folder writes its key while it holds the lock.
    kc.set(
        KEYRING_SERVICE,
        ACCOUNT_FLEET_KEY,
        &Secret::new("other-folders-key".to_owned()),
    )
    .unwrap();
    held.unlock().unwrap();
    assert_eq!(creator.join().unwrap().unwrap(), "other-folders-key");
}

/// The worker key and listener the caller passed belong to the pairing read before
/// the firewall read. A Leave during that read must not leave the old listener shown.
struct LeavesDuringRead(PathBuf);

impl Firewall for LeavesDuringRead {
    fn rule_needed(&self) -> bool {
        true
    }
    fn read_rule<'a>(
        &'a self,
        _id: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<FirewallRuleState, FirewallError>> {
        Box::pin(async move {
            let cfg = DesktopConfig {
                mode: "lead".to_owned(),
                ..DesktopConfig::default()
            };
            std::fs::write(self.0.join(CONFIG_FILE), serde_json::to_vec(&cfg).unwrap()).unwrap();
            std::fs::write(
                self.0.join("pairing.json"),
                br#"{"revision":"after-leave","removeFirewall":true}"#,
            )
            .unwrap();
            Ok(FirewallRuleState {
                found: true,
                program: "/app/cp".to_owned(),
                enabled: true,
                ..FirewallRuleState::default()
            })
        })
    }
    fn ensure_rule<'a>(
        &'a self,
        _spec: &'a FirewallRuleSpec,
        _guard: Option<&'a FirewallRuleGuard>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        Box::pin(async { Ok(()) })
    }
    fn remove_rule<'a>(
        &'a self,
        _id: &'a str,
        _guard: Option<&'a FirewallRuleGuard>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn the_switch_shows_no_listener_after_a_leave_during_the_firewall_read() {
    let dir = TempDir::new().unwrap();
    write_follower(dir.path(), false);
    std::fs::write(
        dir.path().join("pairing.json"),
        br#"{"revision":"joined","serverUrl":"https://hub.example:8443","firewallProgram":"/app/cp"}"#,
    )
    .unwrap();
    let fw = LeavesDuringRead(dir.path().to_path_buf());
    let state = set_server_commands(
        dir.path(),
        dir.path(),
        &fw,
        "/app/cp",
        true,
        true,
        "http://192.168.1.10:8086",
        false,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(
        !state.listening,
        "the old pairing's listener was shown after the Leave"
    );
    assert!(state.url.is_empty());
}

/// A probe that returns a synthetic failure when it is cancelled.
struct CancelAware;

impl MinerProbe for CancelAware {
    fn read_all<'a>(
        &'a self,
        targets: &'a [MinerTarget],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, MinerSnapshot> {
        Box::pin(async move {
            let devices = targets
                .iter()
                .map(|t| cashpilot_desktop_fleet::MinerDevice {
                    target: t.url.clone(),
                    protocol: t.protocol.clone(),
                    ok: !cancel.is_cancelled(),
                    error: if cancel.is_cancelled() {
                        Some("timed out".to_owned())
                    } else {
                        None
                    },
                    ..Default::default()
                })
                .collect();
            MinerSnapshot {
                devices,
                ..MinerSnapshot::default()
            }
        })
    }
}

/// A read cut off by a cancel learned nothing, so the last completed snapshot stays.
#[tokio::test]
async fn a_cancelled_miner_read_keeps_the_last_snapshot() {
    let reader = MinerReader::new(Arc::new(CancelAware));
    let list = "axeos://192.168.1.50";
    let good = reader
        .read_once(list, chrono::Utc::now(), CancellationToken::new())
        .await
        .unwrap();
    assert!(good.devices[0].ok);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let after = reader
        .read_once(list, chrono::Utc::now(), cancel)
        .await
        .unwrap();
    assert!(
        after.devices[0].ok,
        "the cancelled read replaced the last snapshot"
    );
    assert!(reader.snapshot().unwrap().devices[0].ok);
}

/// Go `syncMinerList` reads the saved list and installs it under one lock
/// (`app_miners.go:76-91`). A Settings save that lands right after the reader read the
/// list must not be replaced by the older list.
#[tokio::test(flavor = "multi_thread")]
async fn a_settings_save_during_the_list_read_stays_installed() {
    let reader = Arc::new(MinerReader::new(Arc::new(CancelAware)));
    let old = "axeos://192.168.1.50";
    let new = "axeos://192.168.1.60";
    let saver = Arc::clone(&reader);
    let save = Arc::new(Mutex::new(None));
    let save_slot = Arc::clone(&save);
    let get_list = move || {
        // Settings saves the new list while the reader holds the old one.
        let saver = Arc::clone(&saver);
        *save_slot.lock().unwrap() = Some(std::thread::spawn(move || {
            saver.sync_list(new, chrono::Utc::now());
        }));
        std::thread::sleep(Duration::from_millis(200));
        old.to_owned()
    };
    let _ = reader
        .read_once_with(&get_list, chrono::Utc::now(), CancellationToken::new())
        .await;
    let handle = save.lock().unwrap().take().unwrap();
    handle.join().unwrap();
    // The saved list is the installed one: saving it again changes nothing.
    let (_, changed) = reader.sync_list(new, chrono::Utc::now());
    assert!(!changed, "the older list replaced the one Settings saved");
}

/// Go turns the hub off before it publishes (`mode.go:247-253`). Here the hub stays on
/// until the new pairing is durable: a join whose publication loses a revision race
/// leaves the workers and phones that use this hub served.
#[tokio::test]
async fn a_join_that_cannot_publish_leaves_the_hub_on() {
    use cashpilot_desktop_app::JoinRequest;
    use cashpilot_desktop_runtime::config::Pairing;
    let dir = TempDir::new().unwrap();
    let cfg = DesktopConfig {
        mode: "lead".to_owned(),
        fleet_server_enabled: true,
        ..DesktopConfig::default()
    };
    std::fs::write(
        dir.path().join(CONFIG_FILE),
        serde_json::to_vec(&cfg).unwrap(),
    )
    .unwrap();
    let kc = FakeKeychain::new(true);
    let transport = FakeUpstreamTransport::default();
    let req = JoinRequest::new(SERVER, "enrol-key");
    // The caller read a pairing that is no longer the current one.
    let stale = Pairing {
        revision: "gone".to_owned(),
        ..Pairing::default()
    };
    let got = cashpilot_desktop_fleet::enrol_pairing(
        dir.path(),
        Vec::new(),
        &kc,
        &transport,
        &req,
        &stale,
        None,
        "my-pc",
        "cid-1",
        "",
        CancellationToken::new(),
    )
    .await;
    assert!(got.is_err(), "the stale join was published: {got:?}");
    let after: DesktopConfig =
        serde_json::from_slice(&std::fs::read(dir.path().join(CONFIG_FILE)).unwrap()).unwrap();
    assert!(
        after.fleet_server_enabled,
        "the hub went off for a join that never took effect"
    );
}

/// The kind of a failed request comes from its causes, never from its own text, which
/// carries the request URL: a refused connection to an address whose path says "dns"
/// and "certificate" is still unreachable.
#[tokio::test]
async fn a_word_in_the_address_does_not_change_the_failure_kind() {
    let transport = HttpUpstreamTransport::new();
    let got = transport
        .send_heartbeat(
            "http://127.0.0.1:1/dns-tls-certificate",
            "tok",
            &HeartbeatPayload::default(),
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(got, Err(TransportError::Unreachable(_))),
        "{got:?}"
    );
}

// ---------------------------------------------------------------------------
// Round 3: issued worker keys, lockless re-checks

fn issuing(key: &str) -> HeartbeatResponse {
    HeartbeatResponse {
        status: "ok".to_owned(),
        worker_id: 7,
        worker_key: key.to_owned(),
        ..HeartbeatResponse::default()
    }
}

/// A pairing saved without a worker key (the join reply had none) keeps the key a
/// later heartbeat issues, so the next heartbeat authenticates with it.
#[tokio::test]
async fn a_worker_key_issued_after_the_join_is_saved() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let p = PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred(""))
        .unwrap();
    let transport = Arc::new(FakeUpstreamTransport::ok(issuing("wk-issued")));
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc.clone(), transport.clone());
    mgr.send_once(SERVER, CancellationToken::new()).await;
    let (after, got) = PairingStore::new(dir.path(), kc.as_ref())
        .read_pairing_credential(false)
        .unwrap();
    assert_eq!(after.revision, p.revision);
    assert_eq!(got.worker, "wk-issued", "the issued key was dropped");
    assert_eq!(got.enrolment, "enr");
}

/// A stored worker key is never replaced by a key from a heartbeat reply.
#[tokio::test]
async fn a_stored_worker_key_is_never_replaced() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let transport = Arc::new(FakeUpstreamTransport::ok(issuing("wk-other")));
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc.clone(), transport.clone());
    mgr.send_once(SERVER, CancellationToken::new()).await;
    let (_, got) = PairingStore::new(dir.path(), kc.as_ref())
        .read_pairing_credential(false)
        .unwrap();
    assert_eq!(got.worker, "wk-1");
}

/// The key is saved only for the revision that sent the request, only while no worker
/// key is stored, and never when it is the enrolment key.
#[tokio::test]
async fn an_issued_key_is_saved_only_for_its_own_revision() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let store = PairingStore::new(dir.path(), kc.as_ref());
    let first = store.publish_pairing("", SERVER, false, cred("")).unwrap();
    let second = store
        .publish_pairing(&first.revision, SERVER, false, cred(""))
        .unwrap();
    let cancel = CancellationToken::new();
    assert_eq!(
        store
            .save_issued_worker_key_async(&first.revision, "wk-stale", &cancel)
            .await,
        Ok(false),
        "a key for a replaced revision was saved"
    );
    assert_eq!(
        store
            .save_issued_worker_key_async(&second.revision, "enr", &cancel)
            .await,
        Ok(false),
        "the enrolment key was saved as the worker key"
    );
    assert_eq!(store.read_pairing_credential(false).unwrap().1.worker, "");
    assert_eq!(
        store
            .save_issued_worker_key_async(&second.revision, "wk-new", &cancel)
            .await,
        Ok(true)
    );
    assert_eq!(
        store
            .save_issued_worker_key_async(&second.revision, "wk-later", &cancel)
            .await,
        Ok(false)
    );
    assert_eq!(
        store.read_pairing_credential(false).unwrap().1.worker,
        "wk-new"
    );
}

/// A transport that takes pairing.json.lock while the request is in flight and lets
/// go of it only from a task on the same runtime, after the reply.
struct HoldsThePairingLock {
    lock_path: PathBuf,
}

impl UpstreamTransport for HoldsThePairingLock {
    fn send_heartbeat<'a>(
        &'a self,
        _server_url: &'a str,
        _token: &'a str,
        _payload: &'a HeartbeatPayload,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        Box::pin(async move {
            let held = file_lock::acquire_blocking(&self.lock_path, file_lock::LOCK_WAIT).unwrap();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let _ = held.unlock();
            });
            Ok(HeartbeatResponse {
                status: "ok".to_owned(),
                worker_id: 7,
                features: vec!["desktop_commands".to_owned()],
                ..HeartbeatResponse::default()
            })
        })
    }
}

/// The heartbeat's revision re-checks read pairing.json without its lock (it is only
/// ever replaced whole, by rename). With the lock held by a task on the same
/// current-thread runtime, a re-check that waited for the lock on the thread would
/// stop that task from letting go, and the heartbeat would give up after 10 s.
#[test]
fn the_heartbeat_rechecks_do_not_wait_for_the_pairing_lock() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let path = dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let known = rt.block_on(async {
            let transport = Arc::new(HoldsThePairingLock {
                lock_path: path.join("pairing.json.lock"),
            });
            let mgr = DesktopUpstreamManager::new(&path, "my-pc", kc, transport);
            mgr.send_once(SERVER, CancellationToken::new()).await;
            mgr.snapshot().commands_known
        });
        let _ = tx.send(known);
    });
    let started = Instant::now();
    let known = rx
        .recv_timeout(Duration::from_secs(20))
        .expect("the heartbeat never finished");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a re-check waited for the pairing lock on the executor thread: {:?}",
        started.elapsed()
    );
    assert!(known, "the reply was dropped by a failed re-check");
}

/// A shared keychain slot that holds this pairing's revision with no worker key must
/// not shadow the worker key saved later in this folder's own file.
#[tokio::test]
async fn a_shared_slot_does_not_shadow_a_worker_key_issued_later() {
    use cashpilot_desktop_app::Keychain;
    use cashpilot_desktop_runtime::keychain::{
        ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT, KEYRING_SERVICE, Secret,
    };
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let store = PairingStore::new(dir.path(), kc.as_ref());
    let p = store.publish_pairing("", SERVER, false, cred("")).unwrap();
    let account = if p.alternate {
        ACCOUNT_PAIRING_ALT
    } else {
        ACCOUNT_PAIRING
    };
    let shared = serde_json::json!({
        "revision": p.revision, "worker": "", "enrolment": "enr",
    });
    kc.set(
        KEYRING_SERVICE,
        account,
        &Secret::new(serde_json::to_string(&shared).unwrap()),
    )
    .unwrap();
    assert_eq!(store.read_pairing_credential(false).unwrap().1.worker, "");

    // Through the heartbeat, as a server that issues the key after the join does it.
    let transport = Arc::new(FakeUpstreamTransport::ok(issuing("wk-issued")));
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc.clone(), transport);
    mgr.send_once(SERVER, CancellationToken::new()).await;
    let (_, got) = store.read_pairing_credential(false).unwrap();
    assert_eq!(
        got.worker, "wk-issued",
        "the shared slot shadowed the issued key"
    );
    assert_eq!(got.enrolment, "enr");
    // The shared slot itself is never written.
    assert_eq!(
        kc.get(KEYRING_SERVICE, account).unwrap().expose(),
        serde_json::to_string(&shared).unwrap()
    );
}

// ---------------------------------------------------------------------------
// Round 5: credentials are used only when they are proven to be this folder's.

const FOREIGN_OWNER: &str = "00000000-0000-4000-8000-000000000001@/some/other/folder";

/// A data folder with its client ID, as the desktop app makes it, and its owner ID.
fn owned_folder() -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(dir.path(), None).unwrap();
    let owner = cashpilot_desktop_app::pairing_slot_owner_id(dir.path());
    assert!(!owner.is_empty());
    (dir, owner)
}

fn slot_names(alternate: bool) -> (&'static str, &'static str) {
    use cashpilot_desktop_runtime::keychain::{
        ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT, FALLBACK_PAIRING, FALLBACK_PAIRING_ALT,
    };
    if alternate {
        (ACCOUNT_PAIRING_ALT, FALLBACK_PAIRING_ALT)
    } else {
        (ACCOUNT_PAIRING, FALLBACK_PAIRING)
    }
}

fn stored(revision: &str, worker: &str, enrolment: &str, owner: &str) -> String {
    let mut v =
        serde_json::json!({ "revision": revision, "worker": worker, "enrolment": enrolment });
    if !owner.is_empty() {
        v["owner"] = serde_json::json!(owner);
    }
    serde_json::to_string(&v).unwrap()
}

fn set_shared(kc: &FakeKeychain, account: &str, raw: &str) {
    use cashpilot_desktop_app::Keychain;
    use cashpilot_desktop_runtime::keychain::{KEYRING_SERVICE, Secret};
    kc.set(KEYRING_SERVICE, account, &Secret::new(raw.to_owned()))
        .unwrap();
}

/// Another folder's shared entry for the same revision, with a worker key, is not
/// used: this folder keeps its own credential, and a key issued to it later is saved.
#[tokio::test]
async fn a_foreign_shared_worker_key_is_not_used() {
    let (dir, _) = owned_folder();
    let kc = Arc::new(FakeKeychain::new(true));
    let store = PairingStore::new(dir.path(), kc.as_ref());
    let p = store.publish_pairing("", SERVER, false, cred("")).unwrap();
    let (account, _) = slot_names(p.alternate);
    set_shared(
        &kc,
        account,
        &stored(&p.revision, "wk-foreign", "enr-foreign", FOREIGN_OWNER),
    );

    let (_, got) = store.read_pairing_credential(false).unwrap();
    assert_eq!(got.worker, "", "another folder's worker key was used");
    assert_eq!(got.enrolment, "enr");

    let transport = Arc::new(FakeUpstreamTransport::ok(issuing("wk-issued")));
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc.clone(), transport);
    mgr.send_once(SERVER, CancellationToken::new()).await;
    let (_, got) = store.read_pairing_credential(false).unwrap();
    assert_eq!(
        got.worker, "wk-issued",
        "the key issued to this folder was not saved"
    );
}

/// A same-revision fallback file tagged for another folder (a copy of another
/// folder's file) does not win over this folder's own shared entry, and is not used on
/// its own either.
#[test]
fn a_foreign_fallback_file_does_not_win() {
    let (dir, owner) = owned_folder();
    let kc = FakeKeychain::new(true);
    let store = PairingStore::new(dir.path(), &kc);
    let p = store.publish_pairing("", SERVER, false, cred("")).unwrap();
    let (account, fallback) = slot_names(p.alternate);
    std::fs::write(
        dir.path().join(fallback),
        stored(&p.revision, "wk-copied", "enr-copied", FOREIGN_OWNER),
    )
    .unwrap();
    set_shared(&kc, account, &stored(&p.revision, "wk-ours", "enr", &owner));
    let (_, got) = store.read_pairing_credential(false).unwrap();
    assert_eq!(got.worker, "wk-ours", "a copied fallback file won");

    set_shared(&kc, account, "");
    assert_eq!(
        store.read_pairing_credential(false).err(),
        Some(cashpilot_desktop_fleet::pairing::PairingStoreError::CredentialUnavailable),
        "a fallback file tagged for another folder was used"
    );
}

/// A credential Go wrote (no owner tag) keeps working without a new join. Taken from
/// the shared entry, it is migrated once into this folder's own file with this
/// folder's tag, and the folder no longer depends on the shared entry. An untagged
/// fallback file is tagged in place.
#[test]
fn a_go_credential_migrates_once_and_keeps_working() {
    let (dir, owner) = owned_folder();
    let kc = FakeKeychain::new(true);
    let store = PairingStore::new(dir.path(), &kc);
    let p = store.publish_pairing("", SERVER, false, cred("")).unwrap();
    let (account, fallback) = slot_names(p.alternate);
    let own_file = dir.path().join(fallback);

    // Go's shared entry, and no file of this folder's.
    std::fs::remove_file(&own_file).unwrap();
    set_shared(&kc, account, &stored(&p.revision, "wk-go", "enr-go", ""));
    let (_, got) = store.read_pairing_credential(false).unwrap();
    assert_eq!(
        (got.worker.as_str(), got.enrolment.as_str()),
        ("wk-go", "enr-go")
    );
    let migrated: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&own_file).expect("not migrated")).unwrap();
    assert_eq!(migrated["owner"], serde_json::json!(owner));
    assert_eq!(migrated["worker"], serde_json::json!("wk-go"));
    // The shared entry is never written, and is no longer needed.
    set_shared(
        &kc,
        account,
        &stored(&p.revision, "wk-foreign", "enr-x", FOREIGN_OWNER),
    );
    let (_, got) = store.read_pairing_credential(false).unwrap();
    assert_eq!(got.worker, "wk-go");

    // Go's fallback file: tagged in place.
    std::fs::write(&own_file, stored(&p.revision, "wk-go-file", "enr-f", "")).unwrap();
    let (_, got) = store.read_pairing_credential(false).unwrap();
    assert_eq!(got.worker, "wk-go-file");
    let tagged: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&own_file).unwrap()).unwrap();
    assert_eq!(tagged["owner"], serde_json::json!(owner));
}

/// Go's untagged shared entry is migrated only under the account-wide keychain lock,
/// read again under it. Here another data folder's desktop app replaces the entry with
/// its own tagged credential while it holds that lock; this folder must then not copy it.
#[test]
fn a_go_migration_waits_for_the_account_lock_and_reads_again() {
    let (dir, _owner) = owned_folder();
    let account_dir = TempDir::new().unwrap();
    let lock_path = account_dir.path().join("keychain.lock");
    let kc = Arc::new(FakeKeychain::new(true));
    kc.set_account_lock_path(Some(lock_path.clone()));
    let p = PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred(""))
        .unwrap();
    let (account, fallback) = slot_names(p.alternate);
    let own_file = dir.path().join(fallback);
    std::fs::remove_file(&own_file).unwrap();
    set_shared(&kc, account, &stored(&p.revision, "wk-go", "enr-go", ""));

    // The other folder's desktop app holds the account lock for its publication.
    let held = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    held.lock().unwrap();
    let before = file_lock::contested::count(&lock_path);
    let (path, kc2) = (dir.path().to_path_buf(), Arc::clone(&kc));
    let reader = std::thread::spawn(move || {
        PairingStore::new(&path, kc2.as_ref())
            .read_pairing_credential(false)
            .map(|(_, c)| c.worker)
    });
    let waited = Instant::now();
    while file_lock::contested::count(&lock_path) == before && !reader.is_finished() {
        assert!(
            waited.elapsed() < Duration::from_secs(5),
            "the read neither finished nor asked for the account lock"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    set_shared(
        &kc,
        account,
        &stored(&p.revision, "wk-go", "enr-go", FOREIGN_OWNER),
    );
    held.unlock().unwrap();

    assert_eq!(
        reader.join().unwrap(),
        Err(cashpilot_desktop_fleet::pairing::PairingStoreError::CredentialUnavailable),
        "the Go credential was taken without the account lock"
    );
    assert!(
        !own_file.exists(),
        "another folder's credential was copied into this folder"
    );
}

/// Two data folders with the same pairing (a copied Go data folder) and one untagged
/// Go entry. The migration only copies: neither folder tags, replaces or deletes the
/// entry, so the copy can neither take nor remove the original's credential, even when
/// it then leaves.
#[test]
fn a_copied_folder_cannot_retag_or_remove_the_go_entry() {
    use cashpilot_desktop_app::Keychain;
    use cashpilot_desktop_runtime::keychain::KEYRING_SERVICE;
    let (original, original_owner) = owned_folder();
    let (copy, copy_owner) = owned_folder();
    let kc = FakeKeychain::new(true);
    let p = PairingStore::new(original.path(), &kc)
        .publish_pairing("", SERVER, false, cred(""))
        .unwrap();
    let (account, fallback) = slot_names(p.alternate);
    std::fs::remove_file(original.path().join(fallback)).unwrap();
    for name in [PAIRING_FILE, CONFIG_FILE] {
        std::fs::copy(original.path().join(name), copy.path().join(name)).unwrap();
    }
    let go_entry = stored(&p.revision, "wk-go", "enr-go", "");
    set_shared(&kc, account, &go_entry);
    let entry = || {
        kc.get(KEYRING_SERVICE, account)
            .unwrap()
            .expose()
            .to_owned()
    };

    // The copy migrates first; the entry stays exactly as Go wrote it.
    let copy_store = PairingStore::new(copy.path(), &kc);
    let (_, got) = copy_store.read_pairing_credential(false).unwrap();
    assert_eq!(got.worker, "wk-go");
    assert_eq!(entry(), go_entry, "the copy retagged the Go entry");
    let copied: Value =
        serde_json::from_str(&std::fs::read_to_string(copy.path().join(fallback)).unwrap())
            .unwrap();
    assert_eq!(copied["owner"], serde_json::json!(copy_owner));

    // The original still gets its credential, and the entry is still untouched.
    let (_, got) = PairingStore::new(original.path(), &kc)
        .read_pairing_credential(false)
        .unwrap();
    assert_eq!(got.worker, "wk-go");
    assert_eq!(
        entry(),
        go_entry,
        "the original's migration retagged the Go entry"
    );
    let migrated: Value =
        serde_json::from_str(&std::fs::read_to_string(original.path().join(fallback)).unwrap())
            .unwrap();
    assert_eq!(migrated["owner"], serde_json::json!(original_owner));

    // The copy leaves: only its own file goes, and the Go entry stays.
    copy_store
        .publish_pairing(&p.revision, "", false, cred(""))
        .unwrap();
    assert_eq!(
        entry(),
        go_entry,
        "the copy's Leave removed or changed the Go entry"
    );
    assert!(original.path().join(fallback).exists());
}

// ---------------------------------------------------------------------------
// Round 8: refusals, supersession, revocation and bounded waits

/// Set one top-level key of a JSON file in `dir`.
fn set_json(dir: &Path, file: &str, key: &str, value: Value) {
    let path = dir.join(file);
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    v[key] = value;
    std::fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
}

/// The loop that stops because config.json no longer names its address leaves no
/// address behind: when the same address comes back, the next config sync starts a
/// loop again.
#[tokio::test]
async fn a_loop_stopped_by_a_config_change_is_started_again() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let cfg = serde_json::json!({ "upstreamUrl": SERVER });
    std::fs::write(dir.path().join(CONFIG_FILE), cfg.to_string()).unwrap();
    let transport = Arc::new(FakeUpstreamTransport::default());
    let mgr = Arc::new(DesktopUpstreamManager::new(
        dir.path(),
        "my-pc",
        kc,
        transport,
    ));
    let tick = Some(Duration::from_millis(20));
    mgr.start_upstream(tick).await;
    assert_eq!(mgr.snapshot().link_url, SERVER);

    // An unreadable config.json reads as no address, so the loop stops.
    std::fs::write(dir.path().join(CONFIG_FILE), b"{ not json").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !mgr.snapshot().link_url.is_empty() {
        assert!(Instant::now() < deadline, "the loop never stopped");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    std::fs::write(dir.path().join(CONFIG_FILE), cfg.to_string()).unwrap();
    assert!(
        mgr.sync_config_once(tick).await,
        "the config sync took the stopped loop for a running one"
    );
    assert_eq!(mgr.snapshot().link_url, SERVER);
    mgr.stop_upstream().await;
}

/// A stop leaves no address behind either: with `upstreamUrl` unchanged, the next
/// config sync starts the loop that the stop ended.
#[tokio::test]
async fn a_stopped_loop_is_started_again_by_the_next_sync() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let cfg = serde_json::json!({ "upstreamUrl": SERVER });
    std::fs::write(dir.path().join(CONFIG_FILE), cfg.to_string()).unwrap();
    let transport = Arc::new(FakeUpstreamTransport::default());
    let mgr = Arc::new(DesktopUpstreamManager::new(
        dir.path(),
        "my-pc",
        kc,
        transport,
    ));
    let tick = Some(Duration::from_secs(3600));
    assert!(mgr.sync_config_once(tick).await);
    assert!(!mgr.sync_config_once(tick).await);
    mgr.stop_upstream().await;
    assert!(mgr.snapshot().link_url.is_empty());
    assert!(
        mgr.sync_config_once(tick).await,
        "the config sync took the stopped loop for a running one"
    );
    assert_eq!(mgr.snapshot().link_url, SERVER);
    mgr.stop_upstream().await;
}

/// A refused revision whose suspension failed also lost this folder's key. The next
/// turn still saves the suspension: it does not wait for a key that is gone.
#[cfg(unix)]
#[tokio::test]
async fn a_refused_revision_is_suspended_after_its_key_is_gone() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let _ = cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(dir.path(), None);
    let p = PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let transport = Arc::new(FakeUpstreamTransport::failing(TransportError::Status {
        code: 401,
        body: String::new(),
        is_json: false,
    }));
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc.clone(), transport.clone());
    std::fs::write(dir.path().join("data").join("heartbeat.lock"), b"").unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::write(dir.path().join("probe"), b"").is_ok() {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipped: this user can write a read-only folder");
        return;
    }
    let cancel = CancellationToken::new();
    assert!(!mgr.send_once(SERVER, cancel.clone()).await);
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    // The folder's own copy of the key is gone, as a failed suspension leaves it.
    let (_, fallback) = slot_names(p.alternate);
    let _ = std::fs::remove_file(dir.path().join(fallback));
    assert!(!mgr.send_once(SERVER, cancel).await);
    assert_eq!(transport.sent_payloads().len(), 1);
    let now = PairingStore::new(dir.path(), kc.as_ref())
        .read_pairing()
        .unwrap()
        .unwrap();
    assert!(now.suspended, "the refusal was never saved");
}

/// A publication marks config.json before it writes pairing.json. A heartbeat whose
/// marker moved on while it read the live units sends nothing, even though
/// pairing.json still names its revision.
#[tokio::test]
async fn a_heartbeat_whose_marker_moved_on_sends_nothing() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let transport = Arc::new(FakeUpstreamTransport::default());
    let path = dir.path().to_path_buf();
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc, transport.clone())
        .with_extras_fn(Arc::new(move || {
            let path = path.clone();
            HeartbeatExtras {
                live_containers: Some(LiveReading::new(move || {
                    // Another process starts a publication now.
                    set_json(
                        &path,
                        CONFIG_FILE,
                        "pairingRevision",
                        serde_json::json!("rev-next"),
                    );
                    Ok(Vec::new())
                })),
                ..HeartbeatExtras::default()
            }
        }));
    assert!(!mgr.send_once(SERVER, CancellationToken::new()).await);
    assert!(
        transport.sent_payloads().is_empty(),
        "a heartbeat was sent for a revision being replaced"
    );
}

/// A transport that takes pairing.json.lock and replies with an issued worker key and
/// earnings. While the lock is held, another process replaces the pairing, then lets
/// go of the lock.
struct ReplacedDuringTheKeySave {
    dir: PathBuf,
}

impl UpstreamTransport for ReplacedDuringTheKeySave {
    fn send_heartbeat<'a>(
        &'a self,
        _server_url: &'a str,
        _token: &'a str,
        _payload: &'a HeartbeatPayload,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        Box::pin(async move {
            let held = file_lock::acquire_blocking(
                &self.dir.join("pairing.json.lock"),
                file_lock::LOCK_WAIT,
            )
            .unwrap();
            let dir = self.dir.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                set_json(
                    &dir,
                    PAIRING_FILE,
                    "revision",
                    serde_json::json!("rev-other"),
                );
                let _ = held.unlock();
            });
            Ok(HeartbeatResponse {
                features: vec!["desktop_commands".to_owned()],
                earnings: Some(serde_json::json!({ "total": 1 })),
                ..issuing("wk-issued")
            })
        })
    }
}

/// The issued-key save waits for the pairing locks. A pairing replaced during that
/// wait makes the reply the old server's: none of it is applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_is_dropped_when_the_pairing_changed_during_the_key_save() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred(""))
        .unwrap();
    let transport = Arc::new(ReplacedDuringTheKeySave {
        dir: dir.path().to_path_buf(),
    });
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc, transport);
    assert!(!mgr.send_once(SERVER, CancellationToken::new()).await);
    let snap = mgr.snapshot();
    assert!(
        !snap.commands_known,
        "the old server's features were applied"
    );
    assert!(
        snap.fleet_earnings.is_none(),
        "the old server's earnings were shown"
    );
}

/// Like [`ReplacedDuringTheKeySave`], but the other process has only started its
/// publication: it marks config.json with the next revision, and pairing.json still
/// names the old one when the lock is let go.
struct MarkedDuringTheKeySave {
    dir: PathBuf,
}

impl UpstreamTransport for MarkedDuringTheKeySave {
    fn send_heartbeat<'a>(
        &'a self,
        _server_url: &'a str,
        _token: &'a str,
        _payload: &'a HeartbeatPayload,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        Box::pin(async move {
            let held = file_lock::acquire_blocking(
                &self.dir.join("pairing.json.lock"),
                file_lock::LOCK_WAIT,
            )
            .unwrap();
            let dir = self.dir.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                set_json(
                    &dir,
                    CONFIG_FILE,
                    "pairingRevision",
                    serde_json::json!("rev-next"),
                );
                let _ = held.unlock();
            });
            Ok(HeartbeatResponse {
                features: vec!["desktop_commands".to_owned()],
                earnings: Some(serde_json::json!({ "total": 1 })),
                ..issuing("wk-issued")
            })
        })
    }
}

/// A publication that marked config.json during the issued-key save makes the reply
/// the old server's, even though pairing.json still names its revision: none of it is
/// applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_is_dropped_when_a_publication_started_during_the_key_save() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let first = PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred(""))
        .unwrap();
    let transport = Arc::new(MarkedDuringTheKeySave {
        dir: dir.path().to_path_buf(),
    });
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc.clone(), transport);
    assert!(!mgr.send_once(SERVER, CancellationToken::new()).await);
    let now = PairingStore::new(dir.path(), kc.as_ref())
        .read_pairing()
        .unwrap()
        .unwrap();
    assert_eq!(
        now.revision, first.revision,
        "control: pairing.json still names the old revision"
    );
    let snap = mgr.snapshot();
    assert!(
        !snap.commands_known,
        "the old server's features were applied"
    );
    assert!(
        snap.fleet_earnings.is_none(),
        "the old server's earnings were shown"
    );
}

/// A transport whose reply arrives after another process marked config.json with the
/// next revision. pairing.json still names the old one.
struct MarkedDuringTheSend {
    dir: PathBuf,
}

impl UpstreamTransport for MarkedDuringTheSend {
    fn send_heartbeat<'a>(
        &'a self,
        _server_url: &'a str,
        _token: &'a str,
        _payload: &'a HeartbeatPayload,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        Box::pin(async move {
            set_json(
                &self.dir,
                CONFIG_FILE,
                "pairingRevision",
                serde_json::json!("rev-next"),
            );
            Ok(HeartbeatResponse {
                status: "ok".to_owned(),
                worker_id: 1,
                features: vec!["desktop_commands".to_owned()],
                earnings: Some(serde_json::json!({ "total": 1 })),
                ..HeartbeatResponse::default()
            })
        })
    }
}

/// A publication that marked config.json while the heartbeat was out makes the reply
/// the old server's: none of it is applied.
#[tokio::test]
async fn a_reply_is_dropped_when_a_publication_started_during_the_send() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let transport = Arc::new(MarkedDuringTheSend {
        dir: dir.path().to_path_buf(),
    });
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc, transport);
    assert!(!mgr.send_once(SERVER, CancellationToken::new()).await);
    let snap = mgr.snapshot();
    assert!(
        !snap.commands_known,
        "the old server's features were applied"
    );
    assert!(
        snap.fleet_earnings.is_none(),
        "the old server's earnings were shown"
    );
}

/// A missing client ID is created under data/.client_id.lock. Another process that
/// holds that lock does not hold the heartbeat past its cancel.
#[test]
fn the_client_id_lock_does_not_hold_a_cancelled_heartbeat() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let held = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.path().join("data/.client_id.lock"))
        .unwrap();
    held.lock().unwrap();
    let transport = Arc::new(FakeUpstreamTransport::default());
    let path = dir.path().to_path_buf();
    let sent = transport.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mgr = DesktopUpstreamManager::new(&path, "my-pc", kc, sent);
            let cancel = CancellationToken::new();
            let stop = cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                stop.cancel();
            });
            let _ = tx.send(mgr.send_once(SERVER, cancel).await);
        });
    });
    let res = rx.recv_timeout(Duration::from_secs(3));
    let _ = held.unlock();
    let _ = worker.join();
    assert_eq!(
        res,
        Ok(false),
        "the heartbeat waited for the client ID lock past its cancel"
    );
    assert!(transport.sent_payloads().is_empty());
}

/// A suspension that cannot be saved revokes the revision for every credential
/// source: this folder's shared keychain entry for it is not handed out either. A new
/// publication lifts the revocation.
#[test]
fn a_revision_whose_suspension_failed_hands_out_no_credential() {
    let (dir, owner) = owned_folder();
    let kc = FakeKeychain::new(true);
    let store = PairingStore::new(dir.path(), &kc);
    let p = store
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let (account, _) = slot_names(p.alternate);
    set_shared(&kc, account, &stored(&p.revision, "wk-1", "enr", &owner));
    assert!(store.read_pairing_credential(false).is_ok(), "control");

    store.set_fail_pairing_writes(Some("disk full".to_owned()));
    assert!(
        store
            .update_pairing(&p.revision, |p| {
                p.suspended = true;
                Ok(())
            })
            .is_err()
    );
    store.set_fail_pairing_writes(None);
    let got = store.read_pairing_credential(false);
    assert!(
        matches!(
            got,
            Err(cashpilot_desktop_fleet::PairingStoreError::CredentialUnavailable)
        ),
        "the refused revision's key was handed out: {:?}",
        got.map(|(p, _)| p)
    );

    let next = store
        .publish_pairing(&p.revision, SERVER, false, cred("wk-2"))
        .unwrap();
    let (after, got) = store.read_pairing_credential(false).unwrap();
    assert_eq!(after.revision, next.revision);
    assert_eq!(got.worker, "wk-2");
}

/// A publication removes the replaced revision's shared entry only when it is
/// positively this folder's. Another folder's entry and Go's untagged entry stay.
#[test]
fn a_publication_retires_only_its_own_shared_entry() {
    use cashpilot_desktop_app::Keychain;
    use cashpilot_desktop_runtime::keychain::KEYRING_SERVICE;
    for (owner_of, kept) in [("ours", false), ("foreign", true), ("untagged", true)] {
        let (dir, owner) = owned_folder();
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        let p = store
            .publish_pairing("", SERVER, false, cred("wk-1"))
            .unwrap();
        let (account, _) = slot_names(p.alternate);
        let tag = match owner_of {
            "ours" => owner.clone(),
            "foreign" => FOREIGN_OWNER.to_owned(),
            _ => String::new(),
        };
        let raw = stored(&p.revision, "wk-1", "enr", &tag);
        set_shared(&kc, account, &raw);
        store
            .publish_pairing(&p.revision, SERVER, false, cred("wk-2"))
            .unwrap();
        let left = kc
            .get(KEYRING_SERVICE, account)
            .ok()
            .map(|s| s.expose().to_owned());
        if kept {
            assert_eq!(
                left.as_deref(),
                Some(raw.as_str()),
                "{owner_of} entry changed"
            );
        } else {
            assert!(
                left.is_none(),
                "this folder's replaced entry was left behind"
            );
        }
    }
}

/// A publication that stops at an unreadable config.json leaves the legacy firewall
/// prompt record as it was.
#[test]
fn an_unreadable_config_leaves_the_prompt_record() {
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);
    let prompt = dir.path().join("server-commands-firewall.json");
    let record = br#"{"program":"C:\\cashpilot.exe"}"#;
    std::fs::write(&prompt, record).unwrap();
    std::fs::write(dir.path().join(CONFIG_FILE), b"{ not json").unwrap();
    let res = PairingStore::new(dir.path(), &kc).publish_pairing("", SERVER, false, cred("wk-1"));
    assert!(res.is_err(), "published past an unreadable config.json");
    assert_eq!(std::fs::read(&prompt).unwrap(), record);
}

/// A transport that records the bearer token of each request.
#[derive(Default)]
struct RecordsTheToken {
    tokens: Mutex<Vec<String>>,
}

impl UpstreamTransport for RecordsTheToken {
    fn send_heartbeat<'a>(
        &'a self,
        _server_url: &'a str,
        token: &'a str,
        _payload: &'a HeartbeatPayload,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        Box::pin(async move {
            self.tokens.lock().unwrap().push(token.to_owned());
            Ok(issuing("wk-carry"))
        })
    }
}

/// A carry-over presents the worker key it was given, even when the pasted block also
/// names a fleet key.
#[tokio::test]
async fn a_carry_over_presents_its_worker_key() {
    use cashpilot_desktop_app::JoinRequest;
    use cashpilot_desktop_runtime::config::Pairing;
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);
    let transport = RecordsTheToken::default();
    let mut req = JoinRequest::new("", "enrol-key");
    req.block = format!("CASHPILOT_UI_URL={SERVER}\nCASHPILOT_API_KEY=fleet-key");
    let got = cashpilot_desktop_fleet::enrol_pairing(
        dir.path(),
        Vec::new(),
        &kc,
        &transport,
        &req,
        &Pairing::default(),
        Some("wk-carry"),
        "my-pc",
        "cid-1",
        "",
        CancellationToken::new(),
    )
    .await;
    assert!(got.is_ok(), "{got:?}");
    assert_eq!(
        *transport.tokens.lock().unwrap(),
        vec!["wk-carry".to_owned()]
    );
}

/// Saving the server's merge confirmation holds data/.client_id.lock. Another process
/// that holds that lock does not hold a cancelled heartbeat either.
#[test]
fn the_merge_confirmation_does_not_hold_a_cancelled_heartbeat() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    // A 2.x folder that reports under its hostname until the server confirms the merge.
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let identity = serde_json::json!({
        "id": "6f1c2d3e-4b5a-4c6d-8e7f-0123456789ab",
        "legacyHostname": "old-pc",
        "merged": false,
    });
    std::fs::write(
        dir.path().join("data/.client_id"),
        serde_json::to_vec(&identity).unwrap(),
    )
    .unwrap();
    // The running app has loaded, and so synced, its identity once. Without that, the
    // heartbeat's own load waits for the lock (bounded by its cancel) and never sends,
    // so the merge confirmation below would not be reached.
    let loaded =
        cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(dir.path(), None)
            .unwrap();
    assert!(!loaded.merged, "control: the merge is still pending");
    let held = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.path().join("data/.client_id.lock"))
        .unwrap();
    held.lock().unwrap();
    let transport = Arc::new(FakeUpstreamTransport::ok(HeartbeatResponse {
        status: "ok".to_owned(),
        worker_id: 7,
        client_id_merged: true,
        ..HeartbeatResponse::default()
    }));
    let path = dir.path().to_path_buf();
    let sent = transport.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mgr = DesktopUpstreamManager::new(&path, "my-pc", kc, sent);
            let cancel = CancellationToken::new();
            let stop = cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                stop.cancel();
            });
            mgr.send_once(SERVER, cancel).await;
            let _ = tx.send(());
        });
    });
    let res = rx.recv_timeout(Duration::from_secs(3));
    let _ = held.unlock();
    let _ = worker.join();
    let sent = transport.sent_payloads();
    assert_eq!(sent.len(), 1, "control: the heartbeat was sent");
    assert_eq!(
        sent[0].1.new_client_id.as_deref(),
        Some("6f1c2d3e4b5a4c6d8e7f0123456789ab"),
        "control: the heartbeat asked for the merge"
    );
    assert!(
        res.is_ok(),
        "the heartbeat waited for the client ID lock past its cancel"
    );
}

/// The owner ID that tags this folder's credential is read from `data/.client_id`
/// without `data/.client_id.lock`. The desktop app's identity lookup takes that lock
/// to sync an identity this process has not synced yet, and another process may hold
/// it, so the owner lookup must not wait for it while the pairing locks are held or on
/// a heartbeat's executor. The tag stays the desktop app's owner ID, byte for byte.
#[test]
fn the_owner_id_does_not_wait_for_the_client_id_lock() {
    let dir = TempDir::new().unwrap();
    // An identity written by an earlier process: on disk, never synced by this one.
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    let identity = serde_json::json!({
        "id": "6f1c2d3e-4b5a-4c6d-8e7f-0123456789ab",
        "merged": true,
    });
    std::fs::write(
        dir.path().join("data/.client_id"),
        serde_json::to_vec(&identity).unwrap(),
    )
    .unwrap();
    let held = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.path().join("data/.client_id.lock"))
        .unwrap();
    held.lock().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let path = dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let store = PairingStore::new(&path, kc.as_ref());
        let published = store.publish_pairing("", SERVER, false, cred("wk-1"));
        let _ = tx.send(published.map(|p| p.alternate));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let read =
            rt.block_on(store.read_pairing_credential_async(true, &CancellationToken::new()));
        let _ = tx.send(read.map(|(p, c)| {
            assert_eq!(c.worker, "wk-1");
            p.alternate
        }));
    });
    let published = rx.recv_timeout(Duration::from_secs(3));
    let read = published
        .is_ok()
        .then(|| rx.recv_timeout(Duration::from_secs(3)));
    let _ = held.unlock();
    let _ = worker.join();
    let alternate = published
        .expect("publishing waited for the client ID lock")
        .unwrap();
    let read_alternate = read
        .unwrap()
        .expect("the credential read waited for the client ID lock")
        .unwrap();
    assert_eq!(read_alternate, alternate);
    let (_, fallback) = slot_names(alternate);
    let tagged: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join(fallback)).unwrap()).unwrap();
    let owner = cashpilot_desktop_app::pairing_slot_owner_id(dir.path());
    assert!(!owner.is_empty());
    assert_eq!(tagged["owner"], serde_json::json!(owner));
}
