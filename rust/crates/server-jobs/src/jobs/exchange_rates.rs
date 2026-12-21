//! Job 16: `exchange_rates` (`app/exchange_rates.py:refresh`, `_fetch_crypto`, `_fetch_fiat`,
//! `app/main.py:4071-4079`, `4150-4154`).
//!
//! Fetches crypto-to-USD quotes from CoinGecko and USD-to-fiat rates from Frankfurter
//! concurrently with a 15-second timeout and redirect following, keeping per-source
//! staleness clocks and in-memory cache semantics identical to 3.x.
//!
//! Known differences from the 3.x `httpx.AsyncClient(timeout=15, follow_redirects=True)`
//! request. None of them changes what a successful answer stores; each one either
//! only changes the request or fails closed (the source's cache and clock stay as they were):
//! - User-Agent is `transport::DEFAULT_USER_AGENT` (`Mozilla/5.0 (X11; Linux x86_64)
//!   CashPilot/4.0`), not httpx's `python-httpx/<version>`.
//! - At most 6 requests per fetch (5 redirects) instead of httpx's `max_redirects=20`;
//!   a longer chain is an error.
//! - The 15 s timeout bounds each request hop as a whole; httpx applies 15 s to each
//!   phase (connect, write, read, pool) separately, so a slow-but-steady answer that
//!   httpx accepts can time out here.
//! - `NaN`/`Infinity`/`-Infinity` JSON literals are rejected by `serde_json` (Python's
//!   `json` accepts them), so such a body is handled like any other invalid JSON.
//! - A price string with non-ASCII decimal digits (fullwidth `"１２３"`, Arabic-Indic, ...)
//!   is rejected; Python's `float()` accepts those. The rejection stops the coin loop
//!   the way a 3.x `ValueError` does: earlier coins stay, the clock does not advance.
//!   CoinGecko sends JSON numbers, not such strings.

use chrono::{Duration as ChronoDuration, NaiveDate, Utc};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_pricing::Rates;
use cashpilot_scheduler::Outcome;
use serde_json::Value;

use crate::ServerJobs;

/// All 20 crypto currencies mapped to CoinGecko IDs (`app/exchange_rates.py:CRYPTO_IDS`).
pub const CRYPTO_IDS: &[(&str, &str)] = &[
    ("MYST", "mysterium"),
    ("ANYONE", "airtor-protocol"),
    ("UPT", "uprock"),
    ("USDT", "tether"),
    ("USDC", "usd-coin"),
    ("BTC", "bitcoin"),
    ("XMR", "monero"),
    ("KAS", "kaspa"),
    ("ETC", "ethereum-classic"),
    ("PRL", "pearl-2"),
    ("QTC", "quantus"),
    ("RVN", "ravencoin"),
    ("ERG", "ergo"),
    ("XEL", "xelis"),
    ("QUAI", "quai-network"),
    ("BNB", "binancecoin"),
    ("DOGE", "dogecoin"),
    ("LTC", "litecoin"),
    ("SHIB", "shiba-inu"),
    ("TRX", "tron"),
];

/// Default CoinGecko base URL (`app/exchange_rates.py:137`).
pub const DEFAULT_COINGECKO_BASE: &str = "https://api.coingecko.com";
/// Default Frankfurter base URL (`app/exchange_rates.py:157`).
pub const DEFAULT_FRANKFURTER_BASE: &str = "https://api.frankfurter.dev";

/// Override key for the CoinGecko base URL (shared with `rate_backfill`).
pub const OVERRIDE_CRYPTO_KEY: &str = "exchange_rates";
/// Override key for the Frankfurter base URL. Independent of [`OVERRIDE_CRYPTO_KEY`]:
/// without it, fiat always goes to [`DEFAULT_FRANKFURTER_BASE`].
pub const OVERRIDE_FIAT_KEY: &str = "exchange_rates_fiat";

