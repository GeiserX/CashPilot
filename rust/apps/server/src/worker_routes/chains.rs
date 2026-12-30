//! Public chain reads. State is scoped to the router and shared across requests.
//! Never pass the dashboard session or worker authentication to an explorer.
use super::*;
use chrono::{DateTime, Utc};
use num_bigint::BigUint;
use tokio::sync::Semaphore;

mod address;
mod explorer;
#[cfg(test)]
mod tests;

type Key = (String, String, String);
type Hit = (Instant, Value);
#[derive(Default)]
pub(super) struct Chains {
    balances: Mutex<HashMap<Key, Hit>>,
    paused: Mutex<HashMap<String, Instant>>,
    hosts: Mutex<HashMap<String, Arc<Semaphore>>>,
    receipts: explorer::Cache,
    // Tests substitute loopback HTTP servers without mutating the process environment.
    endpoints: HashMap<String, String>,
    pub(super) now: Option<DateTime<Utc>>,
}
impl Chains {
    pub(super) fn new(now: Option<DateTime<Utc>>) -> Self {
        Self {
            now,
            ..Default::default()
        }
    }
    fn setting(&self, k: &str, default: &str) -> String {
        self.endpoints
            .get(k)
            .cloned()
            .or_else(|| std::env::var(k).ok())
            .unwrap_or_else(|| default.to_owned())
            .trim()
            .to_owned()
    }
    fn endpoint(&self, chain: &str) -> Result<String, String> {
        let default = match chain {
            "bitcoin" => "https://mempool.space/api",
            "kaspa" => "https://api.kaspa.org",
            "solana" => "https://api.mainnet-beta.solana.com",
            "polygon" => "https://polygon-bor-rpc.publicnode.com",
            "ethereum-classic" => "https://geth-at.etc-network.info",
            _ => "https://ethereum-rpc.publicnode.com",
        };
        let name = format!(
            "CASHPILOT_ONCHAIN_URL_{}",
            chain.to_uppercase().replace('-', "_")
        );
        let value = self.setting(&name, default);
        if value.is_empty() {
            return Err(format!("Turned off by {name}."));
        }
        let base = value.trim_end_matches('/');
        if !value.contains(['?', '#'])
            && let Ok(u) = url::Url::parse(base)
            && matches!(u.scheme(), "http" | "https")
            && u.host().is_some()
            && u.port() != Some(0)
            && u.username().is_empty()
            && u.password().is_none()
        {
            return Ok(base.to_owned());
        }
        Err(format!(
            "{name} must be an HTTP or HTTPS base URL without credentials, a query or a fragment."
        ))
    }
    async fn balance(&self, client: &reqwest::Client, chain: &str, address: &str) -> Value {
        let fail = |state: &str, detail: &str| json!({"state":state,"detail":detail});
        if chain == "monero" {
            return Value::Null;
        }
        let endpoint = match self.endpoint(chain) {
            Ok(v) => v,
            Err(e) => return fail("unsupported", &e),
        };
        let address = address.trim();
        if !address::valid(chain, address) {
            return fail("invalid", "That address is not well formed for this chain.");
        }
        let address = if chain == "bitcoin" && address.starts_with("BC1") {
            address.to_lowercase()
        } else {
            address.to_owned()
        };
        let key = (chain.to_owned(), address.clone(), endpoint.clone());
        let cached = || {
            self.balances
                .lock()
                .unwrap()
                .get(&key)
                .filter(|(until, _)| *until > Instant::now())
                .map(|(_, v)| v.clone())
        };
        if let Some(v) = cached() {
            return v;
        }
        let host = url::Url::parse(&endpoint)
            .unwrap()
            .host_str()
            .unwrap()
            .to_owned();
        let sem = self
            .hosts
            .lock()
            .unwrap()
            .entry(host.clone())
            .or_insert_with(|| Arc::new(Semaphore::new(2)))
            .clone();
        let _permit = sem.acquire().await.unwrap();
        if let Some(v) = cached() {
            return v;
        }
        if self
            .paused
            .lock()
            .unwrap()
            .get(&endpoint)
            .is_some_and(|until| *until > Instant::now())
        {
            return fail(
                "unreachable",
                "Backing off after a recent failure from this endpoint.",
            );
        }
        let (amount, pending) = match read(client, chain, &endpoint, &address).await {
            Ok(v) => v,
            Err((error, delay)) => {
                let until = Instant::now() + Duration::from_secs(delay);
                self.paused
                    .lock()
                    .unwrap()
                    .entry(endpoint)
                    .and_modify(|v| *v = until.max(*v))
                    .or_insert(until);
                return fail("unreachable", &format!("{error} while reading the chain."));
            }
        };
        let out = json!({"state":"known","amount":amount,"pending":pending,"source":host});
        let now = Instant::now();
        let mut cache = self.balances.lock().unwrap();
        cache.retain(|_, (until, _)| *until > now);
        if cache.len() >= 512
            && let Some(k) = cache
                .iter()
                .min_by_key(|(_, v)| v.0)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&k);
        }
        cache.insert(key, (now + Duration::from_secs(300), out.clone()));
        out
    }
}

