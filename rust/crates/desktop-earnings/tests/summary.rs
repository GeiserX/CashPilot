//! E02, E15 and E16 vectors from Go `earnings_total_known_test.go` at
//! `9aeb83bc`: MYST at 0.25 USD, the clock at 2026-11-02 12:00 UTC.

use cashpilot_desktop_earnings::fields::pool_address_digest;
use cashpilot_desktop_earnings::store::{self, StoredEarnings};
use cashpilot_desktop_earnings::summary::DISCONTINUED_COUNTS_IN_TOTAL;
use cashpilot_desktop_earnings::testing::{Harness, started};
use cashpilot_desktop_earnings::{
    Cashout, Clock, Collected, EarningsApp, EarningsCatalog, EarningsDeps, EarningsSummary,
    LiveEarningsCatalog, ServiceMeta, account_selector, reader_slugs,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// 2026-11-02T12:00:00Z.
const NOW_MS: i64 = 1_793_620_800_000;

fn svc(slug: &str, name: &str) -> ServiceMeta {
    ServiceMeta {
        slug: slug.into(),
        name: name.into(),
        status: "active".into(),
        ..Default::default()
    }
}

/// Go `summaryFor`.
async fn summary_for(
    dir: &TempDir,
    display: &str,
    fiat: &[(&str, f64)],
    seed: &[(&str, f64, &str, &str)],
) -> (Harness, EarningsSummary) {
    let h = started(
        dir.path(),
        vec![svc("honeygain", "Honeygain"), svc("nosana", "Nosana")],
        NOW_MS,
        &[("MYST", 0.25)],
        fiat,
    );
    if display != "USD" {
        let state = h.desktop.get_settings_state().unwrap();
        let mut values: BTreeMap<String, String> = state
            .environment
            .iter()
            .filter(|row| !row.read_only)
            .map(|row| (row.key.clone(), row.value.clone()))
            .collect();
        values.insert("displayCurrency".into(), display.into());
        h.desktop.save_settings(&values).await.unwrap();
    }
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                for (platform, balance, currency, created_at) in seed {
                    let mut rec = StoredEarnings {
                        platform: (*platform).into(),
                        balance: *balance,
                        currency: (*currency).into(),
                        created_at: (*created_at).into(),
                        ..Default::default()
                    };
                    store::insert_earnings(tx, &mut rec)?;
                }
                Ok(())
            })
            .unwrap()
        })
        .unwrap();
    let latest = h
        .desktop
        .with_store(|s| store::list_latest_earnings(s.connection()))
        .unwrap();
    let sum = h.earnings.compute_earnings_summary_at(&latest, NOW_MS);
    (h, sum)
}

const YESTERDAY: &str = "2026-11-01T10:00:00Z";
const TODAY: &str = "2026-11-02T10:00:00Z";

fn real_money() -> Vec<(&'static str, f64, &'static str, &'static str)> {
    vec![
        ("honeygain", 1.0, "USD", YESTERDAY),
        ("honeygain", 250.0, "USD", TODAY),
    ]
}

