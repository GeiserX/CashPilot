//! Synthetic server surface for reminders and daily rewards. No clock, provider or persistent store.
#![forbid(unsafe_code)]
mod actions;
pub mod calendar;
pub mod reminders;
pub mod rewards;
pub mod schedule;
mod validation;
pub use validation::json_decode_error;

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::any,
};
use chrono::{DateTime, FixedOffset, SecondsFormat};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock, Mutex},
};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}
#[derive(Clone)]
pub struct Fixture(pub Value);

/// Attached to the in-process response only. The router never executes an intent.
#[derive(Clone, Debug, Default)]
pub struct Intents {
    pub operations: Vec<Value>,
    pub audits: Vec<Value>,
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn flag(v: &Value) -> bool {
    v == true || v == 1
}
fn name(service: &Value) -> &str {
    service["name"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| s(&service["slug"]))
}
fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn t(key: &str, params: Value) -> String {
    static EN: LazyLock<Value> =
        LazyLock::new(|| serde_json::from_str(include_str!("en.json")).unwrap());
    cashpilot_i18n::format_message("en", EN[key].as_str().unwrap_or(key), &params)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Memory {
    claim_state: BTreeMap<String, Value>,
    claim_log: Vec<rewards::Entry>,
    obligation_state: reminders::State,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Scene {
    now: Option<DateTime<FixedOffset>>,
    local_now: Option<DateTime<FixedOffset>>,
    services: Vec<Value>,
    in_use: Option<Vec<String>>,
    observations: BTreeMap<String, rewards::Observation>,
    facts: BTreeMap<String, calendar::Facts>,
    busy: bool,
    unavailable: bool,
    seed: Memory,
}

impl Scene {
    fn service(&self, slug: &str) -> &Value {
        self.services
            .iter()
            .find(|v| v["slug"] == slug)
            .unwrap_or(&Value::Null)
    }
    fn used(&self, slug: &str) -> bool {
        self.facts.contains_key(slug)
    }
    fn prepare(&mut self) -> Result<(), Failure> {
        use cashpilot_payouts::{Cashout, Rates, Tier};
        if self
            .seed
            .claim_state
            .values()
            .chain(
                self.seed
                    .obligation_state
                    .values()
                    .flat_map(|rows| rows.values()),
            )
            .any(|row| !row.is_object())
        {
            return Err(unavailable());
        }
        if let Some(used) = &self.in_use {
            self.facts.retain(|slug, _| used.contains(slug));
            for slug in used {
                self.facts.entry(slug.clone()).or_default();
            }
        }
        for service in &self.services {
            let Some(f) = self.facts.get_mut(s(&service["slug"])) else {
                continue;
            };
            let Some(currency) = f.currency.as_mut() else {
                continue;
            };
            currency.make_ascii_uppercase();
            if currency.as_str() == "USD" && f.balance_usd.is_none() {
                f.balance_usd = f.balance
            }
            let c = &service["cashout"];
            if !currency.is_empty() && f.minimum.is_none() {
                let policy = Cashout {
                    min_amount: c["min_amount"].as_f64(),
                    currency: s(&c["currency"]),
                    ..Default::default()
                };
                f.minimum = policy.min_payout_in(currency, Tier::FirstOrUnknown, Rates::default());
            }
        }
        Ok(())
    }
    fn now(&self) -> Result<schedule::Time, Failure> {
        self.now
            .filter(|_| !self.unavailable)
            .map(|t| t.to_utc())
            .ok_or_else(unavailable)
    }
    fn local(&self) -> Result<(chrono::NaiveDate, String), Failure> {
        let now = self
            .local_now
            .or(self.now)
            .filter(|_| !self.unavailable)
            .ok_or_else(unavailable)?;
        let precision = if now.timestamp_subsec_micros() == 0 {
            SecondsFormat::Secs
        } else {
            SecondsFormat::Micros
        };
        Ok((now.date_naive(), now.to_rfc3339_opts(precision, false)))
    }
}

struct Desk<'a> {
    scene: &'a Scene,
    memory: &'a mut Memory,
    user: &'a Caller,
    intents: Intents,
}

struct Failure(StatusCode, Value);
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail":self.1}))).into_response()
    }
}
fn fail(status: StatusCode, key: &str) -> Failure {
    Failure(status, json!(t(key, Value::Null)))
}
fn unavailable() -> Failure {
    fail(StatusCode::SERVICE_UNAVAILABLE, "api.could_not_check")
}

