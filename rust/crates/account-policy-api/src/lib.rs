//! In-process replay of two account policy decisions with no request payloads.
#![forbid(unsafe_code)]

mod policy;
pub use policy::{Action, AuditDecision, Caller, Denial, Fixture, decide};

use axum::{
    Extension, Json, Router,
    body::HttpBody,
    extract::{Path, Request, rejection::PathRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};

pub fn routes() -> Router {
    Router::new()
        .route("/api/users/me/password", post(own))
        .route("/api/users/{user_id}/password", post(set))
        .method_not_allowed_fallback(|| async {
            (
                StatusCode::METHOD_NOT_ALLOWED,
                Json(json!({"detail":"Method Not Allowed"})),
            )
        })
}

async fn own(request: Request) -> Response {
    replay(Action::ChangeOwn, request)
}

async fn set(path: Result<Path<i64>, PathRejection>, request: Request) -> Response {
    replay(Action::SetFor(path.ok().map(|Path(id)| id)), request)
}

fn replay(action: Action, request: Request) -> Response {
    let caller = request.extensions().get::<Caller>();
    // Never read or deserialize request bytes. Only host extensions supply facts.
    let fixture = if request.body().is_end_stream() && request.uri().query().is_none() {
        request.extensions().get::<Fixture>()
    } else {
        None
    };
    let decision = decide(action, caller, fixture);
    let (code, body) = match decision.outcome {
        Ok(()) => {
            let status = match action {
                Action::ChangeOwn => "password_changed",
                Action::SetFor(_) => "password_set",
            };
            (StatusCode::OK, json!({"status":status}))
        }
        Err(reason) => error(reason),
    };
    (code, Extension(decision), Json(body)).into_response()
}

fn error(reason: Denial) -> (StatusCode, Value) {
    use Denial::*;
    use StatusCode as Code;
    let (code, detail) = match reason {
        Anonymous => (Code::UNAUTHORIZED, "Not authenticated"),
        Reader => (Code::FORBIDDEN, "Read-only token"),
        Fleet => (Code::FORBIDDEN, "The fleet key only enrolls workers"),
        OwnerRequired => (Code::FORBIDDEN, "Owner access required"),
        InvalidId => {
            return (
                Code::UNPROCESSABLE_ENTITY,
                json!({
                    "detail":[{"type":"int_parsing","loc":["path","user_id"],
                    "msg":"Input should be a valid integer, unable to parse string as an integer"}]
                }),
            );
        }
        Unsupported => (
            Code::NOT_IMPLEMENTED,
            "Only complete synthetic account decisions are supported.",
        ),
        InvalidFacts => (Code::UNPROCESSABLE_ENTITY, "Invalid account policy facts."),
        ZeroCaller => (
            Code::BAD_REQUEST,
            "API-key sessions cannot change a password",
        ),
        UserMissing => (Code::NOT_FOUND, "User not found"),
        CurrentRejected => (Code::FORBIDDEN, "Current password is incorrect"),
        TooShort => (Code::BAD_REQUEST, "Password must be at least 10 characters"),
        Unchanged => (
            Code::BAD_REQUEST,
            "New password must differ from the current password",
        ),
        OwnerProtected => (
            Code::FORBIDDEN,
            "Sign in to the dashboard to set an owner's password",
        ),
    };
    (code, json!({"detail":detail}))
}
