use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{Json, Router, extract::Path, routing::get};
use cashpilot_collectors_live::{
    Context, EndpointOverrides, ErrorKind, HttpClient, State, collect_one,
};
use serde_json::json;
use tokio::net::TcpListener;

async fn spawn_mock(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

/// Read the whole request (headers plus any Content-Length body) before answering.
/// On Windows, closing a socket that still holds unread request bytes sends a reset,
/// and that reset can destroy the response before the client reads it.
async fn read_http_request(stream: &tokio::net::TcpStream) -> bool {
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    let mut needed: Option<usize> = None;
    loop {
        if let Some(total) = needed {
            if request.len() >= total {
                return true;
            }
        } else if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
            let body_len = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            needed = Some(end + 4 + body_len);
            continue;
        }
        if stream.readable().await.is_err() {
            return false;
        }
        match stream.try_read(&mut chunk) {
            Ok(0) => return false,
            Ok(read) => request.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return false,
        }
    }
}

async fn write_http_response(stream: tokio::net::TcpStream, response: &[u8]) {
    let mut remaining = response;
    while !remaining.is_empty() {
        if stream.writable().await.is_err() {
            return;
        }
        match stream.try_write(remaining) {
            Ok(0) => return,
            Ok(written) => remaining = &remaining[written..],
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return,
        }
    }
}

#[tokio::test]
async fn live_pool_collectors_match_python_parity() {
    let router = Router::new()
        .route(
            "/v1/statsnap/{addr}",
            get(|Path(addr): Path<String>| async move {
                assert_eq!(addr, "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4");
                Json(json!({
                    "result": {
                        "unpaid": "0.00250000",
                        "hashrate_300s": 1200000000000.0,
                        "lastshare": 1766000000
                    }
                }))
            }),
        )
        .route(
            "/api/miner/{addr}/stats",
            get(|| async {
                Json(json!({
                    "amtDue": 500_000_000_000u64,
                    "amtPaid": 0u64,
                    "hash": 2500,
                    "lastHash": 1766000000u64,
                    "totalHashes": 10000u64
                }))
            }),
        )
        .route(
            "/api/stats_address",
            get(|| async {
                Json(json!({
                    "stats": {
                        "balance": "1500000000",
                        "hashrate": 5000,
                        "lastShare": 1766000000
                    }
                }))
            }),
        )
        .route(
            "/api/accounts/{addr}",
            get(|| async {
                Json(json!({
                    "stats": {
                        "balance": 2_500_000_000u64,
                        "lastShare": 1766000000
                    },
                    "currentHashrate": 45000000.0
                }))
            }),
        )
        .route(
            "/v4/address/{addr}",
            get(|| async {
                Json(json!({
                    "success": true,
                    "data": {
                        "fresh": false,
                        "balance": "12.5",
                        "balance_payable": "12.5",
                        "payment_threshold": "30"
                    }
                }))
            }),
        );

    let base = spawn_mock(router).await;
    let client = HttpClient::default();
    let overrides = EndpointOverrides::new()
        .with_base("ocean", &base)
        .with_base("supportxmr", &base)
        .with_base("herominers-kas", &base)
        .with_base("herominers-prl", &base)
        .with_base("herominers-quantus", &base)
        .with_base("2miners-etc", &base)
        .with_base("unmineable", &base);

    let now = Some(1766000100);

    // 1. ocean
    let cfg = BTreeMap::from([(
        "ocean_address".into(),
        "BC1QW508D6QEJXTDG4Y5R3ZARVARY0C5XW7KV8F3T4".into(),
    )]);
    let out = collect_one("ocean", &cfg, Context::default(), now, &client, &overrides).await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(0.0025));
    assert_eq!(out.currency.as_deref(), Some("BTC"));

    // 2. supportxmr
    let xmr_addr = "4".to_owned() + &"1".repeat(94);
    let cfg = BTreeMap::from([("supportxmr_address".into(), xmr_addr)]);
    let out = collect_one(
        "supportxmr",
        &cfg,
        Context::default(),
        now,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(0.5));
    assert_eq!(out.currency.as_deref(), Some("XMR"));

    // 3. herominers-kas
    let cfg = BTreeMap::from([(
        "herominers-kas_address".into(),
        "kaspa:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqkx9awp4e".into(),
    )]);
    let out = collect_one(
        "herominers-kas",
        &cfg,
        Context::default(),
        now,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(15.0));
    assert_eq!(out.currency.as_deref(), Some("KAS"));

    // herominers-prl
    let cfg = BTreeMap::from([(
        "herominers-prl_address".into(),
        "prl1ppcpm8s8f78yt90tupdfhmtmefncaru4sl07qp8d5c5wwehe82yjqg9v5gu".into(),
    )]);
    let out = collect_one(
        "herominers-prl",
        &cfg,
        Context::default(),
        now,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(15.0));
    assert_eq!(out.currency.as_deref(), Some("PRL"));

    // herominers-quantus
    let cfg = BTreeMap::from([(
        "herominers-quantus_address".into(),
        "qzjmcQVrYPcP4dUSCJuB7ASpoMbTqnphm2a9VwTbi45v1A3i6".into(),
    )]);
    let out = collect_one(
        "herominers-quantus",
        &cfg,
        Context::default(),
        now,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(0.0015));
    assert_eq!(out.currency.as_deref(), Some("QTC"));

    // 4. 2miners-etc
    let cfg = BTreeMap::from([(
        "2miners-etc_address".into(),
        "0x1234567890abcdef1234567890abcdef12345678".into(),
    )]);
    let out = collect_one(
        "2miners-etc",
        &cfg,
        Context::default(),
        now,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(2.5));
    assert_eq!(out.currency.as_deref(), Some("ETC"));

    // 5. unmineable
    let cfg = BTreeMap::from([
        (
            "unmineable_address".into(),
            "D7Y55R6Yoc1G8EECxkQ6SuSjTgGJJ7M6yD".into(),
        ),
        ("unmineable_coin".into(), "doge".into()),
    ]);
    let out = collect_one(
        "unmineable",
        &cfg,
        Context::default(),
        now,
        &client,
        &overrides,
    )
    .await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(12.5));
    assert_eq!(out.currency.as_deref(), Some("DOGE"));
}

