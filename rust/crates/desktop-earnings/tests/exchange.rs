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
        "http://fr/v2/rates?base=USD&quotes=EUR&from=2025-11-15&to=2025-11-17&providers=ECB"
    );

    for (why, body) in [
        (
            "another base",
            r#"[{"date":"2025-11-14","base":"EUR","quote":"EUR","rate":0.9}]"#,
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
        ("not JSON", "<html>"),
    ] {
        *src.fr_body.lock().unwrap() = Some(body);
        assert_eq!(ask("EUR").await, Err(Unavailable), "{why}");
    }
    // Missing opening day (uncovered range) and empty 200 array map to UnknownFiat (400), not Unavailable (502).
    *src.fr_body.lock().unwrap() =
        Some(r#"[{"date":"2025-11-17","base":"USD","quote":"EUR","rate":0.9}]"#);
    assert_eq!(ask("EUR").await, Err(UnknownFiat), "no first day");
    *src.fr_body.lock().unwrap() = Some("[]");
    assert_eq!(ask("EUR").await, Err(UnknownFiat), "empty 200 array");
    src.fr_fail.store(true, Ordering::SeqCst);
    assert_eq!(ask("EUR").await, Err(Unavailable));
    src.fr_fail.store(false, Ordering::SeqCst);
    src.fr_unknown.store(true, Ordering::SeqCst);
    assert_eq!(ask("ARS").await, Err(UnknownFiat));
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
async fn v2_refresh_merges_partial_skips_bad_non_fiat_and_rejects_future_or_stale_quotes() {
    let (ex, src, clock) = service();
    // NOW_MS is 2026-11-02T12:00:00Z.
    // Valid fiat: EUR (same day), JPY (carry-forward 2 days), KWD (carry-forward 10 days).
    // Bad non-fiat rows (null/0 rate, invalid date on BTC/ETH/XAU) must be skipped before
    // checking rate or date so they never break the refresh.
    // Future-dated fiat (GBP on 2026-11-03) and >10-day-old fiat (CHF on 2026-10-22) must be rejected.
    let mixed = r#"[
        {"date":"2026-11-02","base":"USD","quote":"EUR","rate":0.9},
        {"date":"2026-10-31","base":"USD","quote":"JPY","rate":150.0},
        {"date":"2026-10-23","base":"USD","quote":"KWD","rate":0.31},
        {"date":"2026-11-02","base":"USD","quote":"BTC","rate":null},
        {"date":"2026-11-02","base":"USD","quote":"ETH","rate":0},
        {"date":"not-a-date","base":"USD","quote":"XAU","rate":null},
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

    // Partial refresh on the same day merges EUR and keeps still-fresh JPY and KWD.
    *src.fr_body.lock().unwrap() =
        Some(r#"[{"date":"2026-11-02","base":"USD","quote":"EUR","rate":0.91}]"#);
    ex.refresh().await.unwrap();
    let merged = ex.snapshot();
    assert_eq!(merged.fiat.get("EUR"), Some(&0.91));
    assert_eq!(merged.fiat.get("JPY"), Some(&150.0));
    assert_eq!(merged.fiat.get("KWD"), Some(&0.31));

    // An older quote date for EUR must not overwrite the newer cached quote,
    // while a new currency (CAD) from the same response still merges in.
    *src.fr_body.lock().unwrap() = Some(
        r#"[{"date":"2026-10-30","base":"USD","quote":"EUR","rate":0.55},{"date":"2026-11-02","base":"USD","quote":"CAD","rate":1.38}]"#,
    );
    ex.refresh().await.unwrap();
    let kept_newer = ex.snapshot();
    assert_eq!(
        kept_newer.fiat.get("EUR"),
        Some(&0.91),
        "older quote date must not replace newer cached EUR quote"
    );
    assert_eq!(
        kept_newer.fiat_dates.get("EUR").map(String::as_str),
        Some("2026-11-02")
    );
    assert_eq!(kept_newer.fiat.get("CAD"), Some(&1.38));

    // One day later (2026-11-03): KWD's 2026-10-23 quote is now 11 days old (> 10) and must drop,
    // while JPY (2026-10-31, 3 days old) stays.
    clock.advance_ms(86_400 * 1000);
    *src.fr_body.lock().unwrap() =
        Some(r#"[{"date":"2026-11-03","base":"USD","quote":"EUR","rate":0.92}]"#);
    ex.refresh().await.unwrap();
    let evicted = ex.snapshot();
    assert_eq!(evicted.fiat.get("EUR"), Some(&0.92));
    assert_eq!(evicted.fiat.get("JPY"), Some(&150.0));
    assert!(!evicted.fiat.contains_key("KWD"));

    // A response whose only fiat quotes are future-dated or too old must fail and keep last known rates.
    for bad in [
        r#"[{"date":"2026-11-04","base":"USD","quote":"EUR","rate":0.5}]"#,
        r#"[{"date":"2026-10-22","base":"USD","quote":"EUR","rate":0.5}]"#,
        r#"[{"date":"2026-11-03","base":"USD","quote":"BTC","rate":0.00002}]"#,
    ] {
        *src.fr_body.lock().unwrap() = Some(bad);
        assert!(ex.refresh().await.is_err(), "{bad} must fail");
        assert_eq!(ex.snapshot().fiat.get("EUR"), Some(&0.92));
    }
}

#[tokio::test]
async fn v2_daily_rates_prefers_ecb_falls_back_cleanly_and_enforces_gaps() {
    use DailyRatesError::{Unavailable, UnknownFiat};
    struct RoutingSource {
        urls: Mutex<Vec<String>>,
    }
    impl RateSource for RoutingSource {
        fn get(&self, url: String) -> BoxFuture<'_, Result<(u16, Vec<u8>), String>> {
            self.urls.lock().unwrap().push(url.clone());
            let is_ecb = url.contains("providers=ECB");
            let answer = if url.contains("quotes=EUR") && is_ecb {
                Ok((
                    200,
                    br#"[{"date":"2025-12-24","base":"USD","quote":"EUR","rate":0.90},{"date":"2025-12-29","base":"USD","quote":"EUR","rate":0.91},{"date":"2026-01-02","base":"USD","quote":"EUR","rate":0.92}]"#.to_vec(),
                ))
            } else if url.contains("quotes=KWD") {
                if is_ecb {
                    Ok((200, b"[]".to_vec()))
                } else {
                    Ok((
                        200,
                        br#"[{"date":"2025-12-31","base":"USD","quote":"KWD","rate":0.308}]"#
                            .to_vec(),
                    ))
                }
            } else if url.contains("quotes=ARS") {
                Ok((
                    422,
                    br#"{"status":422,"message":"invalid currency: ARS"}"#.to_vec(),
                ))
            } else if url.contains("quotes=CLP") {
                Ok((200, b"[]".to_vec()))
            } else if url.contains("quotes=XPF") {
                Ok((
                    200,
                    br#"[{"date":"2025-12-31","base":"USD","quote":"XPF","rate":101.62}]"#.to_vec(),
                ))
            } else if url.contains("quotes=CHF") {
                Ok((
                    200,
                    br#"[{"date":"2026-01-02","base":"USD","quote":"CHF","rate":0.88}]"#.to_vec(),
                ))
            } else if url.contains("quotes=AOA") {
                Ok((
                    200,
                    br#"[{"date":"2025-12-20","base":"USD","quote":"AOA","rate":918.0}]"#.to_vec(),
                ))
            } else if url.contains("quotes=CAD") {
                Ok((
                    200,
                    br#"[{"date":"2025-12-24","base":"USD","quote":"CAD","rate":1.35},{"date":"2026-01-04","base":"USD","quote":"CAD","rate":1.36}]"#.to_vec(),
                ))
            } else if url.contains("quotes=AUD") {
                Ok((
                    200,
                    br#"[{"date":"2025-12-24","base":"USD","quote":"AUD","rate":1.52}]"#.to_vec(),
                ))
            } else if url.contains("quotes=XCG") {
                if is_ecb {
                    Ok((200, b"[]".to_vec()))
                } else {
                    Ok((
                        200,
                        br#"[{"date":"2025-03-31","base":"USD","quote":"XCG","rate":1.79},{"date":"2025-04-04","base":"USD","quote":"XCG","rate":1.79}]"#
                            .to_vec(),
                    ))
                }
            } else if url.contains("quotes=NZD") {
                if is_ecb {
                    Ok((200, b"[]".to_vec()))
                } else {
                    Ok((200, b"not-json".to_vec()))
                }
            } else if url.contains("quotes=SEK") {
                if is_ecb {
                    Ok((503, b"down".to_vec()))
                } else {
                    Ok((
                        200,
                        br#"[{"date":"2025-12-31","base":"USD","quote":"SEK","rate":10.5}]"#
                            .to_vec(),
                    ))
                }
            } else {
                Ok((500, vec![]))
            };
            Box::pin(async move { answer })
        }
    }

    let src = Arc::new(RoutingSource {
        urls: Mutex::new(Vec::new()),
    });
    let clock = Arc::new(ManualClock::new(NOW_MS));
    let ex = Exchange::new(Arc::clone(&src) as Arc<_>, clock as Arc<_>)
        .with_base_urls("http://cg", "http://fr");

    let mar1_2025 = 20_148; // 2025-03-01
    let apr5_2025 = 20_183; // 2025-04-05
    let dec24_2025 = 20_446; // 2025-12-24
    let jan1_2026 = 20_454; // 2026-01-01
    let jan4_2026 = 20_457; // 2026-01-04

    // Non-ISO codes are rejected before any HTTP request.
    for non_fiat in ["BTC", "ETH", "XAU", "XAG", "XDR", "CNH", "BGN", "ZZZ"] {
        assert_eq!(
            ex.fetch_daily_fiat_rates(non_fiat, jan1_2026, jan1_2026)
                .await,
            Err(UnknownFiat),
            "{non_fiat}"
        );
    }
    assert!(src.urls.lock().unwrap().is_empty());

    // EUR hits ECB once and never falls back to blended (5-day Christmas gap passes).
    let eur = ex
        .fetch_daily_fiat_rates("EUR", dec24_2025, jan4_2026)
        .await
        .unwrap();
    assert_eq!(eur.get(&dec24_2025), Some(&0.90));
    assert_eq!(
        *src.urls.lock().unwrap(),
        vec![
            "http://fr/v2/rates?base=USD&quotes=EUR&from=2025-12-24&to=2026-01-04&providers=ECB"
                .to_owned()
        ]
    );

    // KWD gets empty 200 from ECB and falls back to blended cleanly.
    src.urls.lock().unwrap().clear();
    assert_eq!(
        ex.fetch_daily_fiat_rates("KWD", jan1_2026, jan1_2026).await,
        Ok(BTreeMap::from([(jan1_2026 - 1, 0.308)]))
    );
    assert_eq!(
        *src.urls.lock().unwrap(),
        vec![
            "http://fr/v2/rates?base=USD&quotes=KWD&date=2026-01-01&providers=ECB".to_owned(),
            "http://fr/v2/rates?base=USD&quotes=KWD&date=2026-01-01".to_owned(),
        ]
    );

    // 422 and empty 200 [] on both sources map to UnknownFiat.
    assert_eq!(
        ex.fetch_daily_fiat_rates("ARS", jan1_2026, jan1_2026).await,
        Err(UnknownFiat)
    );
    assert_eq!(
        ex.fetch_daily_fiat_rates("CLP", jan1_2026, jan1_2026).await,
        Err(UnknownFiat)
    );

    // Jan 1 carry-forward accepted; uncovered blended ranges (stale opening, 11-day gaps,
    // pre-inception XCG) map to UnknownFiat; future quote, bad JSON, and ECB 5xx stay Unavailable.
    assert_eq!(
        ex.fetch_daily_fiat_rates("XPF", jan1_2026, jan1_2026).await,
        Ok(BTreeMap::from([(jan1_2026 - 1, 101.62)]))
    );
    assert_eq!(
        ex.fetch_daily_fiat_rates("AOA", jan1_2026, jan1_2026).await,
        Err(UnknownFiat)
    );
    assert_eq!(
        ex.fetch_daily_fiat_rates("CAD", dec24_2025, jan4_2026)
            .await,
        Err(UnknownFiat)
    );
    assert_eq!(
        ex.fetch_daily_fiat_rates("AUD", dec24_2025, jan4_2026)
            .await,
        Err(UnknownFiat)
    );
    assert_eq!(
        ex.fetch_daily_fiat_rates("XCG", mar1_2025, apr5_2025).await,
        Err(UnknownFiat)
    );
    assert_eq!(
        ex.fetch_daily_fiat_rates("CHF", jan1_2026, jan1_2026).await,
        Err(Unavailable)
    );
    assert_eq!(
        ex.fetch_daily_fiat_rates("NZD", jan1_2026, jan1_2026).await,
        Err(Unavailable)
    );
    // ECB 5xx while blended would succeed must return Unavailable without sending a blended request.
    src.urls.lock().unwrap().clear();
    assert_eq!(
        ex.fetch_daily_fiat_rates("SEK", jan1_2026, jan1_2026).await,
        Err(Unavailable)
    );
    assert_eq!(
        *src.urls.lock().unwrap(),
        vec!["http://fr/v2/rates?base=USD&quotes=SEK&date=2026-01-01&providers=ECB".to_owned()]
    );
}
