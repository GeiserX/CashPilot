use super::*;
use axum::body::Bytes;
use tokio::net::TcpListener;

const BTC: &str = "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq";
const KAS: &str = "kaspa:qqkqkzjvr7zwxxmjxjkmxxdwju9kjs6e9u82uh59z07vgaks6gg62v8707g73";
#[test]
fn addresses_and_precision() {
    assert!(address::valid("bitcoin", BTC));
    assert!(address::valid(
        "bitcoin",
        "1BoatSLRHtKNngkdXEeobR76b53LETtpyT"
    ));
    assert!(address::valid("kaspa", KAS));
    assert!(!address::valid("bitcoin", &BTC.replace("rr", "qp")));
    assert!(!address::valid("kaspa", &KAS.replace("qq", "qp")));
    assert_eq!(scale(1, 18), "1E-18");
    assert_eq!(scale(123000, 8), "0.00123");
    assert_eq!(scale(-100000000, 8), "-1");
    assert_eq!(scale(0, 8), "0");
    assert_eq!(
        scale(12345678901234567890123456789u128, 18),
        "12345678901.23456789012345679"
    );
    assert!(parse("solana", "", &json!({"result":{"value":true}})).is_none());
    assert!(parse("ethereum", "", &json!({"result":10})).is_none());
}
#[tokio::test]
async fn s6b2_live_rpc_and_explorer() {
    crate::worker_proxy::ensure_tls_provider();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let a = format!("0x{}", "ab".repeat(20));
    let b = format!("0x{}", "cd".repeat(20));
    let captured = Arc::new(Mutex::new(vec![]));
    let seen = captured.clone();
    let app=Router::new().fallback(move |method:Method,uri:Uri,body:Bytes|{
        let seen=seen.clone();
        async move{
            let mut seen=seen.lock().unwrap();
            seen.push((method,uri.clone(),serde_json::from_slice::<Value>(&body).unwrap_or_default()));
            let path=uri.path();
            if path=="/rpc"{
                return Json(if seen.len()==1{json!({"result":"0xde0b6b3a7640001"})}else{json!({"result":true})})
            }
            if path=="/etherscan"{
                return Json(json!({"status":"0","result":"bad key"}))
            }
            let count=seen.iter().filter(|(_,uri,_)|uri.path()==path).count();
            let stats=|n|json!({"tx_count":n,"funded_txo_count":n,"funded_txo_sum":n,"spent_txo_count":0,"spent_txo_sum":0});
            Json(json!({"address":BTC,"chain_stats":stats(if count==1{0}else{1}),"mempool_stats":stats(0)}))
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut chains = Chains::default();
    for (key, path) in [
        ("CASHPILOT_ONCHAIN_URL_ETHEREUM", "rpc"),
        ("CASHPILOT_ONCHAIN_URL_BITCOIN", "btc"),
        ("etherscan", "etherscan"),
    ] {
        chains
            .endpoints
            .insert(key.into(), format!("{base}/{path}"));
    }
    chains
        .endpoints
        .insert("CASHPILOT_ETHERSCAN_API_KEY".into(), "test".into());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for _ in 0..2 {
        assert_eq!(
            chains.balance(&client, "ethereum", &a).await["amount"],
            "1.000000000000000001"
        );
    }
    assert_eq!(
        chains.balance(&client, "ethereum", &b).await["detail"],
        "ValueError while reading the chain."
    );
    assert_eq!(
        chains.balance(&client, "ethereum", &b).await["detail"],
        "Backing off after a recent failure from this endpoint."
    );
    for fresh in [false, false, true] {
        assert_eq!(
            chains.receipt(&client, "bitcoin", BTC, fresh).await["arrived"],
            fresh
        );
    }
    assert_eq!(
        chains.receipt(&client, "ethereum", &a, false).await["reason"],
        "key_refused"
    );
    assert_eq!(
        chains.receipt(&client, "polygon", &b, false).await["reason"],
        "key_refused"
    );
    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0].0, Method::POST);
    assert_eq!(requests[0].1, "/rpc");
    assert_eq!(
        requests[0].2,
        json!({"jsonrpc":"2.0","id":1,"method":"eth_getBalance","params":[a,"latest"]})
    );
    assert_eq!(requests[1].2["params"][0], b);
    assert_eq!(requests[2].0, Method::GET);
    assert_eq!(requests[2].1.path(), format!("/btc/address/{BTC}"));
    assert_eq!(
        requests[4].1.to_string(),
        format!(
            "/etherscan?chainid=1&module=account&action=tokentx&address={a}&page=1&offset=100&sort=asc&apikey=test"
        )
    );
}

fn api(store: ServerStore, chains: Chains) -> Shared {
    use cashpilot_config::secrets::Secret;
    use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
    let auth = Arc::new(
        AuthState::new(
            Arc::new(store),
            Secret::new("x".repeat(48)),
            BearerKeys::default(),
            0.,
            SecureCookiePolicy::Never,
            false,
        )
        .unwrap(),
    );
    Arc::new(WorkerApi {
        auth,
        reveals: Default::default(),
        attempts: Default::default(),
        baselines: Default::default(),
        proxies: Default::default(),
        chains,
        uploads: Arc::new(crate::restore_uploads::RestoreUploads::new(None, None)),
    })
}

/// A service with no address of its own, and one that pays inside its account.
#[tokio::test]
async fn a_service_without_a_payout_address_is_not_asked_about() {
    use cashpilot_store_server::OpenOptions;
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    store.with_connection(|c| {
        c.execute("INSERT INTO deployments(slug,container_id,status) VALUES('ocean','external','external'),('honeygain','external','external')", []).unwrap();
    });
    let node = Node::new(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()).await;
    let Json(answer) = receipts(State(api(store, node.chains())), HeaderMap::new())
        .await
        .unwrap();
    assert_eq!(answer, json!({"receipts":{},"findings":{}}));
    assert_eq!(node.asked(), [""; 0]);
}

#[tokio::test]
async fn s6b2_overdue_checks_only_current_account_and_replaces_initial_receipt() {
    crate::worker_proxy::ensure_tls_provider();
    use cashpilot_store_server::OpenOptions;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    store.set_config("ocean_address", BTC).unwrap();
    store.with_connection(|c|{
        c.execute("INSERT INTO deployments(slug,container_id,status) VALUES('ocean','external','external')",[]).unwrap();
        for (account,retired) in [("active",0),("former",1)]{
            c.execute("INSERT INTO source_accounts(platform,source,account_id,retired) VALUES('ocean','server',?,?)",rusqlite::params![account,retired]).unwrap();
            for day in 14..=21{
                c.execute("INSERT INTO earnings(platform,source,account_id,date,currency,balance,daily_low,payout_address) VALUES('ocean','server',?,?,'BTC',?,?,?)",rusqlite::params![account,format!("2026-12-{day}"),day,day,if retired==0{BTC}else{"old"}]).unwrap();
            }
        }
    });
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app=Router::new().route(&format!("/address/{BTC}"),get(move |headers:HeaderMap|async move{
        assert!(headers.get("authorization").is_none());
        let n=usize::from(seen.fetch_add(1,Ordering::SeqCst)>=2);
        let stats=|n|json!({"tx_count":n,"funded_txo_count":n,"funded_txo_sum":n,"spent_txo_count":0,"spent_txo_sum":0});
        Json(json!({"address":BTC,"chain_stats":stats(n),"mempool_stats":stats(0)}))
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut chains = Chains::new(Some("2026-12-21T12:00:00Z".parse().unwrap()));
    chains
        .endpoints
        .insert("CASHPILOT_ONCHAIN_URL_BITCOIN".into(), base);
    let api = api(store, chains);
    let Json(first) = receipts(State(api.clone()), HeaderMap::new())
        .await
        .unwrap();
    assert_eq!(first["receipts"]["ocean"]["arrived"], false, "{first}");
    assert_eq!(first["findings"]["ocean"]["held_days"], 7, "{first}");
    assert_eq!(count.load(Ordering::SeqCst), 2);
    let Json(second) = receipts(State(api), HeaderMap::new()).await.unwrap();
    assert_eq!(second["receipts"]["ocean"]["arrived"], true);
    assert_eq!(second["findings"], json!({}));
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

const KAS_2: &str = "kaspa:qz0efmwpt789garsw290g47865tz73pwdm3fufqxymchvun9u8tjxlc3ue4s5";
const SEGWIT: &str = "bc1q0pp74ghs25vpn2ah6auz4vkehvzy8z8ddyzts7";
const LEGACY: &str = "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa";

/// One HTTP server for every explorer. It records each path it was asked for.
struct Node {
    base: String,
    asked: Arc<Mutex<Vec<String>>>,
    client: reqwest::Client,
}
impl Node {
    async fn new(answer: impl Fn(&str) -> Response + Clone + Send + Sync + 'static) -> Self {
        crate::worker_proxy::ensure_tls_provider();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(vec![]));
        let log = asked.clone();
        let app = Router::new().fallback(move |uri: Uri| {
            log.lock().unwrap().push(uri.path().to_owned());
            let answer = answer(uri.path());
            async move { answer }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            base,
            asked,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }
    /// Every chain on this server, below a path of its own.
    fn chains(&self) -> Chains {
        let mut chains = Chains::default();
        for (chain, path) in [
            ("BITCOIN", "btc"),
            ("KASPA", "kas"),
            ("SOLANA", "sol"),
            ("ETHEREUM", "eth"),
            ("POLYGON", "pol"),
            ("ETHEREUM_CLASSIC", "etc"),
        ] {
            chains.endpoints.insert(
                format!("CASHPILOT_ONCHAIN_URL_{chain}"),
                format!("{}/{path}", self.base),
            );
        }
        chains
    }
    async fn balance(&self, chain: &str, address: &str) -> Value {
        self.chains().balance(&self.client, chain, address).await
    }
    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}
fn outputs(funded: i64, spent: i64) -> Value {
    json!({"funded_txo_count":i64::from(funded != 0),"funded_txo_sum":funded,
        "spent_txo_count":i64::from(spent != 0),"spent_txo_sum":spent})
}
#[track_caller]
fn unreadable(answer: &Value, label: &str) {
    assert_eq!(answer["state"], "unreachable", "{label}: {answer}");
    assert_eq!(answer["amount"], Value::Null, "{label}: {answer}");
    assert_eq!(answer["pending"], Value::Null, "{label}: {answer}");
}

#[tokio::test]
async fn a_malformed_address_never_reaches_an_explorer() {
    for (chain, address) in [
        ("bitcoin", SEGWIT),
        ("bitcoin", &*SEGWIT.to_uppercase()),
        ("bitcoin", "bc1sw50qgdz25j"),
        ("bitcoin", LEGACY),
        ("bitcoin", "3J98t1WpEZ73CNmQviecrnyiWrnqRhWNLy"),
        (
            "bitcoin",
            "bc1p0xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqzk5jj0",
        ),
        ("kaspa", KAS_2),
    ] {
        assert!(address::valid(chain, address), "{chain} {address}");
    }
    let node = Node::new(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()).await;
    let typo = |address: &str, last: &str| format!("{}{last}", &address[..address.len() - 1]);
    for (chain, address) in [
        ("bitcoin", typo(SEGWIT, "x")),
        (
            "bitcoin",
            format!("{}{}", SEGWIT[..4].to_uppercase(), &SEGWIT[4..]),
        ),
        ("bitcoin", typo(LEGACY, "b")),
        // Of the test network, and with the checksum of another address version.
        (
            "bitcoin",
            "tb1qrp33g0q5c5txsp9arysrx4k6zdkfs4nce4xj0gdcccefvpysxf3q0sl5k7".into(),
        ),
        (
            "bitcoin",
            "bc1p0xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqh2y7hd".into(),
        ),
        ("kaspa", typo(KAS_2, "q")),
        ("kaspa", KAS_2.split_once(':').unwrap().1.into()),
        ("kaspa", SEGWIT.into()),
        ("bitcoin", KAS_2.into()),
    ] {
        let answer = node.balance(chain, &address).await;
        assert_eq!(answer["state"], "invalid", "{chain} {address}: {answer}");
        assert_eq!(answer["amount"], Value::Null);
    }
    assert_eq!(node.asked(), [""; 0]);
}

#[tokio::test]
async fn bitcoin_keeps_pending_money_apart() {
    for (chain, mempool, amount, pending) in [
        (
            outputs(313825056, 1),
            outputs(100, 1100),
            "3.13825055",
            "-0.00001",
        ),
        // Zero is an answer, not a missing one.
        (outputs(0, 0), outputs(0, 0), "0", "0"),
        (outputs(0, 0), outputs(5000, 0), "0", "0.00005"),
    ] {
        let body = json!({"address":SEGWIT,"chain_stats":chain,"mempool_stats":mempool});
        let node = Node::new(move |_| Json(body.clone()).into_response()).await;
        let answer = node.balance("bitcoin", &SEGWIT.to_uppercase()).await;
        assert_eq!(
            answer,
            json!({"state":"known","amount":amount,"pending":pending,"source":"127.0.0.1"})
        );
        assert_eq!(node.asked(), [format!("/btc/address/{SEGWIT}")]);
    }
}

#[tokio::test]
async fn bitcoin_figures_that_are_wrong_or_missing_are_unreadable_not_zero() {
    let odd = |key: &str, value: Value| {
        let mut block = outputs(0, 0);
        block[key] = value;
        block
    };
    let both = |chain: Value, mempool: Value| json!({"chain_stats":chain,"mempool_stats":mempool});
    let none = || outputs(0, 0);
    for body in [
        both(odd("spent_txo_count", json!(true)), none()),
        both(none(), odd("funded_txo_count", json!(1.0))),
        both(odd("spent_txo_sum", json!(-1)), none()),
        both(none(), odd("funded_txo_sum", json!("0"))),
        both(outputs(50, 100), none()),
        both(odd("funded_txo_sum", json!(50)), none()),
        both(odd("funded_txo_sum", Value::Null), none()),
        json!({"chain_stats":none()}),
        json!({"mempool_stats":none()}),
        json!({"address":LEGACY,"chain_stats":outputs(123456789, 0),"mempool_stats":none()}),
        json!([]),
        Value::Null,
    ] {
        let label = body.to_string();
        let node = Node::new(move |_| Json(body.clone()).into_response()).await;
        unreadable(&node.balance("bitcoin", SEGWIT).await, &label);
    }
    for status in [201, 204, 302, 400, 429, 500] {
        let body = both(none(), none());
        let node = Node::new(move |_| {
            let status = StatusCode::from_u16(status).unwrap();
            (status, Json(body.clone())).into_response()
        })
        .await;
        unreadable(
            &node.balance("bitcoin", SEGWIT).await,
            &format!("HTTP {status}"),
        );
    }
    let node = Node::new(|_| StatusCode::OK.into_response()).await;
    unreadable(&node.balance("bitcoin", SEGWIT).await, "no body");
}

#[tokio::test]
async fn kaspa_has_no_pending_money_and_refuses_odd_answers() {
    let node =
        Node::new(|_| Json(json!({"address":KAS_2,"balance":2588155946484_u64})).into_response())
            .await;
    assert_eq!(
        node.balance("kaspa", KAS_2).await,
        json!({"state":"known","amount":"25881.55946484","pending":null,"source":"127.0.0.1"})
    );
    assert_eq!(node.asked(), [format!("/kas/addresses/{KAS_2}/balance")]);
    for body in [
        json!({"address":KAS_2,"balance":"0"}),
        json!({"address":KAS_2,"balance":false}),
        json!({"address":KAS_2,"balance":-1}),
        json!({"address":KAS_2}),
        json!({"address":KAS,"balance":0}),
        json!({"balance":0}),
    ] {
        let label = body.to_string();
        let node = Node::new(move |_| Json(body.clone()).into_response()).await;
        unreadable(&node.balance("kaspa", KAS_2).await, &label);
    }
}

/// A Monero balance needs the private view key, so there is nothing to ask.
#[tokio::test]
async fn monero_is_never_asked() {
    let node = Node::new(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()).await;
    let balance = node.balance("monero", "public-payout-address").await;
    assert_eq!(node.asked(), [""; 0]);
    let entries = [json!({"slug":"pool","model":"external","chain":"monero",
        "address":"public-payout-address"})];
    let shown = cashpilot_payout_registry_api::balances(
        &json!({"observations":[{"chain":"monero","address":"public-payout-address",
            "balance":balance,"slug":"pool"}]}),
        &entries,
    );
    let shown = &shown["balances"]["pool"];
    assert_eq!(shown["state"], "unsupported", "{shown}");
    assert_eq!(shown["symbol"], "XMR");
    assert_eq!(shown["private"], true);
    assert_eq!(shown["amount"], Value::Null);
    assert!(
        shown["detail"]
            .as_str()
            .unwrap()
            .contains("private view key")
    );
}

#[tokio::test]
async fn a_rate_limit_waits_as_long_as_the_explorer_says() {
    for (header, seconds) in [
        ("600", 600),
        ("0600", 600),
        ("9999", 900),
        ("99999999999999999999999", 900),
        ("bad", 120),
        ("-1", 120),
    ] {
        let node = Node::new(move |_| {
            (StatusCode::TOO_MANY_REQUESTS, [("retry-after", header)]).into_response()
        })
        .await;
        let chains = node.chains();
        for _ in 0..2 {
            unreadable(
                &chains.balance(&node.client, "bitcoin", SEGWIT).await,
                header,
            );
        }
        assert_eq!(node.asked().len(), 1, "{header}");
        let until = chains.paused.lock().unwrap()[&format!("{}/btc", node.base)];
        let left = until.saturating_duration_since(Instant::now()).as_secs();
        assert!(
            (seconds - 20..=seconds).contains(&left),
            "{header}: {left} s"
        );
    }
}

#[tokio::test]
async fn one_failing_or_bad_address_does_not_stop_the_others() {
    const NAME: &str = "CASHPILOT_ONCHAIN_URL_BITCOIN";
    let node = Node::new(|path: &str| {
        if path.starts_with("/a/") {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        if path.starts_with("/kas/") {
            return Json(json!({"address":KAS_2,"balance":1})).into_response();
        }
        Json(json!({"chain_stats":outputs(0, 0),"mempool_stats":outputs(0, 0)})).into_response()
    })
    .await;
    let mut chains = node.chains();
    // The stored answer and the pause belong to one URL, and a new URL is asked at once.
    for (path, state, requests) in [
        ("b", "known", 1),
        ("a/", "unreachable", 2),
        ("c", "known", 3),
        ("a", "unreachable", 3),
        ("b", "known", 3),
    ] {
        chains
            .endpoints
            .insert(NAME.into(), format!("{}/{path}", node.base));
        let answer = chains.balance(&node.client, "bitcoin", SEGWIT).await;
        assert_eq!(answer["state"], state, "{path}: {answer}");
        assert_eq!(node.asked().len(), requests, "{path}");
    }
    for bad in [
        "",
        "file:///tmp/api",
        "https://xn--a.test/api",
        "https://example.test/api?",
        "https://example.test/api#",
        "https://example.test:99999/api",
        "https://user:word@example.test/api",
        "example.test/api",
    ] {
        chains.endpoints.insert(NAME.into(), bad.into());
        let answer = chains.balance(&node.client, "bitcoin", SEGWIT).await;
        assert_eq!(answer["state"], "unsupported", "{bad}: {answer}");
        assert!(answer["detail"].as_str().unwrap().contains(NAME), "{bad}");
        let other = chains.balance(&node.client, "kaspa", KAS_2).await;
        assert_eq!(other["amount"], "1E-8", "{bad}: {other}");
    }
}

/// A public explorer is free to use, so one host gets two requests at a time at most.
#[tokio::test]
async fn one_host_gets_two_requests_at_a_time() {
    crate::worker_proxy::ensure_tls_provider();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    // The number of requests in progress now, and the most there were.
    let load = Arc::new(Mutex::new((0, 0)));
    let pair = Arc::new(tokio::sync::Barrier::new(2));
    let busy = load.clone();
    let app = Router::new().fallback(move |uri: Uri| {
        let (busy, pair) = (busy.clone(), pair.clone());
        async move {
            {
                let mut busy = busy.lock().unwrap();
                busy.0 += 1;
                busy.1 = busy.1.max(busy.0);
            }
            // With one request at a time no pair ever meets, and the test ends below.
            pair.wait().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            busy.lock().unwrap().0 -= 1;
            let address = uri.path().split('/').nth(3).unwrap_or_default().to_owned();
            Json(json!({"address":address,"balance":0,
                "chain_stats":outputs(0, 0),"mempool_stats":outputs(0, 0)}))
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut chains = Chains::default();
    for (chain, path) in [("BITCOIN", "btc"), ("KASPA", "kas")] {
        chains.endpoints.insert(
            format!("CASHPILOT_ONCHAIN_URL_{chain}"),
            format!("{base}/{path}"),
        );
    }
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let answers = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(
            chains.balance(&client, "bitcoin", SEGWIT),
            chains.balance(&client, "bitcoin", LEGACY),
            chains.balance(&client, "kaspa", KAS),
            chains.balance(&client, "kaspa", KAS_2),
        )
    })
    .await
    .expect("two requests at a time");
    for answer in [answers.0, answers.1, answers.2, answers.3] {
        assert_eq!(answer["state"], "known", "{answer}");
    }
    assert_eq!(load.lock().unwrap().1, 2);
}

/// A new chain in the catalog needs a reader, or a place in the second list.
#[test]
fn every_payout_chain_of_the_catalog_is_known() {
    const READ: [&str; 6] = [
        "bitcoin",
        "ethereum",
        "ethereum-classic",
        "kaspa",
        "polygon",
        "solana",
    ];
    const NOT_READ: [&str; 8] = [
        "monero",
        "none",
        "base",
        "sia",
        "bittensor",
        "zksync-era",
        "pearl",
        "quantus",
    ];
    let declared: std::collections::BTreeSet<&str> = load_catalog()
        .services()
        .iter()
        .filter_map(|service| service.data()["payout"]["chain"].as_str())
        .collect();
    for chain in &declared {
        assert!(READ.contains(chain) || NOT_READ.contains(chain), "{chain}");
    }
    for chain in READ {
        assert!(declared.contains(chain), "no service pays on {chain}");
    }
}
