//! The balance of a service that its provider ended, on the server and in the Desktop app, from
//! the same readings and the same cash-outs. Row, total and points must show the same rest.

mod server;

use cashpilot_desktop_earnings::store::{self, Payout, StoredEarnings};
use cashpilot_desktop_earnings::testing::{Harness, started};
use cashpilot_desktop_earnings::{Cashout, ServiceMeta};
use chrono::{TimeZone, Utc};
use rusqlite::params;
use server::Server;

const LAST_READ: &str = "2026-06-10";

/// `(amount, currency, dollars for one unit, day)`.
type Paid = (f64, &'static str, Option<f64>, &'static str);

struct Case {
    name: &'static str,
    slug: &'static str,
    /// The balance of the last reading, for each account.
    held: &'static [f64],
    currency: &'static str,
    rate: Option<f64>,
    paid: &'static [Paid],
    /// What is left over all accounts, in `currency`.
    rest: f64,
}

const CASES: &[Case] = &[
    Case {
        name: "no cash-out",
        slug: "repocket",
        held: &[15.0],
        currency: "USD",
        rate: Some(1.0),
        paid: &[],
        rest: 15.0,
    },
    Case {
        name: "a later cash-out",
        slug: "repocket",
        held: &[15.0],
        currency: "USD",
        rate: Some(1.0),
        paid: &[(6.0, "USD", Some(1.0), "2026-06-11")],
        rest: 9.0,
    },
    Case {
        name: "a cash-out on the day of the last reading",
        slug: "repocket",
        held: &[15.0],
        currency: "USD",
        rate: Some(1.0),
        paid: &[(6.0, "USD", Some(1.0), LAST_READ)],
        rest: 15.0,
    },
    Case {
        name: "one on that day and one after it",
        slug: "repocket",
        held: &[15.0],
        currency: "USD",
        rate: Some(1.0),
        paid: &[
            (6.0, "USD", Some(1.0), LAST_READ),
            (4.0, "USD", Some(1.0), "2026-06-20"),
        ],
        rest: 11.0,
    },
    Case {
        name: "a cash-out in another currency than the balance",
        slug: "repocket",
        held: &[20.0],
        currency: "EUR",
        rate: Some(1.25),
        paid: &[(5.0, "USD", Some(1.0), "2026-06-20")],
        rest: 16.0,
    },
    Case {
        name: "the other way round",
        slug: "repocket",
        held: &[20.0],
        currency: "USD",
        rate: Some(1.0),
        paid: &[(4.0, "EUR", Some(1.25), "2026-06-20")],
        rest: 15.0,
    },
    Case {
        name: "a cash-out without a rate in another currency",
        slug: "repocket",
        held: &[20.0],
        currency: "USD",
        rate: Some(1.0),
        paid: &[(4.0, "ZZZ", None, "2026-06-20")],
        rest: 20.0,
    },
    Case {
        name: "all of it, in parts that do not add up exactly",
        slug: "repocket",
        held: &[0.3],
        currency: "USD",
        rate: Some(1.0),
        paid: &[
            (0.1, "USD", Some(1.0), "2026-06-12"),
            (0.2, "USD", Some(1.0), "2026-06-13"),
        ],
        rest: 0.0,
    },
    Case {
        name: "nothing was left before the cash-out",
        slug: "repocket",
        held: &[0.0],
        currency: "USD",
        rate: Some(1.0),
        paid: &[(5.0, "USD", Some(1.0), "2026-06-20")],
        rest: 0.0,
    },
    Case {
        name: "a debt stays as it is",
        slug: "repocket",
        held: &[-3.0],
        currency: "USD",
        rate: Some(1.0),
        paid: &[(5.0, "USD", Some(1.0), "2026-06-20")],
        rest: -3.0,
    },
    Case {
        name: "less than a billionth is nothing",
        slug: "repocket",
        held: &[5.0000000005],
        currency: "USD",
        rate: Some(1.0),
        paid: &[(5.0, "USD", Some(1.0), "2026-06-20")],
        rest: 0.0,
    },
    Case {
        name: "more than there was",
        slug: "repocket",
        held: &[15.0],
        currency: "USD",
        rate: Some(1.0),
        paid: &[(40.0, "USD", Some(1.0), "2026-06-20")],
        rest: 0.0,
    },
    Case {
        name: "two accounts",
        slug: "repocket",
        held: &[15.0, 4.0],
        currency: "USD",
        rate: Some(1.0),
        paid: &[(17.0, "USD", Some(1.0), "2026-06-20")],
        rest: 2.0,
    },
    Case {
        name: "points",
        slug: "gaganode",
        held: &[1000.0],
        currency: "GRASS",
        rate: None,
        paid: &[
            (100.0, "GRASS", None, LAST_READ),
            (300.0, "GRASS", None, "2026-06-20"),
        ],
        rest: 700.0,
    },
    Case {
        name: "a service that is still read",
        slug: "honeygain",
        held: &[15.0],
        currency: "USD",
        rate: Some(1.0),
        paid: &[(6.0, "USD", Some(1.0), "2026-06-20")],
        rest: 15.0,
    },
];

