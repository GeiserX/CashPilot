//! End-to-end tests for background IP quality lookups on heartbeat, proxied exits, and proxy test.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    routing::post,
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::{
    outside::{Client, Failure, Settings},
    router::{ServerRouterConfig, build_routers_with_clients},
};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{TimeZone, Utc};
use rusqlite::params;
use serde_json::{Value, json};
use tower::ServiceExt;

const FLEET_KEY: &str = "fixture-fleet-key-ipq-test";
const ADMIN_KEY: &str = "fixture-admin-key-ipq-test";

#[derive(Default)]
struct RecordingClient {
    lookups: Mutex<Vec<(String, String)>>,
}

impl RecordingClient {
    fn snapshot(&self) -> Vec<(String, String)> {
        self.lookups.lock().unwrap().clone()
    }
}

#[async_trait]
impl Client for RecordingClient {
    async fn download(&self, _url: &str) -> Result<Vec<u8>, Failure> {
        Err(Failure::Unavailable)
    }

    async fn lookup(&self, source: &str, ip: &str, _secret: &str) -> Result<Value, Failure> {
        self.lookups
            .lock()
            .unwrap()
            .push((source.to_owned(), ip.to_owned()));
        Ok(json!({
            "status": "ok",
            ip: { "proxy": "no", "type": "Residential" }
        }))
    }

    async fn nodes(
        &self,
        _slug: &str,
        _config: &BTreeMap<String, String>,
    ) -> Result<Vec<Value>, Failure> {
        Ok(Vec::new())
    }

    async fn reward(
        &self,
        _slug: &str,
        _config: &BTreeMap<String, String>,
        _claim: bool,
    ) -> Result<cashpilot_collectors_live::providers::mysterium::ClaimOutcome, Failure> {
        Err(Failure::Unavailable)
    }
}

fn test_store() -> (tempfile::TempDir, Arc<ServerStore>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        },
    )
    .expect("open store");
    (dir, Arc::new(store))
}

fn build_test_routers(
    store: Arc<ServerStore>,
    client: Arc<RecordingClient>,
) -> cashpilot_server::router::ServerRouters {
    let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
    build_routers_with_clients(
        ServerRouterConfig {
            store,
            secret_key: Secret::new("fixture-secret-key-ipq-test"),
            bearer: BearerKeys {
                fleet: Some(Secret::new(FLEET_KEY)),
                admin: Some(Secret::new(ADMIN_KEY)),
                readonly: None,
                metrics: None,
            },
            session_epoch: 1.0,
            secure_cookie: SecureCookiePolicy::Never,
            trusted_proxy: false,
            base_path_proxies: Vec::new(),
            metrics_enabled: false,
            fleet_tls_enabled: true,
            collect_interval_minutes: 60,
            scheduler: None,
            rates: None,
            fixed_now: Some(now),
        },
        false,
        client,
        Settings {
            mode: String::new(),
            asn_url: String::new(),
            reputation_url: String::new(),
        },
    )
    .expect("build routers")
}

async fn send_heartbeat(
    routers: &cashpilot_server::router::ServerRouters,
    payload: Value,
) -> (StatusCode, Value) {
    send_heartbeat_with_key(routers, FLEET_KEY, payload).await
}

/// Join with the shared key, then confirm the worker's own key, as a worker does.
async fn join_fleet(
    routers: &cashpilot_server::router::ServerRouters,
    payload: Value,
) -> (i64, String) {
    let (st, body) = send_heartbeat(routers, payload.clone()).await;
    assert_eq!(st, StatusCode::OK);
    let own_key = body["worker_key"].as_str().unwrap().to_owned();
    let (st, _) = send_heartbeat_with_key(routers, &own_key, payload).await;
    assert_eq!(st, StatusCode::OK);
    (body["worker_id"].as_i64().unwrap(), own_key)
}

