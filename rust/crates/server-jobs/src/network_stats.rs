//! Bitcoin network statistics and mining-pool hashrate cache.
//!
//! Port of `app/network_stats.py` and `app/main.py:_pool_hashrate` /
//! `_expected_earnings`. Reads difficulty and recent average block reward from
//! the configured Bitcoin Esplora/mempool endpoint (`CASHPILOT_ONCHAIN_URL_BITCOIN`,
//! default `https://mempool.space/api`), with 1-hour caching, 10-minute failure
//! backoff, 5-second timeout, and no redirects.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cashpilot_collectors_live::HttpClient;
use serde_json::{Map, Value, json};
use url::Url;

use crate::notify::translate;

/// Default Bitcoin Esplora/mempool base URL (`app/onchain.py:108`).
pub const DEFAULT_BITCOIN_API: &str = "https://mempool.space/api";
/// Environment variable overriding the Bitcoin Esplora endpoint (`app/onchain.py:108`).
pub const BITCOIN_ENDPOINT_ENV: &str = "CASHPILOT_ONCHAIN_URL_BITCOIN";
/// Cache TTL for successful Bitcoin network stats (`app/network_stats.py:33`).
pub const CACHE_TTL_SECS: u64 = 3600;
/// Backoff after a failed read (`app/network_stats.py:35`).
pub const BACKOFF_SECS: u64 = 600;
/// Per-request timeout (`app/network_stats.py:36`).
pub const TIMEOUT: Duration = Duration::from_secs(5);
/// Blocks the average reward is taken over (`app/network_stats.py:38`).
pub const REWARD_BLOCKS: u32 = 144;
/// Cap response body from network stats endpoints.
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

pub const KNOWN: &str = "known";
pub const UNREACHABLE: &str = "unreachable";
pub const UNSUPPORTED: &str = "unsupported";

/// Last good hashrate reported by one mining pool (`app/main.py:830`).
#[derive(Debug, Clone, PartialEq)]
pub struct PoolHashrateReading {
    pub hashrate_hs: f64,
    pub measured_at: String,
}

#[derive(Debug, Default)]
struct Inner {
    pool_hashrate: BTreeMap<String, PoolHashrateReading>,
    cache: BTreeMap<String, (Instant, Value)>,
    backoff_until: BTreeMap<String, Instant>,
    /// Optional endpoint override for tests (takes precedence over env var).
    endpoint_override: Option<String>,
}

/// Shared live pool hashrate and Bitcoin network stats state.
#[derive(Clone, Default)]
pub struct NetworkStatsState {
    inner: Arc<Mutex<Inner>>,
}

impl std::fmt::Debug for NetworkStatsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkStatsState").finish_non_exhaustive()
    }
}

/// Average BTC a hashrate earns in a day before pool fees (`app/network_stats.py:64-70`).
pub fn expected_btc_per_day(hashrate_hs: f64, difficulty: f64, reward_btc_per_block: f64) -> f64 {
    hashrate_hs * 86_400.0 / (difficulty * 4_294_967_296.0) * reward_btc_per_block
}

fn positive_number(value: &Value) -> Option<f64> {
    if value.is_boolean() {
        return None;
    }
    let num = match value {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    (num.is_finite() && num > 0.0).then_some(num)
}

fn exact_int(value: &Value) -> Option<i64> {
    if value.is_boolean() {
        return None;
    }
    value.as_i64()
}

/// Resolve and validate the Bitcoin Esplora endpoint (`app/onchain.py:242-262`).
pub fn resolve_bitcoin_endpoint(raw_override: Option<&str>) -> Result<(String, String), String> {
    let raw = match raw_override {
        Some(v) => v.trim().to_owned(),
        None => match std::env::var(BITCOIN_ENDPOINT_ENV) {
            Ok(v) => v.trim().to_owned(),
            Err(_) => DEFAULT_BITCOIN_API.to_owned(),
        },
    };
    if raw.is_empty() {
        return Err(format!("Turned off by {BITCOIN_ENDPOINT_ENV}."));
    }
    let invalid = format!(
        "{BITCOIN_ENDPOINT_ENV} must be an HTTP or HTTPS base URL without credentials, a query or a fragment."
    );
    if raw.contains('?') || raw.contains('#') {
        return Err(invalid);
    }
    let trimmed = raw.trim_end_matches('/');
    let url = Url::parse(trimmed).map_err(|_| invalid.clone())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid);
    }
    let host = url.host_str().filter(|h| !h.is_empty()).ok_or(invalid)?;
    Ok((trimmed.to_owned(), host.to_owned()))
}

