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

use chrono::{DateTime, NaiveDate, Utc};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_pricing::{Rates, is_iso4217_fiat, is_valid_quote_date, is_valid_quote_series};
use cashpilot_scheduler::Outcome;
use serde_json::Value;

use crate::ServerJobs;

/// All 21 crypto currencies mapped to CoinGecko IDs (`app/exchange_rates.py:CRYPTO_IDS`).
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
    // unMineable's ticker for Nano (XNO); its API refuses "XNO" as a coin.
    ("NANO", "nano"),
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
    /// Quote date (`YYYY-MM-DD`) returned by Frankfurter v2 for each fiat currency.
    pub fiat_dates: BTreeMap<String, String>,
    /// Crypto token -> USD per unit.
    pub crypto_usd: BTreeMap<String, f64>,
    /// Unix timestamp of the last HTTP 200 from CoinGecko (`0.0` if never fetched).
    pub crypto_last_fetch: f64,
    /// Unix timestamp of the last HTTP 200 from Frankfurter (`0.0` if never fetched).
    pub fiat_last_fetch: f64,
    /// Aggregate clock: `min(crypto_last_fetch, fiat_last_fetch)`.
    pub last_fetch: f64,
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
            fiat_dates: BTreeMap::new(),
            crypto_usd: BTreeMap::new(),
            crypto_last_fetch: 0.0,
            fiat_last_fetch: 0.0,
            last_fetch: 0.0,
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

/// Transport for per-export history, separate from the scheduled quote cache.
struct DailyProvider {
    client: HttpClient,
    overrides: EndpointOverrides,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DailyFiatError {
    UnknownFiat,
    Unavailable,
}

#[derive(Clone)]
pub struct LiveRates {
    inner: Arc<Mutex<ExchangeRatesCache>>,
    daily_provider: Option<Arc<DailyProvider>>,
}

impl Default for LiveRates {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveRates {
    /// An empty cache has no daily HTTP transport. Production supplies one via
    /// ServerJobs::new so exports share the configured provider endpoints.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ExchangeRatesCache::new())),
            daily_provider: None,
        }
    }

    pub fn with_provider(client: HttpClient, overrides: EndpointOverrides) -> Self {
        Self {
            daily_provider: Some(Arc::new(DailyProvider { client, overrides })),
            ..Self::new()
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
            // A snapshot has no transport and cannot trigger external HTTP.
            daily_provider: None,
        }
    }

