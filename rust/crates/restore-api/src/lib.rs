//! In-memory, metadata-only replay of the dashboard restore decisions.
#![forbid(unsafe_code)]
mod preview;

use axum::{
    Extension, Json, Router,
    body::{HttpBody, to_bytes},
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use chrono::DateTime;
use preview::{Record, Source, Worker};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

const MAX_BYTES: u64 = 65 * 1024 * 1024;
const MAX_HEADER: u64 = 64 * 1024;
const SLOTS: usize = 4;
const TTL: i64 = 900;
const TOO_LARGE: &str = "This file is larger than any backup CashPilot makes.";
const BAD_OBJECT: &str = "Expected a JSON object.";

#[derive(Clone)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Default)]
pub struct Fixture(pub Value);

#[derive(Debug)]
pub struct Error {
    pub status: u16,
    pub detail: Value,
}

fn error(status: u16, detail: impl Into<Value>) -> Error {
    Error {
        status,
        detail: detail.into(),
    }
}

fn unavailable() -> Error {
    error(
        501,
        "Restore is available only with synthetic simulation observations.",
    )
}

fn owner(caller: Option<&Caller>) -> Result<i64, Error> {
    let user = caller.ok_or_else(|| error(401, "Not authenticated"))?;
    match user.role.as_str() {
        "reader" => Err(error(403, "Read-only token")),
        "fleet" => Err(error(403, "The fleet key only enrolls workers")),
        "owner" if user.uid > 0 => Ok(user.uid),
        "owner" => Err(error(
            403,
            "Sign in to the dashboard as the owner to see device ids",
        )),
        _ => Err(error(403, "Owner access required")),
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Metadata {
    bytes: u64,
    sha256: String,
    stalled: bool,
    header_bytes: u64,
    valid_header: bool,
    version: Option<i64>,
    mode: String,
    slug: Value,
    made_on: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum StepUp {
    #[default]
    Missing,
    Failed,
    Limited,
    Confirmed,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Outcome {
    Changed,
    NotEnrolled,
    VolumeExists,
    Unreachable,
    Dropped,
    Timeout,
    Restored {
        files: u64,
        started: bool,
        here: Option<String>,
    },
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Observations {
    simulation: bool,
    now: i64,
    receiving: usize,
    inflight: Option<String>,
    missing: Vec<String>,
    upload: Option<Metadata>,
    workers: Vec<Worker>,
    ledger: Vec<Record>,
    phrase_present: bool,
    step_up: StepUp,
    plain_http_now: bool,
    outcome: Option<Outcome>,
}

impl Fixture {
    fn observations(&self) -> Result<Observations, Error> {
        let mut state = Observations::deserialize(&self.0).map_err(|_| unavailable())?;
        if !state.simulation || DateTime::from_timestamp(state.now, 0).is_none() {
            return Err(unavailable());
        }
        if let Some(inflight) = &mut state.inflight {
            inflight.make_ascii_lowercase();
        }
        for record in &mut state.ledger {
            record.sha256.make_ascii_lowercase();
            if let Some(origin) = &mut record.origin
                && !origin.is_empty()
            {
                *origin = format!("f:{origin}");
            }
        }
        Ok(state)
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Selection {
    upload_id: Value,
    worker_id: Value,
    confirm_name: Value,
    allow_plain_http: Value,
}

struct Upload {
    uid: i64,
    created: i64,
    slug: String,
    bytes: u64,
    sha256: String,
    made_on: Option<String>,
}

impl Metadata {
    fn validate(self, uid: i64, created: i64) -> Result<Upload, Error> {
        if self.bytes > MAX_BYTES {
            return Err(error(413, TOO_LARGE));
        }
        if self.stalled {
            return Err(error(
                408,
                "The file stopped arriving, so it was not kept. Check the file again.",
            ));
        }
        if self.bytes < 4 || !(1..=MAX_HEADER).contains(&self.header_bytes) {
            return Err(error(400, "Not a CashPilot backup bundle."));
        }
        if !self.valid_header || self.bytes < 4 + self.header_bytes {
            return Err(error(400, "Not a CashPilotClub backup bundle."));
        }
        if self.version != Some(1) {
            let version = self
                .version
                .map_or_else(|| "None".to_owned(), |v| v.to_string());
            return Err(error(400, format!("Unsupported bundle version {version}.")));
        }
        if self.mode != "passphrase" {
            return Err(error(
                400,
                "This file is sealed to a key, not a passphrase. Its private key never goes through the dashboard: restore it with the command line steps in the backup guide.",
            ));
        }
        let slug = self.slug.as_str().unwrap_or_default();
        preview::service(slug)?;
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(unavailable());
        }
        Ok(Upload {
            uid,
            created,
            slug: slug.to_owned(),
            bytes: self.bytes,
            sha256: self.sha256.to_ascii_lowercase(),
            made_on: self.made_on,
        })
    }
}

/// One disposable simulation. Reuse it for related requests, including Desktop replays.
#[derive(Default)]
pub struct Simulation {
    next: u64,
    uploads: HashMap<String, Upload>,
    records: Vec<Record>,
    /// Ledger rows a successful retry settled: the pending rows of that file
    /// on that worker present in the ledger when it succeeded.
    settled: Vec<(String, String, i64, i64, Option<String>)>,
}

impl Simulation {
    fn sweep(&mut self, obs: &Observations) {
        self.uploads.retain(|id, entry| {
            obs.inflight.as_ref() == Some(&entry.sha256)
                || (obs.now.saturating_sub(entry.created) < TTL && !obs.missing.contains(id))
        });
    }

    /// The supplied length is a header observation. No file or stream is accepted.
    pub fn upload(
        &mut self,
        caller: Option<&Caller>,
        fixture: &Fixture,
        declared: &str,
        empty_body: bool,
    ) -> Result<Value, Error> {
        let uid = owner(caller)?;
        let obs = fixture.observations()?;
        self.upload_observed(uid, obs, declared, empty_body)
    }

    fn upload_observed(
        &mut self,
        uid: i64,
        mut obs: Observations,
        declared: &str,
        empty_body: bool,
    ) -> Result<Value, Error> {
        self.sweep(&obs);
        if self.uploads.len().saturating_add(obs.receiving) >= SLOTS {
            return Err(error(
                429,
                "Too many backup files are waiting. Try again in a few minutes.",
            ));
        }
        if !declared.is_empty()
            && declared.bytes().all(|b| b.is_ascii_digit())
            && declared.parse::<u64>().unwrap_or(u64::MAX) > MAX_BYTES
        {
            return Err(error(413, TOO_LARGE));
        }
        if !empty_body {
            return Err(error(400, "Only synthetic upload metadata is supported."));
        }
        let entry = obs
            .upload
            .take()
            .ok_or_else(unavailable)?
            .validate(uid, obs.now)?;
        self.next += 1;
        let id = format!("simulation-{}", self.next);
        let preview = self.preview(&obs, &entry)?;
        let result = preview.response(&id, &entry);
        self.uploads.insert(id, entry);
        Ok(result)
    }

    /// Accept only public selection fields. The host supplies any observed gate results.
    pub fn restore(
        &mut self,
        caller: Option<&Caller>,
        fixture: &Fixture,
        json_body: &[u8],
    ) -> Result<Value, Error> {
        let uid = owner(caller)?;
        let obs = fixture.observations()?;
        self.restore_observed(uid, obs, json_body)
    }

    fn restore_observed(
        &mut self,
        uid: i64,
        obs: Observations,
        json_body: &[u8],
    ) -> Result<Value, Error> {
        if json_body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
            return Err(error(400, BAD_OBJECT));
        }
        let body: Selection =
            serde_json::from_slice(json_body).map_err(|_| error(400, BAD_OBJECT))?;
        self.sweep(&obs);
        let id = body.upload_id.as_str().unwrap_or_default();
        let entry = self
            .uploads
            .get(id)
            .filter(|e| e.uid == uid)
            .ok_or_else(|| error(404, "That backup file is no longer here. Choose it again."))?;
        if obs.inflight.is_some() {
            return Err(error(
                409,
                "A backup is already being restored. Wait for that restore to end, then try again.",
            ));
        }
        let worker_id = body
            .worker_id
            .as_i64()
            .ok_or_else(|| error(400, "worker_id must be a number."))?;
        let view = self.preview(&obs, entry)?;
        let worker = view.check(worker_id, &body, &entry.slug, &obs)?;
        // An unobserved operation must never be reported as having happened.
        let outcome = obs.outcome.ok_or_else(unavailable)?;
        let entry = self.uploads.remove(id).expect("validated upload");
        let mut row = Record {
            slug: entry.slug,
            sha256: entry.sha256,
            worker_id,
            source: Source::Pending,
            origin: Some(view.origin.unwrap_or_else(|| format!("g:{id}"))),
            here: None,
            first_seen: obs.now,
            last_seen: Some(obs.now),
        };
        match outcome {
            Outcome::Changed => Err(error(
                409,
                "The uploaded file changed on disk. Choose it again.",
            )),
            Outcome::NotEnrolled => Err(error(
                409,
                "This worker has not finished enrolling, so it cannot check a password confirmation. Wait for its next heartbeat and try again.",
            )),
            _ if obs.plain_http_now && body.allow_plain_http != true => Err(error(
                400,
                json!({"error":"restore_plain_http", "message":format!("{worker} is reached over plain HTTP now, so the passphrase would cross your network unencrypted. Nothing was sent. Tick the checkbox that accepts this, or give that worker an HTTPS address.")}),
            )),
            Outcome::VolumeExists => {
                let volume = view
                    .service
                    .mounts
                    .values()
                    .next()
                    .expect("validated volume");
                Err(error(
                    409,
                    format!(
                        "The volume {volume} already exists on this box. A restore never writes into an existing volume: if it holds nothing you need, remove it, then restore."
                    ),
                ))
            }
            Outcome::Unreachable => Err(error(503, "Worker communication failed")),
            Outcome::Dropped | Outcome::Timeout => {
                self.records.push(row);
                let detail = if matches!(outcome, Outcome::Dropped) {
                    "The connection to the worker dropped before it answered. It may still be working on it; check the worker."
                } else {
                    "The worker did not answer within 330 s. It may still be working on it; check the worker."
                };
                Err(error(504, detail))
            }
            Outcome::Restored {
                files,
                started,
                here,
            } => {
                // Only attempts already written when this one succeeded are
                // settled; a pending row written later is a newer attempt.
                self.settled.extend(
                    obs.ledger
                        .iter()
                        .filter(|r| {
                            r.source == Source::Pending
                                && r.sha256 == row.sha256
                                && r.worker_id == worker_id
                        })
                        .map(Record::key),
                );
                self.records.retain(|r| {
                    !(r.source == Source::Pending
                        && r.sha256 == row.sha256
                        && r.worker_id == worker_id)
                });
                row.source = Source::Restore;
                row.here = here;
                self.records.push(row);
                Ok(
                    json!({"status":"restored","service":view.service.name,"worker":worker,
                    "files":files,"targets":view.service.mounts.keys().collect::<Vec<_>>(),"started":started}),
                )
            }
        }
    }
}

type Shared = Arc<Mutex<Simulation>>;

pub fn routes() -> Router {
    Router::new()
        .route("/api/restore/upload", post(upload))
        .route("/api/restore", post(restore))
        .with_state(Shared::default())
}

fn response(result: Result<Value, Error>) -> Response {
    let mut response = match result {
        Ok(body) => Json(body).into_response(),
        Err(err) => (
            StatusCode::from_u16(err.status).expect("fixed status"),
            Json(json!({"detail":err.detail})),
        )
            .into_response(),
    };
    response
        .headers_mut()
        .insert("x-cashpilot-dry-run", "true".parse().unwrap());
    response
}

async fn upload(
    State(state): State<Shared>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    request: Request,
) -> Response {
    let uid = match owner(caller.as_ref().map(|c| &c.0)) {
        Ok(uid) => uid,
        Err(err) => return response(Err(err)),
    };
    let obs = match fixture.map(|f| f.0).unwrap_or_default().observations() {
        Ok(obs) => obs,
        Err(err) => return response(Err(err)),
    };
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let empty = request.body().is_end_stream() || to_bytes(request.into_body(), 0).await.is_ok();
    response(
        state
            .lock()
            .map_err(|_| unavailable())
            .and_then(|mut s| s.upload_observed(uid, obs, &declared, empty)),
    )
}

async fn restore(
    State(state): State<Shared>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    request: Request,
) -> Response {
    let uid = match owner(caller.as_ref().map(|c| &c.0)) {
        Ok(uid) => uid,
        Err(err) => return response(Err(err)),
    };
    let obs = match fixture.map(|f| f.0).unwrap_or_default().observations() {
        Ok(obs) => obs,
        Err(err) => return response(Err(err)),
    };
    let Ok(bytes) = to_bytes(request.into_body(), 16 * 1024).await else {
        return response(Err(error(400, BAD_OBJECT)));
    };
    response(
        state
            .lock()
            .map_err(|_| unavailable())
            .and_then(|mut s| s.restore_observed(uid, obs, &bytes)),
    )
}
