//! Offline Desktop account history transfer. The host owns both SQLite
//! connections, heartbeat evidence, pairing lifetime and transport.
#![forbid(unsafe_code)]

use std::fmt;

use cashpilot_account_readings::{self as server, WorkerReading};
use cashpilot_desktop_accounts as desktop;
use cashpilot_earnings::{Reading, Stream};
use chrono::{DateTime, NaiveDate};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

pub const IMPORT_CHUNK: usize = 1_000;
const HISTORY_DAYS: u32 = 400;
const SERVER_LIMIT: usize = 2_000;

/// Host observations from one successful heartbeat. The two key flags
/// indicate presence after trimming. No key material enters the transfer.
#[derive(Clone, Copy, Debug)]
pub struct Heartbeat<'a> {
    pub target: &'a str,
    pub client_id: &'a str,
    pub sent_worker_key: bool,
    pub received_worker_key: bool,
    pub earnings_account_ids: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ineligible,
    CaughtUp,
    /// Counts are readings, including every day of a named unknown provider.
    Confirmed {
        through: i64,
        imported: usize,
        skipped: usize,
    },
}

#[derive(Debug)]
pub enum Error {
    InvalidPair,
    Cancelled,
    Desktop(desktop::Error),
    InvalidRequest,
    Transport,
    InvalidResponse,
    Incomplete,
    Server(server::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidPair => "missing target or client ID",
            Self::Cancelled => "transfer cancelled or pairing changed",
            Self::Desktop(_) => "Desktop account storage failed",
            Self::InvalidRequest => "invalid earnings import",
            Self::Transport => "earnings import transport failed",
            Self::InvalidResponse => "invalid earnings import response",
            Self::Incomplete => "earnings import was not fully acknowledged",
            Self::Server(_) => "server account import failed",
        })
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Desktop(e) => Some(e),
            Self::Server(e) => Some(e),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload<T> {
    client_id: String,
    #[serde(default)]
    readings: T,
}

// Keep this allowlist independent of the SQLite row and the server stream.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportReading {
    #[serde(
        default,
        deserialize_with = "present_account_id",
        skip_serializing_if = "Option::is_none"
    )]
    account_id: Option<String>,
    slug: String,
    balance: f64,
    date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    currency: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    fx_rate_usd: Option<f64>,
}

// An older client omits the field. An explicit null is not a legacy ID.
fn present_account_id<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    String::deserialize(de).map(Some)
}

#[derive(Serialize, Deserialize)]
struct Response {
    status: String,
    imported: usize,
    skipped: Option<Vec<String>>,
    #[serde(default)]
    source: String,
}

impl TryFrom<desktop::Balance> for ImportReading {
    type Error = Error;

    fn try_from(row: desktop::Balance) -> Result<Self, Error> {
        let slug = row.platform.trim();
        let date = row.day.trim();
        // Validate the local UUID before exposing it to the transport.
        Stream::new(slug, "desktop", Some(&row.account_id)).map_err(|_| Error::InvalidRequest)?;
        if date.is_empty() || !row.balance.is_finite() {
            return Err(Error::InvalidRequest);
        }
        Ok(Self {
            account_id: Some(row.account_id),
            slug: slug.into(),
            balance: row.balance,
            date: date.into(),
            currency: row.currency.trim().into(),
            fx_rate_usd: row.fx_rate_usd,
        })
    }
}