// Decimal division in app/onchain.py uses 28 significant digits, ties to even,
// and scientific notation below 1e-6. No intermediate floating point.
fn scale(raw: impl ToString, places: usize) -> String {
    let raw = raw.to_string();
    let sign = if raw.starts_with('-') { "-" } else { "" };
    let mut digits = raw.trim_start_matches('-').to_owned();
    if digits == "0" {
        return digits;
    }
    let mut exp = digits.len() as i32 - places as i32 - 1;
    if digits.len() > 28 {
        let tail = digits.split_off(28);
        if tail.as_bytes()[0] > b'5'
            || (tail.starts_with('5')
                && (tail[1..].contains(|c| c != '0') || digits.as_bytes()[27] % 2 == 1))
        {
            digits = (digits.parse::<u128>().unwrap() + 1).to_string();
            if digits.len() > 28 {
                exp += 1;
                digits.pop();
            }
        }
    } else {
        while digits.ends_with('0') && digits.len() as i32 > exp + 1 {
            digits.pop();
        }
    }
    if !(-6..28).contains(&exp) {
        if digits.len() > 1 {
            digits.insert(1, '.')
        }
        format!("{sign}{digits}E{exp:+}")
    } else if exp < 0 {
        format!("{sign}0.{}{digits}", "0".repeat((-exp - 1) as usize))
    } else {
        if digits.len() > exp as usize + 1 {
            digits.insert(exp as usize + 1, '.')
        }
        format!("{sign}{digits}")
    }
}
fn stats(v: &Value) -> Option<(i128, i128, i128, i128)> {
    let n = |k: &str| v[k].as_u64().map(i128::from);
    let (a, b, c, d) = (
        n("funded_txo_count")?,
        n("funded_txo_sum")?,
        n("spent_txo_count")?,
        n("spent_txo_sum")?,
    );
    ((a != 0 || b == 0) && (c != 0 || d == 0)).then_some((a, b, c, d))
}
fn parse(chain: &str, a: &str, v: &Value) -> Option<(String, Option<String>)> {
    let amount = match chain {
        "bitcoin" => {
            if v.get("address").is_some_and(|v| v != a) {
                return None;
            }
            let (_, fund, _, spent) = stats(&v["chain_stats"])?;
            let (_, incoming, _, outgoing) = stats(&v["mempool_stats"])?;
            return (fund >= spent)
                .then(|| (scale(fund - spent, 8), Some(scale(incoming - outgoing, 8))));
        }
        "kaspa" if v["address"] == a => scale(v["balance"].as_u64()?, 8),
        "kaspa" => return None,
        _ if v.get("error").is_some() => return None,
        "solana" => scale(v["result"]["value"].as_u64()?, 9),
        _ => {
            let hex = v["result"].as_str()?.strip_prefix("0x")?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            scale(BigUint::parse_bytes(hex.as_bytes(), 16)?, 18)
        }
    };
    Some((amount, None))
}
async fn read(
    client: &reqwest::Client,
    chain: &str,
    url: &str,
    a: &str,
) -> Result<(String, Option<String>), (&'static str, u64)> {
    let req = match chain {
        "bitcoin" => client.get(format!("{url}/address/{a}")),
        "kaspa" => client.get(format!("{url}/addresses/{a}/balance")),
        _ => {
            let (method, params) = if chain == "solana" {
                ("getBalance", json!([a]))
            } else {
                ("eth_getBalance", json!([a, "latest"]))
            };
            client
                .post(url)
                .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        }
    };
    let response = req.send().await.map_err(|e| {
        (
            match (e.is_timeout(), e.is_connect()) {
                (true, true) => "ConnectTimeout",
                (true, false) => "ReadTimeout",
                (_, true) => "ConnectError",
                _ => "RemoteProtocolError",
            },
            120,
        )
    })?;
    if !response.status().is_success() {
        let retry = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| {
                response.status() == 429 && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())
            })
            .map_or(120, |v| v.parse::<u64>().unwrap_or(900).min(900));
        return Err(("HTTPStatusError", retry));
    }
    if matches!(chain, "bitcoin" | "kaspa") && response.status() != 200 {
        return Err(("ValueError", 120));
    }
    let v = crate::outside::explorer_json(response)
        .await
        .ok_or(("JSONDecodeError", 120))?;
    parse(chain, a, &v).ok_or(("ValueError", 120))
}