#[tokio::test]
async fn total_known_separates_unpriceable_from_zero() {
    struct Case {
        name: &'static str,
        display: &'static str,
        seed: Vec<(&'static str, f64, &'static str, &'static str)>,
        known: bool,
        stale: bool,
        /// `None`: exactly 0; `Some(x)`: strictly greater than x.
        above: Option<f64>,
    }
    let mut partial = real_money();
    partial.push(("nosana", 5.0, "NOS", TODAY));
    let cases = [
        Case {
            name: "display currency has no rate",
            display: "JPY",
            seed: real_money(),
            known: false,
            stale: true,
            above: None,
        },
        Case {
            name: "display currency is priced",
            display: "EUR",
            seed: real_money(),
            known: true,
            stale: false,
            above: Some(0.0),
        },
        Case {
            name: "no earnings at all is a real zero",
            display: "USD",
            seed: vec![],
            known: true,
            stale: false,
            above: None,
        },
        Case {
            name: "a priced balance that is genuinely zero",
            display: "USD",
            seed: vec![
                ("honeygain", 0.0, "USD", YESTERDAY),
                ("honeygain", 0.0, "USD", TODAY),
            ],
            known: true,
            stale: false,
            above: None,
        },
        Case {
            name: "one platform unpriceable, another priced",
            display: "USD",
            seed: partial,
            known: true,
            stale: true,
            above: Some(0.0),
        },
    ];
    for c in cases {
        let dir = TempDir::new().unwrap();
        let (_, sum) = summary_for(&dir, c.display, &[("EUR", 0.9)], &c.seed).await;
        assert_eq!(sum.total_known, c.known, "{}: known", c.name);
        assert_eq!(sum.rates_stale, c.stale, "{}: stale", c.name);
        match c.above {
            None => assert_eq!(sum.total, 0.0, "{}", c.name),
            Some(x) => assert!(sum.total > x, "{}: total {}", c.name, sum.total),
        }
    }
}

#[tokio::test]
async fn total_known_false_hides_real_money() {
    let dir = TempDir::new().unwrap();
    let (_, sum) = summary_for(&dir, "JPY", &[("EUR", 0.9)], &real_money()).await;
    assert_eq!(sum.total, 0.0);
    let hg = sum
        .breakdown
        .iter()
        .find(|b| b.platform == "honeygain")
        .unwrap();
    assert_eq!(hg.balance, 250.0);
    assert!(!sum.total_known);
}

#[tokio::test]
async fn the_summary_json_has_gos_shape() {
    let dir = TempDir::new().unwrap();
    let (_, sum) = summary_for(&dir, "USD", &[("EUR", 0.9)], &real_money()).await;
    assert_eq!(sum.total, 250.0);
    assert_eq!(
        sum.today, 249.0,
        "today is the change since yesterday's close"
    );
    assert_eq!(sum.daily.len(), 30);
    let v = serde_json::to_value(&sum).unwrap();
    for key in [
        "displayCurrency",
        "total",
        "totalKnown",
        "today",
        "month",
        "todayChange",
        "monthChange",
        "breakdown",
        "points",
        "daily",
        "ratesStale",
        "ratesUpdated",
        "paidOut",
        "earnedAllTime",
        "unpricedPayouts",
    ] {
        assert!(v.get(key).is_some(), "Go JSON key {key}");
    }
    assert_eq!(v["breakdown"][0]["name"], "Honeygain");
}

/// Save readings `(platform, account, balance, currency, error, created_at)` in order. The
/// account is what the login names it by, such as an email. Empty means no account.
fn seed(h: &Harness, rows: &[(&str, &str, f64, &str, &str, &str)]) {
    h.desktop
        .with_store_and_key_mut(|s, key| {
            s.write(|tx| {
                for (platform, account, balance, currency, error, created_at) in rows {
                    let account_id = match *account {
                        "" => String::new(),
                        name => store::account_id(tx, key, platform, name)?,
                    };
                    let mut rec = StoredEarnings {
                        platform: (*platform).into(),
                        account_id,
                        balance: *balance,
                        currency: (*currency).into(),
                        error: (*error).into(),
                        created_at: (*created_at).into(),
                        ..Default::default()
                    };
                    store::insert_earnings(tx, &mut rec)?;
                }
                Ok(())
            })
            .unwrap()
        })
        .unwrap();
}

fn login(h: &Harness, slug: &str, values: &[(&str, &str)]) {
    let values = values
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    h.desktop.save_credentials(slug, &values).unwrap();
}

fn with_minimum(dir: &TempDir, slug: &str) -> Harness {
    let service = ServiceMeta {
        cashout: Cashout {
            min_amount: 4.0,
            currency: "USD".into(),
            ..Default::default()
        },
        ..svc(slug, slug)
    };
    started(dir.path(), vec![service], NOW_MS, &[("MYST", 0.25)], &[])
}

/// The balance and the date in the breakdown, which must not say that a payout is ready.
fn old_balance(h: &Harness) -> Option<(f64, String)> {
    let sum = h.earnings.get_earnings_summary().unwrap();
    let shown = sum.breakdown.first()?;
    assert!(!shown.cashout.comparable, "{shown:?}");
    assert!(!shown.cashout.eligible, "{shown:?}");
    Some((shown.balance, shown.as_of.clone()))
}

/// PacketShare has no reader here, and its login names the account. A balance of another
/// account is not shown, with or without an error row after it.
#[tokio::test]
async fn an_old_balance_is_only_shown_for_its_own_account() {
    for error_row in [false, true] {
        let dir = TempDir::new().unwrap();
        let h = with_minimum(&dir, "packetshare");
        let sign_in = |email: &str, password: &str| {
            let values = [
                ("PACKETSHARE_EMAIL", email),
                ("PACKETSHARE_PASSWORD", password),
            ];
            login(&h, "packetshare", &values);
        };
        let of_a = Some((4.5, YESTERDAY.to_owned()));

        sign_in("a@example.com", "mock-one");
        seed(
            &h,
            &[("packetshare", "a@example.com", 4.5, "USD", "", YESTERDAY)],
        );
        if error_row {
            seed(&h, &[("packetshare", "", 0.0, "USD", "no reader", TODAY)]);
        }
        assert_eq!(old_balance(&h), of_a, "same login, {error_row}");
        sign_in("a@example.com", "mock-two");
        assert_eq!(old_balance(&h), of_a, "new password, {error_row}");
        sign_in("b@example.com", "mock-two");
        assert_eq!(old_balance(&h), None, "other account, {error_row}");
        sign_in("a@example.com", "mock-two");
        assert_eq!(old_balance(&h), of_a, "back again, {error_row}");
    }
}

/// The login of AntGain is only a key, so a new key does not show whose balance it is.
#[tokio::test]
async fn an_old_balance_of_an_unknown_account_has_its_date() {
    for error_row in [false, true] {
        let dir = TempDir::new().unwrap();
        let h = with_minimum(&dir, "antgain");
        seed(&h, &[("antgain", "mock-one", 4.5, "USD", "", YESTERDAY)]);
        if error_row {
            seed(&h, &[("antgain", "", 0.0, "USD", "no key", TODAY)]);
        }
        let shown = Some((4.5, YESTERDAY.to_owned()));
        assert_eq!(old_balance(&h), shown, "no login, {error_row}");
        login(&h, "antgain", &[("ANTGAIN_API_KEY", "mock-two")]);
        assert_eq!(old_balance(&h), shown, "new key, {error_row}");
    }
}

/// The same rule until a reader has read the new login once.
#[tokio::test]
async fn a_balance_with_a_reader_follows_the_login() {
    let dir = TempDir::new().unwrap();
    let h = with_minimum(&dir, "honeygain");
    login(&h, "honeygain", &[("HONEYGAIN_EMAIL", "a@example.com")]);
    seed(&h, &[("honeygain", "a@example.com", 4.5, "USD", "", TODAY)]);
    let sum = h.earnings.get_earnings_summary().unwrap();
    assert!(sum.breakdown[0].cashout.eligible);
    assert_eq!(sum.breakdown[0].as_of, "");
    login(&h, "honeygain", &[("HONEYGAIN_EMAIL", "b@example.com")]);
    assert_eq!(old_balance(&h), None);

    let dir = TempDir::new().unwrap();
    let h = with_minimum(&dir, "earnapp");
    login(&h, "earnapp", &[("EARNAPP_OAUTH_TOKEN", "mock-one")]);
    seed(&h, &[("earnapp", "mock-one", 4.5, "USD", "", TODAY)]);
    assert!(
        h.earnings.get_earnings_summary().unwrap().breakdown[0]
            .cashout
            .eligible
    );
    login(&h, "earnapp", &[("EARNAPP_OAUTH_TOKEN", "mock-two")]);
    assert_eq!(old_balance(&h), Some((4.5, TODAY.to_owned())));
}

const A: &str = "a@example.com";
const B: &str = "b@example.com";

/// Mysterium readings `(account, balance, created_at)` with `email` signed in, if any.
fn mysterium(dir: &TempDir, email: Option<&str>, rows: &[(&str, f64, &str)]) -> EarningsSummary {
    let services = vec![svc("mysterium", "Mysterium")];
    let h = started(dir.path(), services, NOW_MS, &[("MYST", 0.25)], &[]);
    let rows: Vec<_> = rows
        .iter()
        .map(|(account, balance, at)| ("mysterium", *account, *balance, "MYST", "", *at))
        .collect();
    seed(&h, &rows);
    if let Some(email) = email {
        login(&h, "mysterium", &[("MYSTNODES_EMAIL", email)]);
    }
    h.earnings.get_earnings_summary().unwrap()
}

/// Every cloud account reads the balance of the same nodes, so only the account that is
/// signed in counts: in the total, the periods and the list.
#[tokio::test]
async fn mysterium_counts_the_account_that_is_signed_in() {
    const BEFORE: &str = "2026-10-30 09:00:00";
    let rows = [
        (A, 100.0, BEFORE),
        (B, 100.0, BEFORE),
        (B, 110.0, YESTERDAY),
        (A, 110.0, YESTERDAY),
        (A, 112.0, TODAY),
    ];
    // Back at A: 12 MYST this month and 2 today, at 0.25 USD.
    let sum = mysterium(&TempDir::new().unwrap(), Some(A), &rows);
    assert_eq!((sum.total, sum.month, sum.today), (28.0, 3.0, 0.5));
    assert_eq!(sum.accounts.len(), 1);
    assert_eq!(sum.accounts[0].balance, 112.0);

    // A was not read while B was signed in. Its gain since then counts once, on the day A is
    // read again.
    let gap = [rows[0], rows[1], rows[2], rows[4]];
    let sum = mysterium(&TempDir::new().unwrap(), Some(A), &gap);
    assert_eq!((sum.total, sum.month, sum.today), (28.0, 3.0, 3.0));

    // B is signed in again and not read yet since: its own readings count, not the newest row.
    let sum = mysterium(&TempDir::new().unwrap(), Some(B), &rows);
    assert_eq!((sum.total, sum.month, sum.today), (27.5, 2.5, 0.0));
    assert_eq!(sum.accounts[0].balance, 110.0);

    // An account that was never read has no balance yet.
    let sum = mysterium(&TempDir::new().unwrap(), Some("c@example.com"), &rows);
    assert_eq!((sum.total, sum.month, sum.today), (0.0, 0.0, 0.0));
    assert!(sum.accounts.is_empty() && sum.breakdown.is_empty());

    // Without a login the last day decides.
    let sum = mysterium(&TempDir::new().unwrap(), None, &rows);
    assert_eq!((sum.total, sum.month, sum.today), (28.0, 3.0, 0.5));
}

/// A reading saved while the clock was wrong does not take the balance away.
#[tokio::test]
async fn mysterium_keeps_its_balance_after_a_clock_jump() {
    const JUMPED: &str = "2026-01-01 09:00:00";
    let rows = [(A, 100.0, TODAY), (B, 104.0, JUMPED)];
    for email in [None, Some(A)] {
        let sum = mysterium(&TempDir::new().unwrap(), email, &rows);
        assert_eq!(sum.total, 25.0, "{email:?}");
        assert_eq!(sum.accounts.len(), 1, "{email:?}");
    }
    let same = [(A, 100.0, TODAY), (A, 104.0, JUMPED)];
    let sum = mysterium(&TempDir::new().unwrap(), Some(A), &same);
    assert_eq!(sum.total, 25.0);
}

/// Accounts of the other services hold their own money, so each one counts.
#[tokio::test]
async fn two_accounts_of_another_service_both_count() {
    let dir = TempDir::new().unwrap();
    let h = with_minimum(&dir, "honeygain");
    login(&h, "honeygain", &[("HONEYGAIN_EMAIL", B)]);
    seed(
        &h,
        &[
            ("honeygain", A, 1.0, "USD", "", YESTERDAY),
            ("honeygain", B, 2.0, "USD", "", TODAY),
        ],
    );
    assert_eq!(h.earnings.get_earnings_summary().unwrap().total, 3.0);
}

/// The values that a deploy of `service` saves: every field of its form, filled in.
fn deploy_values(service: &ServiceMeta) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for field in service.docker_env.iter().chain(&service.native_env) {
        let value = if field.key.to_lowercase().contains("email") {
            "contact@example.com".to_owned()
        } else if field.default.is_empty() {
            format!("mock-{}", field.key.to_lowercase())
        } else {
            field.default.clone()
        };
        values.insert(field.key.clone(), value);
    }
    values
}