/// Send one pending snapshot. Serialize calls per Desktop file. The host
/// checks cancellation, suspension and the original revision in `current`.
/// `send` receives the normalized endpoint and JSON body, and returns a
/// successful response body or an error. No SQLite write spans a send.
pub fn push(
    db: &mut Connection,
    heartbeat: Heartbeat<'_>,
    now_unix: i64,
    mut current: impl FnMut() -> bool,
    mut send: impl FnMut(&str, &[u8]) -> Result<Vec<u8>, Error>,
) -> Result<Outcome, Error> {
    if !heartbeat.sent_worker_key
        || heartbeat.received_worker_key
        || !heartbeat.earnings_account_ids
    {
        return Ok(Outcome::Ineligible);
    }
    let target = heartbeat.target.trim().trim_end_matches('/');
    let client = heartbeat.client_id;
    if target.is_empty() || client.trim().is_empty() {
        return Err(Error::InvalidPair);
    }
    let batch =
        desktop::pending(db, target, client, HISTORY_DAYS, now_unix).map_err(Error::Desktop)?;
    if batch.through == 0 {
        return Ok(Outcome::CaughtUp);
    }
    let readings = batch
        .rows
        .into_iter()
        .map(ImportReading::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    let endpoint = format!("{target}/api/workers/earnings-import");
    let mut imported = 0;
    let mut skipped = 0;
    for chunk in readings.chunks(IMPORT_CHUNK) {
        if !current() {
            return Err(Error::Cancelled);
        }
        let payload = Payload {
            client_id: client.into(),
            readings: chunk,
        };
        let body = serde_json::to_vec(&payload).map_err(|_| Error::InvalidRequest)?;
        let reply = send(&endpoint, &body)?;
        if reply.len() > 1 << 20 {
            return Err(Error::InvalidResponse);
        }
        let response: Response =
            serde_json::from_slice(&reply).map_err(|_| Error::InvalidResponse)?;
        // An unknown slug is reported once even when several days were sent.
        let unknown = response.skipped.unwrap_or_default();
        let omitted = chunk.iter().filter(|r| unknown.contains(&r.slug)).count();
        if response.status != "ok" || response.imported != chunk.len() - omitted {
            return Err(Error::Incomplete);
        }
        imported += response.imported;
        skipped += omitted;
    }
    if !current() {
        return Err(Error::Cancelled);
    }
    desktop::confirm(db, target, client, batch.through).map_err(Error::Desktop)?;
    Ok(Outcome::Confirmed {
        through: batch.through,
        imported,
        skipped,
    })
}

/// Import a JSON body on a synthetic v22 server. Only the host chooses the
/// worker source. The catalog lists known slugs. Missing units default to USD.
/// A missing account ID keeps a legacy reading unassigned.
pub fn receive(
    db: &mut Connection,
    source: &str,
    catalog: &[&str],
    now_unix: i64,
    body: &[u8],
) -> Result<Vec<u8>, Error> {
    let payload: Payload<Vec<ImportReading>> =
        serde_json::from_slice(body).map_err(|_| Error::InvalidRequest)?;
    if source.is_empty()
        || source == "server"
        || source != payload.client_id.trim()
        || payload.readings.len() > SERVER_LIMIT
    {
        return Err(Error::InvalidRequest);
    }
    let mut rows = Vec::with_capacity(payload.readings.len());
    let mut skipped = std::collections::BTreeSet::new();
    for r in &payload.readings {
        // The Python input model validates every row before catalog filtering.
        let date_text = r.date.trim();
        let date = date_text
            .parse::<NaiveDate>()
            .map_err(|_| Error::InvalidRequest)?;
        let day = date
            .signed_duration_since(DateTime::UNIX_EPOCH.date_naive())
            .num_days();
        if date_text.len() != 10
            || date.to_string() != date_text
            || date_text.starts_with("0000")
            || day > now_unix.div_euclid(86_400)
        {
            return Err(Error::InvalidRequest);
        }
        let slug = match r.slug.trim() {
            "" => "(blank)",
            value => value,
        };
        Stream::new(slug, source, r.account_id.as_deref()).map_err(|_| Error::InvalidRequest)?;
        if slug == "(blank)" || !catalog.contains(&slug) {
            skipped.insert(slug.to_owned());
            continue;
        }
        rows.push(WorkerReading {
            platform: slug,
            account_id: r.account_id.as_deref(),
            reading: Reading {
                day,
                balance: r.balance,
                currency: if r.currency.is_empty() {
                    "USD".into()
                } else {
                    r.currency.clone()
                },
                earned: None,
                fx_rate_usd: r.fx_rate_usd,
            },
        });
    }
    let imported = server::import_worker(db, source, &rows, now_unix).map_err(Error::Server)?;
    serde_json::to_vec(&Response {
        status: "ok".into(),
        imported,
        skipped: Some(skipped.into_iter().collect()),
        source: source.into(),
    })
    .map_err(|_| Error::InvalidResponse)
}
