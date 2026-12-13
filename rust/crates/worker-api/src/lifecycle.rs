//! Pure lifecycle decisions over observations for the requested service.
//! See lifecycle.md for the synthetic operation and log inputs.
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::LazyLock;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query},
    http::StatusCode,
    routing::{delete, get, post},
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::Fixture;

pub fn routes() -> Router {
    Router::new()
        .route("/api/containers/{slug}/restart", post(restart))
        .route("/api/containers/{slug}/stop", post(stop))
        .route("/api/containers/{slug}/start", post(start))
        .route("/api/containers/{slug}", delete(remove))
        .route(
            "/api/containers/{slug}/instances/{instance}",
            delete(remove_instance),
        )
        .route("/api/containers/{slug}/logs", get(logs))
        .route("/api/containers/{slug}/image-check", post(image_check))
}

type Params = HashMap<String, String>;
type Error = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, Error>;

fn error(status: u16, detail: impl Into<Value>) -> Error {
    let detail = detail.into();
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
        Json(json!({"detail":detail})),
    )
}

fn coded(status: u16, code: &str, message: impl Into<String>) -> Error {
    let message: String = message.into();
    error(status, json!({"error":code, "message":message}))
}

// Parse strings here so malformed query/path values produce the worker's 422
// envelope, distinct from an integer outside the allowed instance range.
fn invalid(location: &str, key: &str, value: &str, kind: &str) -> Value {
    let message = match kind {
        "int" => "Input should be a valid integer, unable to parse string as an integer",
        "float" => "Input should be a valid number, unable to parse string as a number",
        _ => "Input should be a valid boolean, unable to interpret input",
    };
    json!({"type":format!("{kind}_parsing"),"loc":[location,key],"msg":message,"input":value})
}