#[tokio::test]
async fn ocean_network_exhaustion_is_transient() {
    let client = HttpClient::new(Duration::from_millis(200)).with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("ocean", "http://127.0.0.1:1");
    let cfg = BTreeMap::from([(
        "ocean_address".into(),
        "BC1QW508D6QEJXTDG4Y5R3ZARVARY0C5XW7KV8F3T4".into(),
    )]);
    let out = collect_one("ocean", &cfg, Context::default(), None, &client, &overrides).await;
    assert_eq!(out.error_kind, Some(ErrorKind::Transient), "{out:?}");
}

async fn spawn_ocean_retry_server() -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let task_hits = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let hits = Arc::clone(&task_hits);
            tokio::spawn(async move {
                let hit = hits.fetch_add(1, Ordering::SeqCst);
                if hit == 0 {
                    return;
                }
                if !read_http_request(&stream).await {
                    return;
                }
                let body = r#"{"result":{"unpaid":"0.00250000","hashrate_300s":1200000000000.0,"lastshare":1766000000}}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                write_http_response(stream, response.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}"), hits)
}

#[tokio::test]
async fn ocean_retries_connection_reset_before_reading() {
    let (base, hits) = spawn_ocean_retry_server().await;
    let client = HttpClient::new(Duration::from_secs(2)).with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("ocean", &base);
    let cfg = BTreeMap::from([(
        "ocean_address".into(),
        "BC1QW508D6QEJXTDG4Y5R3ZARVARY0C5XW7KV8F3T4".into(),
    )]);
    let out = collect_one("ocean", &cfg, Context::default(), None, &client, &overrides).await;
    assert_eq!(out.state, State::Reading, "{out:?}");
    assert_eq!(out.balance, Some(0.0025), "{out:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 2, "{out:?}");
}

const HEROMINERS_WALLETS: [(&str, &str); 3] = [
    (
        "herominers-kas",
        "kaspa:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
    ),
    (
        "herominers-prl",
        "prl1ppcpm8s8f78yt90tupdfhmtmefncaru4sl07qp8d5c5wwehe82yjqg9v5gu",
    ),
    (
        "herominers-quantus",
        "qzjmcQVrYPcP4dUSCJuB7ASpoMbTqnphm2a9VwTbi45v1A3i6",
    ),
];

async fn read_herominers(
    slug: &str,
    address: &str,
    base: &str,
    timeout: Duration,
) -> cashpilot_collectors_live::Output {
    collect_one(
        slug,
        &BTreeMap::from([(format!("{slug}_address"), address.to_owned())]),
        Context::default(),
        Some(1_766_000_000),
        &HttpClient::new(timeout).with_retry_backoff(Duration::ZERO),
        &EndpointOverrides::new().with_base(slug, base),
    )
    .await
}

/// Counts connections. Drops the first `drops` of them, then sends `response`,
/// or holds the connection open without an answer when there is none.
async fn spawn_raw_server(drops: usize, response: Option<String>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let task_hits = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let dropped = task_hits.fetch_add(1, Ordering::SeqCst) < drops;
            let response = response.clone();
            tokio::spawn(async move {
                if dropped || !read_http_request(&stream).await {
                    return;
                }
                match response {
                    Some(response) => write_http_response(stream, response.as_bytes()).await,
                    None => std::future::pending().await,
                }
            });
        }
    });
    (format!("http://{addr}"), hits)
}