/// Every service with a reader shows the balance that was just read, under the values its
/// deploy saves, alone and together with the login that the reader needs.
#[tokio::test]
async fn a_balance_just_read_is_shown_for_every_reader() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let shared = Arc::new(cashpilot_catalog::Catalog::load(root).unwrap());
    let overlay = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("catalog-overlay/append");
    let catalog = LiveEarningsCatalog::new(shared, Some(&overlay));
    let logins: BTreeMap<String, Vec<serde_json::Value>> =
        serde_json::from_str(include_str!("fixtures/readers.json")).unwrap();

    let mut deploy_is_enough = Vec::new();
    let mut hidden = Vec::new();
    for slug in reader_slugs() {
        // A reader stays in the code when its provider ends the service. It is checked as if
        // the service lived, because nobody reads one that ended.
        let service = ServiceMeta {
            status: "active".into(),
            ..catalog.get(&slug).unwrap()
        };
        let deploy = deploy_values(&service);
        let mut both = deploy.clone();
        let login: BTreeMap<String, String> =
            serde_json::from_value(logins[&slug][0].clone()).unwrap();
        both.extend(login);
        for (name, values) in [("deploy", deploy), ("deploy and login", both)] {
            if account_selector(&slug, &values).is_empty() {
                assert_eq!(name, "deploy", "{slug}: the login names no account");
                continue;
            }
            if name == "deploy" {
                deploy_is_enough.push(slug.clone());
            }
            let dir = TempDir::new().unwrap();
            let h = started(dir.path(), vec![service.clone()], NOW_MS, &[], &[]);
            h.desktop.save_credentials(&slug, &values).unwrap();
            h.collectors.answer(
                &slug,
                Ok(Collected {
                    platform: slug.clone(),
                    balance: 4.5,
                    currency: "USD".into(),
                    ..Default::default()
                }),
            );
            h.earnings.collect_service(&slug).await.unwrap();
            let sum = h.earnings.get_earnings_summary().unwrap();
            let shown: Vec<_> = sum
                .breakdown
                .iter()
                .map(|b| (b.platform.as_str(), b.balance, b.as_of.as_str()))
                .collect();
            if shown != [(slug.as_str(), 4.5, "")] {
                hidden.push(format!("{slug} ({name}): {shown:?}"));
            }
        }
    }
    assert!(hidden.is_empty(), "not shown as just read: {hidden:#?}");
    assert!(
        deploy_is_enough.contains(&"storj".to_owned()),
        "{deploy_is_enough:?}"
    );
}

/// A row from before accounts were kept says nothing about its account. It stays visible
/// with its date, but it does not come back behind a newer balance of another account.
#[tokio::test]
async fn an_old_row_without_an_account_stays_behind_another_account() {
    const LONG_AGO: &str = "2025-06-01T10:00:00Z";
    for error_row in [false, true] {
        let dir = TempDir::new().unwrap();
        let h = with_minimum(&dir, "packetshare");
        let sign_in = |email: &str| login(&h, "packetshare", &[("PACKETSHARE_EMAIL", email)]);
        let no_reader = || {
            if error_row {
                seed(&h, &[("packetshare", "", 0.0, "USD", "no reader", TODAY)]);
            }
        };
        sign_in(B);
        seed(&h, &[("packetshare", "", 8.0, "USD", "", LONG_AGO)]);
        no_reader();
        let unknown = Some((8.0, LONG_AGO.to_owned()));
        assert_eq!(old_balance(&h), unknown, "nothing newer, {error_row}");

        seed(&h, &[("packetshare", A, 12.0, "USD", "", YESTERDAY)]);
        no_reader();
        assert_eq!(old_balance(&h), None, "newer row of A, {error_row}");
        sign_in(A);
        let of_a = Some((12.0, YESTERDAY.to_owned()));
        assert_eq!(old_balance(&h), of_a, "back at A, {error_row}");
    }
}