fn history(store: &ServerStore, slug: &str, date: &str) -> rusqlite::Result<Vec<Value>> {
    store.with_connection(|c|{
        let mut q=c.prepare("SELECT date,daily_low,balance,currency,payout_address FROM earnings e JOIN source_accounts a USING(platform,source,account_id) WHERE platform=? AND source='server' AND a.retired=0 AND date>=date(?,'-90 days') ORDER BY date ASC")?;
        q.query_map([slug,date],|r|Ok(json!({"date":r.get::<_,String>(0)?,"daily_low":r.get::<_,Option<f64>>(1)?,"balance":r.get::<_,Option<f64>>(2)?,"currency":r.get::<_,Option<String>>(3)?,"payout_address":r.get::<_,Option<String>>(4)?})))?.collect()
    })
}
pub(crate) fn chain_http_client(receipts: bool) -> Result<reqwest::Client, String> {
    crate::worker_proxy::outbound_client_builder()
        .map_err(|_| "tls config".to_owned())?
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(if receipts { 10 } else { 8 }))
        .build()
        .map_err(|_| "http client build failed".to_owned())
}

pub(super) async fn balances(State(api): State<Shared>, headers: HeaderMap) -> Reply {
    report(api, headers, false).await
}
pub(super) async fn receipts(State(api): State<Shared>, headers: HeaderMap) -> Reply {
    report(api, headers, true).await
}
async fn report(api: Shared, headers: HeaderMap, receipts: bool) -> Reply {
    let Json(registry) = readings::registry(State(api.clone()), headers).await?;
    let entries = rows(&registry["entries"]);
    let mut tasks = tokio::task::JoinSet::new();
    let client = chain_http_client(receipts).map_err(internal)?;
    for row in entries {
        let (Some(a), Some(c)) = (text(&row["address"]), text(&row["chain"])) else {
            continue;
        };
        if !matches!(row["model"].as_str(), Some("external" | "minted"))
            || (!receipts
                && !matches!(
                    c,
                    "bitcoin"
                        | "kaspa"
                        | "solana"
                        | "polygon"
                        | "ethereum"
                        | "ethereum-classic"
                        | "monero"
                ))
        {
            continue;
        }
        let (a, c, slug) = (
            a.to_owned(),
            c.to_owned(),
            row["slug"].as_str().unwrap_or_default().to_owned(),
        );
        let api = api.clone();
        let client = client.clone();
        tasks.spawn(async move {
            let v = if receipts {
                api.chains.receipt(&client, &c, &a, false).await
            } else {
                api.chains.balance(&client, &c, &a).await
            };
            (slug, c, a, v)
        });
    }
    let mut observations = Vec::new();
    let mut results = json!({});
    while let Some(out) = tasks.join_next().await {
        let (slug, c, a, v) = out.map_err(internal)?;
        if receipts {
            results[slug] = v
        } else {
            observations.push(json!({"chain":c,"address":a,"balance":v,"slug":slug}));
        }
    }
    if !receipts {
        return Ok(Json(cashpilot_payout_registry_api::balances(
            &json!({"observations":observations}),
            entries,
        )));
    }
    let now = api.chains.now.unwrap_or_else(Utc::now).to_rfc3339();
    let mut findings = json!({});
    for e in entries {
        let Some(slug) = text(&e["slug"]) else {
            continue;
        };
        if results[slug]["arrived"] != false {
            continue;
        }
        let Some(svc) = load_catalog().get(slug) else {
            continue;
        };
        if svc.data()["cashout"]["min_fixed"] != true {
            continue;
        }
        let read_history = || history(api.store(), slug, &now);
        let Ok(before) = read_history() else {
            eprintln!("Could not read payout history for {slug}");
            continue;
        };
        let c = text(&e["chain"]).unwrap_or_default();
        let a = text(&e["address"]).unwrap_or_default();
        let Some(warning) = cashpilot_payout_registry_api::candidate(
            &json!({"services":[svc.data()],"history":{(slug):before},"now":now}),
            slug,
            c,
            a,
        ) else {
            continue;
        };
        let fresh = api.chains.receipt(&client, c, a, true).await;
        if fresh["state"] == "known" {
            if fresh["arrived"] == false {
                match read_history() {
                    Ok(after) if after == before => findings[slug] = warning,
                    Ok(_) => {}
                    Err(_) => {
                        eprintln!("Could not recheck payout history for {slug}");
                        continue;
                    }
                }
            }
            results[slug] = fresh;
        }
    }
    Ok(Json(json!({"receipts":results,"findings":findings})))
}

