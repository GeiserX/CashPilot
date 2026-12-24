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

#[tokio::test]
async fn s6b2_overdue_checks_only_current_account_and_replaces_initial_receipt() {
    crate::worker_proxy::ensure_tls_provider();
    use cashpilot_config::secrets::Secret;
    use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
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
    let api = Arc::new(WorkerApi {
        auth,
        reveals: Default::default(),
        attempts: Default::default(),
        baselines: Default::default(),
        proxies: Default::default(),
        chains,
        uploads: Arc::new(crate::restore_uploads::RestoreUploads::new(None, None)),
    });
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