/// A failed read is the last word about a service that lives, and not about one that its
/// provider ended: that one shows its last good balance as an old one, with the date.
#[tokio::test]
async fn only_an_ended_service_shows_its_last_good_balance_after_an_error() {
    let shown = |status: &str, rows: &[(&str, &str, f64, &str, &str, &str)]| {
        let dir = TempDir::new().unwrap();
        let service = ServiceMeta {
            status: status.into(),
            cashout: Cashout {
                min_amount: 4.0,
                currency: "USD".into(),
                ..Default::default()
            },
            ..svc("honeygain", "Honeygain")
        };
        let h = started(dir.path(), vec![service], NOW_MS, &[], &[]);
        login(&h, "honeygain", &[("HONEYGAIN_EMAIL", "a@example.com")]);
        seed(&h, rows);
        let sum = h.earnings.get_earnings_summary().unwrap();
        sum.breakdown.first().map(|s| {
            let ready = s.cashout.comparable || s.cashout.eligible;
            (s.balance, s.error.clone(), s.as_of.clone(), ready)
        })
    };
    let good = ("honeygain", "a@example.com", 4.5, "USD", "", YESTERDAY);
    let failed = ("honeygain", "", 0.0, "USD", "HTTP 403", TODAY);
    let old = Some((4.5, String::new(), YESTERDAY.to_owned(), false));
    assert_eq!(shown("dead", &[good, failed]), old);
    assert_eq!(shown("dead", &[good]), old, "without an error too");
    assert_eq!(shown("dead", &[failed]), None, "no zero");
    for living in ["active", "beta", "broken"] {
        let error = Some((0.0, "HTTP 403".to_owned(), String::new(), false));
        assert_eq!(shown(living, &[good, failed]), error, "{living}");
    }
}

/// A service that ended is never read again. Its last good balance counts whatever its age,
/// after failed reads too; the balance of a service that lives drops out when it gets old.
/// `DISCONTINUED_COUNTS_IN_TOTAL` decides about the total and the points, never about
/// "Earned all time".
#[tokio::test]
async fn the_last_balance_of_an_ended_service_never_drops_out() {
    const LONG_AGO: &str = "2025-03-01T10:00:00Z";
    for at in [YESTERDAY, LONG_AGO] {
        let dir = TempDir::new().unwrap();
        let dead = |slug, name| ServiceMeta {
            status: "dead".into(),
            ..svc(slug, name)
        };
        let services = vec![
            svc("honeygain", "Honeygain"),
            svc("grass", "Grass"),
            dead("nosana", "Nosana"),
            dead("koii", "Koii"),
        ];
        let h = started(dir.path(), services, NOW_MS, &[], &[]);
        seed(
            &h,
            &[
                // An account that was left long before the last reading did not count then.
                ("nosana", A, 99.0, "USD", "", "2024-01-01T10:00:00Z"),
                ("nosana", B, 3.0, "USD", "", "2025-02-28T10:00:00Z"),
                ("nosana", B, 4.5, "USD", "", at),
                ("koii", "", 70.0, "GRASS", "", at),
                ("honeygain", "", 10.0, "USD", "", TODAY),
                ("grass", "", 5.0, "GRASS", "", TODAY),
                ("nosana", "", 0.0, "USD", "HTTP 403", TODAY),
                ("koii", "", 0.0, "USD", "HTTP 403", TODAY),
            ],
        );
        h.earnings
            .record_payout_at("honeygain", 2.0, "USD", "", "2026-10-01", NOW_MS)
            .unwrap();

        let sum = h.earnings.get_earnings_summary().unwrap();
        let points: Vec<_> = sum
            .points
            .iter()
            .map(|p| (&*p.platform, p.balance))
            .collect();
        if DISCONTINUED_COUNTS_IN_TOTAL {
            assert_eq!(sum.total, 14.5, "{at}");
            assert_eq!(points, [("grass", 5.0), ("koii", 70.0)], "{at}");
        } else {
            assert_eq!(sum.total, 10.0, "{at}");
            assert_eq!(points, [("grass", 5.0)], "{at}");
        }
        assert!(sum.total_known);
        assert_eq!(sum.earned_all_time, Some(16.5), "{at}");

        let old = |slug: &str| {
            let row = sum.breakdown.iter().find(|s| s.platform == slug).unwrap();
            (row.balance, row.as_of.clone())
        };
        assert_eq!(old("nosana"), (4.5, at.to_owned()));
        assert_eq!(old("koii"), (70.0, at.to_owned()));
    }

    let dir = TempDir::new().unwrap();
    let services = vec![svc("honeygain", "Honeygain")];
    let h = started(dir.path(), services, NOW_MS, &[], &[]);
    seed(&h, &[("honeygain", "", 10.0, "USD", "", LONG_AGO)]);
    let sum = h.earnings.get_earnings_summary().unwrap();
    assert_eq!((sum.total, sum.earned_all_time), (0.0, Some(0.0)));
}

/// The list of services and the summary name the same balance of a service that ended, also
/// after a change of the account: never the one of an account that was left.
#[tokio::test]
async fn the_dashboard_shows_the_balance_of_an_ended_service_that_the_summary_counts() {
    const C: &str = "c@example.com";
    let of_a = ("honeygain", A, 12.0, "USD", "", YESTERDAY);
    let of_b = ("honeygain", B, 3.0, "USD", "", "2026-10-20T10:00:00Z");
    let failed = ("honeygain", "", 0.0, "USD", "HTTP 403", TODAY);
    for rows in [&[of_b, of_a][..], &[of_b, of_a, failed]] {
        for (email, expected) in [
            (A, Some((12.0, YESTERDAY.to_owned()))),
            (B, Some((3.0, of_b.5.to_owned()))),
            (C, None),
        ] {
            let dir = TempDir::new().unwrap();
            let ended = ServiceMeta {
                status: "dead".into(),
                ..svc("honeygain", "Honeygain")
            };
            let services = vec![ended, svc("grass", "Grass"), svc("nosana", "Nosana")];
            let h = started(dir.path(), services, NOW_MS, &[], &[]);
            login(&h, "honeygain", &[("HONEYGAIN_EMAIL", email)]);
            seed(&h, rows);
            seed(
                &h,
                &[
                    ("nosana", "", 1.0, "USD", "", TODAY),
                    ("grass", "", 2.0, "USD", "HTTP 500", TODAY),
                ],
            );
            assert_eq!(
                old_balance_of(&h, "honeygain"),
                expected,
                "{email}: summary"
            );

            let window = h.earnings.get_app_state().await.unwrap().earnings;
            let shown = window.iter().find(|e| e.platform == "honeygain");
            assert!(shown.is_none_or(|e| e.error.is_empty()));
            let shown = shown.map(|e| (e.balance, e.created_at.clone()));
            assert_eq!(shown, expected, "{email}: dashboard");

            let mut names: Vec<_> = window.iter().map(|e| &*e.platform).collect();
            names.retain(|name| *name != "honeygain");
            assert_eq!(names, ["grass", "nosana"]);
            assert!(window.is_sorted_by_key(|e| &e.platform));
        }
    }
}