async fn send_heartbeat_with_key(
    routers: &cashpilot_server::router::ServerRouters,
    key: &str,
    payload: Value,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let resp = routers.fleet.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

async fn wait_for_lookups(client: &RecordingClient, min: usize) -> Vec<(String, String)> {
    for _ in 0..300 {
        let got = client.snapshot();
        if got.len() >= min {
            return got;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    client.snapshot()
}

#[tokio::test]
async fn heartbeat_and_proxy_test_queue_ip_quality_only_when_online_and_deduplicated() {
    let (_dir, store) = test_store();
    let client = Arc::new(RecordingClient::default());
    let routers = build_test_routers(store.clone(), client.clone());

    // 1. Default mode is "local" -> heartbeat must NOT trigger any online lookup.
    let (st, body) = send_heartbeat(
        &routers,
        json!({
            "name": "ipq-box",
            "client_id": "cid-ipq",
            "system_info": {
                "os": "linux",
                "egress_ip": "1.1.1.1",
                "containers_listed": true
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wid = body["worker_id"].as_i64().unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        client.snapshot().is_empty(),
        "local mode must not send online IP lookups"
    );

    // 2. Switch ip_checks to "online". Send heartbeat with public egress_ip -> 1 lookup.
    store.set_config("ip_checks", "online").unwrap();
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "ipq-box",
            "client_id": "cid-ipq",
            "system_info": {
                "os": "linux",
                "egress_ip": "8.8.8.8",
                "containers_listed": true
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let got = wait_for_lookups(&client, 1).await;
    assert_eq!(
        got.iter().filter(|(_, ip)| ip == "8.8.8.8").count(),
        1,
        "expected 1 lookup for 8.8.8.8, got: {got:?}"
    );

    // 3. Repeated heartbeat with same egress_ip -> still only 1 lookup (cached/deduped).
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "ipq-box",
            "client_id": "cid-ipq",
            "system_info": {
                "os": "linux",
                "egress_ip": "8.8.8.8",
                "containers_listed": true
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        client
            .snapshot()
            .iter()
            .filter(|(_, ip)| ip == "8.8.8.8")
            .count(),
        1,
        "repeated heartbeat must not re-lookup cached IP"
    );

    // 4. Phone worker & private IP -> 0 new lookups.
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "phone-ipq",
            "client_id": "cid-phone-ipq",
            "system_info": {"device_type": "android", "os": "android", "egress_ip": "9.9.9.9"},
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "ipq-box",
            "client_id": "cid-ipq",
            "system_info": {"os": "linux", "egress_ip": "192.168.1.10", "containers_listed": true},
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!client.snapshot().iter().any(|(_, ip)| ip == "9.9.9.9"));
    assert!(!client.snapshot().iter().any(|(_, ip)| ip == "192.168.1.10"));

    // 5. Proxied exits on heartbeat: static proxy queued, rotating proxy skipped.
    let static_def = store
        .fernet()
        .encrypt_value(
            &json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080, "rotating": false})
                .to_string(),
        )
        .unwrap();
    let rotating_def = store
        .fernet()
        .encrypt_value(
            &json!({"kind": "socks5", "host": "1.2.3.5", "port": 1080, "rotating": true})
                .to_string(),
        )
        .unwrap();
    store
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (10, ?1, '{}'), (11, ?2, '{}')",
                params![static_def, rotating_def],
            )?;
            conn.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (10, ?1, 'honeygain'), (11, ?1, 'earnapp')",
                [wid],
            )
        })
        .unwrap();

    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "ipq-box",
            "client_id": "cid-ipq",
            "system_info": {
                "os": "linux",
                "egress_ip": "8.8.8.8",
                "containers_listed": true,
                "proxied": [
                    {"proxy_id": 10, "slug": "honeygain", "exit_ip": "1.0.0.1"},
                    {"proxy_id": 11, "slug": "earnapp", "exit_ip": "4.2.2.1"}
                ]
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let got = wait_for_lookups(&client, 2).await;
    assert!(
        got.iter().any(|(_, ip)| ip == "1.0.0.1"),
        "expected static proxied exit 1.0.0.1 queued, got: {got:?}"
    );
    assert!(
        !got.iter().any(|(_, ip)| ip == "4.2.2.1"),
        "rotating proxied exit 4.2.2.1 must be skipped on heartbeat"
    );

    // 6. Proxy test on rotating proxy (id=11) DOES queue its exit_ip (4.2.2.2)!
    let mock_worker = Router::new().route(
        "/api/proxy-test",
        post(|| async {
            axum::Json(json!({
                "exit_ip": "4.2.2.2",
                "country": "US",
                "ms": 42
            }))
        }),
    );
    let lan_ip = std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("192.0.2.1:80")?;
            Ok(s.local_addr()?.ip())
        })
        .expect("local private ip");
    let listener = tokio::net::TcpListener::bind((lan_ip, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_worker).await;
    });

    // Update worker url and proxy_tunnel feature via heartbeat, and confirm its own key
    join_fleet(
        &routers,
        json!({
            "name": "ipq-box",
            "client_id": "cid-ipq",
            "url": format!("http://{addr}"),
            "system_info": {
                "os": "linux",
                "egress_ip": "8.8.8.8",
                "containers_listed": true,
                "features": ["proxy_tunnel"]
            },
            "containers": []
        }),
    )
    .await;

    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/proxies/11/test?worker_id={wid}"))
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
        .body(Body::empty())
        .unwrap();
    let resp = routers.ui.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let body = to_bytes(resp.into_body(), 65536).await.unwrap();
    assert_eq!(
        st,
        StatusCode::OK,
        "proxy test failed: {}",
        String::from_utf8_lossy(&body)
    );
    let got = wait_for_lookups(&client, 3).await;
    assert!(
        got.iter().any(|(_, ip)| ip == "4.2.2.2"),
        "expected proxy test exit 4.2.2.2 queued even for rotating proxy, got: {got:?}"
    );
    srv.abort();
}