/// The sum of the rows, and the total in dollars.
type Shown = (f64, f64);

async fn on_the_server(case: &Case) -> Shown {
    let now = Utc.with_ymd_and_hms(2026, 6, 25, 12, 0, 0).unwrap();
    let server = Server::started(Some(now), &[("EUR", 0.8)]);
    server.store.with_connection(|conn| {
        for (n, balance) in case.held.iter().enumerate() {
            let source = if n == 0 {
                "server".into()
            } else {
                format!("worker-{n}")
            };
            let account = match case.held.len() {
                1 => String::new(),
                _ => format!("{n}{n}{n}{n}{n}{n}{n}{n}-1111-4111-8111-111111111111"),
            };
            conn.execute(
                "INSERT INTO source_accounts (id, platform, source, account_id, retired)
                 VALUES (?1, ?2, ?3, ?4, 0)",
                params![format!("id-{n}"), case.slug, source, account],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO earnings
                 (platform, balance, currency, date, fx_rate_usd, source, account_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    case.slug,
                    balance,
                    case.currency,
                    LAST_READ,
                    case.rate,
                    source,
                    account
                ],
            )
            .unwrap();
        }
        for (amount, currency, rate, day) in case.paid {
            conn.execute(
                "INSERT INTO payouts
                 (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at)
                 VALUES (?1, ?2, ?3, ?4, 1, '', ?5)",
                params![case.slug, amount, currency, rate, format!("{day} 23:30:00")],
            )
            .unwrap();
        }
    });
    let rows = server.get("/api/earnings").await;
    let rows = rows.as_array().unwrap().iter();
    let rest = rows
        .filter(|r| r["platform"] == case.slug)
        .map(|r| r["balance"].as_f64().unwrap())
        .sum();
    let total = server.get("/api/earnings/summary").await["total"]
        .as_f64()
        .unwrap();
    (rest, total)
}

fn in_the_desktop(case: &Case) -> Shown {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 6, 25, 12, 0, 0).unwrap();
    let service = ServiceMeta {
        slug: case.slug.into(),
        name: case.slug.into(),
        status: if case.slug == "honeygain" {
            "active"
        } else {
            "dead"
        }
        .into(),
        cashout: Cashout {
            currency: case.currency.into(),
            ..Cashout::default()
        },
        ..ServiceMeta::default()
    };
    let rates = [("EUR", 0.8)];
    let h: Harness = started(
        dir.path(),
        vec![service],
        now.timestamp_millis(),
        &[],
        &rates,
    );
    h.desktop
        .with_store_and_key_mut(|s, key| {
            s.write(|tx| {
                for (n, balance) in case.held.iter().enumerate() {
                    let account_id = match case.held.len() {
                        1 => String::new(),
                        _ => store::account_id(tx, key, case.slug, &format!("account {n}"))?,
                    };
                    let mut reading = StoredEarnings {
                        platform: case.slug.into(),
                        account_id,
                        balance: *balance,
                        currency: case.currency.into(),
                        fx_rate_usd: case.rate,
                        created_at: format!("{LAST_READ}T10:00:00Z"),
                        ..StoredEarnings::default()
                    };
                    store::insert_earnings(tx, &mut reading)?;
                }
                for (amount, currency, rate, day) in case.paid {
                    let paid = Payout {
                        platform: case.slug.into(),
                        amount: *amount,
                        currency: (*currency).into(),
                        fx_rate_usd: *rate,
                        paid_on: (*day).into(),
                        ..Payout::default()
                    };
                    store::add_payout(tx, paid, day, &format!("{day}T23:30:00Z"))?;
                }
                Ok(())
            })
            .unwrap();
        })
        .unwrap();
    let sum = h.earnings.get_earnings_summary().unwrap();
    let row = match case.held.len() {
        1 => sum.breakdown[0].balance,
        // The row is of the account that is signed in. Each account has a balance of its own.
        _ => sum.accounts.iter().map(|a| a.balance).sum(),
    };
    let points = sum.points.iter().map(|p| p.balance).next();
    let expected = (case.currency == "GRASS").then_some(row);
    assert_eq!(points, expected, "{}", case.name);
    (row, sum.total)
}

#[tokio::test]
async fn the_desktop_shows_the_rest_that_the_server_shows() {
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    let mut wrong = Vec::new();
    for case in CASES {
        let total = case.rest * case.rate.unwrap_or(0.0);
        let (server, desktop) = (on_the_server(case).await, in_the_desktop(case));
        for (side, (rest, sum)) in [("server", server), ("desktop", desktop)] {
            // `near` alone would let a billionth pass for nothing.
            let row = near(rest, case.rest) && (case.rest != 0.0 || rest == 0.0);
            if !row || !near(sum, total) {
                wrong.push(format!("{}: {side} has {rest}, in total {sum}", case.name));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