enum ReadError {
    Http(&'static str),
    Value(&'static str),
}

impl ReadError {
    fn type_name(&self) -> &'static str {
        match self {
            Self::Http(name) => name,
            Self::Value(name) => name,
        }
    }
}

async fn get_json_object(
    client: &HttpClient,
    url: &str,
    locale: &str,
) -> Result<Map<String, Value>, ReadError> {
    let resp = client
        .get(url, &[], None, false)
        .await
        .map_err(|err| match err {
            cashpilot_collectors_live::HttpError::Timeout => ReadError::Http("TimeoutException"),
            cashpilot_collectors_live::HttpError::Connect(_) => ReadError::Http("ConnectError"),
            cashpilot_collectors_live::HttpError::Tls(_) => ReadError::Http("ConnectError"),
            _ => ReadError::Http("HTTPError"),
        })?;
    if resp.status != 200 {
        let _ = translate(locale, "err.network_stats.unexpected_status", &[]);
        return Err(ReadError::Http("HTTPStatusError"));
    }
    let parsed: Value = serde_json::from_slice(&resp.body).map_err(|_| {
        let _ = translate(locale, "err.network_stats.expected_json_object", &[]);
        ReadError::Value("JSONDecodeError")
    })?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => {
            let _ = translate(locale, "err.network_stats.expected_json_object", &[]);
            Err(ReadError::Value("ValueError"))
        }
    }
}

async fn read_bitcoin_stats(
    base: &str,
    client: &HttpClient,
    locale: &str,
) -> Result<(f64, f64), ReadError> {
    let hashrate =
        get_json_object(client, &format!("{base}/v1/mining/hashrate/3d"), locale).await?;
    let difficulty = hashrate.get("currentDifficulty").and_then(positive_number);

    let rewards = get_json_object(
        client,
        &format!("{base}/v1/mining/reward-stats/{REWARD_BLOCKS}"),
        locale,
    )
    .await?;
    let total_sats = rewards.get("totalReward").and_then(positive_number);
    let start = rewards.get("startBlock").and_then(exact_int);
    let end = rewards.get("endBlock").and_then(exact_int);

    let (Some(start), Some(end)) = (start, end) else {
        let _ = translate(locale, "err.network_stats.reward_stats_carry_no_block", &[]);
        return Err(ReadError::Value("ValueError"));
    };
    if end < start {
        let _ = translate(locale, "err.network_stats.reward_stats_carry_no_block", &[]);
        return Err(ReadError::Value("ValueError"));
    }
    let (Some(difficulty), Some(total_sats)) = (difficulty, total_sats) else {
        let _ = translate(locale, "err.network_stats.no_difficulty_reward_answer", &[]);
        return Err(ReadError::Value("ValueError"));
    };
    let blocks = (i128::from(end) - i128::from(start) + 1) as f64;
    Ok((difficulty, total_sats / blocks / 1e8))
}