/// Cache TTL in seconds (`app/exchange_rates.py:71`, 15 minutes).
pub const CACHE_TTL_SECS: f64 = 900.0;
/// Rates are considered stale after 2x the cache TTL (`app/exchange_rates.py:73`, 30 minutes).
pub const STALE_THRESHOLD_SECS: f64 = 2.0 * CACHE_TTL_SECS;
/// Per-request HTTP timeout (`app/exchange_rates.py:102`, 15 seconds).
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Frankfurter fiat universe used by the daily income-rate hydration.
pub const DAILY_FIAT_CURRENCIES: &[&str] = &[
    "AUD", "BGN", "BRL", "CAD", "CHF", "CNY", "CZK", "DKK", "EUR", "GBP", "HKD", "HUF", "IDR",
    "ILS", "INR", "ISK", "JPY", "KRW", "MXN", "MYR", "NOK", "NZD", "PHP", "PLN", "RON", "SEK",
    "SGD", "THB", "TRY", "ZAR",
];
/// Daily cache span refreshed by the 15-minute exchange-rates job.
pub const DAILY_HISTORY_DAYS: i64 = 365;

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// In-memory exchange rate cache matching `app/exchange_rates.py:76-87`.
#[derive(Debug, Clone)]
pub struct ExchangeRatesCache {
    /// USD -> fiat rates (always contains `"USD": 1.0`).
    pub fiat: BTreeMap<String, f64>,
    /// Crypto token -> USD per unit.
    pub crypto_usd: BTreeMap<String, f64>,
    /// Unix timestamp of the last HTTP 200 from CoinGecko (`0.0` if never fetched).
    pub crypto_last_fetch: f64,
    /// Unix timestamp of the last HTTP 200 from Frankfurter (`0.0` if never fetched).
    pub fiat_last_fetch: f64,
    /// Aggregate clock: `min(crypto_last_fetch, fiat_last_fetch)`.
    pub last_fetch: f64,
    /// Stub-able daily USD-to-fiat series used by income.csv. The scheduler may hydrate this later.
    pub daily_fiat: BTreeMap<String, BTreeMap<i64, f64>>,
}

impl Default for ExchangeRatesCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ExchangeRatesCache {
    pub fn new() -> Self {
        let mut fiat = BTreeMap::new();
        fiat.insert("USD".to_owned(), 1.0);
        Self {
            fiat,
            crypto_usd: BTreeMap::new(),
            crypto_last_fetch: 0.0,
            fiat_last_fetch: 0.0,
            last_fetch: 0.0,
            daily_fiat: BTreeMap::new(),
        }
    }

    pub fn rates(&self) -> Rates {
        Rates {
            fiat: self.fiat.clone(),
            crypto_usd: self.crypto_usd.clone(),
        }
    }

    /// Port of `app/exchange_rates.py:to_usd` (`364-376`): a held crypto quote prices
    /// the amount even when it is 0 or negative.
    pub fn to_usd(&self, amount: f64, currency: &str) -> Option<f64> {
        self.rates().server_to_usd(amount, currency)
    }

    /// Return the daily USD-to-fiat series covering the requested export range.
    pub fn daily_fiat_rates(
        &self,
        currency: &str,
        first: i64,
        last: i64,
    ) -> Option<BTreeMap<i64, f64>> {
        let series = self.daily_fiat.get(currency)?;
        let mut filtered = BTreeMap::new();
        if let Some((&day, &rate)) = series.range(..=first).next_back() {
            filtered.insert(day, rate);
        }
        filtered.extend(series.range(first..=last).map(|(&d, &r)| (d, r)));
        (!filtered.is_empty()).then_some(filtered)
    }

    /// Port of `app/exchange_rates.py:rates_stale` (`277-288`).
    pub fn rates_stale(&self, now: f64) -> bool {
        now - self.last_fetch > STALE_THRESHOLD_SECS
    }

    /// Port of `app/exchange_rates.py:crypto_rates_stale` (`291-293`).
    pub fn crypto_rates_stale(&self, now: f64) -> bool {
        now - self.crypto_last_fetch > STALE_THRESHOLD_SECS
    }

    /// Port of `app/exchange_rates.py:fiat_rates_stale` (`296-298`).
    pub fn fiat_rates_stale(&self, now: f64) -> bool {
        now - self.fiat_last_fetch > STALE_THRESHOLD_SECS
    }
}

/// Shared, thread-safe in-memory quote cache fed by `Job::ExchangeRates` and read
/// by `/metrics` and collectors.
#[derive(Debug, Clone)]
pub struct LiveRates {
    inner: Arc<Mutex<ExchangeRatesCache>>,
}

