//! Replay a closed synthetic v22 database through the income download router.
#![forbid(unsafe_code)]

use std::{
    env,
    error::Error,
    io,
    sync::{OnceLock, mpsc},
};

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_income_api::{Caller, Fixture, routes};
use cashpilot_income_export::{Payout, Service, parse_day};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use tower::ServiceExt;

fn service(slug: &str) -> Result<Service<'static>, &'static str> {
    match slug {
        "grass" => Ok(Service {
            slug: "grass",
            category: "depin",
            pool: false,
        }),
        "pool" => Ok(Service {
            slug: "pool",
            category: "mining",
            pool: true,
        }),
        _ => Err("unexpected fixture service"),
    }
}

struct Payment {
    id: i64,
    platform: String,
    at: String,
    amount: f64,
    currency: String,
    rate: Option<f64>,
    method: String,
    confirmed: bool,
}

fn fixture(today: &str) -> Result<Fixture, Box<dyn Error>> {
    let mut fixture = Fixture::new(parse_day(today).map_err(|_| "invalid fixture clock")?);
    let db = Connection::open_with_flags(
        "file:cashpilot.db?mode=ro&immutable=1",
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    let ledger = cashpilot_account_history::load(&db)?;
    let mut platforms =
        db.prepare("SELECT platform FROM earnings UNION SELECT platform FROM payouts")?;
    for slug in platforms.query_map([], |row| row.get::<_, String>(0))? {
        let meta = service(&slug?)?;
        fixture
            .reports
            .push((meta, ledger.report(meta.slug, fixture.today)));
    }

    // One fixture per process. Keep SQLite's owned strings alive for the router.
    static PAYMENTS: OnceLock<Vec<Payment>> = OnceLock::new();
    let mut statement = db.prepare(
        "SELECT id, platform, detected_at, amount, currency, fx_rate_usd, method, confirmed
         FROM payouts ORDER BY id",
    )?;
    let payments = statement
        .query_map([], |row| {
            Ok(Payment {
                id: row.get(0)?,
                platform: row.get(1)?,
                at: row.get(2)?,
                amount: row.get(3)?,
                currency: row.get(4)?,
                rate: row.get(5)?,
                method: row.get(6)?,
                confirmed: row.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for payment in PAYMENTS.get_or_init(|| payments) {
        fixture.payouts.push(Payout {
            service: service(&payment.platform)?,
            id: payment.id,
            at: &payment.at,
            amount: payment.amount,
            currency: &payment.currency,
            fx_rate_usd: payment.rate,
            method: &payment.method,
            confirmed: payment.confirmed,
        });
    }
    // The offline reference returns an empty series for this known currency.
    fixture.fx.entry("GBP".to_owned()).or_default();
    if db.total_changes() != 0 {
        return Err("replay modified the database".into());
    }
    Ok(fixture)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let today = args.next().ok_or("expected UTC date")?;
    let (audit, events) = mpsc::channel();
    let app = routes(fixture(&today)?, move |event| {
        audit
            .send(json!([
                event.action,
                event.target,
                event.outcome,
                event.actor,
                event.actor_uid,
                event.detail
            ]))
            .expect("audit receiver");
        Ok(())
    });
    let mut replies = Vec::new();
    for path in args {
        let request = Request::get(path)
            .header(header::ACCEPT_LANGUAGE, "en")
            .extension(Caller::Owner {
                uid: 7,
                name: "fixture",
            })
            .body(Body::empty())?;
        let response = app.clone().oneshot(request).await?;
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 8 * 1024 * 1024).await?;
        let header = |name| {
            parts
                .headers
                .get(name)
                .map(|value| value.to_str())
                .transpose()
        };
        replies.push(json!({
            "status": parts.status.as_u16(),
            "type": header(header::CONTENT_TYPE)?,
            "disposition": header(header::CONTENT_DISPOSITION)?,
            "cache": header(header::CACHE_CONTROL)?,
            "body": std::str::from_utf8(&bytes)?,
            "audit": events.try_iter().collect::<Vec<_>>(),
        }));
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}
