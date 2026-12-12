//! Serve a closed synthetic v22 fixture through the in-process earnings router.
#![forbid(unsafe_code)]

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_earnings_api::{Context, Service, Snapshot, demo_router};
use cashpilot_payouts::Cashout;
use rusqlite::{Connection, OpenFlags};
use std::{env, error::Error, io, sync::Arc};
use tower::ServiceExt;

const PLATFORM: &str = "grass";

fn snapshot(through: i64, bonus: &str) -> Result<Snapshot, Box<dyn Error>> {
    // The driver checks that Python closed and checkpointed the private file.
    let db = Connection::open_with_flags(
        "file:cashpilot.db?mode=ro&immutable=1",
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    let ledger = cashpilot_account_history::load(&db)?;
    if db.total_changes() != 0 {
        return Err("replay modified the fixture".into());
    }
    // A pair holding 12 each cannot individually meet the 20 USD minimum.
    let service = Service {
        name: Some("Fixture"),
        signup_bonus: Some(bonus),
        cashout: Some(Cashout {
            currency: "USD",
            min_amount: Some(20.0),
            ..Default::default()
        }),
        ..Default::default()
    };
    let context = Context {
        active_services: Some(0),
        payouts: Some(&[]),
        services: [(PLATFORM.to_owned(), service)].into(),
        ..Default::default()
    };
    Snapshot::from_mapped_ledger(&ledger, &[PLATFORM], through, context)
        .map_err(|error| format!("invalid fixture snapshot: {error:?}").into())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let through: i64 = args.next().ok_or("expected UTC day since epoch")?.parse()?;
    let now = through.checked_mul(86_400).ok_or("invalid UTC day")?;
    let bonus = args.next().ok_or("expected signup bonus")?;
    let view = Arc::new(snapshot(through, &bonus)?);
    let app = demo_router(move || Some(view.clone()), move || now);

    let mut replies = Vec::new();
    for path in args {
        let request = Request::get(path).body(Body::empty())?;
        let response = app.clone().oneshot(request).await?;
        let status = response.status().as_u16();
        let content_type = response.headers()[header::CONTENT_TYPE]
            .to_str()?
            .to_owned();
        let body = to_bytes(response.into_body(), 8 * 1024 * 1024).await?;
        replies.push((status, content_type, String::from_utf8(body.to_vec())?));
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}
