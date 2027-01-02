//! In-process payout fixtures for CashPilot c3c833f4. No authentication or listener.
//! Use only synthetic services, rates, clocks and rows.

mod progress;
mod validation;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_payout_store::{Error as StoreError, Recorded, server};
use cashpilot_payouts::{
    Cashout, Progress, Rates as PayoutRates,
    manual::{BalanceCurrency, Error as ManualError, Origin},
};
use cashpilot_pricing::Rates;
use cashpilot_store_server::{CredentialMigration, migrate};
use chrono::{DateTime, Utc};
use rusqlite::{
    Connection, OptionalExtension,
    backup::{Backup, StepResult},
};
use serde_json::{Value, json};

/// Insert directly into the Tower request extensions. Absence models anonymous access.
#[derive(Clone, Copy, Debug)]
pub enum Caller {
    Reader,
    Fleet,
    Viewer,
    Writer,
    Owner,
}

/// A known service may have no minimum or no cashout section at all.
#[derive(Clone, Copy, Default)]
pub struct Service {
    pub cashout: Cashout<'static>,
    pub notes: &'static str,
    pub node_lifetime: Option<f64>,
    pub discontinued: bool,
    pub per_node_earnings: bool,
}

#[derive(Default)]
pub struct Context {
    pub services: BTreeMap<String, Service>,
    pub rates: Rates,
}

struct App {
    db: Mutex<Connection>,
    context: Context,
    rates: Box<dyn Fn() -> Rates + Send + Sync>,
    progress: BTreeMap<String, Progress>,
    /// Live server data: a slug without a supplied snapshot reads its progress from the
    /// account-mapped history, never from the raw-row fixture fallback.
    live: bool,
    clock: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl App {
    fn db(&self) -> Result<MutexGuard<'_, Connection>, Failure> {
        self.db.lock().map_err(|_| Failure::unavailable())
    }

    fn service_in(&self, db: &Connection, slug: &str) -> Result<(Service, bool), Failure> {
        if let Some(&service) = self.context.services.get(slug) {
            return Ok((service, false));
        }
        if slug.starts_with("custom-") {
            let active: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM custom_services WHERE slug = ?1)",
                [slug],
                |row| row.get(0),
            )?;
            if active {
                return Ok((Service::default(), true));
            }
        }
        Err(Failure(
            StatusCode::NOT_FOUND,
            json!(format!("Unknown service '{slug}'")),
        ))
    }
}

// The server migration takes only a filename. Copy its empty schema before
// seeding so no caller-supplied observations are ever written to this file.
fn migrated_memory() -> Result<Connection, Box<dyn std::error::Error + Send + Sync>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("empty.db");
    migrate(&path, CredentialMigration::SkipForCompatibility)?;
    let source = Connection::open(path)?;
    let mut db = Connection::open_in_memory()?;
    let result = Backup::new(&source, &mut db)?.step(-1)?;
    if !matches!(result, StepResult::Done) {
        return Err("incomplete schema copy".into());
    }
    db.pragma_update(None, "foreign_keys", true)?;
    Ok(db)
}

/// Seed once before serving. Router clones share a single in-memory ledger.
/// Synchronous SQLite operations are intended for small Tower fixtures only.
pub fn demo_router(
    context: Context,
    clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    seed: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) -> Result<Router, Box<dyn std::error::Error + Send + Sync>> {
    demo_router_with_progress(context, clock, seed, BTreeMap::new())
}

/// Mount the payout routes against a real SQLite connection (not an in-memory demo DB).
pub fn router_with_connection(
    db: Connection,
    context: Context,
    clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    progress: BTreeMap<String, Progress>,
) -> Router {
    let fixed_rates = context.rates.clone();
    build(
        db,
        context,
        Box::new(move || fixed_rates.clone()),
        Box::new(clock),
        progress,
        true,
    )
}

/// Mount the payout routes against a real SQLite connection with a live exchange-rate reader.
pub fn router_with_connection_and_rates(
    db: Connection,
    services: BTreeMap<String, Service>,
    rates: impl Fn() -> Rates + Send + Sync + 'static,
    clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    progress: BTreeMap<String, Progress>,
) -> Router {
    let context = Context {
        services,
        rates: Rates::default(),
    };
    build(
        db,
        context,
        Box::new(rates),
        Box::new(clock),
        progress,
        true,
    )
}