/// pydantic's lax integer from a string: surrounding whitespace, an optional
/// sign, ASCII digit groups joined by single underscores and an optional
/// all-zero fraction. A value past i64 saturates for the callers' range checks.
pub(crate) fn int_text(raw: &str) -> Option<i64> {
    let text = raw.trim();
    let whole = match text.split_once('.') {
        Some((whole, fraction)) if !fraction.is_empty() && fraction.bytes().all(|b| b == b'0') => {
            whole
        }
        _ => text,
    };
    let digits = whole.strip_prefix(['+', '-']).unwrap_or(whole);
    if digits
        .split('_')
        .any(|group| group.is_empty() || !group.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let negative = whole.starts_with('-');
    Some(match digits.replace('_', "").parse::<i64>() {
        Ok(n) if negative => -n,
        Ok(n) => n,
        Err(_) if negative => i64::MIN,
        Err(_) => i64::MAX,
    })
}

fn integer(raw: &str, location: &str, key: &str, errors: &mut Vec<Value>) -> i64 {
    int_text(raw).unwrap_or_else(|| {
        errors.push(invalid(location, key, raw, "int"));
        0
    })
}

fn instance(n: i64, errors: Vec<Value>) -> Result<i64, Error> {
    if !errors.is_empty() {
        Err(error(422, errors))
    } else if !(1..=10).contains(&n) {
        Err(error(400, "instance must be between 1 and 10"))
    } else {
        Ok(n)
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Observations {
    #[serde(default = "primary")]
    copies: Vec<CopyInfo>,
    failure: Option<Failure>,
    route_busy: bool,
    restoring: bool,
    removing: bool,
    deploying: bool,
    operating: bool,
    restore_unfinished: bool,
    record_unreadable: bool,
    approved: bool,
    approval_error: Option<String>,
    critical_targets: Option<BTreeMap<String, String>>,
    restore_volumes: Vec<Volume>,
    copy_volume_sources: Vec<String>,
    digests_unavailable: bool,
    proxied: Vec<String>,
    proxy_error: Option<String>,
    deploying_before: BTreeSet<u64>,
    deploying_after: BTreeSet<u64>,
    starts_before: BTreeMap<String, u64>,
    starts_after: BTreeMap<String, u64>,
    latest_id: String,
    latest_digests: Vec<String>,
    pull_error: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Failure {
    Value { message: String },
    Runtime { message: String },
    ContainerRuntime { status: u16, message: String },
    Daemon,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CopyInfo {
    #[serde(default = "one")]
    instance: i64,
    name: Option<String>,
    identity_digest: String,
    route_refused: Option<RouteRefusal>,
    logs: Vec<Chunk>,
    volumes: Vec<Volume>,
    image_ref: String,
    image_id: String,
    repo_digests: Vec<String>,
    container_id: String,
    status: String,
    set_aside: bool,
}

fn one() -> i64 {
    1
}

fn primary() -> Vec<CopyInfo> {
    vec![CopyInfo {
        instance: 1,
        ..Default::default()
    }]
}

#[derive(Deserialize)]
struct RouteRefusal {
    error: String,
    message: String,
}

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    age_hours: f64,
    text: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Volume {
    name: String,
    target: String,
    created: Option<String>,
    age_seconds: Option<f64>,
    final_created: Option<String>,
    failed: bool,
    replaced: bool,
    unverified: bool,
    unread: bool,
}

impl CopyInfo {
    fn name(&self, slug: &str) -> String {
        self.name.clone().unwrap_or_else(|| {
            if self.instance == 1 {
                format!("cashpilot-{slug}")
            } else {
                format!("cashpilot-{slug}-{}", self.instance)
            }
        })
    }

    fn digest(&self) -> Option<&str> {
        (!self.identity_digest.is_empty()).then_some(self.identity_digest.as_str())
    }
}

impl Observations {
    fn read(mut fixture: Value) -> Result<Self, Error> {
        let input = fixture
            .get_mut("lifecycle")
            .map(Value::take)
            .unwrap_or_else(|| json!({}));
        serde_json::from_value(input).map_err(|_| error(500, "Invalid lifecycle observations"))
    }

    fn find(&self, n: i64) -> Option<&CopyInfo> {
        self.copies.iter().find(|c| c.instance == n)
    }

    fn operation(&self, preserve_status: bool) -> Result<(), Error> {
        match &self.failure {
            None => Ok(()),
            Some(Failure::Value { message }) => Err(error(404, message.as_str())),
            Some(Failure::Runtime { message }) => Err(error(503, message.as_str())),
            Some(Failure::ContainerRuntime { status, message }) => Err(error(
                if preserve_status { *status } else { 503 },
                message.as_str(),
            )),
            Some(Failure::Daemon) => Err(daemon_error()),
        }
    }
}

fn daemon_error() -> Error {
    error(503, "The worker's Docker daemon did not answer.")
}

fn missing(slug: &str, n: i64) -> String {
    if n == 1 {
        format!("Container for {slug} not found")
    } else {
        format!("Instance {n} of {slug} not found")
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Restart,
    Stop,
    Start,
}

async fn restart(
    Path(slug): Path<String>,
    Query(params): Query<Params>,
    Extension(Fixture(fixture)): Extension<Fixture>,
) -> Reply {
    change(&slug, params, fixture, Action::Restart)
}

async fn stop(
    Path(slug): Path<String>,
    Query(params): Query<Params>,
    Extension(Fixture(fixture)): Extension<Fixture>,
) -> Reply {
    change(&slug, params, fixture, Action::Stop)
}

async fn start(
    Path(slug): Path<String>,
    Query(params): Query<Params>,
    Extension(Fixture(fixture)): Extension<Fixture>,
) -> Reply {
    change(&slug, params, fixture, Action::Start)
}

fn change(slug: &str, params: Params, fixture: Value, action: Action) -> Reply {
    let mut errors = vec![];
    let n = params
        .get("instance")
        .map_or(1, |raw| integer(raw, "query", "instance", &mut errors));
    let n = instance(n, errors)?;
    let obs = Observations::read(fixture)?;
    if obs.route_busy {
        match action {
            Action::Stop => {
                return Err(error(
                    409,
                    format!(
                        "A deploy of {slug} is still running, so it was not stopped. Stop it again once the deploy is done."
                    ),
                ));
            }
            Action::Restart => {
                return Err(error(
                    409,
                    format!(
                        "A deploy of {slug} is still running, so it was not restarted. Restart it once the deploy has finished."
                    ),
                ));
            }
            Action::Start => {}
        }
    }
    if action != Action::Stop {
        if obs.restoring || obs.removing {
            let work = if obs.restoring { "restore" } else { "removal" };
            return Err(error(
                409,
                format!(
                    "A {work} of {slug} is running on this box, so it was not started. Try again when it ends."
                ),
            ));
        }
        if obs.record_unreadable {
            return Err(error(
                503,
                format!(
                    "The worker could not read its record of restores that did not finish, so {slug} may hold a half-written restore and it was not started. The worker's log says why."
                ),
            ));
        }
        if obs.restore_unfinished {
            return Err(error(
                409,
                format!(
                    "A restore of {slug} did not finish, so its data may be half-written and it was not started. Remove the service with its data (Remove from this box, in the service's dashboard panel, offers it), then restore the backup again."
                ),
            ));
        }
    }
    obs.operation(true)?;
    let copy = obs.find(n).ok_or_else(|| error(404, missing(slug, n)))?;
    if action != Action::Stop
        && let Some(refusal) = &copy.route_refused
    {
        return Err(coded(403, &refusal.error, &refusal.message));
    }
    let status = match action {
        Action::Start => "started",
        Action::Stop => "stopped",
        Action::Restart => "restarted",
    };
    Ok(Json(json!({"status":status})))
}

async fn logs(
    Path(slug): Path<String>,
    Query(params): Query<Params>,
    Extension(Fixture(fixture)): Extension<Fixture>,
) -> Reply {
    let mut errors = vec![];
    let lines = params
        .get("lines")
        .map_or(50, |raw| integer(raw, "query", "lines", &mut errors))
        .min(1000);
    let n = params
        .get("instance")
        .map_or(1, |raw| integer(raw, "query", "instance", &mut errors));
    let hours = params.get("since_hours").map_or(0.0, |raw| {
        raw.trim().parse::<f64>().unwrap_or_else(|_| {
            errors.push(invalid("query", "since_hours", raw, "float"));
            0.0
        })
    });
    let n = instance(n, errors)?;
    let pattern = params.get("match").map(String::as_str).unwrap_or("");
    let filter = if pattern.is_empty() || hours <= 0.0 {
        None
    } else {
        if pattern.chars().count() > 200 {
            return Err(error(400, "match is too long"));
        }
        Some(
            Regex::new(pattern)
                .map_err(|_| error(400, "match is not a valid regular expression"))?,
        )
    };
    let obs = Observations::read(fixture)?;
    obs.operation(false)?;
    let copy = obs.find(n).ok_or_else(|| error(404, missing(&slug, n)))?;
    if let Some(filter) = filter {
        if hours.is_nan() {
            return Err(error(404, "cannot convert float NaN to integer"));
        }
        if lines < 0 {
            return Err(error(404, "maxlen must be non-negative"));
        }
        let logs = grep(&copy.logs, &filter, hours.min(24.0), lines as usize);
        Ok(Json(json!({"logs":logs,"filtered":true})))
    } else {
        // A plain Docker tail preserves the last record's newline. A negative tail means all.
        let text: String = copy.logs.iter().map(|chunk| chunk.text.as_str()).collect();
        let skip = text
            .split_inclusive('\n')
            .count()
            .saturating_sub(usize::try_from(lines).unwrap_or(usize::MAX));
        let tail: String = text.split_inclusive('\n').skip(skip).collect();
        Ok(Json(json!({"logs":tail})))
    }
}

fn grep(chunks: &[Chunk], pattern: &Regex, hours: f64, limit: usize) -> String {
    const MAX_PENDING: usize = 1 << 20;
    let mut kept = VecDeque::with_capacity(limit);
    let mut pending = Vec::new();
    let mut consider = |bytes: &[u8]| {
        let line = String::from_utf8_lossy(bytes);
        if limit > 0 && pattern.is_match(&line) {
            if kept.len() == limit {
                kept.pop_front();
            }
            kept.push_back(line.into_owned());
        }
    };
    for chunk in chunks.iter().filter(|c| c.age_hours <= hours) {
        for part in chunk.text.split_inclusive('\n') {
            if let Some(line) = part.strip_suffix('\n') {
                pending.extend_from_slice(line.as_bytes());
                consider(&pending);
                pending.clear();
            } else {
                pending.extend_from_slice(part.as_bytes());
                if pending.len() > MAX_PENDING {
                    pending.drain(..pending.len() - MAX_PENDING);
                }
            }
        }
    }
    if !pending.is_empty() {
        consider(&pending);
    }
    kept.into_iter().collect::<Vec<_>>().join("\n")
}

#[derive(Default)]
struct VolumeReport<'a> {
    deleted: Vec<&'a str>,
    failed: Vec<&'a str>,
    replaced: Vec<&'a str>,
    unverified: Vec<&'a str>,
    unread: Vec<&'a str>,
}

impl<'a> VolumeReport<'a> {
    fn copy_volumes(&mut self, copy: &'a CopyInfo, sources: &[String]) {
        for volume in &copy.volumes {
            if sources
                .iter()
                .any(|source| volume.name == format!("{source}-{}", copy.instance))
            {
                if volume.failed {
                    self.failed.push(&volume.name);
                } else {
                    self.deleted.push(&volume.name);
                }
            }
        }
    }

    fn write(&self, result: &mut Value, service: bool) {
        if service || !self.deleted.is_empty() {
            result["deleted_volumes"] = json!(self.deleted);
        }
        if service || !self.failed.is_empty() {
            result["failed_volumes"] = json!(self.failed);
        }
        if service && result.get("container").is_some() {
            result["replaced_volumes"] = json!(self.replaced);
            result["unverified_volumes"] = json!(self.unverified);
            result["unread_volumes"] = json!(self.unread);
        }
    }
}

async fn remove_instance(
    Path((slug, raw)): Path<(String, String)>,
    Extension(Fixture(fixture)): Extension<Fixture>,
) -> Reply {
    let mut errors = vec![];
    let n = instance(integer(&raw, "path", "instance", &mut errors), errors)?;
    if n == 1 {
        return Err(error(
            404,
            "The first instance is removed with the service, not on its own",
        ));
    }
    let obs = Observations::read(fixture)?;
    obs.operation(false)?;
    let copy = obs
        .find(n)
        .ok_or_else(|| coded(404, "copy_not_found", missing(&slug, n)))?;
    let mut result = json!({"status":"removed","container":copy.name(&slug)});
    if let Some(digest) = copy.digest() {
        result["identity_digest"] = json!(digest);
    }
    let mut report = VolumeReport::default();
    report.copy_volumes(copy, &obs.copy_volume_sources);
    report.write(&mut result, false);
    Ok(Json(result))
}

struct Removal<'a> {
    volumes: bool,
    allow: bool,
    partial_only: bool,
    reviewed: &'a str,
}

impl<'a> Removal<'a> {
    fn parse(params: &'a Params) -> Result<Self, Error> {
        let mut errors = vec![];
        let mut flag = |key: &str| {
            let Some(raw) = params.get(key) else {
                return false;
            };
            match raw.to_ascii_lowercase().as_str() {
                "true" | "yes" | "on" | "y" | "t" | "1" => true,
                "false" | "no" | "off" | "n" | "f" | "0" => false,
                _ => {
                    errors.push(invalid("query", key, raw, "bool"));
                    false
                }
            }
        };
        let request = Self {
            volumes: flag("delete_volumes"),
            allow: flag("allow_delete_critical"),
            partial_only: flag("only_if_restore_unfinished"),
            reviewed: params.get("critical_set").map(String::as_str).unwrap_or(""),
        };
        if !errors.is_empty() {
            return Err(error(422, errors));
        }
        Ok(request)
    }

    fn check(&self, slug: &str, obs: &Observations) -> Result<(), Error> {
        if self.allow && self.volumes && (!obs.approved || obs.approval_error.is_some()) {
            let reason = obs
                .approval_error
                .as_deref()
                .unwrap_or("The password confirmation is missing or malformed");
            return Err(coded(
                403,
                "step_up_rejected",
                format!("{reason}. Nothing was removed."),
            ));
        }
        let work = if obs.restoring {
            Some("restore")
        } else if obs.deploying {
            Some("deploy")
        } else if obs.operating {
            Some("start, restart or backup")
        } else {
            None
        };
        if let Some(work) = work {
            return Err(error(
                409,
                format!(
                    "A {work} of {slug} is running on this box, so nothing was removed. Try again when it ends."
                ),
            ));
        }
        if obs.record_unreadable {
            return Err(error(
                503,
                format!(
                    "The worker could not read its record of restores that did not finish, so it cannot tell whether {slug}'s data is half-written, and nothing was removed. The worker's log says why."
                ),
            ));
        }
        if self.partial_only && !obs.restore_unfinished {
            return Err(coded(
                409,
                "restore_cleared",
                format!(
                    "No restore of {slug} that did not finish is on this box now, so nothing was removed. Open the service again to see what runs there."
                ),
            ));
        }
        if !self.volumes && obs.restore_unfinished {
            return Err(coded(
                409,
                "restore_unfinished",
                format!(
                    "A restore of {slug} did not finish, so its data volume holds a partial restore and nothing was removed. Remove the service with its data, then restore the backup again."
                ),
            ));
        }
        obs.operation(true)
    }
}

fn mount(target: &str) -> &str {
    let path = target.trim_end_matches('/');
    if path.is_empty() { "/" } else { path }
}

// The approval observation is already scoped to this request. The live set
// still has to equal the reviewed set, even when the live set is now empty.
fn check_critical(
    slug: &str,
    request: &Removal<'_>,
    blocked: &[(&Volume, &str, String)],
) -> Result<(), Error> {
    let entries: BTreeMap<_, _> = blocked
        .iter()
        .map(|(v, _, _)| {
            let created = v
                .created
                .as_deref()
                .filter(|_| v.age_seconds.is_none_or(|age| age >= 2.0));
            (v.name.as_str(), created)
        })
        .collect();
    let mut names: Vec<_> = entries
        .iter()
        .map(|(name, created)| format!("{name}@{}", created.unwrap_or("?")))
        .collect();
    names.sort();
    let set = names.join(",");
    let unreadable = entries.values().any(Option::is_none);
    if (!request.allow && blocked.is_empty())
        || (request.allow && !unreadable && request.reviewed == set)
    {
        return Ok(());
    }
    let targets = if blocked.is_empty() {
        "none now".to_string()
    } else {
        blocked
            .iter()
            .map(|(_, target, _)| *target)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let message = if request.allow && unreadable {
        format!(
            "Docker did not say when it made the critical volume(s) of {slug} ({targets}), or made one in the last 2 seconds, so the worker cannot tell they are the ones you confirmed. Nothing was removed. Try again."
        )
    } else if request.allow && !request.reviewed.is_empty() {
        format!(
            "The critical data of {slug} changed since you confirmed its delete (critical volume(s) now: {targets}). Nothing was removed. Review it and confirm again."
        )
    } else {
        format!("Refusing to delete critical volume(s) for {slug}: {targets}")
    };
    let blocked: Vec<_> = blocked
        .iter()
        .map(|(v, target, holds)| json!({"volume":v.name,"target":target,"holds":holds}))
        .collect();
    Err(error(
        409,
        json!({
            "error":"critical_volume","message":message,"blocked":blocked,"critical_set":set,
            "hint":"Nothing was removed. Back up the listed volumes first. To proceed anyway, repeat the request with allow_delete_critical=true."
        }),
    ))
}

fn service_volumes<'a>(
    slug: &str,
    request: &Removal<'_>,
    obs: &'a Observations,
    report: &mut VolumeReport<'a>,
) -> Result<(), Error> {
    let mut volumes = vec![];
    let mut blocked = vec![];
    if let Some(primary) = obs.find(1) {
        let mut replaced = vec![];
        for v in primary.volumes.iter().filter(|v| !v.name.is_empty()) {
            volumes.push(v);
            let target = mount(&v.target);
            let holds = match &obs.critical_targets {
                None => Some(format!(
                    "Cannot determine whether this volume is critical: '{slug}' is not in the catalog on this worker. Refusing to delete something that might be irreplaceable."
                )),
                Some(catalog) => catalog
                    .iter()
                    .find(|(key, _)| mount(key) == target)
                    .map(|(_, holds)| holds.clone()),
            };
            if let Some(holds) = holds {
                blocked.push((v, target, holds));
            }
            if request.partial_only && v.replaced {
                replaced.push(v.name.as_str());
            }
        }
        if !replaced.is_empty() {
            replaced.sort();
            let names = replaced.join(", ");
            let message = if replaced.len() == 1 {
                format!(
                    "The volume {names} that {slug} mounts is not the one the restore that did not finish made: another client replaced it, so nothing was removed. Check it yourself."
                )
            } else {
                format!(
                    "The volumes {names} that {slug} mounts are not the ones the restore that did not finish made: another client replaced them, so nothing was removed. Check them yourself."
                )
            };
            return Err(coded(409, "restore_cleared", message));
        }
    }
    if obs.restore_unfinished {
        let mut held: Vec<_> = obs.restore_volumes.iter().collect();
        held.sort_by_key(|&v| v.name.as_str());
        for v in held {
            if volumes.iter().any(|m| m.name == v.name) {
                // Another client's volume under the name is an ordinary mount.
                if !v.replaced && !blocked.iter().any(|(m, _, _)| m.name == v.name) {
                    blocked.push((
                        v,
                        v.name.as_str(),
                        format!("what a restore of {slug} that did not finish wrote"),
                    ));
                }
            } else if v.replaced || v.unverified || v.unread {
                report.failed.push(&v.name);
                if v.replaced {
                    report.replaced.push(&v.name);
                }
                if v.unverified {
                    report.unverified.push(&v.name);
                }
                if v.unread {
                    report.unread.push(&v.name);
                }
            } else {
                volumes.push(v);
                blocked.push((
                    v,
                    v.name.as_str(),
                    format!("what a restore of {slug} that did not finish wrote"),
                ));
            }
        }
    }
    check_critical(slug, request, &blocked)?;
    for v in volumes {
        // An empty final stamp is a volume already gone: deleted, as NotFound.
        if v.final_created.as_deref() == Some("") {
            report.deleted.push(&v.name);
            continue;
        }
        let changed = blocked.iter().any(|(m, _, _)| {
            m.name == v.name && v.final_created.is_some() && v.final_created != m.created
        });
        if changed {
            report.replaced.push(&v.name);
        }
        if changed || v.failed {
            report.failed.push(&v.name);
        } else {
            report.deleted.push(&v.name);
        }
    }
    Ok(())
}

fn proxy_cleanup(slug: &str, obs: &Observations) -> Option<String> {
    if let Some(message) = &obs.proxy_error {
        static USERINFO: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"([a-zA-Z][a-zA-Z0-9+.-]*://)[^/\s'"]*@"#).unwrap());
        return Some(
            USERINFO
                .replace_all(message, "$1")
                .chars()
                .take(300)
                .collect(),
        );
    }
    // The union catches deploys that started and finished during cleanup.
    let mut held = obs.deploying_before.clone();
    held.extend(&obs.deploying_after);
    for (id, n) in &obs.starts_after {
        if obs.starts_before.get(id) != Some(n)
            && let Ok(pid) = id.parse::<u64>()
        {
            held.insert(pid);
        }
    }
    if held.is_empty() {
        return None;
    }
    let ids = held
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "A deploy of {slug} through proxy {ids} ran during this removal on this worker"
    ))
}

async fn remove(
    Path(slug): Path<String>,
    Query(params): Query<Params>,
    Extension(Fixture(fixture)): Extension<Fixture>,
) -> Reply {
    let request = Removal::parse(&params)?;
    let obs = Observations::read(fixture)?;
    request.check(&slug, &obs)?;
    let primary = obs.find(1);
    let retry = primary.is_none() && !obs.restore_unfinished;
    if retry && (request.volumes || request.partial_only) {
        return Err(error(404, missing(&slug, 1)));
    }
    let mut result = json!({"status":"removed"});
    let mut report = VolumeReport::default();
    if !retry {
        let name = primary
            .map(|c| c.name(&slug))
            .unwrap_or_else(|| format!("cashpilot-{slug}.restore"));
        result["container"] = json!(name);
        if request.volumes {
            service_volumes(&slug, &request, &obs, &mut report)?;
        }
    }
    let mut digests = BTreeMap::new();
    let mut extras = vec![];
    for copy in obs.copies.iter().filter(|copy| copy.instance > 1) {
        extras.push(copy.name(&slug));
        if !obs.digests_unavailable
            && let Some(digest) = copy.digest()
        {
            digests.insert(copy.instance.to_string(), digest);
        }
        if request.volumes {
            report.copy_volumes(copy, &obs.copy_volume_sources);
        }
    }
    if !digests.is_empty() {
        result["identity_digests"] = json!(digests);
    }
    if !extras.is_empty() {
        result["extra_instances"] = json!(extras);
    }
    let proxy_error = proxy_cleanup(&slug, &obs);
    if let Some(message) = proxy_error {
        if retry && !message.is_empty() {
            return Err(error(503, message));
        }
        result["proxied_error"] = json!(message);
    }
    if obs.proxy_error.is_none() && !obs.proxied.is_empty() {
        result["proxied"] = json!(obs.proxied);
    }
    if retry && extras.is_empty() && result.get("proxied").is_none() {
        return Err(error(404, missing(&slug, 1)));
    }
    report.write(&mut result, true);
    Ok(Json(result))
}

fn repository(name: &str) -> String {
    let mut parts: Vec<_> = name.split('/').collect();
    if parts[0] == "index.docker.io" {
        parts[0] = "docker.io";
    }
    if parts.len() == 1 || (!parts[0].contains(['.', ':']) && parts[0] != "localhost") {
        parts.insert(0, "docker.io");
    }
    if parts[0] == "docker.io" && parts.len() == 2 {
        parts.insert(1, "library");
    }
    parts.join("/")
}

fn digest<'a>(reference: &str, digests: &'a [String]) -> &'a str {
    let repo = match reference.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => name,
        _ => reference,
    };
    let repo = repository(repo);
    digests
        .iter()
        .filter_map(|entry| entry.split_once('@'))
        .find(|(name, _)| repository(name) == repo)
        .map_or("", |(_, hash)| hash)
}