impl Default for LiveRates {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveRates {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ExchangeRatesCache::new())),
        }
    }

    /// Construct a cache pre-populated with `rates` (useful for tests).
    pub fn from_rates(rates: Rates) -> Self {
        let mut cache = ExchangeRatesCache::new();
        for (code, rate) in rates.fiat {
            cache.fiat.insert(code, rate);
        }
        cache.crypto_usd = rates.crypto_usd;
        Self {
            inner: Arc::new(Mutex::new(cache)),
        }
    }

    pub fn snapshot(&self) -> Rates {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .rates()
    }

    pub fn cache_snapshot(&self) -> ExchangeRatesCache {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn to_usd(&self, amount: f64, currency: &str) -> Option<f64> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .to_usd(amount, currency)
    }

    /// Install a deterministic daily series. Production hydration can replace this cache entry.
    pub fn set_daily_fiat_rates(&self, currency: impl Into<String>, rates: BTreeMap<i64, f64>) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .daily_fiat
            .insert(currency.into(), rates);
    }

    pub fn daily_fiat_rates(
        &self,
        currency: &str,
        first: i64,
        last: i64,
    ) -> Option<BTreeMap<i64, f64>> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .daily_fiat_rates(currency, first, last)
    }

    /// Port of `app/exchange_rates.py:refresh` (`90-125`).
    pub async fn refresh(&self, client: &HttpClient, overrides: &EndpointOverrides) {
        self.refresh_at(client, overrides, unix_now()).await;
    }

    /// Refresh the historical USD-to-fiat series from Frankfurter. A provider
    /// failure leaves the previous series intact, matching 3.x's fail-closed
    /// export path. The exchange-rates job calls this every 15 minutes.
    pub async fn refresh_daily_fiat_at(
        &self,
        client: &HttpClient,
        overrides: &EndpointOverrides,
        start: NaiveDate,
        end: NaiveDate,
    ) {
        let base = overrides.resolve(OVERRIDE_FIAT_KEY, DEFAULT_FRANKFURTER_BASE);
        let Some(series) = fetch_daily_fiat(client, base, start, end).await else {
            return;
        };
        let mut cache = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        cache.daily_fiat.extend(series);
    }

    /// Deterministic variant of [`Self::refresh`] that stamps successful fetches at `now`.
    pub async fn refresh_at(&self, client: &HttpClient, overrides: &EndpointOverrides, now: f64) {
        let http = if client.timeout() > HTTP_TIMEOUT {
            client.clone().with_timeout(HTTP_TIMEOUT)
        } else {
            client.clone()
        };
        let (crypto_base, fiat_base) = quote_bases(overrides);

        let (crypto_res, fiat_res) = tokio::join!(
            fetch_crypto(&http, crypto_base),
            fetch_fiat(&http, fiat_base)
        );

        let mut cache = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        // 3.x writes each quote in place, so the coins written before a mid-batch
        // exception stay even though the clock does not advance.
        for (token, price) in crypto_res.written {
            cache.crypto_usd.insert(token, price);
        }
        if crypto_res.completed {
            cache.crypto_last_fetch = now;
        }
        if let Some(new_fiat) = fiat_res {
            cache.fiat = new_fiat;
            cache.fiat_last_fetch = now;
        }
        cache.last_fetch = cache.crypto_last_fetch.min(cache.fiat_last_fetch);
    }
}

/// CoinGecko and Frankfurter base URLs. Each source reads only its own override key.
fn quote_bases(overrides: &EndpointOverrides) -> (&str, &str) {
    (
        overrides.resolve(OVERRIDE_CRYPTO_KEY, DEFAULT_COINGECKO_BASE),
        overrides.resolve(OVERRIDE_FIAT_KEY, DEFAULT_FRANKFURTER_BASE),
    )
}

/// Python truthiness of a JSON value, for 3.x's `(data.get(cg_id) or {})`.
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Python `float(value)` for a decoded JSON value. `None` where 3.x raises
/// (`TypeError` for null/list/dict, `ValueError` for a string `float()` rejects).
/// Every accepted value is returned as is, including `0`, negatives, `true -> 1.0`
/// and the strings `"nan"`/`"inf"`.
fn py_float(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => py_float_str(s),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

/// `float(str)`: surrounding whitespace is ignored and single underscores are
/// allowed between digits (`"1_000"`); the rest follows Rust's `f64` grammar,
/// which accepts the same signs, exponents and `inf`/`infinity`/`nan` spellings.
/// Non-ASCII decimal digits are rejected (a known difference, see the module doc).
fn py_float_str(raw: &str) -> Option<f64> {
    let text = raw.trim();
    let bytes = text.as_bytes();
    let digit_at = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'_' && !(i > 0 && digit_at(i - 1) && digit_at(i + 1)) {
            return None;
        }
    }
    text.replace('_', "").parse().ok()
}

/// What one CoinGecko answer does to the crypto cache in 3.x.
#[derive(Debug, Default)]
struct CryptoFetch {
    /// Quotes written in place, in `CRYPTO_IDS` order, before the loop ended.
    written: Vec<(String, f64)>,
    /// True when 3.x reaches `_crypto_last_fetch = time.time()`.
    completed: bool,
}

