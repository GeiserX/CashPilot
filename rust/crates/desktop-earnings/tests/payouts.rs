//! E04–E06 vectors from Go `payouts_test.go` at `9aeb83bc`: MYST at 0.25 USD,
//! EUR at 0.9, the clock at 2026-11-02 12:00 UTC.

use cashpilot_desktop_earnings::store::{self, StoredEarnings};
use cashpilot_desktop_earnings::testing::{Harness, started};
use cashpilot_desktop_earnings::{Cashout, EarningsSummary, ServiceMeta};
use std::collections::BTreeMap;
use tempfile::TempDir;

/// 2026-11-02T12:00:00Z.
const NOW_MS: i64 = 1_793_620_800_000;

fn svc(slug: &str, name: &str, currency: &str) -> ServiceMeta {
    ServiceMeta {
        slug: slug.into(),
        name: name.into(),
        status: "active".into(),
        cashout: Cashout {
            currency: currency.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn app(dir: &TempDir) -> Harness {
    started(
        dir.path(),
        vec![
            svc("earnapp", "EarnApp", "USD"),
            svc("mysterium", "Mysterium", "MYST"),
            svc("unmineable", "unMineable", ""),
        ],
        NOW_MS,
        &[("MYST", 0.25), ("DVPN", 0.10)],
        &[("EUR", 0.9)],
    )
}

fn save_earnings(h: &Harness, platform: &str, balance: f64, currency: &str, error: &str) {
    save_earnings_hashed(h, platform, balance, currency, error, "");
}

fn save_earnings_hashed(
    h: &Harness,
    platform: &str,
    balance: f64,
    currency: &str,
    error: &str,
    pool_address_hash: &str,
) {
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                let mut rec = StoredEarnings {
                    platform: platform.into(),
                    balance,
                    currency: currency.into(),
                    error: error.into(),
                    pool_address_hash: pool_address_hash.into(),
                    created_at: "2026-11-02 11:00:00".into(),
                    ..Default::default()
                };
                store::insert_earnings(tx, &mut rec)?;
                Ok(())
            })
            .unwrap()
        })
        .unwrap();
}

fn summary(h: &Harness) -> EarningsSummary {
    let latest = h
        .desktop
        .with_store(|s| store::list_latest_earnings(s.connection()))
        .unwrap();
    h.earnings.compute_earnings_summary_at(&latest, NOW_MS)
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn a_recorded_cash_out_counts_toward_earned_all_time() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_earnings(&h, "earnapp", 120.0, "USD", "");
    let p = h
        .earnings
        .record_payout_at("earnapp", 37.54, "", " PayPal ", "2026-01-15", NOW_MS)
        .unwrap();
    assert_eq!((p.currency.as_str(), p.method.as_str()), ("USD", "PayPal"));
    assert_eq!(
        (p.paid_on.as_str(), p.fx_rate_usd),
        ("2026-01-15", Some(1.0))
    );
    let s = summary(&h);
    assert!(approx(s.paid_out.unwrap(), 37.54));
    assert!(approx(s.earned_all_time.unwrap(), 157.54));
}

#[test]
fn no_cash_outs_is_a_known_zero() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let s = h.earnings.compute_earnings_summary_at(&[], NOW_MS);
    assert_eq!((s.paid_out, s.earned_all_time), (Some(0.0), Some(0.0)));
}

#[test]
fn payout_sum_overflow_keeps_the_summary_encodable() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    for _ in 0..2 {
        h.earnings
            .record_payout_at("earnapp", 1e308, "USD", "", "", NOW_MS)
            .unwrap();
    }
    let s = h.earnings.compute_earnings_summary_at(&[], NOW_MS);
    serde_json::to_string(&s).unwrap();
    assert_eq!((s.paid_out, s.earned_all_time), (None, None));
}

#[test]
fn payout_method_limit_counts_characters() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let method = "é".repeat(40);
    let got = h
        .earnings
        .record_payout_at("earnapp", 5.0, "USD", &method, "", NOW_MS)
        .unwrap();
    assert_eq!(got.method, method);
    assert!(
        h.earnings
            .record_payout_at("earnapp", 5.0, "USD", &format!("{method}é"), "", NOW_MS)
            .is_err()
    );
}

#[test]
fn a_backdated_token_cash_out_is_not_priced_at_todays_rate() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let old = h
        .earnings
        .record_payout_at("mysterium", 500.0, "myst", "", "2026-01-15", NOW_MS)
        .unwrap();
    let today = h
        .earnings
        .record_payout_at("mysterium", 100.0, "MYST", "", "", NOW_MS)
        .unwrap();
    assert_eq!(old.fx_rate_usd, None);
    assert_eq!(today.fx_rate_usd, Some(0.25));
    let s = h.earnings.compute_earnings_summary_at(&[], NOW_MS);
    assert!(approx(s.paid_out.unwrap(), 25.0));
    assert_eq!(s.unpriced_payouts, 1);
}

#[tokio::test]
async fn cash_outs_are_shown_in_the_display_currency() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    h.earnings
        .record_payout_at("earnapp", 10.0, "USD", "", "", NOW_MS)
        .unwrap();
    let state = h.desktop.get_settings_state().unwrap();
    let mut values: BTreeMap<String, String> = state
        .environment
        .iter()
        .filter(|row| !row.read_only)
        .map(|row| (row.key.clone(), row.value.clone()))
        .collect();
    values.insert("displayCurrency".into(), "EUR".into());
    h.desktop.save_settings(&values).await.unwrap();
    let s = h.earnings.compute_earnings_summary_at(&[], NOW_MS);
    assert!(approx(s.paid_out.unwrap(), 9.0), "{:?}", s.paid_out);
    assert_eq!(s.display_currency, "EUR");
}

