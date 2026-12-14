//! Offline POST /api/collect. Only host extensions supply callers and observations.
mod worker;

pub use worker::{
    Failure, Memory, Pending, Rates, collection_outcome, run_account_batch, run_server_batch,
};

use axum::{Extension, Json, Router, extract::State, http::StatusCode, routing::post};
use cashpilot_collection_runtime::{Context, Job, Response, Stream};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Default)]
pub struct Fixture(pub Value);

#[derive(Default, Deserialize)]
#[serde(default)]
struct Input {
    now: u64,
    jobs: Vec<Provider>,
    rates: Rates,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provider {
    slug: String,
    #[serde(default)]
    arguments: Value,
    #[serde(default)]
    context: Context,
    #[serde(default)]
    responses: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    method: String,
    path_suffix: String,
    status: u16,
    #[serde(default)]
    json: Value,
    text: Option<String>,
    final_path: Option<String>,
}

impl From<Step> for Response {
    fn from(step: Step) -> Self {
        Self {
            method: step.method,
            path_suffix: step.path_suffix,
            status: step.status,
            json: step.json,
            text: step.text,
            final_path: step.final_path,
        }
    }
}

impl Provider {
    fn local_job(self) -> Result<Job, cashpilot_earnings::Error> {
        Ok(Job {
            stream: Stream::new(&self.slug, "server", None)?,
            arguments: self.arguments,
            context: self.context,
            responses: self.responses.into_iter().map(Response::from).collect(),
        })
    }
}

type Denial = (StatusCode, Json<Value>);

fn require_writer(caller: Option<Extension<Caller>>) -> Result<(), Denial> {
    let detail = match caller.as_ref().map(|Extension(user)| user.role.as_str()) {
        None => {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({"detail":"Not authenticated"})),
            ));
        }
        Some("owner" | "writer") => return Ok(()),
        Some("reader") => "Read-only token",
        Some("fleet") => "The fleet key only enrolls workers",
        Some(_) => "Insufficient permissions",
    };
    Err((StatusCode::FORBIDDEN, Json(json!({"detail":detail}))))
}

async fn collect(
    State(memory): State<Memory>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
) -> Result<Json<Value>, Denial> {
    require_writer(caller)?;
    let data = fixture.map(|Extension(Fixture(v))| v).unwrap_or_default();
    // The server acknowledges dispatch even on skips and worker failures.
    // Inline replay makes synthetic storage observable without spawning tasks.
    if let Ok(input) = serde_json::from_value::<Option<Input>>(data) {
        let Input { now, jobs, rates } = input.unwrap_or_default();
        if let Ok(Some(pending)) = memory.begin(worker::clock(now))
            && let Ok(jobs) = jobs
                .into_iter()
                .map(Provider::local_job)
                .collect::<Result<Vec<_>, _>>()
        {
            let _ = pending.complete(jobs, &rates);
        }
    }
    Ok(Json(json!({"status":"collection_started"})))
}

pub fn routes_with(memory: Memory) -> Router {
    Router::new()
        .route("/api/collect", post(collect))
        .with_state(memory)
}

pub fn routes() -> Router {
    routes_with(Memory::new().expect("in-memory collection schema"))
}