/// Port of `app/exchange_rates.py:_fetch_crypto` (`127-149`), coin by coin:
/// - non-200, transport error, invalid JSON or a non-object body: nothing written,
///   clock unchanged (`data.get` raises before any write);
/// - a falsy entry (missing, `null`, `false`, `0`, `""`, `[]`, `{}`) or a missing or
///   `null` `usd`: that coin is skipped;
/// - any value `float()` accepts is stored as is (`0`, negatives, `true -> 1.0`);
/// - a truthy non-object entry or a `usd` that `float()` rejects raises in 3.x:
///   the coins already written stay, the rest are untouched and the clock does not
///   advance (`refresh` logs the exception and carries on).
async fn fetch_crypto(client: &HttpClient, base: &str) -> CryptoFetch {
    let ids: Vec<&str> = CRYPTO_IDS.iter().map(|&(_, id)| id).collect();
    let url = format!(
        "{}/api/v3/simple/price?ids={}&vs_currencies=usd",
        base.trim_end_matches('/'),
        ids.join(","),
    );
    let mut out = CryptoFetch::default();
    let Ok(resp) = client.get(&url, &[], None, true).await else {
        return out;
    };
    if resp.status != 200 {
        return out;
    }
    let Ok(data) = serde_json::from_slice::<Value>(&resp.body) else {
        return out;
    };
    let Some(obj) = data.as_object() else {
        return out;
    };
    for &(token, cg_id) in CRYPTO_IDS {
        let entry = obj.get(cg_id).unwrap_or(&Value::Null);
        if !py_truthy(entry) {
            continue;
        }
        let Some(coin) = entry.as_object() else {
            return out;
        };
        let raw_price = coin.get("usd").unwrap_or(&Value::Null);
        if raw_price.is_null() {
            continue;
        }
        let Some(price) = py_float(raw_price) else {
            return out;
        };
        out.written.push((token.to_owned(), price));
    }
    out.completed = true;
    out
}

/// Port of `app/exchange_rates.py:_fetch_fiat` (`151-169`).
/// Returns `Some(new_rates)` (`"USD": 1.0` plus every Frankfurter rate as `float()`
/// gives it, zeros and negatives included; `to_usd` ignores rates that are not
/// positive) on HTTP 200. 3.x builds the new map locally, so anything that raises
/// (invalid JSON, a non-object body or `rates`, a rate `float()` rejects) returns
/// `None` and leaves the cached fiat rates and staleness clock untouched.
async fn fetch_fiat(client: &HttpClient, base: &str) -> Option<BTreeMap<String, f64>> {
    let url = format!("{}/v1/latest?from=USD", base.trim_end_matches('/'));
    let resp = client.get(&url, &[], None, true).await.ok()?;
    if resp.status != 200 {
        return None;
    }
    let data: Value = serde_json::from_slice(&resp.body).ok()?;
    let obj = data.as_object()?;
    let mut new_rates = BTreeMap::new();
    new_rates.insert("USD".to_owned(), 1.0);
    if let Some(raw_rates) = obj.get("rates") {
        for (code, raw_rate) in raw_rates.as_object()? {
            new_rates.insert(code.clone(), py_float(raw_rate)?);
        }
    }
    Some(new_rates)
}

fn day_number(day: NaiveDate) -> i64 {
    day.signed_duration_since(NaiveDate::from_ymd_opt(1970, 1, 1).unwrap())
        .num_days()
}

/// Fetch the daily USD-to-fiat series used by income.csv. Frankfurter accepts
/// the same inclusive date range and comma-separated `to` currencies. Invalid
/// individual series are omitted so another fiat can still hydrate, while a
/// malformed whole response leaves the cache untouched.
async fn fetch_daily_fiat(
    client: &HttpClient,
    base: &str,
    start: NaiveDate,
    end: NaiveDate,
) -> Option<BTreeMap<String, BTreeMap<i64, f64>>> {
    if start > end {
        return None;
    }
    let currencies = DAILY_FIAT_CURRENCIES.join(",");
    let url = format!(
        "{}/v1/{}..{}?from=USD&to={currencies}",
        base.trim_end_matches('/'),
        start.format("%Y-%m-%d"),
        end.format("%Y-%m-%d"),
    );
    let response = client.get(&url, &[], None, true).await.ok()?;
    if response.status != 200 {
        return None;
    }
    let payload: Value = serde_json::from_slice(&response.body).ok()?;
    if payload.get("base").and_then(Value::as_str) != Some("USD") {
        return None;
    }
    let dates = payload.get("rates")?.as_object()?;
    let mut output: BTreeMap<String, BTreeMap<i64, f64>> = DAILY_FIAT_CURRENCIES
        .iter()
        .map(|&currency| (currency.to_owned(), BTreeMap::new()))
        .collect();
    let mut invalid = BTreeSet::new();
    for (day_text, quoted) in dates {
        let day = NaiveDate::parse_from_str(day_text, "%Y-%m-%d").ok()?;
        if day_text.as_str() != day.format("%Y-%m-%d").to_string() || day > end {
            return None;
        }
        let quoted = quoted.as_object()?;
        for &currency in DAILY_FIAT_CURRENCIES {
            let Some(raw) = quoted.get(currency) else {
                continue;
            };
            let Some(rate) = raw.as_f64() else {
                continue;
            };
            if !rate.is_finite() || rate <= 0.0 {
                invalid.insert(currency);
                continue;
            }
            output
                .get_mut(currency)
                .expect("daily fiat constant")
                .insert(day_number(day), rate);
        }
    }
    output.retain(|currency, series| {
        !invalid.contains(currency.as_str())
            && series
                .keys()
                .next()
                .is_some_and(|opening| *opening <= day_number(start))
    });
    (!output.is_empty()).then_some(output)
}

