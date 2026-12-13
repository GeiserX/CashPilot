//! In-memory, synthetic public metadata only. No external actions.
#![forbid(unsafe_code)]

mod ledger;
pub use ledger::{Caller, Change, CopyNumber, Create, Decision, Failure, Ledger, Owner};

use std::sync::{Arc, Mutex};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{
        Path, Query, RawQuery, State,
        rejection::{BytesRejection, JsonRejection, PathRejection, QueryRejection},
    },
    http::StatusCode,
    routing::{delete, get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Fixture(pub Value);

type Shared = Arc<Mutex<Option<(Value, Ledger)>>>;
type Actor = Option<Extension<Caller>>;
type Input = Option<Extension<Fixture>>;
type Target = Result<Path<i64>, PathRejection>;
type Empty = Result<Bytes, BytesRejection>;
type Reply = (StatusCode, Json<Value>);

/// One isolated replay per router. All clones share its ledger.
pub fn routes() -> Router {
    Router::new()
        .route("/api/identities", get(list).head(disallowed).post(create))
        .route("/api/identities/{identity_id}", delete(forget))
        .route("/api/identities/{identity_id}/change", post(change))
        .route("/api/identities/reuse/{slug}", get(reuse).head(disallowed))
        .method_not_allowed_fallback(disallowed)
        .with_state(Shared::default())
}

async fn disallowed() -> Reply {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({"detail":"Method Not Allowed"})),
    )
}

fn dispatch(
    state: Shared,
    actor: Actor,
    input: Input,
    operation: impl FnOnce(&mut Ledger, &Owner) -> Decision,
) -> Reply {
    let result = (|| {
        let owner = Owner::check(actor.as_ref().map(|Extension(c)| c))?;
        let Extension(Fixture(seed)) = input.ok_or_else(Failure::unsupported)?;
        let mut memory = state
            .lock()
            .map_err(|_| Failure::new(500, "Ledger unavailable"))?;
        let ledger = match memory.as_mut() {
            Some((original, ledger)) if *original == seed => ledger,
            Some(_) => return Err(Failure::unsupported()),
            None => {
                let ledger = Ledger::from_fixture(&seed)?;
                &mut memory.insert((seed, ledger)).1
            }
        };
        operation(ledger, &owner)
    })();
    match result {
        Ok(value) => (StatusCode::OK, Json(value)),
        Err(err) => (
            StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(json!({"detail":err.detail})),
        ),
    }
}

fn check_empty(query: RawQuery, body: Option<Empty>) -> Result<(), Failure> {
    if query.0.is_some_and(|q| !q.is_empty())
        || body.is_some_and(|b| !b.is_ok_and(|b| b.is_empty()))
    {
        return Err(Failure::unsupported());
    }
    Ok(())
}

/// Python's `_json_body` keeps only a JSON object. Serde would also accept a
/// struct written as a positional array, so check the shape first.
fn object<T: serde::de::DeserializeOwned>(body: Result<Json<Value>, JsonRejection>) -> Option<T> {
    match body {
        Ok(Json(value @ Value::Object(_))) => serde_json::from_value(value).ok(),
        _ => None,
    }
}

fn invalid_integer(location: &str, field: &str) -> Failure {
    Failure::new(
        422,
        json!([{
            "type":"int_parsing","loc":[location,field],
            "msg":"Input should be a valid integer, unable to parse string as an integer"
        }]),
    )
}

fn row_id(target: Target) -> Result<i64, Failure> {
    target
        .map(|Path(id)| id)
        .map_err(|_| invalid_integer("path", "identity_id"))
}

async fn list(
    State(state): State<Shared>,
    actor: Actor,
    input: Input,
    query: RawQuery,
    body: Empty,
) -> Reply {
    dispatch(state, actor, input, |ledger, owner| {
        check_empty(query, Some(body))?;
        Ok(ledger.list(owner))
    })
}

async fn create(
    State(state): State<Shared>,
    actor: Actor,
    input: Input,
    query: RawQuery,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    dispatch(state, actor, input, |ledger, owner| {
        check_empty(query, None)?;
        let create =
            object(body).ok_or_else(|| Failure::message(400, "api.give_service_field_name_id"))?;
        ledger.create(owner, create)
    })
}

async fn forget(
    State(state): State<Shared>,
    actor: Actor,
    input: Input,
    target: Target,
    query: RawQuery,
    body: Empty,
) -> Reply {
    dispatch(state, actor, input, |ledger, owner| {
        check_empty(query, Some(body))?;
        ledger.delete(owner, row_id(target)?)
    })
}

async fn change(
    State(state): State<Shared>,
    actor: Actor,
    input: Input,
    target: Target,
    query: RawQuery,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    dispatch(state, actor, input, |ledger, owner| {
        check_empty(query, None)?;
        let id = row_id(target)?;
        let change = object(body)
            .ok_or_else(|| Failure::message(422, "api.expected_container_ids_indexed_instance"))?;
        ledger.change(owner, id, change)
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reuse {
    #[serde(default)]
    key: String,
    worker_id: Option<i64>,
}

async fn reuse(
    State(state): State<Shared>,
    actor: Actor,
    input: Input,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<Reuse>, QueryRejection>,
    body: Empty,
) -> Reply {
    dispatch(state, actor, input, |ledger, owner| {
        check_empty(RawQuery(None), Some(body))?;
        let Path(slug) = path.map_err(|_| Failure::unsupported())?;
        let Query(q) = query.map_err(|_| invalid_integer("query", "worker_id"))?;
        ledger.reuse(owner, &slug, &q.key, q.worker_id)
    })
}