#[tokio::test]
async fn herominers_retries_dropped_connections_before_reading() {
    let body = r#"{"stats":{"balance":"250000000","lastShare":"1766000000"}}"#;
    for (slug, address) in HEROMINERS_WALLETS {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (base, hits) = spawn_raw_server(2, Some(response)).await;
        let out = read_herominers(slug, address, &base, Duration::from_secs(5)).await;
        assert_eq!(out.state, State::Reading, "{slug} {out:?}");
        assert_eq!(hits.load(Ordering::SeqCst), 3, "{slug} {out:?}");
    }
}

#[tokio::test]
async fn herominers_timeout_is_transient_after_three_attempts() {
    for (slug, address) in HEROMINERS_WALLETS {
        let (base, hits) = spawn_raw_server(0, None).await;
        let out = read_herominers(slug, address, &base, Duration::from_millis(300)).await;
        assert_eq!(out.state, State::Error, "{slug} {out:?}");
        assert_eq!(out.error_kind, Some(ErrorKind::Transient), "{slug} {out:?}");
        assert_eq!(hits.load(Ordering::SeqCst), 3, "{slug} {out:?}");
    }
}

/// Nothing in Rust logs a request, so an address could only reach a log inside an
/// error text. No HeroMiners failure may name it, whatever the server sends back.
#[tokio::test]
async fn herominers_errors_never_name_the_payout_address() {
    for (slug, address) in HEROMINERS_WALLETS {
        let echo = |head: String| {
            format!(
                "{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{address}",
                address.len()
            )
        };
        let (bad_gateway, _) =
            spawn_raw_server(0, Some(echo(format!("HTTP/1.1 502 Unknown {address}")))).await;
        let (malformed, _) = spawn_raw_server(0, Some(echo(address.to_owned()))).await;
        for base in [
            bad_gateway.as_str(),
            malformed.as_str(),
            "http://127.0.0.1:1",
        ] {
            let out = read_herominers(slug, address, base, Duration::from_secs(5)).await;
            assert_eq!(out.state, State::Error, "{slug} {out:?}");
            assert_eq!(out.error_kind, Some(ErrorKind::Transient), "{slug} {out:?}");
            assert!(!out.error.is_empty(), "{slug}");
            let body = address.trim_start_matches("kaspa:");
            assert!(!format!("{out:?}").contains(body), "{slug} {out:?}");
        }
    }
}