/// Job 16: `exchange_rates` (`app/main.py:4071-4079`, `4150-4154`).
/// Refreshes live CoinGecko + Frankfurter quotes into `jobs.rates` and mirrors
/// USD-per-unit quotes into `jobs.health.exchange_rates_usd`. Never fails the
/// scheduler run on upstream HTTP/network errors, matching 3.x `refresh()`.
pub async fn run_exchange_rates(jobs: &ServerJobs) -> Outcome {
    jobs.rates.refresh(&jobs.client, &jobs.overrides).await;
    let today = Utc::now().date_naive();
    jobs.rates
        .refresh_daily_fiat_at(
            &jobs.client,
            &jobs.overrides,
            today - ChronoDuration::days(DAILY_HISTORY_DAYS),
            today,
        )
        .await;
    let snap = jobs.rates.snapshot();
    if let Ok(mut h) = jobs.health.lock() {
        h.exchange_rates_usd.clear();
        for (code, rate) in &snap.fiat {
            if rate.is_finite() && *rate > 0.0 {
                h.exchange_rates_usd.insert(code.clone(), 1.0 / *rate);
            }
        }
        // 3.x `to_usd(1.0, token)` returns any crypto quote it holds, 0 and negatives
        // included; only fiat needs a positive rate. A non-finite quote stays out.
        for (token, usd) in &snap.crypto_usd {
            if usd.is_finite() {
                h.exchange_rates_usd.insert(token.clone(), *usd);
            }
        }
    }
    Outcome::Success
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expected values are CPython 3.15.0 `float(s)` output.
    #[test]
    fn py_float_str_matches_python_float() {
        let accepted: &[(&str, f64)] = &[
            ("inf", f64::INFINITY),
            ("-inf", f64::NEG_INFINITY),
            ("+Inf", f64::INFINITY),
            ("INFINITY", f64::INFINITY),
            ("-Infinity", f64::NEG_INFINITY),
            ("iNfInItY", f64::INFINITY),
            ("+1.5", 1.5),
            ("-2.5", -2.5),
            ("1e3", 1000.0),
            ("1E-2", 0.01),
            ("-1.5e+2", -150.0),
            (".5", 0.5),
            ("5.", 5.0),
            ("  7  ", 7.0),
            ("1_000.5", 1000.5),
        ];
        for &(text, want) in accepted {
            assert_eq!(py_float_str(text), Some(want), "float({text:?})");
        }
        // float("nan") / "NaN" / "-nan" / "+NAN" -> nan
        for text in ["nan", "NaN", "-nan", "+NAN"] {
            assert!(
                py_float_str(text).is_some_and(f64::is_nan),
                "float({text:?})"
            );
        }
        // ValueError in Python.
        for text in ["0x10", "1__0", "_1", "1_", "1e", "infinit", ""] {
            assert_eq!(py_float_str(text), None, "float({text:?}) raises");
        }
        // Known difference: Python gives 123.0; rejected here (fails closed).
        assert_eq!(py_float_str("１２３"), None);
    }

    #[test]
    fn fiat_base_never_falls_back_to_the_crypto_override() {
        let only_crypto = EndpointOverrides::new().with_base(OVERRIDE_CRYPTO_KEY, "http://mock");
        assert_eq!(
            quote_bases(&only_crypto),
            ("http://mock", DEFAULT_FRANKFURTER_BASE)
        );
        let only_fiat = EndpointOverrides::new().with_base(OVERRIDE_FIAT_KEY, "http://fiat");
        assert_eq!(
            quote_bases(&only_fiat),
            (DEFAULT_COINGECKO_BASE, "http://fiat")
        );
    }
}
