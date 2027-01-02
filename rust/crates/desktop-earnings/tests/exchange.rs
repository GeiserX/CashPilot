//! E11 vectors from Go `internal/exchange/exchange_test.go` at `9aeb83bc`:
//! MYST at 0.25 USD, EUR 0.9 and GBP 0.8 per USD.

use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_earnings::exchange::DailyRatesError;
use cashpilot_desktop_earnings::{Exchange, ManualClock, RateSource};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const COINGECKO_BODY: &str = r#"{"mysterium":{"usd":0.25}}"#;
const FRANKFURTER_BODY: &str = r#"[{"date":"2026-11-02","base":"USD","quote":"EUR","rate":0.9},{"date":"2026-11-02","base":"USD","quote":"GBP","rate":0.8}]"#;

/// Go `toggleHandler` for both servers; `down` fails at the transport.
#[derive(Default)]
struct Toggle {
    cg_fail: AtomicBool,
    fr_fail: AtomicBool,
    /// Frankfurter answers 200 with this body instead of the good one.
    fr_body: Mutex<Option<&'static str>>,
    down: AtomicBool,
    /// Frankfurter does not know the currency.
    fr_unknown: AtomicBool,
    last_url: Mutex<String>,
    hits: AtomicUsize,
}

impl RateSource for Toggle {
    fn get(&self, url: String) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        self.last_url.lock().unwrap().clone_from(&url);
        let answer = if self.down.load(Ordering::SeqCst) {
            Err("transport boom".to_owned())
        } else if url.starts_with("http://cg") {
            Ok(if self.cg_fail.load(Ordering::SeqCst) {
                (500, vec![])
            } else {
                (200, COINGECKO_BODY.as_bytes().to_vec())
            })
        } else {
            Ok(if self.fr_unknown.load(Ordering::SeqCst) {
                (404, vec![])
            } else if self.fr_fail.load(Ordering::SeqCst) {
                (500, vec![])
            } else if let Some(body) = *self.fr_body.lock().unwrap() {
                (200, body.as_bytes().to_vec())
            } else {
                (200, FRANKFURTER_BODY.as_bytes().to_vec())
            })
        };
        Box::pin(async move { answer })
    }
}

/// 2026-11-02T12:00:00Z.
const NOW_MS: i64 = 1_793_620_800_000;

fn service() -> (Exchange, Arc<Toggle>, Arc<ManualClock>) {
    let src = Arc::new(Toggle::default());
    let clock = Arc::new(ManualClock::new(NOW_MS));
    let ex = Exchange::new(Arc::clone(&src) as Arc<_>, Arc::clone(&clock) as Arc<_>)
        .with_base_urls("http://cg", "http://fr")
        .with_crypto_ids(&[("MYST", "mysterium")]);
    (ex, src, clock)
}

fn approx(got: Option<f64>, want: f64) -> bool {
    got.is_some_and(|g| (g - want).abs() <= 1e-6)
}

fn assert_cache_preserved(ex: &Exchange) {
    assert!(approx(ex.to_usd(4.0, "MYST"), 1.0));
    assert!(approx(ex.to_usd(10.0, "EUR"), 10.0 / 0.9));
    assert!(approx(ex.to_usd(5.0, "USD"), 5.0));
}