#[test]
fn a_recorded_cash_out_is_validated() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let e = &h.earnings;
    let cases = [
        (
            "unknown service",
            e.record_payout_at("no-such-service", 5.0, "", "", "", NOW_MS),
        ),
        (
            "zero amount",
            e.record_payout_at("earnapp", 0.0, "", "", "", NOW_MS),
        ),
        (
            "negative amount",
            e.record_payout_at("earnapp", -1.0, "", "", "", NOW_MS),
        ),
        (
            "future date",
            e.record_payout_at("earnapp", 5.0, "", "", "2026-11-03", NOW_MS),
        ),
        (
            "not a date",
            e.record_payout_at("earnapp", 5.0, "", "", "2026-02-30", NOW_MS),
        ),
    ];
    for (name, got) in cases {
        assert!(got.is_err(), "{name}: accepted");
    }
    assert_eq!(
        e.record_payout_at("no-such-service", 5.0, "", "", "", NOW_MS)
            .unwrap_err(),
        "unknown service \"no-such-service\""
    );
    assert!(e.list_payouts("").unwrap().is_empty());
}

#[test]
fn a_mistaken_cash_out_can_be_removed() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let p = h
        .earnings
        .record_payout_at("earnapp", 5.0, "", "", "", NOW_MS)
        .unwrap();
    h.earnings.remove_payout(p.id).unwrap();
    assert!(h.earnings.remove_payout(p.id).is_err());
    assert!(h.earnings.list_payouts("earnapp").unwrap().is_empty());
}

#[test]
fn payout_bindings_list_record_and_remove_through_one_ledger() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let p = h
        .earnings
        .record_payout("earnapp", 5.0, "USD", "PayPal", "")
        .unwrap();
    let got = h.earnings.list_payouts("earnapp").unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, p.id);
    // Go JSON of a ledger row.
    let v = serde_json::to_value(&got[0]).unwrap();
    assert_eq!(v["platform"], "earnapp");
    assert_eq!(v["amount"], 5.0);
    assert_eq!(v["currency"], "USD");
    assert_eq!(v["method"], "PayPal");
    assert_eq!(v["paidOn"], "2026-11-02");
    assert_eq!(v["fxRateUsd"], 1.0);
    h.earnings.remove_payout(p.id).unwrap();
    assert!(h.earnings.list_payouts("earnapp").unwrap().is_empty());
}

/// Go `unMineablePayoutApp`: a synthetic address mining `coin`.
fn unmineable_account(h: &Harness, coin: &str) -> String {
    let address = format!("D{}", "A".repeat(33));
    let creds = BTreeMap::from([
        ("WALLET".to_owned(), address.clone()),
        ("PAYOUT_COIN".to_owned(), coin.to_owned()),
    ]);
    h.earnings.save_credentials("unmineable", &creds).unwrap();
    address
}

fn pool_hash(coin_and_address: &str) -> String {
    cashpilot_desktop_earnings::fields::pool_address_digest(coin_and_address)
}

#[test]
fn blank_payout_currency_uses_the_balance_before_a_failed_check() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let address = unmineable_account(&h, "DOGE");
    save_earnings_hashed(
        &h,
        "unmineable",
        12.5,
        "DOGE",
        "",
        &pool_hash(&format!("DOGE:{address}")),
    );
    save_earnings(&h, "unmineable", 0.0, "USD", "synthetic read failure");
    let p = h
        .earnings
        .record_payout_at("unmineable", 10.0, "", "", "", NOW_MS)
        .unwrap();
    assert_eq!(p.currency, "DOGE");
}

#[test]
fn blank_payout_currency_is_refused_when_the_coin_is_unknown() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let address = unmineable_account(&h, "DOGE");
    save_earnings_hashed(
        &h,
        "unmineable",
        0.02,
        "XMR",
        "",
        &pool_hash(&format!("XMR:{address}")),
    );
    assert!(
        h.earnings
            .record_payout_at("unmineable", 10.0, "", "", "", NOW_MS)
            .is_err()
    );
    assert!(h.earnings.list_payouts("").unwrap().is_empty());
    let p = h
        .earnings
        .record_payout_at("unmineable", 10.0, "doge", "", "", NOW_MS)
        .unwrap();
    assert_eq!(p.currency, "DOGE");
}

#[test]
fn blank_payout_currency_is_refused_with_no_balance_at_all() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    let err = h
        .earnings
        .record_payout_at("unmineable", 10.0, "", "", "", NOW_MS)
        .unwrap_err();
    assert!(err.contains("type the currency"), "{err}");
}

#[test]
fn blank_payout_currency_keeps_the_catalog_default() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir);
    save_earnings(&h, "earnapp", 0.0, "USD", "synthetic read failure");
    let p = h
        .earnings
        .record_payout_at("earnapp", 5.0, "", "", "", NOW_MS)
        .unwrap();
    assert_eq!(p.currency, "USD");
    save_earnings(&h, "mysterium", 0.0, "USD", "synthetic read failure");
    let p = h
        .earnings
        .record_payout_at("mysterium", 5.0, "", "", "", NOW_MS)
        .unwrap();
    assert_eq!(p.currency, "MYST");
}