/// A service that ended, with a balance above its payout minimum: the list has it once, the
/// total counts it, and nobody says that a payout is ready, because the balance is old.
#[tokio::test]
async fn an_ended_service_above_its_minimum_is_there_once_and_not_ready_for_a_payout() {
    for status in ["active", "dead"] {
        let dir = TempDir::new().unwrap();
        let service = ServiceMeta {
            status: status.into(),
            cashout: Cashout {
                min_amount: 20.0,
                currency: "USD".into(),
                ..Default::default()
            },
            ..svc("honeygain", "Honeygain")
        };
        let h = started(dir.path(), vec![service], NOW_MS, &[], &[]);
        login(&h, "honeygain", &[("HONEYGAIN_EMAIL", A)]);
        seed(&h, &[("honeygain", A, 25.0, "USD", "", TODAY)]);

        let state = h.earnings.get_app_state().await.unwrap();
        let rows: Vec<_> = state.earnings.iter().map(|e| e.balance).collect();
        assert_eq!(rows, [25.0], "{status}");
        assert_eq!(state.summary.total, 25.0, "{status}");
        let summary = h.earnings.get_earnings_summary().unwrap();
        let [row] = &summary.breakdown[..] else {
            panic!("{status}: {:?}", summary.breakdown);
        };
        assert_eq!(row.cashout.eligible, status == "active", "{status}");
        assert_eq!(row.as_of.is_empty(), status == "active", "{status}");
    }
}

/// Two accounts of a service that ended. A cash-out names no account, so it is of the one that
/// is signed in first, and what is more than that of the other. Row, account and total agree.
#[tokio::test]
async fn a_cash_out_of_an_ended_service_is_taken_off_once() {
    let ended = |slug: &str| ServiceMeta {
        status: "dead".into(),
        ..svc(slug, slug)
    };
    let last = "2026-10-20T10:00:00Z";
    for (own, paid, left) in [
        (A, 5.0, [7.0, 3.0]),
        (B, 5.0, [10.0, 0.0]),
        (A, 13.0, [0.0, 2.0]),
        (A, 99.0, [0.0, 0.0]),
    ] {
        let dir = TempDir::new().unwrap();
        let services = vec![
            ended("honeygain"),
            svc("grass", "Grass"),
            ended("mysterium"),
        ];
        let h = started(dir.path(), services, NOW_MS, &[], &[]);
        login(&h, "honeygain", &[("HONEYGAIN_EMAIL", own)]);
        seed(
            &h,
            &[
                ("honeygain", A, 12.0, "USD", "", last),
                ("honeygain", B, 3.0, "USD", "", last),
                // Still read: its own next reading shows the cash-out.
                ("grass", "", 20.0, "USD", "", last),
                // A node's cash-outs are settlements, which its balance leaves out already.
                ("mysterium", "", 40.0, "USD", "", last),
            ],
        );
        for (slug, amount, day) in [
            ("honeygain", paid, "2026-10-21"),
            ("honeygain", 50.0, "2026-10-20"),
            ("grass", 1.0, "2026-10-21"),
            ("mysterium", 1.0, "2026-10-21"),
        ] {
            h.earnings
                .record_payout_at(slug, amount, "USD", "", day, NOW_MS)
                .unwrap();
        }
        let sum = h.earnings.get_earnings_summary().unwrap();
        let of = |id: &str| {
            let id = h.desktop.with_store_and_key_mut(|s, key| {
                s.write(|tx| Ok(store::account_id(tx, key, "honeygain", id)?))
                    .unwrap()
            });
            let id = id.unwrap();
            let row = sum.accounts.iter().find(|a| a.account_id == id);
            row.unwrap().balance
        };
        assert_eq!([of(A), of(B)], left, "{own} {paid}");
        assert_eq!(sum.total, left[0] + left[1] + 60.0, "{own} {paid}");
        let row = old_balance_of(&h, "honeygain").unwrap().0;
        assert_eq!(
            row,
            if own == A { left[0] } else { left[1] },
            "{own} {paid}"
        );
        assert_eq!(old_balance_of(&h, "mysterium").unwrap().0, 40.0);
    }
}

/// A currency that was renamed is the same one, so a cash-out in the new name needs no rate.
#[test]
fn a_cash_out_in_the_new_name_of_the_currency_is_taken_off() {
    let dir = TempDir::new().unwrap();
    let service = ServiceMeta {
        status: "dead".into(),
        cashout: Cashout {
            currency: "NEW".into(),
            currency_aliases: vec!["OLD".into()],
            ..Default::default()
        },
        ..svc("honeygain", "Honeygain")
    };
    let h = started(dir.path(), vec![service], NOW_MS, &[], &[]);
    let last = "2026-10-20T10:00:00Z";
    seed(&h, &[("honeygain", "", 10.0, "OLD", "", last)]);
    h.earnings
        .record_payout_at("honeygain", 4.0, "NEW", "", "2026-10-21", NOW_MS)
        .unwrap();
    assert_eq!(old_balance_of(&h, "honeygain").unwrap().0, 6.0);
}

/// A cash-out comes off the accounts that the total counts, and off no other: not off an old row
/// without an account, and not off an account that had its last reading long before.
#[test]
fn a_cash_out_is_not_taken_off_a_balance_that_does_not_count() {
    let last = "2026-10-20T10:00:00Z";
    let counts = ("honeygain", A, 12.0, "USD", "", last);
    let unnamed = ("honeygain", "", 9.0, "USD", "", last);
    let old = ("honeygain", B, 9.0, "USD", "", "2026-05-20T10:00:00Z");
    for (own, other, rows, newest) in [
        (None, unnamed, [unnamed, counts], 7.0),
        (None, unnamed, [counts, unnamed], 9.0),
        (Some(B), old, [old, counts], 7.0),
    ] {
        let dir = TempDir::new().unwrap();
        let service = ServiceMeta {
            status: "dead".into(),
            ..svc("honeygain", "Honeygain")
        };
        let h = started(dir.path(), vec![service], NOW_MS, &[], &[]);
        if let Some(own) = own {
            login(&h, "honeygain", &[("HONEYGAIN_EMAIL", own)]);
        }
        seed(&h, &rows);
        h.earnings
            .record_payout_at("honeygain", 5.0, "USD", "", "2026-10-21", NOW_MS)
            .unwrap();
        let sum = h.earnings.get_earnings_summary().unwrap();
        assert_eq!(sum.total, 7.0, "{other:?}");
        // The other one keeps its 9.0, so the 5.0 came off once.
        let mut accounts: Vec<f64> = sum.accounts.iter().map(|a| a.balance).collect();
        accounts.sort_by(f64::total_cmp);
        let all: &[f64] = if own.is_some() { &[7.0, 9.0] } else { &[7.0] };
        assert_eq!(accounts, all, "{other:?}");
        // The row is of the account that is signed in, else of the newest reading.
        let row = if own.is_some() { 9.0 } else { newest };
        assert_eq!(old_balance_of(&h, "honeygain").unwrap().0, row, "{other:?}");
        let dashboard = h.earnings.latest_earnings().unwrap();
        assert_eq!(dashboard[0].balance, row, "{other:?}");
    }
}

