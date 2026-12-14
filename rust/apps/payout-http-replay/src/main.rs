//! Replay a trusted synthetic payout sequence against one in-memory Tower router.
#![forbid(unsafe_code)]

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_payout_api::{Caller, Context, Service, demo_router};
use cashpilot_payouts::Cashout;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use std::{collections::BTreeMap, io};
use tower::ServiceExt;

const SEED: &str = include_str!("../../../compat/payout-http/seed.sql");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    now: String,
    fiat: BTreeMap<String, f64>,
    crypto_usd: BTreeMap<String, f64>,
    requests: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    role: Option<String>,
    method: String,
    path: String,
    body: String,
}

fn context() -> Context {
    let mut context = Context::default();
    for (slug, cashout) in [
        (
            "demo",
            Cashout {
                currency: "USD",
                min_amount: Some(25.0),
                min_after_first: Some(12.5),
                ..Default::default()
            },
        ),
        (
            "points",
            Cashout {
                currency: "NEW",
                currency_aliases: &["OLD"],
                prefer_payout_currency: true,
                min_amount: Some(20.0),
                ..Default::default()
            },
        ),
    ] {
        context.services.insert(
            slug.into(),
            Service {
                cashout,
                ..Default::default()
            },
        );
    }
    context
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let fixture: Fixture = serde_json::from_reader(io::stdin().lock())?;
    let now: DateTime<Utc> = fixture.now.parse()?;
    let mut context = context();
    context.rates.fiat = fixture.fiat;
    context.rates.crypto_usd = fixture.crypto_usd;
    let app = demo_router(
        context,
        move || now,
        |db| {
            let in_memory: bool = db.query_row(
                "SELECT coalesce(file, '') = '' FROM pragma_database_list WHERE name = 'main'",
                [],
                |row| row.get(0),
            )?;
            assert!(in_memory, "fixture requires an in-memory ledger");
            db.execute_batch(SEED)
        },
    )?;

    let mut replies = Vec::new();
    for step in fixture.requests {
        let mut builder = Request::builder()
            .method(step.method.as_str())
            .uri(step.path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT_LANGUAGE, "en");
        if let Some(role) = step.role {
            builder = builder.extension(match role.as_str() {
                "viewer" => Caller::Viewer,
                "writer" => Caller::Writer,
                "owner" => Caller::Owner,
                "reader" => Caller::Reader,
                "fleet" => Caller::Fleet,
                _ => return Err(format!("unknown synthetic role {role}").into()),
            });
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::from(step.body))?)
            .await?;
        let code = response.status().as_u16();
        let content_type = response.headers()[header::CONTENT_TYPE]
            .to_str()?
            .to_owned();
        let body = to_bytes(response.into_body(), 1024 * 1024).await?;
        replies.push(json!([code, content_type, std::str::from_utf8(&body)?]));
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}
