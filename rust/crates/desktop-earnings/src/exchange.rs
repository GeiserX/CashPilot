//! E11: Go `internal/exchange/exchange.go` at `9aeb83bc`, line by line.
//!
//! Crypto-to-USD rates come from CoinGecko and USD-to-fiat rates from
//! Frankfurter. The cache is stale-graceful: a failed refresh keeps the last
//! good rates. The HTTP leg is a trait so tests replay Go's fixed bodies.

use crate::Clock;
use cashpilot_desktop_app::BoxFuture;
use cashpilot_pricing::{
    Rates as PricingRates, is_iso4217_fiat, is_valid_quote_date, is_valid_quote_series,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

/// Go `CacheTTL`: 15 minutes.
pub const CACHE_TTL_SECS: i64 = 15 * 60;
/// Go `StaleThreshold`: 30 minutes.
pub const STALE_THRESHOLD_SECS: i64 = 30 * 60;

pub const DEFAULT_COINGECKO_URL: &str = "https://api.coingecko.com";
pub const DEFAULT_FRANKFURTER_URL: &str = "https://api.frankfurter.dev";

/// Go `DefaultCryptoIDs` (`exchange.go:41-86`).
pub const DEFAULT_CRYPTO_IDS: &[(&str, &str)] = &[
    ("BTC", "bitcoin"),
    ("XMR", "monero"),
    ("KAS", "kaspa"),
    ("ETC", "ethereum-classic"),
    ("BNB", "binancecoin"),
    ("DOGE", "dogecoin"),
    ("LTC", "litecoin"),
    // unMineable's ticker for Nano (XNO); its API refuses "XNO" as a coin.
    ("NANO", "nano"),
    ("SHIB", "shiba-inu"),
    ("TRX", "tron"),
    ("MYST", "mysterium"),
    ("ANYONE", "airtor-protocol"),
    ("STORJ", "storj"),
    ("HNT", "helium"),
    ("GLM", "golem"),
    ("PRE", "presearch"),
    ("DVPN", "sentinel"),
    ("DPR", "deeper-network"),
    ("NOS", "nosana"),
    ("FLUX", "zelcash"),
    ("KOII", "koii"),
    ("NODL", "nodle-network"),
    ("TFUEL", "theta-fuel"),
    ("UPT", "uprock"),
    ("PRL", "pearl-2"),
    ("QTC", "quantus"),
    ("RVN", "ravencoin"),
    ("ERG", "ergo"),
    ("XEL", "xelis"),
    ("QUAI", "quai-network"),
    ("USDT", "tether"),
    ("USDC", "usd-coin"),
];

/// Go `PointsCurrencies`.
pub const POINTS_CURRENCIES: &[&str] = &["GRASS"];

/// One HTTP GET: the status and the body bytes, or a transport error.
pub trait RateSource: Send + Sync {
    fn get(&self, url: String) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>>;

    /// One HTTP GET whose body is cut to at most `cap` bytes (Go `io.LimitReader`).
    /// The live source stops reading at `cap`; this default, for sources that already
    /// hold the whole body in memory, only cuts it.
    fn get_capped(&self, url: String, cap: usize) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        Box::pin(async move {
            let (status, mut body) = self.get(url).await?;
            body.truncate(cap);
            Ok((status, body))
        })
    }
}

/// The live source: `collectors-live`'s HTTP client with Go's 15 s timeout.
pub struct HttpRateSource {
    client: cashpilot_collectors_live::HttpClient,
}

impl Default for HttpRateSource {
    fn default() -> Self {
        Self {
            client: cashpilot_collectors_live::HttpClient::new(std::time::Duration::from_secs(15)),
        }
    }
}

impl RateSource for HttpRateSource {
    fn get(&self, url: String) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        Box::pin(async move {
            let resp = self
                .client
                .get(&url, &[], None, true)
                .await
                .map_err(|e| e.to_string())?;
            Ok((resp.status, resp.body.to_vec()))
        })
    }

    fn get_capped(&self, url: String, cap: usize) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        Box::pin(async move {
            let resp = self
                .client
                .clone()
                .with_max_body(cap)
                .get(&url, &[], None, true)
                .await
                .map_err(|e| e.to_string())?;
            Ok((resp.status, resp.body.to_vec()))
        })
    }
}

