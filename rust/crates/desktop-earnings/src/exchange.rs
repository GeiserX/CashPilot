//! E11: Go `internal/exchange/exchange.go` at `9aeb83bc`, line by line.
//!
//! Crypto-to-USD rates come from CoinGecko and USD-to-fiat rates from
//! Frankfurter. The cache is stale-graceful: a failed refresh keeps the last
//! good rates. The HTTP leg is a trait so tests replay Go's fixed bodies.

use crate::Clock;
use cashpilot_desktop_app::BoxFuture;
use cashpilot_pricing::Rates as PricingRates;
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
pub const DEFAULT_FRANKFURTER_URL: &str = "https://api.frankfurter.app";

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
    pub crypto_usd: BTreeMap<String, f64>,
    pub last_updated: String,
}

#[derive(Default)]
struct Cache {
    fiat: BTreeMap<String, f64>,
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

    /// Go `Refresh`: both fetches must succeed before the cache is replaced.
    pub async fn refresh(&self) -> Result<(), String> {
        let crypto = self.fetch_crypto().await?;
        let fiat = self.fetch_fiat().await?;
        let now = self.clock.now_unix();
        let mut c = self.cache.write().unwrap_or_else(|p| p.into_inner());
        c.crypto_usd = crypto;
        c.fiat = fiat;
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

    /// Go `FetchDailyFiatRates`: how much of `currency` one USD was worth, by UTC day since
    /// 1970, for `start` through `end`. The first rate can be from before `start`, when
    /// that is a day without a quote. An answer with one wrong part is refused whole.
    pub async fn fetch_daily_fiat_rates(
        &self,
        currency: &str,
        start: i64,
        end: i64,
    ) -> Result<BTreeMap<i64, f64>, DailyRatesError> {
        use DailyRatesError::{Unavailable, UnknownFiat};
        let currency = currency.trim().to_uppercase();
        if currency == "USD" {
            return Ok(BTreeMap::from([(start, 1.0)]));
        }
        let iso = |day: i64| {
            let at = chrono::DateTime::from_timestamp(day.checked_mul(86_400)?, 0)?;
            Some(at.format("%Y-%m-%d").to_string())
        };
        let (first, last) = iso(start).zip(iso(end)).ok_or(Unavailable)?;
        let url = format!(
            "{}/{first}..{last}?from=USD&to={currency}",
            self.frankfurter_url
        );
        let (status, body) = self.source.get(url).await.map_err(|_| Unavailable)?;
        match status {
            200 => {}
            404 => return Err(UnknownFiat),
            _ => return Err(Unavailable),
        }
        let answer: Value = serde_json::from_slice(&body).map_err(|_| Unavailable)?;
        if answer["base"] != "USD" {
            return Err(Unavailable);
        }
        let mut rates = BTreeMap::new();
        for (text, quoted) in answer["rates"].as_object().ok_or(Unavailable)? {
            let date =
                chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| Unavailable)?;
            let day = date.and_time(chrono::NaiveTime::MIN).and_utc().timestamp() / 86_400;
            let rate = quoted[&currency].as_f64().filter(|r| *r > 0.0);
            if date.to_string() != *text || day > end {
                return Err(Unavailable);
            }
            rates.insert(day, rate.ok_or(Unavailable)?);
        }
        match rates.first_key_value() {
            Some((opening, _)) if *opening <= start => Ok(rates),
            _ => Err(Unavailable),
        }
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

    /// Go `fetchFiat`: USD is seeded at 1.0. Unlike Go, which decodes `null`,
    /// `{}` or an empty `rates` into a USD-only map and marks it fresh, an answer
    /// without a non-empty `rates` object is an error, so the held rates stay.
    async fn fetch_fiat(&self) -> Result<BTreeMap<String, f64>, String> {
        let endpoint = format!("{}/latest?from=USD", self.frankfurter_url);
        let data = self.get_json(endpoint).await?;
        let Value::Object(body) = data else {
            return Err("exchange: bad Frankfurter response".to_owned());
        };
        let Some(Value::Object(map)) = body.get("rates") else {
            return Err("exchange: bad Frankfurter rates".to_owned());
        };
        if map.is_empty() {
            return Err("exchange: empty Frankfurter rates".to_owned());
        }
        let mut fiat = BTreeMap::new();
        fiat.insert("USD".to_owned(), 1.0);
        for (code, rate) in map {
            let v = match rate {
                Value::Number(n) => n.as_f64().unwrap_or(0.0),
                Value::Null => 0.0,
                _ => return Err("exchange: bad Frankfurter rate".to_owned()),
            };
            fiat.insert(code.clone(), v);
        }
        Ok(fiat)
    }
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
