//! In-process notification routes for a disposable migrated CashPilot fixture.
//! No listener, authentication, wall clock, channel configuration or delivery.

mod bell;
pub use bell::view as bell_view;

use std::sync::{Arc, Mutex};

use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::any,
};
use cashpilot_notification_store::{Error, Store};
use cashpilot_notifications::{Channels, DeviceMasks, LocalTime};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};

const BELL: &str = "/api/collector-alerts";
const SETTINGS: &str = "/api/notifications";

/// Trusted synthetic request extension. Missing means anonymous.
#[derive(Clone, Copy, Debug)]
pub enum Caller {
    Viewer,
    Writer,
    Reader,
    Fleet,
    Owner { uid: i64, name: &'static str },
    Admin,
}

impl Caller {
    fn owner(self) -> Option<(i64, &'static str)> {
        match self {
            Self::Owner { uid, name } => Some((uid, name)),
            Self::Admin => Some((0, "api")),
            _ => None,
        }
    }
}

/// The age comes from elapsed time, independently of UTC and quiet hours.
pub struct Clock {
    pub utc: DateTime<Utc>,
    pub local: Option<(LocalTime, String)>,
    pub last_run_age_seconds: u64,
    pub interval_minutes: u32,
}

pub struct Fixture {
    pub clock: Clock,
    pub channels: Channels,
    pub masks: DeviceMasks,
    /// Extra synthetic in-memory entries, separate from restored history.
    pub alerts: Vec<Value>,
    /// Already evaluated synthetic deadline, claim and tax_export entries.
    pub reminders: Vec<Value>,
}

impl Fixture {
    pub fn new(clock: Clock) -> Self {
        Self {
            clock,
            channels: Channels::default(),
            masks: DeviceMasks::from_catalog([], None),
            alerts: Vec::new(),
            reminders: Vec::new(),
        }
    }
}

struct App {
    db: Mutex<Connection>,
    fixture: Fixture,
}

enum Operation {
    Bell(Caller),
    Settings,
    Save {
        uid: i64,
        name: &'static str,
        raw: Value,
    },
}

/// Take ownership of one idle, synthetic, already migrated connection. This
/// standalone Tower service does small blocking SQLite operations inline.
pub fn routes(mut db: Connection, fixture: Fixture) -> Result<Router, Error> {
    Store::new(&mut db, &fixture.masks)?;
    Ok(Router::new()
        .route(BELL, any(handle))
        .route(SETTINGS, any(handle))
        .fallback(missing)
        .with_state(Arc::new(App {
            db: Mutex::new(db),
            fixture,
        })))
}

fn error(code: StatusCode, detail: &str) -> Response {
    (code, Json(json!({"detail": detail}))).into_response()
}

async fn missing(uri: Uri) -> Response {
    let path = uri.path().trim_end_matches('/');
    if matches!(path, BELL | SETTINGS) {
        let mut target = path.to_owned();
        if let Some(query) = uri.query() {
            target.push('?');
            target.push_str(query);
        }
        return Redirect::temporary(&target).into_response();
    }
    error(StatusCode::NOT_FOUND, "Not Found")
}

async fn handle(
    State(app): State<Arc<App>>,
    caller: Option<Extension<Caller>>,
    request: Request,
) -> Response {
    let bell = request.uri().path() == BELL;
    let save = !bell && request.method() == Method::PUT;
    // Axum's get() accepts HEAD. FastAPI registers GET separately and its
    // first partial path match supplies Allow for unsupported methods.
    if request.method() != Method::GET && !save {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({"detail": "Method Not Allowed"})),
        )
            .into_response();
    }

    let caller = match caller {
        None => return error(StatusCode::UNAUTHORIZED, "Not authenticated"),
        Some(Extension(Caller::Reader)) => return error(StatusCode::FORBIDDEN, "Read-only token"),
        Some(Extension(Caller::Fleet)) => {
            return error(StatusCode::FORBIDDEN, "The fleet key only enrolls workers");
        }
        Some(Extension(role)) => role,
    };
    let operation = if bell {
        Operation::Bell(caller)
    } else if let Some((uid, name)) = caller.owner() {
        if save {
            // request.json() runs inside the owner guard, regardless of Content-Type.
            let Ok(bytes) = to_bytes(request.into_body(), usize::MAX).await else {
                return error(StatusCode::BAD_REQUEST, "Could not read JSON body");
            };
            match serde_json::from_slice(&bytes) {
                Ok(raw) => Operation::Save { uid, name, raw },
                Err(_) if bytes.is_empty() => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "Expecting value: line 1 column 1 (char 0)",
                    );
                }
                Err(_) => return error(StatusCode::BAD_REQUEST, "Invalid JSON"),
            }
        } else {
            Operation::Settings
        }
    } else {
        return error(StatusCode::FORBIDDEN, "Owner access required");
    };

    match app.respond(operation) {
        Ok(view) => Json(view).into_response(),
        Err(Error::InvalidSettings(reason)) => error(StatusCode::BAD_REQUEST, &reason),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response(),
    }
}

impl App {
    // Never hold the connection lock while awaiting request bytes.
    fn respond(&self, operation: Operation) -> Result<Value, Error> {
        let fixture = &self.fixture;
        let mut db = self.db.lock().unwrap_or_else(|err| err.into_inner());
        let mut store = Store::new(&mut db, &fixture.masks)?;
        let settings = match operation {
            Operation::Bell(caller) => return bell::view(&store, fixture, caller),
            Operation::Settings => store.preferences()?,
            Operation::Save { uid, name, raw } => {
                store.save_preferences(&raw, name, uid, fixture.clock.utc)?
            }
        };
        let local = fixture
            .clock
            .local
            .as_ref()
            .map(|(time, zone)| (*time, zone.as_str()));
        Ok(settings.view(fixture.channels, local, english))
    }
}

// English settings.notify messages from app/i18n/en.json at c3c833f4.
fn english(key: &str) -> String {
    match key {
        "settings.notify.kind.reminders" => "Money waiting reminders",
        "settings.notify.kind.payouts" => "Payout questions",
        "settings.notify.kind.collection" => "Collection problems",
        "settings.notify.kind.slowed" => "Earning slowed",
        "settings.notify.kind.fleet" => "Earners and boxes",
        "settings.notify.kind.activity" => "Activity alerts (owner only)",
        "settings.notify.ex.reminders" => "Claim within 3 days, or the balance is lost",
        "settings.notify.ex.payouts" => "A balance dropped: was this a payout?",
        "settings.notify.ex.collection" => "A login expired, so a balance stopped updating",
        "settings.notify.ex.slowed" => "A balance has not moved for 2 days",
        "settings.notify.ex.fleet" => "An earner stopped, or a box lost Docker",
        "settings.notify.ex.activity" => "An earner sent mail or probed your network",
        _ => key,
    }
    .to_owned()
}