/// The rate of the day of the reading decides, not the one of today.
#[test]
fn a_cash_out_uses_the_rate_that_was_saved_with_the_balance() {
    let dir = TempDir::new().unwrap();
    let service = ServiceMeta {
        status: "dead".into(),
        ..svc("honeygain", "Honeygain")
    };
    // Today a euro is two dollars.
    let h = started(dir.path(), vec![service], NOW_MS, &[], &[("EUR", 0.5)]);
    let mut row = StoredEarnings {
        platform: "honeygain".into(),
        balance: 20.0,
        currency: "EUR".into(),
        fx_rate_usd: Some(1.25),
        created_at: "2026-10-20T10:00:00Z".into(),
        ..Default::default()
    };
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| Ok(store::insert_earnings(tx, &mut row)?))
                .unwrap();
        })
        .unwrap();
    h.earnings
        .record_payout_at("honeygain", 5.0, "USD", "", "2026-10-21", NOW_MS)
        .unwrap();
    assert_eq!(old_balance_of(&h, "honeygain").unwrap().0, 16.0);
}

/// The oldest cash-out comes off first. The first takes the euros, so nothing is left for the
/// second, and without a rate that one cannot be taken off the dollars.
#[test]
fn the_cash_outs_of_an_ended_service_are_taken_off_in_the_order_of_their_days() {
    let dir = TempDir::new().unwrap();
    let service = ServiceMeta {
        status: "dead".into(),
        ..svc("honeygain", "Honeygain")
    };
    let h = started(dir.path(), vec![service], NOW_MS, &[], &[("EUR", 0.8)]);
    let last = "2026-10-20T10:00:00Z";
    seed(
        &h,
        &[
            ("honeygain", A, 10.0, "USD", "", last),
            ("honeygain", B, 8.0, "EUR", "", last),
        ],
    );
    let paid = |amount, currency: &str, rate, day: &str| store::Payout {
        platform: "honeygain".into(),
        amount,
        currency: currency.into(),
        fx_rate_usd: rate,
        paid_on: day.into(),
        ..Default::default()
    };
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                let (first, second) = ("2026-10-21", "2026-10-22");
                store::add_payout(tx, paid(5.0, "GBP", Some(2.0), first), first, last)?;
                store::add_payout(tx, paid(8.0, "EUR", None, second), second, last)?;
                Ok(())
            })
            .unwrap();
        })
        .unwrap();
    assert_eq!(h.earnings.get_earnings_summary().unwrap().total, 10.0);
}

/// Before accounts were kept, the readings of all payout addresses of a pool had no account. The
/// address that is saved now counts with its own coin and rate, whatever the newest one had.
#[test]
fn a_cash_out_comes_off_the_payout_address_that_counts() {
    // The newest reading is of another address: with the same number, and with another one.
    for newest in [5.0, 6.0] {
        for (amount, currency, left) in [(4.0, "DOGE", 1.0), (4.0, "USD", 3.0)] {
            let dir = TempDir::new().unwrap();
            let service = ServiceMeta {
                status: "dead".into(),
                ..svc("unmineable", "unMineable")
            };
            let coins = [("DOGE", 2.0), ("TRX", 0.5)];
            let h = started(dir.path(), vec![service], NOW_MS, &coins, &[]);
            login(
                &h,
                "unmineable",
                &[("PAYOUT_COIN", "DOGE"), ("WALLET", "made-up")],
            );
            let write = |s: &mut cashpilot_store_desktop::Store| {
                s.write(|tx| {
                    for (coin, balance, rate, day) in
                        [("DOGE", 5.0, 2.0, "19"), ("TRX", newest, 0.5, "20")]
                    {
                        let mut row = StoredEarnings {
                            platform: "unmineable".into(),
                            balance,
                            currency: coin.into(),
                            fx_rate_usd: Some(rate),
                            pool_address_hash: pool_address_digest(&format!("{coin}:made-up")),
                            created_at: format!("2026-10-{day}T10:00:00Z"),
                            ..Default::default()
                        };
                        store::insert_earnings(tx, &mut row)?;
                    }
                    Ok(())
                })
                .unwrap();
            };
            h.desktop.with_store_mut(write).unwrap();
            h.earnings
                .record_payout_at("unmineable", amount, currency, "", "2026-10-21", NOW_MS)
                .unwrap();
            // One DOGE is two dollars.
            let total = h.earnings.get_earnings_summary().unwrap().total;
            assert_eq!(total, left * 2.0, "{newest} {amount} {currency}");
        }
    }
}

#[test]
fn old_pool_balance_outside_window_is_not_counted_as_current() {
    // Review Finding 2: DOGE (50 DOGE @ $2 = $100) last read 2026-03-19 (outside reporting window),
    // TRX read 2026-10-20 (inside window), DOGE is the configured payout address.
    // Full pool history is kept for step calculation, but active address/current balance must only
    // come from rows inside the reporting window, so total must be 0.0 (not 100.0).
    let dir = TempDir::new().unwrap();
    let service = svc("unmineable", "unMineable");
    let coins = [("DOGE", 2.0), ("TRX", 0.5)];
    let h = started(dir.path(), vec![service], NOW_MS, &coins, &[]);
    login(
        &h,
        "unmineable",
        &[("PAYOUT_COIN", "DOGE"), ("WALLET", "made-up")],
    );
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                for (coin, balance, rate, created_at) in [
                    ("DOGE", 50.0, 2.0, "2026-03-19T10:00:00Z"),
                    ("TRX", 10.0, 0.5, "2026-10-20T10:00:00Z"),
                ] {
                    let mut row = StoredEarnings {
                        platform: "unmineable".into(),
                        balance,
                        currency: coin.into(),
                        fx_rate_usd: Some(rate),
                        pool_address_hash: pool_address_digest(&format!("{coin}:made-up")),
                        created_at: created_at.into(),
                        ..Default::default()
                    };
                    store::insert_earnings(tx, &mut row)?;
                }
                Ok(())
            })
            .unwrap();
        })
        .unwrap();

    let sum = h.earnings.get_earnings_summary().unwrap();
    assert!(
        sum.total.abs() < 1e-9,
        "old DOGE pool row from March must not count in current total (got {})",
        sum.total
    );
}

fn old_balance_of(h: &Harness, slug: &str) -> Option<(f64, String)> {
    let sum = h.earnings.get_earnings_summary().unwrap();
    let row = sum.breakdown.iter().find(|s| s.platform == slug)?;
    Some((row.balance, row.as_of.clone()))
}

/// Saves a balance when it is asked for the time, which is between the rows and the history.
struct SavesMeanwhile(
    std::sync::Weak<cashpilot_desktop_app::DesktopApp>,
    Mutex<Vec<f64>>,
);