/// Why [`Exchange::fetch_daily_fiat_rates`] has no rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DailyRatesError {
    /// The source does not know the currency (Go `ErrUnknownFiat`).
    UnknownFiat,
    /// No answer, or one that cannot be trusted for the whole range.
    Unavailable,
}

/// Go `exchange.Rates`: the JSON snapshot for the window.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RatesSnapshot {
    pub fiat: BTreeMap<String, f64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub fiat_dates: BTreeMap<String, String>,
    pub crypto_usd: BTreeMap<String, f64>,
    pub last_updated: String,
}

#[derive(Default)]
struct Cache {
    fiat: BTreeMap<String, f64>,
    fiat_dates: BTreeMap<String, String>,
    crypto_usd: BTreeMap<String, f64>,
    /// Unix seconds of the last fully successful refresh; `None` never fetched.
    last_fetch: Option<i64>,
}

/// Go `exchange.Service`.
pub struct Exchange {
    cache: RwLock<Cache>,
    source: Arc<dyn RateSource>,
    clock: Arc<dyn Clock>,
    coingecko_url: String,
    frankfurter_url: String,
    crypto_ids: Vec<(String, String)>,
    refreshing: Arc<AtomicBool>,
}

impl Exchange {
    /// Go `NewService` with the default URLs and ids.
    pub fn new(source: Arc<dyn RateSource>, clock: Arc<dyn Clock>) -> Self {
        Self {
            cache: RwLock::new(Cache::default()),
            source,
            clock,
            coingecko_url: DEFAULT_COINGECKO_URL.to_owned(),
            frankfurter_url: DEFAULT_FRANKFURTER_URL.to_owned(),
            crypto_ids: DEFAULT_CRYPTO_IDS
                .iter()
                .map(|(c, id)| ((*c).to_owned(), (*id).to_owned()))
                .collect(),
            refreshing: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Go `WithBaseURLs`: empty keeps the default; trailing slashes are trimmed.
    pub fn with_base_urls(mut self, coingecko: &str, frankfurter: &str) -> Self {
        if !coingecko.is_empty() {
            self.coingecko_url = coingecko.trim_end_matches('/').to_owned();
        }
        if !frankfurter.is_empty() {
            self.frankfurter_url = frankfurter.trim_end_matches('/').to_owned();
        }
        self
    }

    /// Go `WithCryptoIDs`.
    pub fn with_crypto_ids(mut self, ids: &[(&str, &str)]) -> Self {
        self.crypto_ids = ids
            .iter()
            .map(|(c, id)| ((*c).to_owned(), (*id).to_owned()))
            .collect();
        self
    }

    /// Seed the cache directly (tests and a restored snapshot).
    pub fn set_rates(
        &self,
        fiat: BTreeMap<String, f64>,
        crypto_usd: BTreeMap<String, f64>,
        last_fetch: Option<i64>,
    ) {
        if let Ok(mut c) = self.cache.write() {
            c.fiat = fiat;
            c.crypto_usd = crypto_usd;
            c.last_fetch = last_fetch;
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Cache> {
        self.cache.read().unwrap_or_else(|p| p.into_inner())
    }

    /// Go `Refresh`: both fetches must succeed before the cache is updated.
    /// Valid fiat quotes merge into the existing map so a partial answer keeps
    /// still-fresh currencies, dropping old entries only once their quote date
    /// is more than `MAX_CARRY_FORWARD_DAYS` before today.
    pub async fn refresh(&self) -> Result<(), String> {
        let crypto = self.fetch_crypto().await?;
        let FiatSnapshot {
            rates: fiat,
            dates: fiat_dates,
            today_day,
        } = self.fetch_fiat().await?;
        let now = self.clock.now_unix();
        let mut c = self.cache.write().unwrap_or_else(|p| p.into_inner());
        c.crypto_usd = crypto;
        c.fiat.insert("USD".to_owned(), 1.0);
        for (code, rate) in fiat {
            if code == "USD" {
                continue;
            }
            let Some(new_date) = fiat_dates.get(&code) else {
                continue;
            };
            let Some(new_day) = parse_canonical_date_day(new_date) else {
                continue;
            };
            let keep_new = c
                .fiat_dates
                .get(&code)
                .and_then(|existing| parse_canonical_date_day(existing))
                .is_none_or(|prev_day| new_day >= prev_day);
            if keep_new {
                c.fiat.insert(code.clone(), rate);
                c.fiat_dates.insert(code, new_date.clone());
            }
        }
        let mut expired = Vec::new();
        c.fiat_dates.retain(|code, date_str| {
            let keep = code != "USD"
                && parse_canonical_date_day(date_str)
                    .is_some_and(|day| is_valid_quote_date(day, today_day));
            if !keep {
                expired.push(code.clone());
            }
            keep
        });
        for code in expired {
            if code != "USD" {
                c.fiat.remove(&code);
            }
        }
        c.last_fetch = Some(now);
        Ok(())
    }

    fn is_fresh(&self) -> bool {
        let now = self.clock.now_unix();
        self.read()
            .last_fetch
            .is_some_and(|t| now.saturating_sub(t) <= CACHE_TTL_SECS)
    }

    /// Go `EnsureFresh`: non-blocking, single-flight background refresh when the
    /// cache is older than `CacheTTL`. Errors are swallowed.
    pub fn ensure_fresh(self: &Arc<Self>) {
        if self.is_fresh() {
            return;
        }
        if self
            .refreshing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.refreshing.store(false, Ordering::Release);
            return;
        };
        let this = Arc::clone(self);
        handle.spawn(async move {
            let _ = this.refresh().await;
            this.refreshing.store(false, Ordering::Release);
        });
    }

    /// True while a background refresh started by [`Self::ensure_fresh`] runs.
    pub fn refreshing(&self) -> bool {
        self.refreshing.load(Ordering::Acquire)
    }

    /// Refresh exchange rates immediately
    /// and then repeat every 15 minutes (`CACHE_TTL_SECS`) with
    /// `MissedTickBehavior::Skip` until `cancel` is triggered.
    pub fn start_refresh_loop(
        self: &Arc<Self>,
        cancel: tokio_util::sync::CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = this.refresh() => {}
            }
            let period = std::time::Duration::from_secs(CACHE_TTL_SECS as u64);
            let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = ticker.tick() => {
                        tokio::select! {
                            _ = cancel.cancelled() => return,
                            _ = this.refresh() => {}
                        }
                    }
                }
            }
        })
    }

    /// Go `Snapshot`.
    pub fn snapshot(&self) -> RatesSnapshot {
        let c = self.read();
        RatesSnapshot {
            fiat: c.fiat.clone(),
            fiat_dates: c.fiat_dates.clone(),
            crypto_usd: c.crypto_usd.clone(),
            last_updated: c.last_fetch.map(rfc3339).unwrap_or_default(),
        }
    }

    /// The same cache as the `pricing` crate's rates, for `desktop-periods`.
    pub fn pricing_rates(&self) -> PricingRates {
        let c = self.read();
        PricingRates {
            fiat: c.fiat.clone(),
            crypto_usd: c.crypto_usd.clone(),
        }
    }

    /// Go `Stale`.
    pub fn stale(&self) -> bool {
        let now = self.clock.now_unix();
        match self.read().last_fetch {
            None => true,
            Some(t) => now.saturating_sub(t) > STALE_THRESHOLD_SECS,
        }
    }

    /// Go `ToUSD`.
    pub fn to_usd(&self, amount: f64, currency: &str) -> Option<f64> {
        to_usd_in(&self.read(), amount, currency)
    }

    /// Go `FreshUSDRate`.
    pub fn fresh_usd_rate(&self, currency: &str) -> Option<f64> {
        let cur = currency.trim().to_uppercase();
        if cur == "USD" {
            return Some(1.0);
        }
        let now = self.clock.now_unix();
        let c = self.read();
        match c.last_fetch {
            Some(t) if now.saturating_sub(t) <= STALE_THRESHOLD_SECS => {}
            _ => return None,
        }
        if let Some(&rate) = c.crypto_usd.get(&cur)
            && rate > 0.0
        {
            return Some(rate);
        }
        if let Some(&rate) = c.fiat.get(&cur)
            && rate > 0.0
        {
            return Some(1.0 / rate);
        }
        None
    }

    /// Go `FromUSD`.
    pub fn from_usd(&self, usd: f64, display: &str) -> Option<f64> {
        from_usd_in(&self.read(), usd, display)
    }

    /// Go `ToDisplay`.
    pub fn to_display(&self, amount: f64, from: &str, display: &str) -> Option<f64> {
        // One snapshot for both legs, so a refresh between them cannot mix rates.
        let c = self.read();
        let usd = to_usd_in(&c, amount, from)?;
        from_usd_in(&c, usd, display)
    }

    /// Go `Convertible`.
    pub fn convertible(&self, currency: &str) -> bool {
        if currency == "USD" {
            return true;
        }
        let c = self.read();
        c.fiat.get(currency).is_some_and(|r| *r > 0.0)
            || c.crypto_usd.get(currency).is_some_and(|r| *r > 0.0)
    }

    /// Go `IsPoints` (case-insensitive).
    pub fn is_points(&self, currency: &str) -> bool {
        is_points(currency)
    }

    /// Fetch daily USD->`currency` rates from Frankfurter v2, keyed by UTC day since
    /// 1970, for `start` through `end`. Rejects non-ISO-4217 currencies before any
    /// request. Tries ECB reference rates (`providers=ECB`) first, falling back to
    /// Frankfurter's default blended rates only when ECB does not know the currency
    /// or does not cover the range (never mixing providers within one export).
    /// Enforces `MAX_CARRY_FORWARD_DAYS` on the opening carry-forward, every gap
    /// between quotes, and the tail through `end`.
    pub async fn fetch_daily_fiat_rates(
        &self,
        currency: &str,
        start: i64,
        end: i64,
    ) -> Result<BTreeMap<i64, f64>, DailyRatesError> {
        use DailyRatesError::{Unavailable, UnknownFiat};
        if start > end {
            return Err(Unavailable);
        }
        let currency = currency.trim().to_uppercase();
        if currency == "USD" {
            return Ok(BTreeMap::from([(start, 1.0)]));
        }
        if !is_iso4217_fiat(&currency) {
            return Err(UnknownFiat);
        }
        let iso = |day: i64| {
            let at = chrono::DateTime::from_timestamp(day.checked_mul(86_400)?, 0)?;
            Some(at.format("%Y-%m-%d").to_string())
        };
        let (first, last) = iso(start).zip(iso(end)).ok_or(Unavailable)?;
        let base_url = if start == end {
            format!(
                "{}/v2/rates?base=USD&quotes={currency}&date={first}",
                self.frankfurter_url
            )
        } else {
            format!(
                "{}/v2/rates?base=USD&quotes={currency}&from={first}&to={last}",
                self.frankfurter_url
            )
        };
        let ecb_url = format!("{base_url}&providers=ECB");
        match self
            .fetch_daily_fiat_once(ecb_url, &currency, start, end)
            .await
        {
            DailyFetchOutcome::Rates(rates) => return Ok(rates),
            DailyFetchOutcome::Unavailable => return Err(Unavailable),
            DailyFetchOutcome::UnknownStatus(status) => {
                eprintln!("exchange: Frankfurter ECB returned HTTP {status} for {currency}");
            }
            DailyFetchOutcome::Empty | DailyFetchOutcome::Uncovered => {}
        }
        match self
            .fetch_daily_fiat_once(base_url, &currency, start, end)
            .await
        {
            DailyFetchOutcome::Rates(rates) => Ok(rates),
            DailyFetchOutcome::UnknownStatus(_)
            | DailyFetchOutcome::Empty
            | DailyFetchOutcome::Uncovered => Err(UnknownFiat),
            DailyFetchOutcome::Unavailable => Err(Unavailable),
        }
    }

    async fn fetch_daily_fiat_once(
        &self,
        url: String,
        currency: &str,
        start: i64,
        end: i64,
    ) -> DailyFetchOutcome {
        let Ok((status, body)) = self.source.get(url).await else {
            return DailyFetchOutcome::Unavailable;
        };
        match status {
            200 => {}
            404 | 422 => return DailyFetchOutcome::UnknownStatus(status),
            _ => return DailyFetchOutcome::Unavailable,
        }
        let Ok(answer) = serde_json::from_slice::<Value>(&body) else {
            return DailyFetchOutcome::Unavailable;
        };
        let Some(rows) = answer.as_array() else {
            return DailyFetchOutcome::Unavailable;
        };
        if rows.is_empty() {
            return DailyFetchOutcome::Empty;
        }
        let mut rates = BTreeMap::new();
        for entry in rows {
            let Some(obj) = entry.as_object() else {
                return DailyFetchOutcome::Unavailable;
            };
            if obj.get("base").and_then(Value::as_str) != Some("USD")
                || obj.get("quote").and_then(Value::as_str) != Some(currency)
            {
                return DailyFetchOutcome::Unavailable;
            }
            let Some(text) = obj.get("date").and_then(Value::as_str) else {
                return DailyFetchOutcome::Unavailable;
            };
            let Ok(date) = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d") else {
                return DailyFetchOutcome::Unavailable;
            };
            let day = date.and_time(chrono::NaiveTime::MIN).and_utc().timestamp() / 86_400;
            if date.to_string() != *text || day > end {
                return DailyFetchOutcome::Unavailable;
            }
            let Some(rate) = obj
                .get("rate")
                .and_then(Value::as_f64)
                .filter(|r| r.is_finite() && *r > 0.0)
            else {
                return DailyFetchOutcome::Unavailable;
            };
            rates.insert(day, rate);
        }
        if !is_valid_quote_series(rates.keys().copied(), start, end) {
            return DailyFetchOutcome::Uncovered;
        }
        DailyFetchOutcome::Rates(rates)
    }

    async fn get_json(&self, url: String) -> Result<Value, String> {
        let (status, body) = self.source.get(url.clone()).await?;
        if status != 200 {
            return Err(format!("exchange: GET {url} returned HTTP {status}"));
        }
        serde_json::from_slice(&body).map_err(|e| e.to_string())
    }

    /// Go `fetchCrypto`: a missing id is left out; a non-number price fails the
    /// decode as Go's typed struct does.
    async fn fetch_crypto(&self) -> Result<BTreeMap<String, f64>, String> {
        let mut out = BTreeMap::new();
        if self.crypto_ids.is_empty() {
            return Ok(out);
        }
        let ids: Vec<&str> = self.crypto_ids.iter().map(|(_, id)| id.as_str()).collect();
        let endpoint = format!(
            "{}/api/v3/simple/price?ids={}&vs_currencies=usd",
            self.coingecko_url,
            ids.join(",")
        );
        let data = self.get_json(endpoint).await?;
        let obj = match data {
            Value::Object(obj) => obj,
            Value::Null => serde_json::Map::new(),
            _ => return Err("exchange: unexpected CoinGecko body".to_owned()),
        };
        for (token, cg_id) in &self.crypto_ids {
            if let Some(entry) = obj.get(cg_id) {
                let usd = match entry {
                    Value::Null => 0.0,
                    Value::Object(fields) => match fields.get("usd") {
                        None | Some(Value::Null) => 0.0,
                        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
                        Some(_) => return Err("exchange: bad CoinGecko price".to_owned()),
                    },
                    _ => return Err("exchange: bad CoinGecko entry".to_owned()),
                };
                out.insert(token.clone(), usd);
            }
        }
        Ok(out)
    }

    /// Fetch USD->fiat rates from Frankfurter v2 using an explicit UTC date
    /// (`/v2/rates?base=USD&date={YYYY-MM-DD}`). Only the 155 circulating ISO-4217
    /// fiat currencies enter `fiat`; non-ISO codes (crypto, metals, SDR) are skipped
    /// before checking rate or date so a malformed non-fiat row never aborts refresh.
    async fn fetch_fiat(&self) -> Result<FiatSnapshot, String> {
        let today = chrono::DateTime::from_timestamp(self.clock.now_unix(), 0)
            .ok_or_else(|| "exchange: invalid clock timestamp".to_owned())?
            .date_naive();
        let today_day = today.and_time(chrono::NaiveTime::MIN).and_utc().timestamp() / 86_400;
        let endpoint = format!(
            "{}/v2/rates?base=USD&date={}",
            self.frankfurter_url,
            today.format("%Y-%m-%d"),
        );
        let data = self.get_json(endpoint).await?;
        let Value::Array(rows) = data else {
            return Err("exchange: bad Frankfurter response".to_owned());
        };
        if rows.is_empty() {
            return Err("exchange: empty Frankfurter rates".to_owned());
        }
        let mut fiat = BTreeMap::new();
        let mut fiat_dates = BTreeMap::new();
        let mut best_day: BTreeMap<String, i64> = BTreeMap::new();
        fiat.insert("USD".to_owned(), 1.0);
        for entry in rows {
            let Value::Object(obj) = entry else {
                return Err("exchange: bad Frankfurter entry".to_owned());
            };
            if obj.get("base").and_then(Value::as_str) != Some("USD") {
                return Err("exchange: unexpected Frankfurter base".to_owned());
            }
            let Some(quote) = obj.get("quote").and_then(Value::as_str) else {
                return Err("exchange: missing Frankfurter quote".to_owned());
            };
            if !is_iso4217_fiat(quote) || quote == "USD" {
                continue;
            }
            let Some(date_str) = obj.get("date").and_then(Value::as_str) else {
                return Err("exchange: missing Frankfurter date".to_owned());
            };
            let date = chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
                .map_err(|_| "exchange: bad Frankfurter date".to_owned())?;
            if date.to_string() != date_str {
                return Err("exchange: non-canonical Frankfurter date".to_owned());
            }
            let Some(rate) = obj
                .get("rate")
                .and_then(Value::as_f64)
                .filter(|r| r.is_finite() && *r > 0.0)
            else {
                return Err("exchange: bad Frankfurter rate".to_owned());
            };
            let quote_day = date.and_time(chrono::NaiveTime::MIN).and_utc().timestamp() / 86_400;
            if !is_valid_quote_date(quote_day, today_day) {
                continue;
            }
            if best_day.get(quote).is_none_or(|&prev| quote_day >= prev) {
                fiat.insert(quote.to_owned(), rate);
                fiat_dates.insert(quote.to_owned(), date_str.to_owned());
                best_day.insert(quote.to_owned(), quote_day);
            }
        }
        if fiat.len() <= 1 {
            return Err("exchange: no valid Frankfurter fiat rates".to_owned());
        }
        Ok(FiatSnapshot {
            rates: fiat,
            dates: fiat_dates,
            today_day,
        })
    }
}