#[tokio::test]
async fn heartbeat_rejects_non_public_3x_ranges_and_queues_public_ipv6() {
    let (_dir, store) = test_store();
    let client = Arc::new(RecordingClient::default());
    let routers = build_test_routers(store.clone(), client.clone());
    store.set_config("ip_checks", "online").unwrap();

    // Every address below is rejected by 3.x app/egress.py:public_ip and must
    // never be sent to an outside lookup service.
    let rejected = [
        "2002:c0a8:101::1",    // 6to4 (2002::/16, can carry LAN IPv4)
        "64:ff9b::192.0.2.1",  // NAT64 well-known (64:ff9b::/96)
        "64:ff9b:1::1",        // NAT64 local-use (64:ff9b:1::/48)
        "fec0::1",             // deprecated site-local (fec0::/10)
        "2001:db8::1",         // documentation (2001:db8::/32)
        "198.18.0.1",          // benchmarking (198.18.0.0/15)
        "240.0.0.1",           // reserved (240.0.0.0/4)
        "3fff::1",             // documentation (3fff::/20)
        "100::1",              // discard-only (100::/64)
        "2001:0:4136:e378::1", // Teredo inside 2001::/23
        "::ffff:192.168.1.1",  // IPv4-mapped private
        "ff02::1",             // multicast
    ];

    for (idx, addr) in rejected.iter().enumerate() {
        let (st, _) = send_heartbeat(
            &routers,
            json!({
                "name": format!("ipq-reject-{idx}"),
                "client_id": format!("cid-ipq-reject-{idx}"),
                "system_info": {
                    "os": "linux",
                    "egress_ip": addr,
                    "containers_listed": true
                },
                "containers": []
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        client.snapshot().is_empty(),
        "3.x-rejected ranges must never be looked up, got: {:?}",
        client.snapshot()
    );

    // Public IPv6 address must be accepted and looked up once.
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "ipq-v6-ok",
            "client_id": "cid-ipq-v6-ok",
            "system_info": {
                "os": "linux",
                "egress_ip": "2606:4700:4700::1111",
                "containers_listed": true
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let got = wait_for_lookups(&client, 1).await;
    assert_eq!(
        got.iter()
            .filter(|(_, ip)| ip == "2606:4700:4700::1111")
            .count(),
        1,
        "expected 1 lookup for public IPv6 2606:4700:4700::1111, got: {got:?}"
    );
}

#[derive(Default)]
struct SlowCountingClient {
    delay_ms: u64,
    in_flight: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
    total: std::sync::atomic::AtomicUsize,
    lookups: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl Client for SlowCountingClient {
    async fn download(&self, _url: &str) -> Result<Vec<u8>, Failure> {
        Err(Failure::Unavailable)
    }

    async fn lookup(&self, source: &str, ip: &str, _secret: &str) -> Result<Value, Failure> {
        use std::sync::atomic::Ordering;
        self.total.fetch_add(1, Ordering::SeqCst);
        let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(cur, Ordering::SeqCst);
        self.lookups
            .lock()
            .unwrap()
            .push((source.to_owned(), ip.to_owned()));
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(json!({ "status": "ok", ip: { "proxy": "no", "type": "Residential" } }))
    }

    async fn nodes(
        &self,
        _slug: &str,
        _config: &BTreeMap<String, String>,
    ) -> Result<Vec<Value>, Failure> {
        Ok(Vec::new())
    }

    async fn reward(
        &self,
        _slug: &str,
        _config: &BTreeMap<String, String>,
        _claim: bool,
    ) -> Result<cashpilot_collectors_live::providers::mysterium::ClaimOutcome, Failure> {
        Err(Failure::Unavailable)
    }
}

fn build_custom_routers(
    store: Arc<ServerStore>,
    client: Arc<dyn Client>,
    reputation_url: &str,
) -> cashpilot_server::router::ServerRouters {
    let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
    build_routers_with_clients(
        ServerRouterConfig {
            store,
            secret_key: Secret::new("fixture-secret-key-ipq-custom"),
            bearer: BearerKeys {
                fleet: Some(Secret::new(FLEET_KEY)),
                admin: Some(Secret::new(ADMIN_KEY)),
                readonly: None,
                metrics: None,
            },
            session_epoch: 1.0,
            secure_cookie: SecureCookiePolicy::Never,
            trusted_proxy: false,
            base_path_proxies: Vec::new(),
            metrics_enabled: false,
            fleet_tls_enabled: true,
            collect_interval_minutes: 60,
            scheduler: None,
            rates: None,
            fixed_now: Some(now),
        },
        false,
        client,
        Settings {
            mode: String::new(),
            asn_url: String::new(),
            reputation_url: reputation_url.to_owned(),
        },
    )
    .expect("build routers")
}

#[tokio::test]
async fn one_address_per_recorded_copy_and_bounded_custom_concurrency() {
    use std::sync::atomic::Ordering;

    // 1. Local mode with 150 config keys and 2,000 entries -> 0 lookups.
    {
        let (_dir, store) = test_store();
        let client = Arc::new(SlowCountingClient {
            delay_ms: 100,
            ..Default::default()
        });
        let routers = build_custom_routers(store.clone(), client.clone(), "https://rep.invalid/x");
        store.set_config("ip_checks", "local").unwrap();
        for i in 0..150 {
            store
                .set_config(&format!("fixture_k_{i}"), "fixture")
                .unwrap();
        }
        let (st, body) = send_heartbeat(
            &routers,
            json!({
                "name": "batch-local",
                "client_id": "cid-batch-local",
                "system_info": {"os": "linux", "containers_listed": true},
                "containers": []
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let wid = body["worker_id"].as_i64().unwrap();
        let def = store
            .fernet()
            .encrypt_value(
                &json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080, "rotating": false})
                    .to_string(),
            )
            .unwrap();
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO proxies (id, definition_encrypted, state) VALUES (7, ?1, '{}')",
                    [&def],
                )?;
                c.execute(
                    "INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (7, ?1, 'proxyrack')",
                    [wid],
                )
            })
            .unwrap();
        let px: Vec<Value> = (0..2000)
            .map(|i| {
                json!({
                    "slug": "proxyrack",
                    "proxy_id": 7,
                    "exit_ip": format!("9.1.{}.{}", i / 250, i % 250 + 1)
                })
            })
            .collect();
        let (st, _) = send_heartbeat(
            &routers,
            json!({
                "name": "batch-local",
                "client_id": "cid-batch-local",
                "system_info": {"os": "linux", "containers_listed": true, "proxied": px},
                "containers": []
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(client.total.load(Ordering::SeqCst), 0);
    }

    // 2. Online mode with custom URL, 1 recorded copy + 1 unreadable proxy, 2,000 entries ->
    //    at most 1 custom lookup and unreadable proxy skipped.
    {
        let (_dir, store) = test_store();
        let client = Arc::new(SlowCountingClient {
            delay_ms: 50,
            ..Default::default()
        });
        let routers = build_custom_routers(store.clone(), client.clone(), "https://rep.invalid/x");
        store.set_config("ip_checks", "online").unwrap();
        let (st, body) = send_heartbeat(
            &routers,
            json!({
                "name": "batch-one",
                "client_id": "cid-batch-one",
                "system_info": {"os": "linux", "containers_listed": true},
                "containers": []
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let wid = body["worker_id"].as_i64().unwrap();
        let def = store
            .fernet()
            .encrypt_value(
                &json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080, "rotating": false})
                    .to_string(),
            )
            .unwrap();
        store
            .with_connection(|c| {
                // Proxy 7 is valid non-rotating; Proxy 8 has an unreadable definition and is skipped.
                c.execute(
                    "INSERT INTO proxies (id, definition_encrypted, state) VALUES (7, ?1, '{}'), (8, 'not-valid-fernet', '{}')",
                    [&def],
                )?;
                c.execute(
                    "INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (7, ?1, 'proxyrack'), (8, ?1, 'honeygain')",
                    [wid],
                )
            })
            .unwrap();
        let mut px: Vec<Value> = (0..2000)
            .map(|i| {
                json!({
                    "slug": "proxyrack",
                    "proxy_id": 7,
                    "exit_ip": format!("9.2.{}.{}", i / 250, i % 250 + 1)
                })
            })
            .collect();
        px.push(json!({"slug": "honeygain", "proxy_id": 8, "exit_ip": "8.8.4.4"}));
        let (st, _) = send_heartbeat(
            &routers,
            json!({
                "name": "batch-one",
                "client_id": "cid-batch-one",
                "system_info": {"os": "linux", "containers_listed": true, "proxied": px},
                "containers": []
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let seen = client.lookups.lock().unwrap().clone();
        let custom_ips: Vec<&String> = seen
            .iter()
            .filter(|(src, _)| src == "custom_url")
            .map(|(_, ip)| ip)
            .collect();
        assert_eq!(
            custom_ips.len(),
            1,
            "expected at most 1 custom lookup for 1 recorded copy across 2,000 entries, got: {seen:?}"
        );
        assert!(
            !seen.iter().any(|(_, ip)| ip == "8.8.4.4"),
            "unreadable proxy definition must be skipped, got: {seen:?}"
        );
    }

    // 3. Online mode with custom URL, 10 recorded copies with 200 entries each (2,000 total) and
    //    slow 200ms lookup -> exactly 10 custom lookups and peak concurrent custom lookups <= 4.
    {
        let (_dir, store) = test_store();
        let client = Arc::new(SlowCountingClient {
            delay_ms: 200,
            ..Default::default()
        });
        let routers = build_custom_routers(store.clone(), client.clone(), "https://rep.invalid/x");
        store.set_config("ip_checks", "online").unwrap();
        let (st, body) = send_heartbeat(
            &routers,
            json!({
                "name": "batch-ten",
                "client_id": "cid-batch-ten",
                "system_info": {"os": "linux", "containers_listed": true},
                "containers": []
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let wid = body["worker_id"].as_i64().unwrap();
        let def = store
            .fernet()
            .encrypt_value(
                &json!({"kind": "socks5", "host": "1.2.3.4", "port": 1080, "rotating": false})
                    .to_string(),
            )
            .unwrap();
        store
            .with_connection(|c| {
                for pid in 1..=10i64 {
                    c.execute(
                        "INSERT INTO proxies (id, definition_encrypted, state) VALUES (?1, ?2, '{}')",
                        params![pid, def],
                    )?;
                    c.execute(
                        "INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (?1, ?2, 'proxyrack')",
                        params![pid, wid],
                    )?;
                }
                Ok::<(), rusqlite::Error>(())
            })
            .unwrap();
        let mut px: Vec<Value> = Vec::with_capacity(2000);
        for pid in 1..=10i64 {
            for j in 0..200 {
                px.push(json!({
                    "slug": "proxyrack",
                    "proxy_id": pid,
                    "exit_ip": format!("9.{}.{}.{}", 10 + pid, j / 200, j % 200 + 1)
                }));
            }
        }
        let (st, _) = send_heartbeat(
            &routers,
            json!({
                "name": "batch-ten",
                "client_id": "cid-batch-ten",
                "system_info": {"os": "linux", "containers_listed": true, "proxied": px},
                "containers": []
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        for _ in 0..60 {
            let custom_n = client
                .lookups
                .lock()
                .unwrap()
                .iter()
                .filter(|(s, _)| s == "custom_url")
                .count();
            if custom_n >= 10 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        let custom_n = client
            .lookups
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, _)| s == "custom_url")
            .count();
        assert_eq!(
            custom_n, 10,
            "expected exactly 10 custom lookups (1 per recorded copy)"
        );
        // Peak includes up to 4 custom + at most 1 serialized built-in lookup = at most 5.
        let peak = client.peak.load(Ordering::SeqCst);
        assert!(
            peak <= 5,
            "expected custom concurrency capped at 4 (plus at most 1 built-in), got peak={peak}"
        );
    }
}

#[tokio::test]
async fn dedupes_in_flight_address_and_skips_unrecorded_proxied_copy() {
    use std::sync::atomic::Ordering;

    let (_dir, store) = test_store();
    let client = Arc::new(SlowCountingClient {
        delay_ms: 250,
        ..Default::default()
    });
    let routers = build_custom_routers(store.clone(), client.clone(), "");
    store.set_config("ip_checks", "online").unwrap();

    // Send a heartbeat with only an unrecorded proxied copy (no egress_ip so built-in rate
    // limiting cannot mask an accidental lookup).
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "dedupe-box",
            "client_id": "cid-dedupe",
            "system_info": {
                "os": "linux",
                "containers_listed": true,
                "proxied": [
                    {"proxy_id": 99, "slug": "honeygain", "exit_ip": "8.8.4.4"}
                ]
            },
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !client
            .lookups
            .lock()
            .unwrap()
            .iter()
            .any(|(_, ip)| ip == "8.8.4.4"),
        "unrecorded proxied copy must never be looked up"
    );

    // Send 2 concurrent heartbeats with the same brand-new egress address.
    let payload = json!({
        "name": "dedupe-box",
        "client_id": "cid-dedupe",
        "system_info": {
            "os": "linux",
            "egress_ip": "1.1.1.1",
            "containers_listed": true
        },
        "containers": []
    });
    let (r1, r2) = tokio::join!(
        send_heartbeat(&routers, payload.clone()),
        send_heartbeat(&routers, payload),
    );
    assert_eq!(r1.0, StatusCode::OK);
    assert_eq!(r2.0, StatusCode::OK);

    tokio::time::sleep(Duration::from_millis(450)).await;
    let seen = client.lookups.lock().unwrap().clone();
    assert_eq!(
        seen.iter().filter(|(_, ip)| ip == "1.1.1.1").count(),
        1,
        "concurrent heartbeats for one address must trigger at most 1 in-flight lookup, got: {seen:?}"
    );
    assert!(
        !seen.iter().any(|(_, ip)| ip == "8.8.4.4"),
        "unrecorded proxied copy must never be looked up, got: {seen:?}"
    );
    assert_eq!(client.total.load(Ordering::SeqCst), 1);
}