impl Clock for SavesMeanwhile {
    fn now_ms(&self) -> i64 {
        if let Some(balance) = self.1.lock().unwrap().pop() {
            let app = self.0.upgrade().unwrap();
            let save = |s: &mut cashpilot_store_desktop::Store| {
                s.write(|tx| {
                    let mut row = StoredEarnings {
                        platform: "honeygain".into(),
                        balance,
                        currency: "USD".into(),
                        created_at: "2026-11-02T11:00:00Z".into(),
                        ..Default::default()
                    };
                    Ok(store::insert_earnings(tx, &mut row)?)
                })
            };
            app.with_store_mut(save).unwrap().unwrap();
        }
        NOW_MS
    }
}

#[test]
fn desktop_summary_recovers_earnings_around_recorded_payout_and_reverts_on_removal() {
    let dir = TempDir::new().unwrap();
    let h = started(
        dir.path(),
        vec![svc("honeygain", "Honeygain")],
        NOW_MS,
        &[],
        &[],
    );
    // NOW_MS is 2026-11-02T12:00:00Z.
    seed(
        &h,
        &[
            ("honeygain", "", 10.0, "USD", "", "2026-10-31T10:00:00Z"),
            ("honeygain", "", 19.75, "USD", "", "2026-11-01T10:00:00Z"),
            ("honeygain", "", 0.0, "USD", "", "2026-11-02T10:00:00Z"),
        ],
    );
    // Before recording payout: Nov 01 earned 9.75, Nov 02 drop counts as 0.0 -> month is 9.75.
    let before = h.earnings.get_earnings_summary().unwrap();
    assert_eq!(before.today, 0.0);
    assert!(
        (before.month - 9.75).abs() < 1e-9,
        "before.month={}",
        before.month
    );

    // Record the 20.00 USD payout on 2026-11-02.
    let recorded = h
        .earnings
        .record_payout_at("honeygain", 20.0, "USD", "PayPal", "2026-11-02", NOW_MS)
        .unwrap();
    let after = h.earnings.get_earnings_summary().unwrap();
    assert!(
        (after.today - 0.25).abs() < 1e-9,
        "today should recover 0.25, got {}",
        after.today
    );
    assert!(
        (after.month - 10.0).abs() < 1e-9,
        "month should recover 10.0, got {}",
        after.month
    );
    assert!(
        (after.daily.last().unwrap().amount - 0.25).abs() < 1e-9,
        "daily last point should match today"
    );

    // Removing the payout reverts today to 0.0 and month back to 9.75.
    h.earnings.remove_payout(recorded.id).unwrap();
    let reverted = h.earnings.get_earnings_summary().unwrap();
    assert_eq!(reverted.today, 0.0);
    assert!(
        (reverted.month - 9.75).abs() < 1e-9,
        "reverted.month={}",
        reverted.month
    );
}

#[test]
fn malformed_non_ascii_stored_payout_and_reading_dates_are_skipped_without_panicking() {
    let dir = TempDir::new().unwrap();
    let h = started(
        dir.path(),
        vec![svc("honeygain", "Honeygain")],
        NOW_MS,
        &[],
        &[],
    );
    seed(
        &h,
        &[
            ("honeygain", "", 10.0, "USD", "", "2026-10-31T10:00:00Z"),
            ("honeygain", "", 19.75, "USD", "", "2026-11-01T10:00:00Z"),
            ("honeygain", "", 0.0, "USD", "", "2026-11-02T10:00:00Z"),
            // Malformed non-ASCII reading timestamp in stored history.
            ("honeygain", "", 99.0, "USD", "", "2026-11-0é"),
        ],
    );
    // Valid confirmed payout plus a stored payout with a malformed non-ASCII date.
    h.earnings
        .record_payout_at("honeygain", 20.0, "USD", "PayPal", "2026-11-02", NOW_MS)
        .unwrap();
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO payouts (platform, amount, currency, paid_on, method, created_at) \
                     VALUES ('honeygain', 5.0, 'USD', '2026-11-0é', 'manual', '2026-11-02T10:00:00Z')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        })
        .unwrap();

    let sum = h.earnings.get_earnings_summary().unwrap();
    assert!(
        (sum.today - 0.25).abs() < 1e-9,
        "today should still recover 0.25, got {}",
        sum.today
    );
    assert!(
        (sum.month - 10.0).abs() < 1e-9,
        "month should still recover 10.0, got {}",
        sum.month
    );
}

#[test]
fn alias_currency_payout_matches_readings_for_summary_periods() {
    // Minor 1: sentinel-dvpn declares cashout.currency = P2P with alias DVPN, while
    // CoinGecko rates are keyed under DVPN. Readings and payouts must share one currency
    // normalization so both DVPN and P2P payouts match DVPN/P2P readings and price cleanly.
    let sentinel = || ServiceMeta {
        cashout: Cashout {
            currency: "P2P".into(),
            currency_aliases: vec!["DVPN".into()],
            ..Default::default()
        },
        ..svc("sentinel-dvpn", "Sentinel dVPN")
    };

    for (label, open_ccy, close_ccy, payout_ccy) in [
        ("dvpn_readings_dvpn_payout", "DVPN", "DVPN", "DVPN"),
        ("dvpn_readings_p2p_payout", "DVPN", "DVPN", "P2P"),
        ("rename_dvpn_to_p2p_with_p2p_payout", "DVPN", "P2P", "P2P"),
    ] {
        let dir = TempDir::new().unwrap();
        let h = started(dir.path(), vec![sentinel()], NOW_MS, &[("DVPN", 0.10)], &[]);
        seed(
            &h,
            &[
                ("sentinel-dvpn", A, 19.75, open_ccy, "", YESTERDAY),
                ("sentinel-dvpn", A, 0.00, close_ccy, "", TODAY),
            ],
        );
        // Save the raw payout row directly so legacy/saved DVPN and P2P rows are both tested.
        h.desktop
            .with_store_mut(|s| {
                s.write(|tx| {
                    tx.execute(
                        "INSERT INTO payouts (platform, amount, currency, paid_on, method, created_at) \
                         VALUES ('sentinel-dvpn', 20.0, ?1, '2026-11-02', 'manual', '2026-11-02T12:00:00Z')",
                        [payout_ccy],
                    )?;
                    Ok(())
                })
                .unwrap();
            })
            .unwrap();
        let sum = h.earnings.get_earnings_summary().unwrap();
        assert!(
            (sum.today - 0.025).abs() < 1e-9,
            "{label}: expected today=0.025 USD (0.25 * 0.10), got {}",
            sum.today
        );
        assert!(
            (sum.month - 0.025).abs() < 1e-9,
            "{label}: expected month=0.025 USD (0.25 * 0.10), got {}",
            sum.month
        );
    }
}

