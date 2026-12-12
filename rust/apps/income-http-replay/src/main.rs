//! One trusted synthetic ledger per process, queried through Tower without a listener.
#![forbid(unsafe_code)]

use std::{
    collections::BTreeMap,
    io,
    sync::{OnceLock, mpsc},
};

use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use cashpilot_earnings::{Day, Ledger, Reading, Stream};
use cashpilot_income_api::{AuditUnavailable, Caller, Fixture, routes};
use cashpilot_income_export::{Payout, Service, parse_day};
use serde::Deserialize;
use serde_json::json;
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    category: String,
    pool: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Close {
    platform: String,
    date: String,
    balance: f64,
    currency: String,
    earned: Option<f64>,
    fx_rate_usd: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Payment {
    platform: String,
    detected_at: String,
    amount: f64,
    currency: String,
    fx_rate_usd: Option<f64>,
    confirmed: bool,
    method: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    Owner,
    Admin,
    Viewer,
    Writer,
    Reader,
    Fleet,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    role: Option<Role>,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    today: String,
    services: BTreeMap<String, Metadata>,
    rows: Vec<Close>,
    payouts: Vec<Payment>,
    fx: BTreeMap<String, BTreeMap<String, f64>>,
    fail_audit: bool,
    requests: Vec<Probe>,
}

fn day(date: &str) -> Day {
    parse_day(date).expect("synthetic date")
}

impl Case {
    fn service(&'static self, slug: &'static str) -> Service<'static> {
        let meta = &self.services[slug];
        Service {
            slug,
            category: &meta.category,
            pool: meta.pool,
        }
    }

    fn fixture(&'static self) -> Fixture {
        let mut fixture = Fixture::new(day(&self.today));
        let mut ledger = Ledger::default();
        for row in &self.rows {
            let stream = Stream::new(&row.platform, "server", None).expect("fixture stream");
            ledger
                .upsert(
                    &stream,
                    Reading {
                        day: day(&row.date),
                        balance: row.balance,
                        currency: row.currency.clone(),
                        earned: row.earned,
                        fx_rate_usd: row.fx_rate_usd,
                    },
                )
                .expect("fixture close");
        }
        for slug in self.services.keys() {
            fixture
                .reports
                .push((self.service(slug), ledger.report(slug, fixture.today)));
        }
        for (index, payment) in self.payouts.iter().enumerate() {
            fixture.payouts.push(Payout {
                id: index as i64 + 1,
                service: self.service(&payment.platform),
                at: &payment.detected_at,
                amount: payment.amount,
                currency: &payment.currency,
                fx_rate_usd: payment.fx_rate_usd,
                method: &payment.method,
                confirmed: payment.confirmed,
            });
        }
        for (unit, quotes) in &self.fx {
            fixture.fx.insert(
                unit.clone(),
                quotes
                    .iter()
                    .map(|(date, &rate)| (day(date), rate))
                    .collect(),
            );
        }
        fixture
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The router borrows service and payout strings for the process lifetime.
    static INPUT: OnceLock<Case> = OnceLock::new();
    let input: Case = serde_json::from_reader(io::stdin().lock())?;
    let case = INPUT.get_or_init(|| input);
    let (audit, events) = mpsc::channel();
    let app = routes(case.fixture(), move |event| {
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
        if case.fail_audit {
            Err(AuditUnavailable)
        } else {
            Ok(())
        }
    });

    let mut replies = Vec::new();
    for probe in &case.requests {
        let mut request = Request::get(probe.path.as_str()).header(header::ACCEPT_LANGUAGE, "en");
        if let Some(role) = &probe.role {
            request = request.extension(match role {
                Role::Owner => Caller::Owner {
                    uid: 7,
                    name: "fixture",
                },
                Role::Admin => Caller::Admin,
                Role::Viewer => Caller::Viewer,
                Role::Writer => Caller::Writer,
                Role::Reader => Caller::Reader,
                Role::Fleet => Caller::Fleet,
            });
        }
        let response = app.clone().oneshot(request.body(Body::empty())?).await?;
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
