//! In-process replay of GET /api/earnings/income.csv at CashPilot c3c833f4.
//! All inputs are synthetic. There is no listener, credential handling or store.

use std::{
    collections::{BTreeMap, HashMap},
    convert::Infallible,
    sync::{Arc, LazyLock},
};

use axum::{
    Extension, Json, Router,
    body::Body,
    extract::State,
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::any,
};
use cashpilot_earnings::{Day, Report};
use cashpilot_income_export::{Error, Payout, Provider, Rates, Request, Service, parse_day};
use chrono::DateTime;
use regex::Regex;
use serde_json::json;

const PATH: &str = "/api/earnings/income.csv";

/// Pre-resolved role supplied via a request extension. Absence means anonymous.
#[derive(Clone, Copy, Debug)]
pub enum Caller {
    Viewer,
    Writer,
    Reader,
    Fleet,
    Owner { uid: i64, name: &'static str },
    Admin,
}

#[derive(Debug, PartialEq, Eq)]
pub struct AuditEvent {
    pub action: &'static str,
    pub target: String,
    pub outcome: &'static str,
    pub actor: &'static str,
    pub actor_uid: i64,
    pub detail: String,
}

#[derive(Debug)]
pub struct AuditUnavailable;

/// Immutable once installed. Supply one complete ledger report per service,
/// including opening history, and literal service and payout metadata.
pub struct Fixture {
    pub today: Day,
    pub reports: Vec<(Service<'static>, Report)>,
    pub payouts: Vec<Payout<'static>>,
    /// USD-to-local quotes. Missing currency means unknown, empty means unavailable.
    pub fx: BTreeMap<String, Rates>,
}

impl Fixture {
    pub fn new(today: Day) -> Self {
        Self {
            today,
            reports: Vec::new(),
            payouts: Vec::new(),
            fx: BTreeMap::new(),
        }
    }

    fn rates(&self, currency: &str, first: Day, end: Day) -> Result<Rates, Error> {
        let table = self.fx.get(currency).ok_or(Error::UnknownFiat)?;
        // Carry the last available quote into the requested interval (weekends).
        let (&opening, _) = table
            .range(..=first)
            .next_back()
            .ok_or(Error::RatesUnavailable)?;
        table
            .range(opening..=end)
            .map(|(&day, &rate)| {
                if rate.is_finite() && rate > 0.0 {
                    Ok((day, rate))
                } else {
                    Err(Error::RatesUnavailable)
                }
            })
            .collect()
    }
}

struct App {
    fixture: Fixture,
    audit: Box<dyn Fn(AuditEvent) -> Result<(), AuditUnavailable> + Send + Sync>,
}

/// Build the standalone fixture router. The audit callback runs before a download
/// is released, including for a successful header-only CSV.
pub fn routes(
    fixture: Fixture,
    audit: impl Fn(AuditEvent) -> Result<(), AuditUnavailable> + Send + Sync + 'static,
) -> Router {
    Router::new()
        .route(PATH, any(download))
        .fallback(missing)
        .with_state(Arc::new(App {
            fixture,
            audit: Box::new(audit),
        }))
}

async fn missing(uri: Uri) -> Response {
    if uri.path().trim_end_matches('/') == PATH {
        let mut target = PATH.to_owned();
        if let Some(query) = uri.query() {
            target.push('?');
            target.push_str(query);
        }
        return Redirect::temporary(&target).into_response();
    }
    error(StatusCode::NOT_FOUND, "Not Found")
}

fn error(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({"detail": detail}))).into_response()
}

fn internal_error() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

fn invalid_date(start: &str, end: &str) -> Response {
    // Python distinguishes a failed _ISO_DATE.fullmatch from date.fromisoformat.
    static ISO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").unwrap());
    for (name, value) in [("start", start), ("end", end)] {
        if value.is_empty() {
            continue;
        }
        if !ISO.is_match(value) {
            return error(
                StatusCode::BAD_REQUEST,
                &format!("{name} must use YYYY-MM-DD."),
            );
        }
        if value.starts_with("0000-") || parse_day(value).is_err() {
            return error(
                StatusCode::BAD_REQUEST,
                &format!("{name} must be a real calendar date."),
            );
        }
    }
    // Neither query field failed. The fixture clock was invalid.
    internal_error()
}