#[derive(Clone, Copy)]
enum Op {
    Reminders,
    Act,
    Claims,
    Log,
    Claim,
    Mark,
    Check,
    Auto,
    Resume,
}

impl Op {
    fn method(self) -> Method {
        match self {
            Self::Claims | Self::Log | Self::Reminders => Method::GET,
            Self::Auto => Method::PUT,
            _ => Method::POST,
        }
    }
    fn allow(self, role: &str) -> Result<(), Failure> {
        let key = match role {
            "fleet" => "api.fleet_key_only_enrolls_workers",
            "owner" => return Ok(()),
            _ if self.method() == Method::GET => return Ok(()),
            "reader" => "api.read_only_token",
            _ if matches!(self, Self::Auto | Self::Check | Self::Resume) => {
                "api.owner_access_required"
            }
            "writer" => return Ok(()),
            _ => "api.insufficient_permissions",
        };
        Err(fail(StatusCode::FORBIDDEN, key))
    }
}

type Shared = Arc<Mutex<Option<Memory>>>;
type Params = BTreeMap<String, String>;

/// Give each synthetic household its own router. Clones share writes.
pub fn routes() -> Router {
    let mut router = Router::new();
    for (path, op) in [
        ("/api/obligations", Op::Reminders),
        ("/api/obligations/{slug}/{rule}", Op::Act),
        ("/api/claims", Op::Claims),
        ("/api/claims/{slug}/log", Op::Log),
        ("/api/claims/{slug}/claim", Op::Claim),
        ("/api/claims/{slug}/mark", Op::Mark),
        ("/api/claims/{slug}/check", Op::Check),
        ("/api/claims/{slug}/auto", Op::Auto),
        ("/api/claims/{slug}/resume", Op::Resume),
    ] {
        router = router
            .route(
                path,
                any(
                    move |State(state): State<Shared>, Path(params): Path<Params>, req: Request| {
                        handle(op, state, params, req)
                    },
                ),
            )
            .route(&format!("{path}/"), any(redirect));
    }
    router.with_state(Shared::default())
}

async fn redirect(uri: Uri) -> Redirect {
    let mut target = uri.path().trim_end_matches('/').to_owned();
    if let Some(q) = uri.query() {
        target.push('?');
        target.push_str(q)
    }
    Redirect::temporary(&target)
}

async fn handle(
    op: Op,
    state: Shared,
    params: Params,
    mut request: Request,
) -> Result<Response, Failure> {
    if request.method() != op.method() {
        return Ok((
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, op.method().as_str())],
            Json(json!({"detail":"Method Not Allowed"})),
        )
            .into_response());
    }
    let caller = request.extensions_mut().remove::<Caller>();
    let fixture = request.extensions_mut().remove::<Fixture>();
    // FastAPI validates query and body parameters before the handler checks the caller.
    let body = validation::parse(op, request).await?;
    let caller = caller.ok_or_else(|| fail(StatusCode::UNAUTHORIZED, "api.not_authenticated"))?;
    let fixture = fixture.ok_or_else(unavailable)?;
    op.allow(&caller.role)?;
    let mut scene: Scene = serde_json::from_value(fixture.0).map_err(|_| unavailable())?;
    scene.prepare()?;
    let mut memory = state.lock().map_err(|_| unavailable())?;
    let memory = memory.get_or_insert_with(|| std::mem::take(&mut scene.seed));
    let mut desk = Desk {
        scene: &scene,
        memory,
        user: &caller,
        intents: Intents::default(),
    };
    let slug = params.get("slug").map(String::as_str).unwrap_or_default();
    let result = match op {
        Op::Reminders => desk.reminders(),
        Op::Act => desk.act(slug, &params["rule"], &body),
        Op::Log => desk.log(slug, body["limit"].as_i64().unwrap_or(50)),
        _ => desk.reward(op, slug, &body),
    };
    let mut response = match result {
        Ok(value) => Json(value).into_response(),
        Err(err) => err.into_response(),
    };
    response.extensions_mut().insert(desk.intents);
    Ok(response)
}
