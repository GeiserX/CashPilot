//! Owner-only supporter key API (Settings > About): both the synthetic replay
//! router (`routes`) and the real `ServerStore`-backed router (`routes_with_store`).
mod profile;
pub mod verify;

pub use profile::{InvalidObservation, Observation, View};
pub use verify::{Supporter, normalize, verify as verify_key, view as supporter_view};

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use cashpilot_store_server::ServerStore;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub username: String,
    pub role: String,
}

/// Trusted synthetic observations supplied by the host, never by HTTP input.
#[derive(Clone)]
pub struct Fixture(pub Value);

type Shared = Arc<Mutex<Option<View>>>;

pub fn routes() -> Router {
    Router::new()
        .route("/api/supporter-key", any(handle))
        .with_state(Shared::default())
}

#[derive(Clone, Copy)]
struct Failure(StatusCode, &'static str);

impl Failure {
    // These messages take no arguments. The shared catalog also supplies
    // the English fallback when the requested translation is missing.
    fn localized(headers: &HeaderMap, status: StatusCode, key: &'static str) -> Self {
        let messages = cashpilot_server_auth::request_messages(headers);
        Self(status, messages.lookup(key).unwrap_or(key))
    }

    fn invalid(headers: &HeaderMap) -> Self {
        Self::localized(
            headers,
            StatusCode::BAD_REQUEST,
            "api.supporter_key_invalid",
        )
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail": self.1}))).into_response()
    }
}

fn owner(headers: &HeaderMap, caller: Option<Extension<Caller>>) -> Result<Caller, Failure> {
    let Some(Extension(caller)) = caller else {
        return Err(Failure::localized(
            headers,
            StatusCode::UNAUTHORIZED,
            "api.not_authenticated",
        ));
    };
    let detail = match caller.role.as_str() {
        "owner" => return Ok(caller),
        "reader" => "api.read_only_token",
        "fleet" => "api.fleet_key_only_enrolls_workers",
        _ => "api.owner_access_required",
    };
    Err(Failure::localized(headers, StatusCode::FORBIDDEN, detail))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    initial: Option<Observation>,
    candidate: Option<Observation>,
}

impl Replay {
    fn decode(fixture: Option<Extension<Fixture>>) -> Option<Self> {
        let Some(Extension(Fixture(value))) = fixture else {
            return Some(Self::default());
        };
        // Enforce object syntax even where serde would accept a positional array.
        if !value
            .as_object()
            .is_some_and(|fields| fields.values().all(Value::is_object))
        {
            return None;
        }
        serde_json::from_value(value).ok()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    // The differential uses the source field name with a boolean intent only.
    #[serde(alias = "key")]
    save: bool,
}

async fn handle(
    State(shared): State<Shared>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    request: Request,
) -> Result<Response, Failure> {
    let method = request.method().clone();
    if !matches!(method, Method::GET | Method::PUT | Method::DELETE) {
        return Ok((
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({"detail":"Method Not Allowed"})),
        )
            .into_response());
    }
    owner(request.headers(), caller)?;
    let invalid = Failure::invalid(request.headers());
    let replay = Replay::decode(fixture).ok_or(invalid)?;
    let body = to_bytes(request.into_body(), 1024)
        .await
        .map_err(|_| invalid)?;
    let replacement = if method == Method::PUT {
        // Serde also accepts positional struct arrays. Require an object explicitly.
        if !body.trim_ascii_start().starts_with(b"{")
            || !serde_json::from_slice::<Save>(&body).is_ok_and(|intent| intent.save)
        {
            return Err(invalid);
        }
        Some(
            replay
                .candidate
                .ok_or(invalid)?
                .save_view()
                .map_err(|_| invalid)?,
        )
    } else if !body.is_empty() {
        return Err(invalid);
    } else if method == Method::DELETE {
        Some(View::default())
    } else {
        None
    };

    let initial = replay
        .initial
        .map(Observation::stored_view)
        .transpose()
        .map_err(|_| invalid)?
        .unwrap_or_default();
    let mut state = shared
        .lock()
        .map_err(|_| Failure(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"))?;
    let view = state.get_or_insert(initial);
    if let Some(next) = replacement {
        *view = next;
    }
    Ok(Json(view.clone()).into_response())
}

#[derive(Clone)]
struct StoreState {
    store: ServerStore,
    keys: Arc<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct SaveKey {
    key: String,
}

fn record_audit_best_effort(store: &ServerStore, action: &str, caller: &Caller) {
    // Best-effort audit log matching `app/routers/supporter.py:21-25`: the key change
    // is already committed and a failed audit write must not turn the response into 500.
    let result = store.with_connection_mut(|conn| {
        conn.execute(
            "INSERT INTO audit_events (action, target, outcome, actor, actor_uid) \
             VALUES (?1, ?2, 'ok', ?3, ?4)",
            (
                action,
                verify::CONFIG_KEY,
                caller.username.as_str(),
                caller.uid,
            ),
        )
    });
    if let Err(error) = result {
        eprintln!("WARNING Could not write supporter key audit event {action} ({error})");
    }
}

/// Real `ServerStore`-backed `/api/supporter-key` routes using the production Ed25519 keys.
pub fn routes_with_store(store: ServerStore) -> Router {
    let keys = verify::PUBLIC_KEYS
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    routes_with_store_and_keys(store, keys)
}

/// Real `ServerStore`-backed `/api/supporter-key` routes with caller-supplied Ed25519 public keys.
pub fn routes_with_store_and_keys(store: ServerStore, keys: BTreeMap<String, String>) -> Router {
    Router::new()
        .route("/api/supporter-key", any(handle_store))
        .with_state(StoreState {
            store,
            keys: Arc::new(keys),
        })
}

async fn handle_store(
    State(state): State<StoreState>,
    caller: Option<Extension<Caller>>,
    request: Request,
) -> Result<Response, Failure> {
    let method = request.method().clone();
    if !matches!(method, Method::GET | Method::PUT | Method::DELETE) {
        return Ok((
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({"detail": "Method Not Allowed"})),
        )
            .into_response());
    }
    let caller = owner(request.headers(), caller)?;
    let key_refs: BTreeMap<&str, &str> = state
        .keys
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    match method {
        Method::GET => {
            let stored = state
                .store
                .get_supporter_key()
                .map_err(|_| Failure(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"))?;
            Ok(Json(verify::view_with_keys(stored.as_deref(), &key_refs)).into_response())
        }
        Method::PUT => {
            let invalid = Failure::invalid(request.headers());
            let body = to_bytes(request.into_body(), 4096)
                .await
                .map_err(|_| invalid)?;
            if !body.trim_ascii_start().starts_with(b"{") {
                return Err(invalid);
            }
            let payload: SaveKey = serde_json::from_slice(&body).map_err(|_| invalid)?;
            if verify::verify_with_keys(&payload.key, &key_refs).is_none() {
                return Err(invalid);
            }
            let normalized = verify::normalize(&payload.key);
            state
                .store
                .set_supporter_key(&normalized)
                .map_err(|_| Failure(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"))?;
            record_audit_best_effort(&state.store, "supporter_key_saved", &caller);
            Ok(Json(verify::view_with_keys(Some(&normalized), &key_refs)).into_response())
        }
        Method::DELETE => {
            state
                .store
                .clear_supporter_key()
                .map_err(|_| Failure(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"))?;
            record_audit_best_effort(&state.store, "supporter_key_removed", &caller);
            Ok(Json(View::default()).into_response())
        }
        _ => unreachable!(),
    }
}
