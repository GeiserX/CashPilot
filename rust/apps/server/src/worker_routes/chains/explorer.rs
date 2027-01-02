use super::*;
use std::collections::HashSet;

#[cfg(test)]
mod tests;

const BAD: &str = "The explorer sent an answer CashPilotClub could not read.";
const LIMITED: &str = "rate_limited";
const FAILED: &str = "explorer_failed";
const ETHERSCAN: &str = "https://api.etherscan.io/v2/api";
type Failure = (&'static str, String);
type Answer = Result<Option<bool>, Failure>;
#[derive(Default)]
struct State {
    hits: HashMap<Key, (Instant, Value, Instant)>,
    reading: HashSet<Key>,
    paused: HashMap<(String, String), (Instant, &'static str)>,
}
#[derive(Default)]
pub(super) struct Cache {
    state: Mutex<State>,
    pace: tokio::sync::Mutex<Option<Instant>>,
}
struct Reading<'a>(&'a Cache, Key);
impl Drop for Reading<'_> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().reading.remove(&self.1);
    }
}
fn bad() -> Failure {
    (FAILED, BAD.into())
}
fn key_wide(reason: &str) -> bool {
    matches!(reason, LIMITED | "key_refused")
}
fn paused(state: &State, url: &str, c: &str) -> Option<Failure> {
    state
        .paused
        .get(&(url.into(), c.into()))
        .filter(|(end, _)| *end > Instant::now())
        .map(|(_, why)| {
            (
                *why,
                "Backing off after a recent failure from this explorer.".into(),
            )
        })
}
impl Chains {
    pub(super) async fn receipt(
        &self,
        client: &reqwest::Client,
        chain: &str,
        original: &str,
        fresh: bool,
    ) -> Value {
        let chain = chain.to_lowercase();
        let c = chain.as_str();
        let result = |state: &str,
                      arrived: Option<bool>,
                      host: Option<&str>,
                      reason: Option<&str>,
                      detail: Option<&str>| json!({"chain":c,"address":original,"state":state,"arrived":arrived,"source":host,"reason":reason,"detail":detail});
        let fail = |state, why, msg: &str| result(state, None, None, Some(why), Some(msg));
        match c {
            "bitcoin" | "ethereum" | "polygon" | "kaspa" => {}
            "ethereum-classic" => {
                return fail(
                    "unsupported",
                    "ethereum_classic",
                    "No explorer CashPilotClub can use lists Ethereum Classic transfers.",
                );
            }
            "solana" => {
                return fail(
                    "unsupported",
                    "solana",
                    "A Solana token payout lands in a token account this address's history does not list.",
                );
            }
            "monero" => {
                return fail(
                    "unsupported",
                    "monero",
                    "Monero transfers are private by design.",
                );
            }
            _ => {
                return fail(
                    "unsupported",
                    "no_explorer",
                    "No explorer is configured for this chain.",
                );
            }
        }
        let invalid = || {
            fail(
                "invalid",
                "invalid_address",
                "That address is not well formed for this chain.",
            )
        };
        let raw = original.trim();
        if !address::valid(c, raw) {
            return invalid();
        }
        let mut url = match self.endpoint(c) {
            Ok(v) => v,
            Err(e) => return fail("unsupported", "chain_off", &e),
        };
        let evm = matches!(c, "ethereum" | "polygon");
        let a = if evm || raw.starts_with("BC1") {
            raw.to_lowercase()
        } else {
            raw.into()
        };
        if c == "kaspa" {
            let b = self.balance(client, c, &a).await;
            return if b["state"] != "known" {
                fail(
                    "unreachable",
                    FAILED,
                    "The Kaspa balance could not be read.",
                )
            } else if b["amount"] != "0" {
                result("known", Some(true), b["source"].as_str(), None, None)
            } else {
                fail(
                    "unreachable",
                    "kaspa_history",
                    "Kaspa's explorer cannot list an address's full history; only a balance above zero shows a receipt.",
                )
            };
        }
        let mut token = String::new();
        if evm {
            if a[2..].bytes().all(|b| b == b'0') {
                return invalid();
            }
            token = self.setting("CASHPILOT_ETHERSCAN_API_KEY", "");
            if token.is_empty() {
                return fail(
                    "no_key",
                    "no_key",
                    "Set CASHPILOT_ETHERSCAN_API_KEY to your own Etherscan API key.",
                );
            }
            url = self
                .endpoints
                .get("etherscan")
                .cloned()
                .unwrap_or_else(|| ETHERSCAN.into());
        }
        let host = url::Url::parse(&url)
            .unwrap()
            .host_str()
            .unwrap()
            .to_owned();
        let incomplete = || {
            result(
                "unreachable",
                None,
                Some(&host),
                Some("incomplete"),
                Some("Not decided: the history is incomplete or pending."),
            )
        };
        let key = (c.to_owned(), a.clone(), url.clone());
        let cache = &self.receipts;
        {
            let mut s = cache.state.lock().unwrap();
            let now = Instant::now();
            if let Some((expires, v, retry)) = s.hits.get(&key) {
                if !fresh && *expires > now {
                    let mut hit = v.clone();
                    hit["address"] = json!(original);
                    return hit;
                }
                if *retry > now {
                    return incomplete();
                }
            }
            if s.reading.contains(&key) {
                return incomplete();
            }
            if let Some((why, msg)) = paused(&s, &url, c) {
                return fail("unreachable", why, &msg);
            }
            s.reading.insert(key.clone());
        }
        let _guard = Reading(cache, key.clone());
        let answer = if evm {
            cache.etherscan(client, &url, c, &a, &token).await
        } else {
            get(client.get(format!("{url}/address/{a}")))
                .await
                .and_then(|v| esplora(&v, &a))
        };
        let mut s = cache.state.lock().unwrap();
        let now = Instant::now();
        let arrived = match answer {
            Ok(v) => v,
            Err((why, msg)) => {
                if !msg.starts_with("Backing off") {
                    let until = now + Duration::from_secs(300);
                    s.paused.insert((url.clone(), chain.clone()), (until, why));
                    if evm && key_wide(why) {
                        for slug in ["polygon", "ethereum"] {
                            s.paused.insert((url.clone(), slug.into()), (until, why));
                        }
                    }
                }
                return fail("unreachable", why, &msg);
            }
        };
        let out = if arrived.is_some() {
            result("known", arrived, Some(&host), None, None)
        } else {
            incomplete()
        };
        s.hits
            .retain(|_, (expiry, _, retry)| *expiry > now || *retry > now);
        let retry = now + Duration::from_secs(if arrived.is_none() { 30 } else { 0 });
        if arrived.is_none()
            && let Some(hit) = s.hits.get_mut(&key)
            && hit.1["state"] == "known"
        {
            hit.2 = retry
        } else {
            s.hits.insert(
                key,
                (
                    now + Duration::from_secs(if arrived == Some(true) { 3600 } else { 600 }),
                    out.clone(),
                    retry,
                ),
            );
        }
        out
    }
}
async fn get(req: reqwest::RequestBuilder) -> Result<Value, Failure> {
    let r = req.send().await.map_err(|e| {
        (
            FAILED,
            if e.is_timeout() {
                "The explorer did not answer in time."
            } else {
                "The explorer did not answer."
            }
            .into(),
        )
    })?;
    match r.status().as_u16() {
        200 => crate::outside::explorer_json(r).await.ok_or_else(bad),
        429 => Err((
            LIMITED,
            "The explorer is limiting requests; trying again later.".into(),
        )),
        status => Err((FAILED, format!("The explorer answered HTTP {status}."))),
    }
}
fn esplora(v: &Value, a: &str) -> Answer {
    let block = |k: &str| {
        v[k]["tx_count"].as_u64().ok_or_else(bad)?;
        stats(&v[k]).ok_or_else(bad)
    };
    let (count, total, spent_count, spent) = block("chain_stats")?;
    let (mc, mt, ms, mv) = block("mempool_stats")?;
    if v["address"] != a
        || spent_count > count
        || spent > total
        || ms > count - spent_count + mc
        || mv > total - spent + mt
    {
        return Err(bad());
    }
    Ok(if total > 0 {
        Some(true)
    } else if mt > 0 {
        None
    } else {
        Some(false)
    })
}
fn incoming(r: &Value, a: &str, action: &str) -> Result<bool, Failure> {
    let addr = |key: &str| {
        r[key]
            .as_str()
            .filter(|s| address::evm(s))
            .map(str::to_lowercase)
            .ok_or_else(bad)
    };
    let number = |key: &str| {
        let raw = r[key]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 78 && s.bytes().all(|b| b.is_ascii_digit()))
            .ok_or_else(bad)?;
        let n = BigUint::parse_bytes(raw.as_bytes(), 10).ok_or_else(bad)?;
        if n.bits() > 256 {
            return Err(bad());
        }
        Ok(n.bits() > 0)
    };
    if action == "getminedblocks" {
        return number("blockReward");
    }
    if action == "txsBeaconWithdrawal" {
        let target = addr("address")?;
        return Ok(number("amount")? && target == a);
    }
    let from = addr("from")?;
    if matches!(action, "tokentx" | "tokennfttx" | "token1155tx") {
        let to = addr("to")?;
        if action != "tokentx" {
            number("tokenID")?;
        }
        let value = action == "tokennfttx"
            || number(if action == "token1155tx" {
                "tokenValue"
            } else {
                "value"
            })?;
        return Ok(value && to == a && from != a);
    }
    let value = number("value")?;
    if !matches!(r["isError"].as_str(), Some("0" | "1"))
        || (action == "txlist" && !matches!(r["txreceipt_status"].as_str(), Some("0" | "1" | "")))
    {
        return Err(bad());
    }
    let moves = if action == "txlistinternal" {
        match r["type"].as_str() {
            Some("call" | "create" | "create2" | "suicide" | "selfdestruct") => true,
            Some("delegatecall" | "staticcall" | "callcode") => false,
            _ => return Err(bad()),
        }
    } else {
        true
    };
    let to = addr(if r["to"] == "" {
        "contractAddress"
    } else {
        "to"
    })?;
    Ok(moves
        && value
        && r["isError"] != "1"
        && r["txreceipt_status"] != "0"
        && to == a
        && from != a)
}
fn listed(v: &Value, a: &str, action: &str) -> Answer {
    if !v.is_object() {
        return Err(bad());
    }
    if let Some(rows) = v["result"].as_array() {
        if v["status"] == "1" && v["message"] == "OK" {
            for row in rows {
                if incoming(row, a, action)? {
                    return Ok(Some(true));
                }
            }
            return Ok((rows.len() < 100).then_some(false));
        }
        if v["status"] == "0"
            && matches!(
                v["message"].as_str(),
                Some("No transactions found" | "No records found")
            )
            && rows.is_empty()
        {
            return Ok(Some(false));
        }
    }
    let error = v["result"].as_str().unwrap_or_default().to_lowercase();
    Err(if error.contains("rate limit") {
        (
            LIMITED,
            "Etherscan is limiting requests; trying again later.".into(),
        )
    } else if error.contains("key") {
        ("key_refused", "Etherscan refused the API key.".into())
    } else {
        (FAILED, "Etherscan answered with an error.".into())
    })
}
impl Cache {
    async fn etherscan(
        &self,
        client: &reqwest::Client,
        url: &str,
        c: &str,
        a: &str,
        token: &str,
    ) -> Answer {
        let mut error = None;
        let mut complete = true;
        for (action, extra) in [
            ("tokentx", ""),
            ("tokennfttx", ""),
            ("token1155tx", ""),
            ("txlist", ""),
            ("txlistinternal", ""),
            ("getminedblocks", "blocks"),
            ("getminedblocks", "uncles"),
            ("txsBeaconWithdrawal", ""),
        ]
        .into_iter()
        .take(if c == "ethereum" { 8 } else { 6 })
        {
            let mut last = self.pace.lock().await;
            if let Some(at) = *last {
                tokio::time::sleep(
                    (at + Duration::from_millis(400)).saturating_duration_since(Instant::now()),
                )
                .await
            }
            if let Some(e) = paused(&self.state.lock().unwrap(), url, c) {
                return Err(error.unwrap_or(e));
            }
            let mut params = vec![
                ("chainid", if c == "ethereum" { "1" } else { "137" }),
                ("module", "account"),
                ("action", action),
                ("address", a),
                ("page", "1"),
                ("offset", "100"),
                ("sort", "asc"),
                ("apikey", token),
            ];
            if !extra.is_empty() {
                params.push(("blocktype", extra))
            }
            let reply = get(client.get(url).query(&params)).await;
            *last = Some(Instant::now());
            drop(last);
            match reply.and_then(|v| listed(&v, a, action)) {
                Ok(Some(true)) => return Ok(Some(true)),
                Ok(None) => complete = false,
                Ok(Some(false)) => {}
                Err(e) if key_wide(e.0) => return Err(e),
                Err(e) => {
                    error.get_or_insert(e);
                }
            }
        }
        error.map_or(Ok(complete.then_some(false)), Err)
    }
}
