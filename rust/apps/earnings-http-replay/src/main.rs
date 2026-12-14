//! Replay one trusted, synthetic earnings observation over Tower. No listener.
#![forbid(unsafe_code)]

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_earnings::{Amounts, Reading, Stream};
use cashpilot_earnings_api::{Context, Service, Snapshot, demo_router};
use cashpilot_payouts::{Cashout, Payout};
use serde::Deserialize;
use serde_json::json;
use std::{collections::BTreeMap, io, sync::Arc};
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Close {
    platform: String,
    source: String,
    day: i64,
    balance: f64,
    currency: String,
    earned: Option<f64>,
    fx_rate_usd: Option<f64>,
}

impl Close {
    fn into_row(self) -> (Stream, Reading) {
        (
            Stream::new(&self.platform, &self.source, None).expect("fixture stream"),
            Reading {
                day: self.day,
                balance: self.balance,
                currency: self.currency,
                earned: self.earned,
                fx_rate_usd: self.fx_rate_usd,
            },
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Payment {
    amount: f64,
    currency: String,
    fx_rate_usd: Option<f64>,
    confirmed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    currency: Option<String>,
    min_amount: Option<f64>,
    min_exclusive: Option<bool>,
    method: Option<String>,
    dashboard_url: Option<String>,
    notes: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    name: String,
    signup_bonus: Option<String>,
    cashout: Option<Policy>,
}

impl Metadata {
    fn service(&self) -> Service<'_> {
        let policy = self.cashout.as_ref();
        Service {
            name: Some(&self.name),
            signup_bonus: self.signup_bonus.as_deref(),
            cashout: policy.map(|p| Cashout {
                currency: p.currency.as_deref().unwrap_or_default(),
                min_amount: p.min_amount,
                min_exclusive: p.min_exclusive.unwrap_or_default(),
                ..Default::default()
            }),
            method: policy.and_then(|p| p.method.as_deref()),
            dashboard_url: policy
                .and_then(|p| p.dashboard_url.as_deref())
                .unwrap_or_default(),
            notes: policy.and_then(|p| p.notes.as_deref()).unwrap_or_default(),
            ..Default::default()
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    now: i64,
    rows: Vec<Close>,
    active_services: Option<usize>,
    payouts: Option<Vec<Payment>>,
    services: BTreeMap<String, Metadata>,
    crypto_usd: Amounts,
    fiat: Amounts,
    requests: Vec<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let fixture: Fixture = serde_json::from_reader(io::stdin().lock())?;
    let rows: Vec<_> = fixture.rows.into_iter().map(Close::into_row).collect();
    let payouts = fixture.payouts.as_ref().map(|payments| {
        payments
            .iter()
            .map(|p| Payout {
                amount: p.amount,
                currency: &p.currency,
                fx_rate_usd: p.fx_rate_usd,
                confirmed: p.confirmed,
            })
            .collect::<Vec<_>>()
    });
    let mut context = Context {
        active_services: fixture.active_services,
        payouts: payouts.as_deref(),
        services: fixture
            .services
            .iter()
            .map(|(slug, svc)| (slug.clone(), svc.service()))
            .collect(),
        ..Default::default()
    };
    context.rates.crypto_usd = fixture.crypto_usd;
    context.rates.fiat = fixture.fiat;
    let snapshot = Arc::new(Snapshot::new(&rows, context).expect("fixture snapshot"));
    let app = demo_router(move || Some(snapshot.clone()), move || fixture.now);

    let mut replies = Vec::new();
    for path in fixture.requests {
        let request = Request::get(path).body(Body::empty())?;
        let response = app.clone().oneshot(request).await?;
        let status = response.status().as_u16();
        let content_type = response.headers()[header::CONTENT_TYPE]
            .to_str()?
            .to_owned();
        let body = to_bytes(response.into_body(), 8 * 1024 * 1024).await?;
        replies.push(json!([status, content_type, std::str::from_utf8(&body)?]));
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}