#[test]
#[ignore = "3-year hourly 30x3 Desktop benchmark; run with --ignored --nocapture"]
fn bench_desktop_three_years_hourly_30_services_3_accounts() {
    use std::time::Instant;

    let dir = TempDir::new().unwrap();
    let services: Vec<ServiceMeta> = (0..30)
        .map(|i| svc(&format!("svc-{i:02}"), &format!("Service {i:02}")))
        .collect();
    // 2026-12-31T12:00:00Z
    let now_ms = 1_798_718_400_000_i64;
    let h = started(dir.path(), services, now_ms, &[], &[]);
    let accounts = [
        "00000000-0000-4000-8000-000000000001",
        "00000000-0000-4000-8000-000000000002",
        "00000000-0000-4000-8000-000000000003",
    ];
    let seed_start = Instant::now();
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                let mut e_stmt = tx.prepare(
                    "INSERT INTO earnings (platform, balance, currency, error, error_kind, pool_address_hash, created_at, account_id) \
                     VALUES (?1, ?2, 'USD', '', '', '', ?3, ?4)",
                )?;
                let mut p_stmt = tx.prepare(
                    "INSERT INTO payouts (platform, amount, currency, paid_on, method, created_at) \
                     VALUES (?1, 20.0, 'USD', ?2, 'paypal', ?3)",
                )?;
                let start = chrono::NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();
                for i in 0..30 {
                    let slug = format!("svc-{i:02}");
                    for acct in accounts {
                        let mut bal = 0.0_f64;
                        for day_idx in 0..1095_i64 {
                            let d = start + chrono::Duration::days(day_idx);
                            let ds = d.format("%Y-%m-%d").to_string();
                            if day_idx > 0 && day_idx % 80 == 0 {
                                bal = (bal - 20.0).max(0.0);
                                let created = format!("{ds}T12:00:00Z");
                                p_stmt.execute(rusqlite::params![&slug, &ds, &created])?;
                            }
                            for hour in 0..24 {
                                bal += 0.01;
                                let ts = format!("{ds}T{hour:02}:00:00Z");
                                e_stmt.execute(rusqlite::params![&slug, bal, ts, acct])?;
                            }
                        }
                    }
                }
                Ok(())
            })
            .unwrap();
        })
        .unwrap();
    eprintln!(
        "desktop 3y hourly 30x3 seed (2,365,200 rows) took {:?}",
        seed_start.elapsed()
    );
    for run in 1..=2 {
        let t = Instant::now();
        let sum = h.earnings.get_earnings_summary().unwrap();
        assert!(sum.month > 0.0);
        eprintln!("desktop get_earnings_summary run {run}: {:?}", t.elapsed());
    }
}

#[tokio::test]
async fn the_rows_and_the_total_are_of_the_same_readings() {
    let dir = TempDir::new().unwrap();
    let seed = [("honeygain", 5.0, "USD", "2026-11-02T10:00:00Z")];
    let (h, _) = summary_for(&dir, "USD", &[], &seed).await;
    let clock = SavesMeanwhile(Arc::downgrade(&h.desktop), Mutex::new(vec![7.0]));
    let clock = Arc::new(clock);
    let deps = EarningsDeps {
        catalog: Arc::clone(&h.catalog) as Arc<_>,
        exchange: Arc::clone(h.earnings.exchange()),
        collectors: Arc::clone(&h.collectors) as Arc<_>,
        checker: None,
        clock: Arc::clone(&clock) as Arc<_>,
    };
    let earnings = EarningsApp::new(Arc::clone(&h.desktop), deps);
    let summary = earnings.get_earnings_summary().unwrap();
    assert!(
        clock.1.lock().unwrap().is_empty(),
        "nothing was saved meanwhile"
    );
    assert_eq!(summary.breakdown[0].balance, 7.0);
    assert_eq!(summary.total, 7.0);
}

fn deploy(h: &Harness, slug: &str) {
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
                     VALUES(?1, 'c1', ?1, 'img', 'running', 'existing-docker', '', '')",
                    [slug],
                )?;
                Ok(())
            })
        })
        .unwrap()
        .unwrap();
}

fn join_a_server(h: &Harness, dir: &TempDir) {
    let path = dir
        .path()
        .join(cashpilot_desktop_runtime::config::CONFIG_FILE);
    let mut cfg: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    cfg["mode"] = "follower".into();
    std::fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
    h.desktop.reload_config().unwrap();
}

/// Desktop 2.x saved this error when a key of its own was missing. This version has the key. Its
/// row says so only where the next check reads the balance here: with a login or a deployed
/// service, and not on a computer that joined a server. Elsewhere the last good balance is shown.
#[tokio::test]
async fn an_error_of_the_earlier_version_is_shown_only_where_this_version_reads() {
    for (slug, name, key, with_login) in [
        ("earnfm", "Earn.fm", "EARNFM_SUPABASE_ANON_KEY", true),
        ("earnfm", "Earn.fm", "EARNFM_SUPABASE_ANON_KEY", false),
        ("repocket", "Repocket", "REPOCKET_FIREBASE_KEY", true),
        ("repocket", "Repocket", "REPOCKET_FIREBASE_KEY", false),
    ] {
        let case = format!("{slug}, login {with_login}");
        let old = format!("CASHPILOT_{key} must be configured to collect {name} earnings");
        let text = format!(
            "Your earlier version could not read {name} balances. This version can, and tries at the next check."
        );
        let dir = TempDir::new().unwrap();
        let h = started(dir.path(), vec![svc(slug, name)], NOW_MS, &[], &[]);
        h.collectors.answer(slug, Ok(Collected::default()));
        let shown = || -> Vec<(f64, String, String)> {
            let rows = h.earnings.latest_earnings().unwrap();
            rows.into_iter()
                .map(|r| (r.balance, r.error, r.error_kind))
                .collect()
        };
        let row = |balance, error: &str, kind: &str| vec![(balance, error.into(), kind.into())];

        seed(&h, &[(slug, "", 0.0, "USD", &old, TODAY)]);
        assert_eq!(shown(), [], "{case}: no check would replace it");
        seed(&h, &[(slug, "", 3.5, "USD", "", YESTERDAY)]);
        seed(&h, &[(slug, "", 0.0, "USD", &old, TODAY)]);
        assert_eq!(shown(), row(3.5, "", ""), "{case}: the last good balance");

        if with_login {
            let prefix = slug.to_uppercase();
            let (email, password) = (format!("{prefix}_EMAIL"), format!("{prefix}_PASSWORD"));
            login(&h, slug, &[(&email, A), (&password, "invented")]);
        } else {
            deploy(&h, slug);
        }
        let reads = row(0.0, &text, "earlier_version");
        assert_eq!(shown(), reads, "{case}: the next check reads it");

        join_a_server(&h, &dir);
        assert_eq!(shown(), row(3.5, "", ""), "{case}: the server reads it");

        // An error of this version keeps its own text.
        let later = "2026-11-02T11:00:00Z";
        seed(&h, &[(slug, "", 0.0, "USD", "401", later)]);
        assert_eq!(shown(), row(0.0, "401", ""), "{case}");
    }
}