    pub async fn fetch_daily_fiat_on_demand(
        &self,
        currency: &str,
        start: i64,
        end: i64,
    ) -> Result<BTreeMap<i64, f64>, DailyFiatError> {
        if currency == "USD" {
            return Ok([(start, 1.0)].into_iter().collect());
        }
        let first = NaiveDate::from_num_days_from_ce_opt(
            i32::try_from(
                start
                    .checked_add(719_163)
                    .ok_or(DailyFiatError::Unavailable)?,
            )
            .map_err(|_| DailyFiatError::Unavailable)?,
        )
        .ok_or(DailyFiatError::Unavailable)?;
        let last = NaiveDate::from_num_days_from_ce_opt(
            i32::try_from(
                end.checked_add(719_163)
                    .ok_or(DailyFiatError::Unavailable)?,
            )
            .map_err(|_| DailyFiatError::Unavailable)?,
        )
        .ok_or(DailyFiatError::Unavailable)?;
        let provider = self
            .daily_provider
            .as_ref()
            .ok_or(DailyFiatError::Unavailable)?;
        let base = provider
            .overrides
            .resolve(OVERRIDE_FIAT_KEY, DEFAULT_FRANKFURTER_BASE);
        fetch_daily_fiat_currency(&provider.client, base, currency, first, last).await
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

    /// Port of `app/exchange_rates.py:refresh` (`90-125`).
    pub async fn refresh(&self, client: &HttpClient, overrides: &EndpointOverrides) {
        self.refresh_at(client, overrides, unix_now()).await;
    }

    /// Deterministic variant of [`Self::refresh`] that stamps successful fetches at `now`.
    pub async fn refresh_at(&self, client: &HttpClient, overrides: &EndpointOverrides, now: f64) {
        let http = if client.timeout() > HTTP_TIMEOUT {
            client.clone().with_timeout(HTTP_TIMEOUT)
        } else {
            client.clone()
        };
        let (crypto_base, fiat_base) = quote_bases(overrides);
        let requested_day = DateTime::<Utc>::from_timestamp(now.floor() as i64, 0)
            .map(|dt| dt.date_naive())
            .unwrap_or_else(|| Utc::now().date_naive());

        let (crypto_res, fiat_res) = tokio::join!(
            fetch_crypto(&http, crypto_base),
            fetch_fiat(&http, fiat_base, requested_day)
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
            let requested_num = day_number(requested_day);
            cache.fiat.insert("USD".to_owned(), 1.0);
            for (code, rate) in new_fiat.rates {
                if code == "USD" {
                    continue;
                }
                let Some(new_date) = new_fiat.dates.get(&code) else {
                    continue;
                };
                let Some(new_day) = parse_canonical_date(new_date) else {
                    continue;
                };
                let keep_new = cache
                    .fiat_dates
                    .get(&code)
                    .and_then(|existing| parse_canonical_date(existing))
                    .is_none_or(|prev_day| new_day >= prev_day);
                if keep_new {
                    cache.fiat.insert(code.clone(), rate);
                    cache.fiat_dates.insert(code, new_date.clone());
                }
            }
            let mut expired = Vec::new();
            cache.fiat_dates.retain(|code, date_str| {
                let keep = code != "USD"
                    && parse_canonical_date(date_str)
                        .is_some_and(|d| is_valid_quote_date(day_number(d), requested_num));
                if !keep {
                    expired.push(code.clone());
                }
                keep
            });
            for code in expired {
                if code != "USD" {
                    cache.fiat.remove(&code);
                }
            }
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

struct FiatSnapshot {
    rates: BTreeMap<String, f64>,
    dates: BTreeMap<String, String>,
}

fn parse_canonical_date(raw: &str) -> Option<NaiveDate> {
    let day = NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()?;
    (raw == day.format("%Y-%m-%d").to_string()).then_some(day)
}

/// Fetch live USD->fiat quotes from Frankfurter v2 using an explicit UTC date
/// (`/v2/rates?base=USD&date={YYYY-MM-DD}`). Only the 155 circulating ISO-4217
/// fiat currencies are accepted; crypto, metals, non-ISO codes, future-dated
/// quotes, and quotes older than `MAX_CARRY_FORWARD_DAYS` are rejected.
/// On any HTTP, JSON, schema, or empty-result failure, returns `None` so the
/// cached fiat map and staleness clock stay untouched.
async fn fetch_fiat(
    client: &HttpClient,
    base: &str,
    requested_day: NaiveDate,
) -> Option<FiatSnapshot> {
    let url = format!(
        "{}/v2/rates?base=USD&date={}",
        base.trim_end_matches('/'),
        requested_day.format("%Y-%m-%d"),
    );
    let resp = client.get(&url, &[], None, true).await.ok()?;
    if resp.status != 200 {
        return None;
    }
    let data: Value = serde_json::from_slice(&resp.body).ok()?;
    let rows = data.as_array()?;
    let requested_num = day_number(requested_day);
    let mut rates = BTreeMap::new();
    let mut dates = BTreeMap::new();
    let mut best_day: BTreeMap<String, i64> = BTreeMap::new();
    rates.insert("USD".to_owned(), 1.0);
    for entry in rows {
        let obj = entry.as_object()?;
        if obj.get("base").and_then(Value::as_str) != Some("USD") {
            return None;
        }
        let quote = obj.get("quote").and_then(Value::as_str)?;
        if !is_iso4217_fiat(quote) || quote == "USD" {
            continue;
        }
        let date_str = obj.get("date").and_then(Value::as_str)?;
        let quote_day = parse_canonical_date(date_str)?;
        let rate = obj
            .get("rate")
            .and_then(Value::as_f64)
            .filter(|r| r.is_finite() && *r > 0.0)?;
        let quote_num = day_number(quote_day);
        if !is_valid_quote_date(quote_num, requested_num) {
            continue;
        }
        if best_day.get(quote).is_none_or(|&prev| quote_num >= prev) {
            rates.insert(quote.to_owned(), rate);
            dates.insert(quote.to_owned(), date_str.to_owned());
            best_day.insert(quote.to_owned(), quote_num);
        }
    }
    if rates.len() <= 1 {
        return None;
    }
    Some(FiatSnapshot { rates, dates })
}

fn day_number(day: NaiveDate) -> i64 {
    day.signed_duration_since(NaiveDate::from_ymd_opt(1970, 1, 1).unwrap())
        .num_days()
}

enum DailyFetchOutcome {
    Rates(BTreeMap<i64, f64>),
    UnknownStatus(u16),
    Empty,
    Uncovered,
    Unavailable,
}

async fn fetch_daily_fiat_once(
    client: &HttpClient,
    url: &str,
    currency: &str,
    start: NaiveDate,
    end: NaiveDate,
) -> DailyFetchOutcome {
    let Ok(response) = client
        .clone()
        .with_timeout(HTTP_TIMEOUT)
        .get(url, &[], None, false)
        .await
    else {
        return DailyFetchOutcome::Unavailable;
    };
    if matches!(response.status, 404 | 422) {
        return DailyFetchOutcome::UnknownStatus(response.status);
    }
    if response.status != 200 {
        return DailyFetchOutcome::Unavailable;
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&response.body) else {
        return DailyFetchOutcome::Unavailable;
    };
    let Some(rows) = payload.as_array() else {
        return DailyFetchOutcome::Unavailable;
    };
    if rows.is_empty() {
        return DailyFetchOutcome::Empty;
    }
    let mut output = BTreeMap::new();
    for entry in rows {
        let Some(obj) = entry.as_object() else {
            return DailyFetchOutcome::Unavailable;
        };
        if obj.get("base").and_then(Value::as_str) != Some("USD")
            || obj.get("quote").and_then(Value::as_str) != Some(currency)
        {
            return DailyFetchOutcome::Unavailable;
        }
        let Some(day_text) = obj.get("date").and_then(Value::as_str) else {
            return DailyFetchOutcome::Unavailable;
        };
        let Some(day) = parse_canonical_date(day_text) else {
            return DailyFetchOutcome::Unavailable;
        };
        if day > end {
            return DailyFetchOutcome::Unavailable;
        }
        let Some(rate) = obj
            .get("rate")
            .and_then(Value::as_f64)
            .filter(|r| r.is_finite() && *r > 0.0)
        else {
            return DailyFetchOutcome::Unavailable;
        };
        output.insert(day_number(day), rate);
    }
    if !is_valid_quote_series(output.keys().copied(), day_number(start), day_number(end)) {
        return DailyFetchOutcome::Uncovered;
    }
    DailyFetchOutcome::Rates(output)
}

async fn fetch_daily_fiat_currency(
    client: &HttpClient,
    base: &str,
    currency: &str,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<BTreeMap<i64, f64>, DailyFiatError> {
    if start > end {
        return Err(DailyFiatError::Unavailable);
    }
    let currency = currency.trim().to_ascii_uppercase();
    if currency == "USD" {
        return Ok([(day_number(start), 1.0)].into_iter().collect());
    }
    if !is_iso4217_fiat(&currency) {
        return Err(DailyFiatError::UnknownFiat);
    }
    let base_url = if start == end {
        format!(
            "{}/v2/rates?base=USD&quotes={currency}&date={}",
            base.trim_end_matches('/'),
            start.format("%Y-%m-%d"),
        )
    } else {
        format!(
            "{}/v2/rates?base=USD&quotes={currency}&from={}&to={}",
            base.trim_end_matches('/'),
            start.format("%Y-%m-%d"),
            end.format("%Y-%m-%d"),
        )
    };
    let ecb_url = format!("{base_url}&providers=ECB");
    match fetch_daily_fiat_once(client, &ecb_url, &currency, start, end).await {
        DailyFetchOutcome::Rates(rates) => return Ok(rates),
        DailyFetchOutcome::Unavailable => return Err(DailyFiatError::Unavailable),
        DailyFetchOutcome::UnknownStatus(status) => {
            eprintln!("exchange_rates: Frankfurter ECB returned HTTP {status} for {currency}");
        }
        DailyFetchOutcome::Empty | DailyFetchOutcome::Uncovered => {}
    }
    match fetch_daily_fiat_once(client, &base_url, &currency, start, end).await {
        DailyFetchOutcome::Rates(rates) => Ok(rates),
        DailyFetchOutcome::UnknownStatus(_)
        | DailyFetchOutcome::Empty
        | DailyFetchOutcome::Uncovered => Err(DailyFiatError::UnknownFiat),
        DailyFetchOutcome::Unavailable => Err(DailyFiatError::Unavailable),
    }
}

/// Job 16: `exchange_rates` (`app/main.py:4071-4079`, `4150-4154`).
/// Refreshes live CoinGecko + Frankfurter quotes into `jobs.rates` and mirrors
/// USD-per-unit quotes into `jobs.health.exchange_rates_usd`. Never fails the
/// scheduler run on upstream HTTP/network errors, matching 3.x `refresh()`.
pub async fn run_exchange_rates(jobs: &ServerJobs) -> Outcome {
    jobs.rates.refresh(&jobs.client, &jobs.overrides).await;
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

    #[test]
    fn unconfigured_rates_have_no_daily_transport() {
        // Check before any fetch. Even a failed DNS lookup would escape the fixture.
        for rates in [LiveRates::new(), LiveRates::default()] {
            assert!(rates.daily_provider.is_none());
        }
    }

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