fn query_error(reason: Error, start: &str, end: &str, currency: &str) -> Response {
    // Request::server detects a reversed range first. Python checks currency first.
    let detail = match reason {
        Error::UnknownFormat => "format must be one of cashpilot, koinly-cash, koinly-accrual.",
        Error::InvalidDate => return invalid_date(start, end),
        Error::FutureEnd => "The end date cannot be in the future (UTC).",
        Error::ReversedRange
            if currency.len() == 3 && currency.bytes().all(|c| c.is_ascii_uppercase()) =>
        {
            "The start date must be on or before the end date."
        }
        Error::InvalidCurrency | Error::ReversedRange => {
            "Currency must have three uppercase letters, such as USD."
        }
        Error::NoFinishedMonth => concat!(
            "No whole, finished UTC month in this range can go in the file. ",
            "The current month is left out until it ends, and a month is left out ",
            "if the 400-day deletion can remove one of its readings."
        ),
        Error::UnknownFiat => {
            return error(
                StatusCode::BAD_REQUEST,
                &format!(
                    "No daily ECB rate for {currency} in this date range. Export in USD or choose a supported currency."
                ),
            );
        }
        Error::RatesUnavailable => {
            return error(
                StatusCode::BAD_GATEWAY,
                "Could not get the daily exchange rates. Try again or export in USD.",
            );
        }
    };
    error(StatusCode::BAD_REQUEST, detail)
}

// Only called with days validated by the exporter.
fn iso(day: Day) -> chrono::NaiveDate {
    DateTime::from_timestamp(day * 86_400, 0)
        .unwrap()
        .date_naive()
}

async fn download(
    State(app): State<Arc<App>>,
    method: Method,
    uri: Uri,
    caller: Option<Extension<Caller>>,
) -> Response {
    // Axum's get() would also accept HEAD.
    if method != Method::GET {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({"detail":"Method Not Allowed"})),
        )
            .into_response();
    }
    let (actor_uid, actor) = match caller.map(|Extension(role)| role) {
        None => return error(StatusCode::UNAUTHORIZED, "Not authenticated"),
        Some(Caller::Viewer | Caller::Writer) => {
            return error(StatusCode::FORBIDDEN, "Owner access required");
        }
        Some(Caller::Reader) => return error(StatusCode::FORBIDDEN, "Read-only token"),
        Some(Caller::Fleet) => {
            return error(StatusCode::FORBIDDEN, "The fleet key only enrolls workers");
        }
        Some(Caller::Owner { uid, name }) => (uid, name),
        Some(Caller::Admin) => (0, "api"),
    };

    // Starlette keeps blank values and takes the last occurrence of a scalar.
    let query: HashMap<_, _> =
        form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).collect();
    let start = query.get("start").map_or("", |v| v.as_ref());
    let end = query.get("end").map_or("", |v| v.as_ref());
    let currency = query.get("currency").map_or("USD", |v| v.as_ref());
    let format = query.get("format").map_or("cashpilot", |v| v.as_ref());
    let fixture = &app.fixture;
    let request = match Request::server(start, end, currency, format, fixture.today) {
        Ok(request) => request,
        Err(reason) => return query_error(reason, start, end, currency),
    };
    let providers: Vec<_> = fixture
        .reports
        .iter()
        .map(|(service, report)| Provider {
            service: *service,
            report,
        })
        .collect();
    let csv = match request.build(&providers, &fixture.payouts, |unit, first, last| {
        fixture.rates(unit, first, last)
    }) {
        Ok(csv) => csv,
        Err(Error::InvalidDate) => return internal_error(), // malformed fixture record
        Err(reason) => return query_error(reason, start, end, currency),
    };

    let (start, end) = request.window();
    let first = start.or(csv.first_day).unwrap_or(end);
    let event = AuditEvent {
        action: "income_export",
        target: format!("{}..{}", iso(first), iso(end)),
        outcome: "exported",
        actor,
        actor_uid,
        detail: if format == "cashpilot" {
            currency.to_owned()
        } else {
            format!("{currency} {format}")
        },
    };
    if (app.audit)(event).is_err() {
        return internal_error();
    }

    let disposition = format!("attachment; filename=\"{}\"", csv.filename);
    let chunks = futures_util::stream::iter(csv.chunks.into_iter().map(Ok::<_, Infallible>));
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (header::CONTENT_DISPOSITION, &disposition),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(chunks),
    )
        .into_response()
}