fn build(
    db: Connection,
    context: Context,
    rates: Box<dyn Fn() -> Rates + Send + Sync>,
    clock: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    progress: BTreeMap<String, Progress>,
    live: bool,
) -> Router {
    let app = Arc::new(App {
        db: Mutex::new(db),
        context,
        rates,
        progress,
        live,
        clock,
    });
    Router::new()
        .route(
            "/api/earnings/payouts",
            get(history).head(disallowed).post(add),
        )
        .route(
            "/api/earnings/payouts/{payout_id}",
            delete(change).layer(Extension(Action::Delete)),
        )
        .route(
            "/api/earnings/payouts/{payout_id}/confirm",
            post(change).layer(Extension(Action::Confirm)),
        )
        .route(
            "/api/earnings/payouts/{payout_id}/reject",
            post(change).layer(Extension(Action::Reject)),
        )
        .route(
            "/api/services/{slug}/payout-progress",
            get(progress::show).head(disallowed),
        )
        .method_not_allowed_fallback(disallowed)
        .with_state(app)
}

/// Supply immutable account-mapped balance snapshots for selected services.
/// Confirmations and tiers still come from the in-memory payout ledger.
pub fn demo_router_with_progress(
    context: Context,
    clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    seed: impl FnOnce(&Connection) -> rusqlite::Result<()>,
    progress: BTreeMap<String, Progress>,
) -> Result<Router, Box<dyn std::error::Error + Send + Sync>> {
    let db = migrated_memory()?;
    seed(&db)?;
    let fixed_rates = context.rates.clone();
    Ok(build(
        db,
        context,
        Box::new(move || fixed_rates.clone()),
        Box::new(clock),
        progress,
        false,
    ))
}

async fn disallowed() -> Failure {
    Failure(StatusCode::METHOD_NOT_ALLOWED, json!("Method Not Allowed"))
}

type Reply = Result<Json<Value>, Failure>;
type Role = Option<Extension<Caller>>;

struct Failure(StatusCode, Value);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail": self.1}))).into_response()
    }
}

impl Failure {
    fn unavailable() -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            json!("Payout ledger unavailable"),
        )
    }
}

impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self::unavailable()
    }
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Pending(_) => Self(
                StatusCode::CONFLICT,
                json!(
                    "CashPilot Club detected a cash-out for this service that is waiting in the alerts. Confirm or reject it first, so the same cash-out is not counted twice."
                ),
            ),
            _ => Self::unavailable(),
        }
    }
}

fn authorize(caller: Role, write: bool) -> Result<(), Failure> {
    let reason = match caller.map(|Extension(role)| role) {
        None => {
            return Err(Failure(
                StatusCode::UNAUTHORIZED,
                json!("Not authenticated"),
            ));
        }
        Some(Caller::Reader) => "Read-only token",
        Some(Caller::Fleet) => "The fleet key only enrolls workers",
        Some(Caller::Viewer) if write => "Insufficient permissions",
        Some(Caller::Viewer | Caller::Writer | Caller::Owner) => return Ok(()),
    };
    Err(Failure(StatusCode::FORBIDDEN, json!(reason)))
}

fn query(uri: &Uri, key: &str) -> String {
    form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .last()
        .unwrap_or_default()
}

async fn history(State(app): State<Arc<App>>, caller: Role, uri: Uri) -> Reply {
    authorize(caller, false)?;
    let db = app.db()?;
    let rows = server::list(&db, &query(&uri, "platform"), false)?;
    drop(db);
    let mut paid = Vec::new();
    let mut pending = Vec::new();
    for row in rows {
        let Recorded::Server {
            detected_at,
            confirmed,
            confirmed_at,
        } = row.recorded
        else {
            return Err(Failure::unavailable());
        };
        let currency = app.context.services.get(&row.platform).map_or_else(
            || row.currency.clone(),
            |s| s.cashout.payout_currency(&row.currency),
        );
        let target = if confirmed { &mut paid } else { &mut pending };
        target.push(json!({
            "id": row.id, "platform": row.platform, "amount": row.amount,
            "currency": currency, "fx_rate_usd": row.fx_rate_usd,
            "method": row.method, "detected_at": detected_at,
            "confirmed": u8::from(confirmed), "confirmed_at": confirmed_at,
        }));
    }
    Ok(Json(json!({"confirmed": paid, "probable": pending})))
}