#[cfg(test)]
mod proxy_tests {
    use super::chain_http_client;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn chain_http_client_routes_through_configured_http_proxy_never_direct() {
        const CHILD_ENV: &str = "CASHPILOT_TEST_CHAIN_PROXY_TARGET";
        if let Ok(target) = std::env::var(CHILD_ENV) {
            let client = chain_http_client(false).expect("chain_http_client must build");
            let body: serde_json::Value = client
                .get(&target)
                .send()
                .await
                .expect("proxied chain request must succeed")
                .json()
                .await
                .unwrap();
            assert_eq!(body, serde_json::json!({"via": "http-proxy"}));
            return;
        }

        let direct_hits = Arc::new(Mutex::new(0usize));
        let dh = direct_hits.clone();
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = target_listener.accept().await {
                *dh.lock().unwrap() += 1;
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 16\r\nConnection: close\r\n\r\n{\"via\":\"direct\"}",
                    )
                    .await;
            }
        });

        let proxy_hits = Arc::new(Mutex::new(0usize));
        let ph = proxy_hits.clone();
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = proxy_listener.accept().await {
                *ph.lock().unwrap() += 1;
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 20\r\nConnection: close\r\n\r\n{\"via\":\"http-proxy\"}",
                    )
                    .await;
            }
        });

        let exe = std::env::current_exe().unwrap();
        let status = tokio::task::spawn_blocking(move || {
            std::process::Command::new(exe)
                .arg("--exact")
                .arg("worker_routes::chains::proxy_tests::chain_http_client_routes_through_configured_http_proxy_never_direct")
                .env_remove("http_proxy")
                .env_remove("https_proxy")
                .env_remove("HTTPS_PROXY")
                .env_remove("all_proxy")
                .env_remove("ALL_PROXY")
                .env_remove("no_proxy")
                .env_remove("NO_PROXY")
                .env("HTTP_PROXY", format!("http://{proxy_addr}"))
                .env(CHILD_ENV, format!("http://{target_addr}/rpc"))
                .status()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(status.success(), "chain_http_client proxy child failed");
        assert_eq!(
            *direct_hits.lock().unwrap(),
            0,
            "chain reads must make 0 direct hits"
        );
        assert_eq!(
            *proxy_hits.lock().unwrap(),
            1,
            "chain reads must hit the configured proxy"
        );
    }
}