struct FiatSnapshot {
    rates: BTreeMap<String, f64>,
    dates: BTreeMap<String, String>,
    today_day: i64,
}

fn parse_canonical_date_day(raw: &str) -> Option<i64> {
    let date = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()?;
    if date.to_string() != raw {
        return None;
    }
    Some(date.and_time(chrono::NaiveTime::MIN).and_utc().timestamp() / 86_400)
}

enum DailyFetchOutcome {
    Rates(BTreeMap<i64, f64>),
    UnknownStatus(u16),
    Empty,
    Uncovered,
    Unavailable,
}

/// Go `IsPoints` as a free function.
pub fn is_points(currency: &str) -> bool {
    let upper = currency.to_uppercase();
    POINTS_CURRENCIES.contains(&upper.as_str())
}

/// Go `time.Time.UTC().Format(time.RFC3339)` for whole seconds.
pub fn rfc3339(unix: i64) -> String {
    chrono::DateTime::from_timestamp(unix, 0)
        .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// Go `ToUSD` over one cache snapshot.
fn to_usd_in(c: &Cache, amount: f64, currency: &str) -> Option<f64> {
    if currency == "USD" {
        return Some(amount);
    }
    if let Some(&rate) = c.crypto_usd.get(currency)
        && rate > 0.0
    {
        return Some(amount * rate);
    }
    if let Some(&rate) = c.fiat.get(currency)
        && rate > 0.0
    {
        return Some(amount / rate);
    }
    None
}

/// Go `FromUSD` over one cache snapshot.
fn from_usd_in(c: &Cache, usd: f64, display: &str) -> Option<f64> {
    if display == "USD" {
        return Some(usd);
    }
    if let Some(&rate) = c.fiat.get(display)
        && rate > 0.0
    {
        return Some(usd * rate);
    }
    if let Some(&rate) = c.crypto_usd.get(display)
        && rate > 0.0
    {
        return Some(usd / rate);
    }
    None
}