#[tokio::test]
async fn refresh_and_convert() {
    let (ex, _, _) = service();
    assert!(ex.stale());
    ex.refresh().await.unwrap();
    assert!(!ex.stale());
    assert!(approx(ex.to_usd(4.0, "MYST"), 1.0));
    assert!(approx(ex.to_usd(10.0, "EUR"), 10.0 / 0.9));
    assert!(approx(ex.to_usd(5.0, "USD"), 5.0));
    assert_eq!(ex.to_usd(1.0, "GRASS"), None);
    assert_eq!(ex.to_usd(1.0, "DOGE"), None);
    assert!(approx(ex.to_display(4.0, "MYST", "EUR"), 0.9));
    assert!(approx(ex.from_usd(1.0, "MYST"), 4.0));
    for c in ["USD", "EUR", "MYST"] {
        assert!(ex.convertible(c), "{c}");
    }
    for c in ["GRASS", "DOGE"] {
        assert!(!ex.convertible(c), "{c}");
    }
    let snap = ex.snapshot();
    let v = serde_json::to_value(&snap).unwrap();
    assert_eq!(v["cryptoUsd"]["MYST"], 0.25);
    assert_eq!(v["fiat"]["EUR"], 0.9);
    assert_eq!(v["fiat"]["USD"], 1.0);
    assert_eq!(v["lastUpdated"], "2026-11-02T12:00:00Z");
}

#[tokio::test]
async fn rates_go_stale_after_thirty_minutes() {
    let (ex, _, clock) = service();
    ex.refresh().await.unwrap();
    clock.advance_ms(30 * 60 * 1000);
    assert!(!ex.stale());
    clock.advance_ms(1000);
    assert!(ex.stale());
}

#[tokio::test]
async fn stale_graceful_on_http_500() {
    let (ex, src, _) = service();
    ex.refresh().await.unwrap();
    src.cg_fail.store(true, Ordering::SeqCst);
    assert!(ex.refresh().await.is_err());
    assert_cache_preserved(&ex);
    src.cg_fail.store(false, Ordering::SeqCst);
    src.fr_fail.store(true, Ordering::SeqCst);
    assert!(ex.refresh().await.is_err());
    assert_cache_preserved(&ex);
}

#[tokio::test]
async fn refresh_transport_error_keeps_usd() {
    let (ex, src, _) = service();
    src.down.store(true, Ordering::SeqCst);
    assert!(ex.refresh().await.is_err());
    assert!(ex.stale());
    assert!(approx(ex.to_usd(5.0, "USD"), 5.0));
    assert!(approx(ex.from_usd(5.0, "USD"), 5.0));
    assert_eq!(ex.to_usd(1.0, "EUR"), None);
}

