//! Inert adapters for the protected routes. No handler consumes a request body.
#![forbid(unsafe_code)]

mod policy;
pub use policy::{Caller, Denial, Fixture, Operation, WorkerChoice, decide};

use axum::{
    Extension, Json, Router,
    extract::{
        Path, Query,
        rejection::{PathRejection, QueryRejection},
    },
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;

type Actor = Option<Extension<Caller>>;
type Input = Option<Extension<Fixture>>;
type Id = Result<Path<i64>, PathRejection>;
type Slug = Result<Path<String>, PathRejection>;

// Keep malformed paths inside the same authorization and redaction boundary.
fn slug(path: &Slug) -> &str {
    path.as_ref().map_or("", |Path(value)| value.as_str())
}

impl IntoResponse for Denial {
    fn into_response(self) -> Response {
        (
            self.status(),
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"detail": self.detail()})),
        )
            .into_response()
    }
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/services/{slug}/test-credentials", post(service))
        .route("/api/payout-registry/{slug}/backup-export", post(backup))
        .route("/api/fleet/api-key/reveal", post(fleet))
        .route("/api/identities/export", post(identities))
        .route("/api/identities/{identity_id}/reveal", post(identity))
        .route("/api/services/{slug}/wallet-seed/reveal", post(wallet))
        .route(
            "/api/workers/{worker_id}/secure-vm/commands",
            get(vm).head(disallowed),
        )
        .route("/api/settings/encryption-key/reveal", post(encryption))
        .method_not_allowed_fallback(disallowed)
}

async fn disallowed() -> impl IntoResponse {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({"detail":"Method Not Allowed"})),
    )
}

fn reply(caller: Actor, fixture: Input, op: Operation<'_>) -> Denial {
    decide(
        caller.as_ref().map(|Extension(c)| c),
        fixture.as_ref().map(|Extension(f)| f),
        op,
    )
}

async fn service(c: Actor, f: Input, path: Slug) -> Denial {
    reply(c, f, Operation::Service(slug(&path)))
}

async fn backup(c: Actor, f: Input, path: Slug) -> Denial {
    reply(c, f, Operation::Backup(slug(&path)))
}

async fn fleet(c: Actor, f: Input) -> Denial {
    reply(c, f, Operation::Fleet)
}

async fn identities(c: Actor, f: Input) -> Denial {
    reply(c, f, Operation::Identities)
}

async fn identity(c: Actor, f: Input, id: Id) -> Denial {
    reply(c, f, Operation::Identity(id.ok().map(|Path(id)| id)))
}

#[derive(Deserialize)]
struct Selection {
    worker_id: Option<i64>,
}

async fn wallet(
    c: Actor,
    f: Input,
    path: Slug,
    query: Result<Query<Selection>, QueryRejection>,
) -> Denial {
    let worker = match query {
        Err(_) => WorkerChoice::Invalid,
        Ok(Query(Selection { worker_id: None })) => WorkerChoice::Auto,
        Ok(Query(Selection {
            worker_id: Some(id),
        })) => WorkerChoice::Id(id),
    };
    reply(c, f, Operation::Wallet(slug(&path), worker))
}

async fn vm(c: Actor, f: Input, id: Id) -> Denial {
    reply(c, f, Operation::Vm(id.ok().map(|Path(id)| id)))
}

async fn encryption(c: Actor, f: Input) -> Denial {
    reply(c, f, Operation::Encryption)
}