async fn add(State(app): State<Arc<App>>, caller: Role, headers: HeaderMap, body: Bytes) -> Reply {
    let now = (app.clock)();
    let input = validation::body(&headers, &body)?;
    let (platform, manual) = validation::fields(&input, now.date_naive())?;
    authorize(caller, true)?;
    let mut db = app.db()?;
    let (service, _) = app.service_in(&db, platform)?;
    let policy = service.cashout;
    let prefer_declared = policy.prefer_payout_currency && !policy.currency.trim().is_empty();
    let latest: Option<String> = if manual.currency.trim().is_empty() && !prefer_declared {
        db.query_row(
            "SELECT currency FROM earnings
             WHERE platform = ?1 AND date >= date(?2, '-3650 days')
             ORDER BY date DESC, id DESC LIMIT 1",
            [platform, &now.date_naive().to_string()],
            |row| row.get(0),
        )
        .optional()?
    } else {
        None
    };
    let balance = latest
        .as_deref()
        .map_or(BalanceCurrency::Missing, BalanceCurrency::Known);
    // Resolve the final ticker and calendar day first. Only today's non-USD
    // rows may consult the pricing snapshot, which excludes points.
    let mut entry = manual
        .prepare(
            Origin::Server,
            Some(policy),
            balance,
            now.date_naive(),
            PayoutRates::default(),
        )
        .map_err(|error| match error {
            ManualError::CurrencyNeeded => {
                let unit = policy.currency.trim().to_uppercase();
                let unit = if unit.is_empty() { "None" } else { &unit };
                Failure(StatusCode::BAD_REQUEST, json!(format!(
                    "Say which currency this earlier cash-out was paid in. CashPilot Club assumes {unit} only for a cash-out dated today."
                )))
            }
            _ => Failure::unavailable(),
        })?;
    if entry.paid_on == now.date_naive() && entry.currency != "USD" {
        entry.fx_rate_usd = (app.rates)().server_to_usd(1.0, &entry.currency);
    }
    let id = server::add_manual(&mut db, platform, &entry, now).map_err(|error| match error {
        StoreError::Pending(_) => Failure(
            StatusCode::CONFLICT,
            json!(
                cashpilot_server_auth::request_messages(&headers)
                    .t("api.cashpilot_detected_cash_out_service", &json!({}))
            ),
        ),
        other => Failure::from(other),
    })?;
    Ok(Json(
        json!({"ok":true,"id":id,"currency":entry.currency,"priced":entry.fx_rate_usd.is_some()}),
    ))
}

/// Port of `app/routers/star_prompt.py:arm`: arm once per install, never re-arm a clicked or
/// dismissed note, and never fail the recorded payout (any error reads as "do not show").
fn arm_star_prompt(db: &Connection) -> bool {
    let read = || {
        db.query_row(
            "SELECT value FROM config WHERE key = 'star_prompt'",
            [],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map(Option::flatten)
    };
    let armed = (|| -> rusqlite::Result<bool> {
        let mut state = read()?;
        if state.is_none() {
            // `set_config_if_absent` (`app/database.py:3059-3071`).
            db.execute(
                "INSERT INTO config (key, value, updated_at) VALUES ('star_prompt', 'armed', datetime('now')) \
                 ON CONFLICT(key) DO NOTHING",
                [],
            )?;
            state = read()?;
        }
        Ok(state.as_deref() == Some("armed"))
    })();
    armed.unwrap_or(false)
}

#[derive(Clone, Copy)]
enum Action {
    Confirm,
    Reject,
    Delete,
}

async fn change(
    State(app): State<Arc<App>>,
    caller: Role,
    Extension(action): Extension<Action>,
    Path(raw): Path<String>,
    uri: Uri,
) -> Reply {
    let id = validation::id(&raw)?;
    authorize(caller, true)?;
    let db = app.db()?;
    let changed = match action {
        Action::Delete => server::delete_confirmed(&db, id)?,
        Action::Confirm | Action::Reject => {
            // Reject destroys the only link to the alert. A missing alert or
            // failed cleanup must never invalidate a successful human answer.
            let platform: Option<String> = db
                .query_row("SELECT platform FROM payouts WHERE id = ?1", [id], |row| {
                    row.get(0)
                })
                .ok();
            let changed = match action {
                Action::Confirm => server::confirm(&db, id, &query(&uri, "method"), (app.clock)())?,
                _ => server::reject(&db, id)?,
            };
            if changed && let Some(platform) = platform.filter(|p| !p.is_empty()) {
                let _ = db.execute(
                    "DELETE FROM alerts WHERE kind = 'payout' AND subject = ?1",
                    [platform],
                );
            }
            changed
        }
    };
    // The first confirmed payout arms the one-time star note (`app/main.py:13301-13303`).
    let star_prompt = (changed && matches!(action, Action::Confirm)).then(|| arm_star_prompt(&db));
    if !changed {
        let detail = match action {
            Action::Delete => "No confirmed payout with that id",
            _ => "No unconfirmed payout with that id",
        };
        return Err(Failure(StatusCode::NOT_FOUND, json!(detail)));
    }
    Ok(Json(match action {
        Action::Confirm => {
            json!({"ok":true,"id":id,"confirmed":true,"star_prompt":star_prompt.unwrap_or(false)})
        }
        _ => json!({"ok":true,"id":id,"removed":true}),
    }))
}