fn image_error(status: u16, message: &str) -> Error {
    static USERINFO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)(\b[a-z][a-z0-9+.-]*://)[^/?#\s@"]+@"#).unwrap());
    static QUERY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)(https?://[^\s?#'"]+)\?[^\s'"]*"#).unwrap());
    let cleaned = USERINFO.replace_all(message, "${1}<redacted>@");
    let cleaned = QUERY.replace_all(&cleaned, "${1}?<redacted>");
    coded(
        status,
        "image_check_failed",
        cleaned.chars().take(400).collect::<String>(),
    )
}

async fn image_check(
    Path(slug): Path<String>,
    Extension(Fixture(fixture)): Extension<Fixture>,
) -> Reply {
    let obs = Observations::read(fixture)?;
    match &obs.failure {
        Some(Failure::ContainerRuntime { status, message }) => {
            return Err(image_error(*status, message));
        }
        Some(Failure::Runtime { message }) => return Err(image_error(503, message)),
        _ => obs.operation(true)?,
    }
    let found: Vec<_> = obs
        .copies
        .iter()
        .filter(|c| !c.set_aside || c.status == "running")
        .collect();
    let first = found.first().ok_or_else(|| error(404, missing(&slug, 1)))?;
    let reference = first.image_ref.as_str();
    if found.iter().any(|c| c.image_ref != reference) {
        return Ok(Json(
            json!({"floating":false,"reason":"its copies run different images"}),
        ));
    }
    let trimmed = reference.trim();
    if trimmed.is_empty() || trimmed.contains('@') || trimmed.starts_with("sha256:") {
        return Ok(Json(json!({"floating":false,"ref":reference})));
    }
    if let Some(reason) = &obs.pull_error {
        let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        return Err(image_error(
            502,
            &format!("Could not check {reference}: {reason}"),
        ));
    }
    let containers: Vec<_> = found
        .iter()
        .map(|copy| {
            let mut item = json!({
                "instance": copy.instance,
                "container_id": copy.container_id,
                "status": copy.status,
                "image_id": copy.image_id,
                "digest": digest(reference, &copy.repo_digests)
            });
            if copy.set_aside {
                item["set_aside"] = json!(true);
            }
            item
        })
        .collect();
    Ok(Json(json!({"floating":true,"ref":reference,
        "latest":{"id":obs.latest_id,"digest":digest(reference,&obs.latest_digests)},
        "containers":containers})))
}
