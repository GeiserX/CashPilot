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
    CONFIG_FILE, CONFIG_LOCK_FILE, DesktopConfig, PairingCredential,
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
/// holds `heartbeat.lock`.
#[tokio::test]
async fn traffic_counters_are_read_under_the_heartbeat_lock() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, cred("wk-1"))
        .unwrap();
    let transport = Arc::new(FakeUpstreamTransport::default());
    let lock_path = dir.path().join("heartbeat.lock");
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

/// Go `http.NewRequestWithContext` (upstream.go:366): the context covers the reply
/// body, so a server that sends its headers and then stalls cannot hold a cancelled
/// heartbeat.
#[tokio::test]
async fn a_cancelled_heartbeat_stops_reading_a_stalled_body() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 65536];
        let mut seen = Vec::new();
        // Read the request head and its JSON body (the body has no blank line).
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = sock.read(&mut buf).await.unwrap();
            seen.extend_from_slice(&buf[..n]);
        }
        sock.write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n{",
        )
        .await
        .unwrap();
        // Stall with the body unfinished.
        tokio::time::sleep(Duration::from_secs(60)).await;
        drop(sock);
    });
    let transport = HttpUpstreamTransport::new();
    let payload = HeartbeatPayload::default();
    let url = format!("http://127.0.0.1:{port}");
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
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
        HubState::new(conn, [7u8; 32], true, false, None)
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