#[tokio::test]
async fn ensure_fresh_refreshes_once_and_never_blocks() {
    let (ex, src, _) = service();
    let ex = Arc::new(ex);
    ex.ensure_fresh();
    ex.ensure_fresh();
    for _ in 0..100 {
        if !ex.refreshing() && !ex.stale() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(!ex.stale());
    let hits = src.hits.load(Ordering::SeqCst);
    assert_eq!(hits, 2, "one crypto and one fiat fetch");
    ex.ensure_fresh();
    assert_eq!(
        src.hits.load(Ordering::SeqCst),
        hits,
        "a fresh cache fetches nothing"
    );
}

#[test]
fn is_points() {
    for c in ["GRASS", "grass", "Grass"] {
        assert!(cashpilot_desktop_earnings::exchange::is_points(c));
    }
    for c in ["USD", "EUR", "MYST", "DOGE"] {
        assert!(!cashpilot_desktop_earnings::exchange::is_points(c));
    }
}

#[test]
fn convertible_requires_a_positive_rate() {
    let (ex, _, _) = service();
    ex.set_rates(
        BTreeMap::from([
            ("USD".to_owned(), 1.0),
            ("ZWL".to_owned(), 0.0),
            ("EUR".to_owned(), 0.9),
        ]),
        BTreeMap::from([("MYST".to_owned(), 0.0)]),
        Some(NOW_MS / 1000),
    );
    assert!(ex.convertible("USD") && ex.convertible("EUR"));
    for c in ["MYST", "ZWL"] {
        assert!(!ex.convertible(c), "{c}");
        assert_eq!(ex.to_usd(1.0, c), None, "{c}");
    }
    assert!(!ex.convertible("DOGE"));
}

/// Go decodes Frankfurter into a struct, so a 200 with an array is an error
/// and the rates it held stay (`exchange.go:383-398`). `null`, `{}` and an
/// empty or `null` `rates` decode cleanly in Go and leave USD only; here they
/// are refused too, so the held EUR rate and its age stay.
#[tokio::test]
async fn a_frankfurter_answer_without_rates_keeps_the_held_rates() {
    for body in [
        "[]",
        "5",
        "null",
        "{}",
        r#"{"rates":null}"#,
        r#"{"rates":{}}"#,
    ] {
        let (ex, src, clock) = service();
        ex.refresh().await.unwrap();
        clock.advance_ms(31 * 60 * 1000);
        *src.fr_body.lock().unwrap() = Some(body);
        assert!(ex.refresh().await.is_err(), "{body} must fail the refresh");
        assert_cache_preserved(&ex);
        assert!(ex.stale(), "{body}: a failed fiat read must not look fresh");
        let snap = serde_json::to_value(ex.snapshot()).unwrap();
        assert_eq!(snap["lastUpdated"], "2026-11-02T12:00:00Z", "{body}");
    }
}

#[test]
fn default_crypto_ids_includes_unmineable_nano() {
    assert!(
        cashpilot_desktop_earnings::exchange::DEFAULT_CRYPTO_IDS.contains(&("NANO", "nano")),
        "unMineable Nano (XNO) must map to CoinGecko id 'nano'"
    );
}

/// Go `TestFetchDailyFiatRates`: 2025-11-15 is a Saturday, so the first rate is Friday's.
#[tokio::test]
async fn daily_rates_come_whole_or_not_at_all() {
    use DailyRatesError::{Unavailable, UnknownFiat};
    let (ex, src, _) = service();
    let (saturday, monday) = (20_407, 20_409);
    let ask = |currency: &'static str| ex.fetch_daily_fiat_rates(currency, saturday, monday);

    assert_eq!(ask("usd").await, Ok(BTreeMap::from([(saturday, 1.0)])));
    assert_eq!(src.hits.load(Ordering::SeqCst), 0, "USD needs no request");

    let good = r#"[{"date":"2025-11-14","base":"USD","quote":"EUR","rate":0.9},{"date":"2025-11-17","base":"USD","quote":"EUR","rate":0.8}]"#;
    *src.fr_body.lock().unwrap() = Some(good);
    let want = BTreeMap::from([(saturday - 1, 0.9), (monday, 0.8)]);
    assert_eq!(ask(" eur ").await, Ok(want));
    assert_eq!(
        *src.last_url.lock().unwrap(),
        "http://fr/v2/rates?base=USD&quotes=EUR&from=2025-11-15&to=2025-11-17"
    );

    for (why, body) in [
        (
            "another base",
            r#"[{"date":"2025-11-14","base":"EUR","quote":"EUR","rate":0.9}]"#,
        ),
        (
            "no first day",
            r#"[{"date":"2025-11-17","base":"USD","quote":"EUR","rate":0.9}]"#,
        ),
        (
            "a day after the end",
            r#"[{"date":"2025-11-14","base":"USD","quote":"EUR","rate":0.9},{"date":"2025-11-18","base":"USD","quote":"EUR","rate":0.9}]"#,
        ),
        (
            "a short date",
            r#"[{"date":"2025-11-1","base":"USD","quote":"EUR","rate":0.9}]"#,
        ),
        (
            "a rate of zero",
            r#"[{"date":"2025-11-14","base":"USD","quote":"EUR","rate":0.9},{"date":"2025-11-17","base":"USD","quote":"EUR","rate":0}]"#,
        ),
        (
            "a day without the currency",
            r#"[{"date":"2025-11-14","base":"USD","quote":"EUR","rate":0.9},{"date":"2025-11-17","base":"USD","quote":"GBP","rate":1}]"#,
        ),
        ("no rates", r#"[]"#),
        ("not JSON", "<html>"),
    ] {
        *src.fr_body.lock().unwrap() = Some(body);
        assert_eq!(ask("EUR").await, Err(Unavailable), "{why}");
    }
    src.fr_fail.store(true, Ordering::SeqCst);
    assert_eq!(ask("EUR").await, Err(Unavailable));
    src.fr_unknown.store(true, Ordering::SeqCst);
    assert_eq!(ask("ZZZ").await, Err(UnknownFiat));
    src.down.store(true, Ordering::SeqCst);
    assert_eq!(ask("EUR").await, Err(Unavailable));
}

#[test]
fn default_frankfurter_url_points_to_frankfurter_dev() {
    assert_eq!(
        cashpilot_desktop_earnings::exchange::DEFAULT_FRANKFURTER_URL,
        "https://api.frankfurter.dev"
    );
}

#[tokio::test]
async fn v2_refresh_uses_explicit_date_filters_non_fiat_and_rejects_future_or_stale_quotes() {
    let (ex, src, _) = service();
    // NOW_MS is 2026-11-02T12:00:00Z.
    // Valid fiat: EUR (same day), JPY (carry-forward 2 days), KWD (carry-forward 10 days).
    // Must be excluded: crypto (BTC, ETH), metals (XAU, XAG), non-ISO/SDR (CMD, CNH, GGP, IMP, JEP, XDR),
    // future-dated fiat (GBP on 2026-11-03), and >10-day-old fiat (CHF on 2026-10-22).
    let mixed = r#"[
        {"date":"2026-11-02","base":"USD","quote":"EUR","rate":0.9},
        {"date":"2026-10-31","base":"USD","quote":"JPY","rate":150.0},
        {"date":"2026-10-23","base":"USD","quote":"KWD","rate":0.31},
        {"date":"2026-11-02","base":"USD","quote":"BTC","rate":0.00002},
        {"date":"2026-11-02","base":"USD","quote":"ETH","rate":0.0003},
        {"date":"2026-11-02","base":"USD","quote":"XAU","rate":0.0004},
        {"date":"2026-11-02","base":"USD","quote":"XAG","rate":0.03},
        {"date":"2026-11-02","base":"USD","quote":"CMD","rate":1.0},
        {"date":"2026-11-02","base":"USD","quote":"CNH","rate":7.2},
        {"date":"2026-11-02","base":"USD","quote":"GGP","rate":0.8},
        {"date":"2026-11-02","base":"USD","quote":"IMP","rate":0.8},
        {"date":"2026-11-02","base":"USD","quote":"JEP","rate":0.8},
        {"date":"2026-11-02","base":"USD","quote":"XDR","rate":0.75},
        {"date":"2026-11-03","base":"USD","quote":"GBP","rate":0.8},
        {"date":"2026-10-22","base":"USD","quote":"CHF","rate":0.88}
    ]"#;
    *src.fr_body.lock().unwrap() = Some(mixed);
    ex.refresh().await.unwrap();
    assert_eq!(
        *src.last_url.lock().unwrap(),
        "http://fr/v2/rates?base=USD&date=2026-11-02"
    );
    let snap = ex.snapshot();
    assert_eq!(snap.fiat.get("USD"), Some(&1.0));
    assert_eq!(snap.fiat.get("EUR"), Some(&0.9));
    assert_eq!(snap.fiat.get("JPY"), Some(&150.0));
    assert_eq!(snap.fiat.get("KWD"), Some(&0.31));
    for forbidden in [
        "BTC", "ETH", "XAU", "XAG", "CMD", "CNH", "GGP", "IMP", "JEP", "XDR", "GBP", "CHF",
    ] {
        assert!(
            !snap.fiat.contains_key(forbidden),
            "{forbidden} must never enter fiat cache"
        );
    }

    // A response whose only fiat quotes are future-dated or too old must fail and keep last known rates.
    for bad in [
        r#"[{"date":"2026-11-03","base":"USD","quote":"EUR","rate":0.5}]"#,
        r#"[{"date":"2026-10-22","base":"USD","quote":"EUR","rate":0.5}]"#,
        r#"[{"date":"2026-11-02","base":"USD","quote":"BTC","rate":0.00002}]"#,
    ] {
        *src.fr_body.lock().unwrap() = Some(bad);
        assert!(ex.refresh().await.is_err(), "{bad} must fail");
        assert_eq!(ex.snapshot().fiat.get("EUR"), Some(&0.9));
    }
}

#[tokio::test]
async fn v2_daily_rates_maps_422_and_enforces_quote_date_window() {
    use DailyRatesError::{Unavailable, UnknownFiat};
    struct StatusSource {
        status: u16,
        body: &'static str,
        last_url: Mutex<String>,
    }
    impl RateSource for StatusSource {
        fn get(&self, url: String) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
            *self.last_url.lock().unwrap() = url;
            let answer = Ok((self.status, self.body.as_bytes().to_vec()));
            Box::pin(async move { answer })
        }
    }

    // 422 from Frankfurter v2 maps to UnknownFiat.
    let src422 = Arc::new(StatusSource {
        status: 422,
        body: r#"{"status":422,"message":"invalid currency: ZZZ"}"#,
        last_url: Mutex::new(String::new()),
    });
    let clock = Arc::new(ManualClock::new(NOW_MS));
    let ex422 = Exchange::new(src422.clone() as Arc<_>, clock.clone() as Arc<_>)
        .with_base_urls("http://cg", "http://fr");
    let jan1_2026 = 20_454; // 2026-01-01
    assert_eq!(
        ex422
            .fetch_daily_fiat_rates("ZZZ", jan1_2026, jan1_2026)
            .await,
        Err(UnknownFiat)
    );
    assert_eq!(
        *src422.last_url.lock().unwrap(),
        "http://fr/v2/rates?base=USD&quotes=ZZZ&date=2026-01-01"
    );

    // Jan 1 holiday carry-forward (2025-12-31) is accepted; next-day quote (2026-01-02) is rejected.
    let src_ok = Arc::new(StatusSource {
        status: 200,
        body: r#"[{"date":"2025-12-31","base":"USD","quote":"XPF","rate":101.62}]"#,
        last_url: Mutex::new(String::new()),
    });
    let ex_ok = Exchange::new(src_ok as Arc<_>, clock.clone() as Arc<_>)
        .with_base_urls("http://cg", "http://fr");
    assert_eq!(
        ex_ok
            .fetch_daily_fiat_rates("XPF", jan1_2026, jan1_2026)
            .await,
        Ok(BTreeMap::from([(jan1_2026 - 1, 101.62)]))
    );

    let src_future = Arc::new(StatusSource {
        status: 200,
        body: r#"[{"date":"2026-01-02","base":"USD","quote":"XPF","rate":101.67}]"#,
        last_url: Mutex::new(String::new()),
    });
    let ex_future = Exchange::new(src_future as Arc<_>, clock.clone() as Arc<_>)
        .with_base_urls("http://cg", "http://fr");
    assert_eq!(
        ex_future
            .fetch_daily_fiat_rates("XPF", jan1_2026, jan1_2026)
            .await,
        Err(Unavailable)
    );

    // Too-old carry-forward (>10 days, e.g. 2025-12-31 returned for 2026-06-01) is rejected.
    let june1_2026 = 20_605; // 2026-06-01
    let src_stale = Arc::new(StatusSource {
        status: 200,
        body: r#"[{"date":"2025-12-31","base":"USD","quote":"BGN","rate":1.6634}]"#,
        last_url: Mutex::new(String::new()),
    });
    let ex_stale = Exchange::new(src_stale as Arc<_>, clock as Arc<_>)
        .with_base_urls("http://cg", "http://fr");
    assert_eq!(
        ex_stale
            .fetch_daily_fiat_rates("BGN", june1_2026, june1_2026)
            .await,
        Err(Unavailable)
    );
}
