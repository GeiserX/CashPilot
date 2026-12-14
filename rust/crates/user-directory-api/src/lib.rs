//! Synthetic user directory for in-process Tower requests.
#![forbid(unsafe_code)]

mod directory;
pub use directory::{Caller, Denial, Directory, Owner, User};

use std::sync::{Arc, LazyLock, Mutex};

use axum::{
    Extension, Json, Router,
    extract::{
        Path, State,
        rejection::{JsonRejection, PathRejection},
    },
    http::StatusCode,
    routing::{get, patch},
};
use cashpilot_i18n::Catalog;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug, Default)]
pub struct Fixture(pub Value);

type Shared = Arc<Mutex<Option<Directory>>>;
type Identity = Option<Extension<Caller>>;
type Input = Option<Extension<Fixture>>;
type Target = Result<Path<i64>, PathRejection>;
type Error = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, Error>;

/// Use one router per scenario. All clones share the same directory.
pub fn routes() -> Router {
    Router::new()
        .route("/api/users", get(list).head(disallowed))
        .route("/api/users/{user_id}", patch(update).delete(delete))
        .method_not_allowed_fallback(disallowed)
        .with_state(Shared::default())
}

async fn disallowed() -> Error {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({"detail":"Method Not Allowed"})),
    )
}

fn denied(reason: Denial, fixture: &Value) -> Error {
    use axum::http::StatusCode as Code;
    let (status, key) = match reason {
        Denial::Anonymous => (Code::UNAUTHORIZED, "api.not_authenticated"),
        Denial::Reader => (Code::FORBIDDEN, "api.read_only_token"),
        Denial::Fleet => (Code::FORBIDDEN, "api.fleet_key_only_enrolls_workers"),
        Denial::OwnerRequired => (Code::FORBIDDEN, "api.owner_access_required"),
        Denial::InvalidRole => (Code::BAD_REQUEST, "api.role_must_viewer_writer_owner"),
        Denial::MissingUser => (Code::NOT_FOUND, "api.user_not_found"),
        Denial::PositiveUidRequired => (Code::FORBIDDEN, "api.sign_dashboard_owner_make_someone"),
        Denial::SelfDemotion => (Code::BAD_REQUEST, "api.cannot_demote_yourself"),
        Denial::LastOwner => (Code::BAD_REQUEST, "api.cannot_remove_last_owner"),
        Denial::SelfDeletion => (Code::BAD_REQUEST, "api.cannot_delete_yourself"),
    };
    static EN: LazyLock<Value> =
        LazyLock::new(|| serde_json::from_str(include_str!("en.json")).unwrap());
    let locale = fixture["locale"].as_str().unwrap_or("en");
    let messages = Catalog::web(locale, &EN, &fixture["translations"]);
    (
        status,
        Json(json!({"detail": messages.t(key, &Value::Null)})),
    )
}

fn validation(loc: &[&str], kind: &str, message: &str) -> Error {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "detail":[{"loc":loc,"type":kind,"msg":message}]
        })),
    )
}

fn user_id(target: Target) -> Result<i64, Error> {
    target.map(|Path(id)| id).map_err(|_| {
        validation(
            &["path", "user_id"],
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        )
    })
}

fn role(body: &Value) -> Result<&str, Error> {
    if body.is_null() {
        return Err(validation(&["body"], "missing", "Field required"));
    }
    if !body.is_object() {
        return Err(validation(
            &["body"],
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        ));
    }
    let loc = &["body", "role"];
    body.get("role")
        .ok_or_else(|| validation(loc, "missing", "Field required"))?
        .as_str()
        .ok_or_else(|| validation(loc, "string_type", "Input should be a valid string"))
}

struct Context {
    caller: Caller,
    fixture: Value,
}

impl Context {
    fn new(caller: Identity, input: Input) -> Result<Self, Error> {
        let fixture = input.map(|Extension(f)| f.0).unwrap_or_default();
        let Extension(caller) = caller.ok_or_else(|| denied(Denial::Anonymous, &fixture))?;
        Ok(Self { caller, fixture })
    }

    fn with_directory(
        self,
        state: Shared,
        operation: impl FnOnce(&mut Directory, Owner) -> Result<Value, Denial>,
    ) -> Reply {
        let Self { caller, fixture } = self;
        let failure = |reason| denied(reason, &fixture);
        let owner = caller.owner().map_err(failure)?;

        // Keep checking the last owner and applying the write in one critical section.
        let mut memory = state.lock().expect("directory lock poisoned");
        let directory = match memory.as_mut() {
            Some(directory) => directory,
            None => {
                let users = match fixture.get("users") {
                    None => Vec::new(),
                    Some(rows) => Vec::<User>::deserialize(rows).map_err(|_| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"detail":"Invalid users fixture"})),
                        )
                    })?,
                };
                memory.insert(Directory::new(users))
            }
        };
        operation(directory, owner).map(Json).map_err(failure)
    }
}

async fn list(State(state): State<Shared>, caller: Identity, input: Input) -> Reply {
    Context::new(caller, input)?.with_directory(state, |directory, owner| {
        Ok(json!(directory.list(owner).collect::<Vec<_>>()))
    })
}

async fn update(
    State(state): State<Shared>,
    caller: Identity,
    input: Input,
    target: Target,
    body: Result<Json<Value>, JsonRejection>,
) -> Reply {
    let context = Context::new(caller, input)?;
    let id = user_id(target)?;
    let Json(body) =
        body.map_err(|_| validation(&["body"], "json_invalid", "JSON decode error"))?;
    let role = role(&body)?;
    context.with_directory(state, |directory, owner| {
        directory.set_role(owner, id, role)?;
        Ok(json!({"status":"updated"}))
    })
}

async fn delete(
    State(state): State<Shared>,
    caller: Identity,
    input: Input,
    target: Target,
) -> Reply {
    let context = Context::new(caller, input)?;
    let id = user_id(target)?;
    context.with_directory(state, |directory, owner| {
        directory.delete(owner, id)?;
        Ok(json!({"status":"deleted"}))
    })
}