impl NetworkStatsState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Override the Bitcoin Esplora endpoint (used by tests to point at a local server or disable).
    pub fn set_endpoint_override(&self, endpoint: Option<String>) {
        if let Ok(mut g) = self.inner.lock() {
            g.endpoint_override = endpoint;
        }
    }

    /// Clear cached network stats and backoff timers.
    pub fn reset_state(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.cache.clear();
            g.backoff_until.clear();
        }
    }

    /// Store the latest pool hashrate for `slug` (`app/main.py:2891`).
    pub fn record_pool_hashrate(&self, slug: &str, hashrate_hs: f64, measured_at: String) {
        if !hashrate_hs.is_finite() || hashrate_hs < 0.0 {
            self.clear_pool_hashrate(slug);
            return;
        }
        if let Ok(mut g) = self.inner.lock() {
            g.pool_hashrate.insert(
                slug.to_owned(),
                PoolHashrateReading {
                    hashrate_hs,
                    measured_at,
                },
            );
        }
    }

    /// Remove any stored pool hashrate for `slug` (`app/main.py:2744, 2893`).
    pub fn clear_pool_hashrate(&self, slug: &str) {
        if let Ok(mut g) = self.inner.lock() {
            g.pool_hashrate.remove(slug);
        }
    }

    /// Snapshot of all current pool hashrate readings.
    pub fn pool_hashrate_snapshot(&self) -> BTreeMap<String, PoolHashrateReading> {
        self.inner
            .lock()
            .map(|g| g.pool_hashrate.clone())
            .unwrap_or_default()
    }

    /// Render the pool hashrate map in the JSON shape expected by `fleet-summary-api`.
    pub fn pool_hashrate_json(&self) -> Value {
        let mut map = Map::new();
        for (slug, reading) in self.pool_hashrate_snapshot() {
            map.insert(
                slug,
                json!({
                    "hashrate_hs": reading.hashrate_hs,
                    "measured_at": reading.measured_at,
                }),
            );
        }
        Value::Object(map)
    }

    /// Bitcoin's current difficulty and average block reward, or why not (`app/network_stats.py:97-130`).
    pub async fn bitcoin(&self, client: &HttpClient, locale: &str) -> Value {
        let (base, host) = {
            let override_val = self
                .inner
                .lock()
                .ok()
                .and_then(|g| g.endpoint_override.clone());
            match resolve_bitcoin_endpoint(override_val.as_deref()) {
                Ok(pair) => pair,
                Err(why_not) => {
                    return json!({
                        "state": UNSUPPORTED,
                        "detail": why_not,
                    });
                }
            }
        };

        let now = Instant::now();
        {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((expires_at, cached)) = g.cache.get(&base)
                && *expires_at > now
            {
                return cached.clone();
            }
            if let Some(until) = g.backoff_until.get(&base)
                && *until > now
            {
                return json!({
                    "state": UNREACHABLE,
                    "detail": translate(locale, "network_stats.backing_off_after_recent_failure", &[]),
                });
            }
        }

        let bounded = client
            .clone()
            .with_timeout(TIMEOUT)
            .with_max_body(MAX_BODY_BYTES);
        match read_bitcoin_stats(&base, &bounded, locale).await {
            Ok((difficulty, reward)) => {
                let out = json!({
                    "state": KNOWN,
                    "difficulty": difficulty,
                    "reward_btc_per_block": reward,
                    "reward_blocks": REWARD_BLOCKS,
                    "source": host,
                });
                if let Ok(mut g) = self.inner.lock() {
                    g.cache.insert(
                        base,
                        (
                            Instant::now() + Duration::from_secs(CACHE_TTL_SECS),
                            out.clone(),
                        ),
                    );
                }
                out
            }
            Err(err) => {
                let name = err.type_name();
                if let Ok(mut g) = self.inner.lock() {
                    g.backoff_until
                        .insert(base, Instant::now() + Duration::from_secs(BACKOFF_SECS));
                }
                json!({
                    "state": UNREACHABLE,
                    "detail": translate(
                        locale,
                        "network_stats.while_reading_network_stats",
                        &[("name", json!(name))],
                    ),
                })
            }
        }
    }
}
