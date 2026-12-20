//! `migrate-owners`: the one-shot migration to the socket proxy's owner isolation, ported line by
//! line from 3.x `app/owner_migrate.py`.
//!
//! The proxy lets the worker touch only containers, volumes and networks that carry
//! `cashpilot.deployed-by=worker`. Docker cannot add a label to an existing volume or network, so
//! what an older release made without it would become unusable through the proxy.
//!
//! This runs from the compose file with the host's raw socket, before the proxy starts, and does
//! three jobs (`app/owner_migrate.py:10-24`):
//!
//! - copies each compose volume the file renamed from its old name into its new, labelled one,
//!   and leaves the old one;
//! - recreates an unlabelled fence network with the label, and puts its containers back on it;
//! - moves every named volume a worker container uses onto a labelled volume of the same name:
//!   the container is stopped, the volume copied to a backup and verified, the container removed,
//!   the volume recreated with the label, the backup copied back and verified, and the container
//!   recreated as it was.
//!
//! Every step is recorded in the state folder before the next one starts, so a run killed at any
//! point is finished by the next one, including a run of the 3.x migrator: the records and the
//! copy digests have the 3.x shape. Backups and old volumes are never deleted.

pub mod cli;
pub mod copy;
pub mod engine;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

pub use crate::runtime::{OWNER, OWNER_LABEL};

/// On a backup volume: the volume whose data it holds (`app/owner_migrate.py:43`).
pub const BACKUP_LABEL: &str = "cashpilot.backup-of";
pub const BACKUP_SUFFIX: &str = "-pre-isolation";
/// On every helper container, so a leftover from a killed run can be found.
pub const HELPER_LABEL: &str = "cashpilot.migrate";
pub const HELPER_NAME: &str = "cashpilot-migrate-copy";
/// On each container the migration recreates: the id of the one it replaces.
pub const RECREATED_LABEL: &str = "cashpilot.migrated-from";
/// The fence network's own label (`app/lan_fence.py` `NETWORK_LABEL`).
pub const FENCE_LABEL: &str = "cashpilot.isolation";
/// Docker's own networks: they carry no labels and cannot be recreated.
pub const BUILTIN_NETWORKS: [&str; 4] = ["bridge", "host", "none", "default"];
/// Labels of the short-lived containers older workers left behind on a crash.
pub const HELPER_KINDS: [&str; 2] = ["cashpilot.updater", "cashpilot.probe"];
/// `app/constants.py:LABEL_STATE_CREATED`.
pub const LABEL_STATE_CREATED: &str = "cashpilot.state-created";
/// `app/constants.py:CASHPILOT_DEPLOYED`.
pub const CASHPILOT_DEPLOYED: [&str; 2] = ["worker", "direct"];
/// The copy helper's entry in the 4.0 worker image. 3.x ran `python -c COPY_SCRIPT`; the 4.0
/// image has no Python, so the same job is `cashpilot-worker migrate-copy` (see [`copy`]).
pub const COPY_ENTRYPOINT: [&str; 2] = ["/app/cashpilot-worker", "migrate-copy"];
/// The helper's argument for a digest of `/from` alone, with nothing mounted to write.
pub const DIGEST_MODE: &str = "digest";

/// A Docker call that failed. `NotFound` is docker-py's `docker.errors.NotFound`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    NotFound(String),
    Other(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(m) | Self::Other(m) => f.write_str(m),
        }
    }
}

/// Why a step stopped: `Left` is 3.x `LeftAlone` (a warning: something else shares it), `Error`
/// is every other exception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    Left(String),
    Error(String),
}

impl Fault {
    pub fn message(&self) -> &str {
        match self {
            Self::Left(m) | Self::Error(m) => m,
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl From<EngineError> for Fault {
    fn from(e: EngineError) -> Self {
        Self::Error(e.to_string())
    }
}

impl From<io::Error> for Fault {
    fn from(e: io::Error) -> Self {
        Self::Error(e.to_string())
    }
}

type Step<T> = Result<T, Fault>;

/// One of the run's jobs, given the compose volume pairs.
type Job<M> = fn(&mut M, &[(String, String)]) -> Step<()>;

fn error<T>(message: impl Into<String>) -> Step<T> {
    Err(Fault::Error(message.into()))
}

/// The Docker calls the migration makes, in docker-py's terms. Container and volume values are
/// Docker's own inspect JSON (docker-py `Model.attrs`); a container list returns the full inspect
/// of each, as docker-py's `containers.list` does.
pub trait Engine {
    /// The daemon's API version (docker-py `version="auto"`).
    fn api_version(&self) -> String;
    fn containers(&self, all: bool, filters: &Value) -> Result<Vec<Value>, EngineError>;
    fn container(&self, reference: &str) -> Result<Value, EngineError>;
    fn stop(&self, id: &str) -> Result<(), EngineError>;
    fn start(&self, id: &str) -> Result<(), EngineError>;
    /// `remove(force=True)`.
    fn remove_container(&self, id: &str) -> Result<(), EngineError>;
    fn create_container(&self, name: &str, body: &Value) -> Result<String, EngineError>;
    fn wait(&self, id: &str) -> Result<Value, EngineError>;
    /// stdout and stderr, demultiplexed, in order.
    fn logs(&self, id: &str) -> Result<Vec<u8>, EngineError>;
    /// Volumes carrying every `key=value` label given.
    fn volumes(&self, labels: &[String]) -> Result<Vec<Value>, EngineError>;
    fn volume(&self, name: &str) -> Result<Value, EngineError>;
    fn create_volume(&self, name: &str, labels: &Value) -> Result<(), EngineError>;
    fn remove_volume(&self, name: &str) -> Result<(), EngineError>;
    /// Networks carrying the label `label` (any value).
    fn networks(&self, label: &str) -> Result<Vec<Value>, EngineError>;
    fn network(&self, reference: &str) -> Result<Value, EngineError>;
    /// Returns the new network's id.
    fn create_network(&self, body: &Value) -> Result<String, EngineError>;
    fn remove_network(&self, id: &str) -> Result<(), EngineError>;
    fn connect(&self, network: &str, container: &str, endpoint: &Value) -> Result<(), EngineError>;
    /// `disconnect(container, force=True)`.
    fn disconnect(&self, network: &str, container: &str) -> Result<(), EngineError>;
    fn image_id(&self, reference: &str) -> Result<String, EngineError>;
}

fn labels_of(labels: Option<&Value>) -> Option<&Map<String, Value>> {
    labels.and_then(Value::as_object)
}

/// `owned(labels)`: carries `cashpilot.deployed-by=worker`.
pub fn owned(labels: Option<&Value>) -> bool {
    labels_of(labels)
        .and_then(|m| m.get(OWNER_LABEL))
        .and_then(Value::as_str)
        == Some(OWNER)
}

/// `ours(labels)`: deployed by the worker, or by the pre-worker deploy path ("direct").
pub fn ours(labels: Option<&Value>) -> bool {
    labels_of(labels)
        .and_then(|m| m.get(OWNER_LABEL))
        .and_then(Value::as_str)
        .is_some_and(|v| CASHPILOT_DEPLOYED.contains(&v))
}

/// The volume a backup volume holds the data of (`cashpilot.backup-of`).
fn backup_of(volume: &Value) -> Option<&str> {
    volume
        .get("Labels")
        .and_then(|l| l.get(BACKUP_LABEL))
        .and_then(Value::as_str)
}

/// What a record says about the unlabelled volume now at its name, before any container is
/// asked. A label-less volume alone proves nothing: once the restore removed the original,
/// another volume can take the name, and copying it would wipe the only backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Claim {
    /// `cut_over: false`: nothing was removed yet.
    Original,
    /// `cut_over: true`: the removal may have happened, whatever the creation times say.
    CutOver,
    /// A 3.x record: it has no mark, so only positive evidence makes the volume the original.
    Unknown,
}

fn claim(record: &Value) -> Claim {
    match record.get("cut_over") {
        Some(Value::Bool(false)) => Claim::Original,
        None => Claim::Unknown,
        Some(_) => Claim::CutOver,
    }
}

/// 3.x `record["digest"]["digest"]`: a record without the backup's digest cannot verify the
/// restore, so nothing is removed on its word.
fn recorded_digest(record: &Value, vol: &str) -> Step<String> {
    match record
        .get("digest")
        .and_then(|d| d.get("digest"))
        .and_then(Value::as_str)
    {
        Some(d) if !d.is_empty() => Ok(d.to_owned()),
        _ => error(format!(
            "the record of {vol} holds no digest of its backup {}; {vol} was not used. Both are kept.",
            text(record, "backup")
        )),
    }
}

/// An unlabelled volume at `vol` that the record cannot show to be the original, and that does
/// not hold the recorded data. The original may or may not be removed, so it never says which.
fn not_the_original(vol: &str, backup: &str, recorded: &str) -> Fault {
    Fault::Error(format!(
        "{vol} is not the volume whose data {backup} holds, or it changed since that copy: it does not hold \
         what was copied (sha256 {recorded}). The migration may already have removed the original, so \
         {backup} may be the only copy: nothing was removed or copied, and both are kept. Check what {vol} \
         holds, rename or remove it if it is not the original, and run docker compose up -d again."
    ))
}

pub fn backup_name(volume: &str) -> String {
    format!("{volume}{BACKUP_SUFFIX}")
}

/// Python truthiness of a JSON value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn object(v: Option<&Value>) -> Map<String, Value> {
    v.and_then(Value::as_object).cloned().unwrap_or_default()
}

/// docker-py `Container.name`.
fn name_of(c: &Value) -> String {
    text(c, "Name").trim_start_matches('/').to_owned()
}

fn id_of(c: &Value) -> String {
    text(c, "Id").to_owned()
}

/// docker-py `Container.labels`: `Config.Labels or {}`.
fn container_labels(c: &Value) -> Option<&Value> {
    c.get("Config").and_then(|cfg| cfg.get("Labels"))
}

/// docker-py `Container.status`: `State.Status`.
fn status_of(c: &Value) -> &str {
    match c.get("State") {
        Some(Value::Object(s)) => s.get("Status").and_then(Value::as_str).unwrap_or(""),
        Some(Value::String(s)) => s,
        _ => "",
    }
}

fn networks_of(c: &Value) -> Map<String, Value> {
    object(c.get("NetworkSettings").and_then(|n| n.get("Networks")))
}

/// `_namespace_of`: the container whose network namespace this one shares, if any.
pub fn namespace_of(info: &Value) -> Option<String> {
    let mode = info
        .get("HostConfig")
        .and_then(|h| h.get("NetworkMode"))
        .and_then(Value::as_str)
        .unwrap_or("");
    mode.strip_prefix("container:").map(ToOwned::to_owned)
}

/// The last 400 characters of a helper's output.
fn tail(out: &str) -> String {
    let chars: Vec<char> = out.chars().collect();
    chars[chars.len().saturating_sub(400)..].iter().collect()
}

fn short_id(id: &str) -> &str {
    id.get(..12).unwrap_or(id)
}

fn version_gte(version: &str, floor: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> { s.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    parse(version) >= parse(floor)
}

/// docker-py `_post_json` drops the top-level keys whose value is `None`.
fn without_top_level_nulls(body: Value) -> Value {
    match body {
        Value::Object(map) => {
            Value::Object(map.into_iter().filter(|(_, v)| !v.is_null()).collect())
        }
        other => other,
    }
}

/// docker-py `EndpointConfig` (7.x): only the fields that are set.
pub fn endpoint_config(
    aliases: Option<&Value>,
    links: Option<&Value>,
    ipv4: Option<&str>,
    ipv6: Option<&str>,
    link_local_ips: Option<&Value>,
    driver_opt: Option<&Value>,
    mac_address: Option<&str>,
) -> Value {
    let mut ep = Map::new();
    if truthy(aliases) {
        ep.insert("Aliases".into(), aliases.cloned().unwrap_or(Value::Null));
    }
    if truthy(links) {
        ep.insert("Links".into(), links.cloned().unwrap_or(Value::Null));
    }
    let mut ipam = Map::new();
    if let Some(v4) = ipv4.filter(|s| !s.is_empty()) {
        ipam.insert("IPv4Address".into(), json!(v4));
    }
    if let Some(v6) = ipv6.filter(|s| !s.is_empty()) {
        ipam.insert("IPv6Address".into(), json!(v6));
    }
    if let Some(mac) = mac_address.filter(|s| !s.is_empty()) {
        ep.insert("MacAddress".into(), json!(mac));
    }
    if let Some(ips) = link_local_ips.filter(|v| !v.is_null()) {
        ipam.insert("LinkLocalIPs".into(), ips.clone());
    }
    if !ipam.is_empty() {
        ep.insert("IPAMConfig".into(), Value::Object(ipam));
    }
    if truthy(driver_opt) {
        ep.insert(
            "DriverOpts".into(),
            driver_opt.cloned().unwrap_or(Value::Null),
        );
    }
    Value::Object(ep)
}

/// `CASHPILOT_MIGRATE_COMPOSE_VOLUMES` parsed like `_pairs`: `old=new` items, comma separated.
pub fn pairs(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for item in raw.split(',') {
        let item = item.trim();
        if let Some((old, new)) = item.split_once('=')
            && !old.is_empty()
            && !new.is_empty()
        {
            out.push((old.to_owned(), new.to_owned()));
        }
    }
    out
}

/// Sort object keys recursively, like `json.dumps(sort_keys=True)`.
fn sorted_keys(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), sorted_keys(&map[k]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_keys).collect()),
        other => other.clone(),
    }
}

/// One JSON file per record, written atomically, in the state folder (`State`). The folder is
/// root's only: the records hold each migrated container's settings, earner credentials among
/// them, so folders are 0700 and files 0600 (3.x sets `umask 077`).
pub struct State {
    root: PathBuf,
}

impl State {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, kind: &str, key: &str) -> io::Result<PathBuf> {
        if key.is_empty() || key == "." || key == ".." || key.contains(['/', '\\', '\0']) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not a state record name: {key:?}"),
            ));
        }
        Ok(self.root.join(kind).join(format!("{key}.json")))
    }

    pub fn get(&self, kind: &str, key: &str) -> io::Result<Option<Value>> {
        let path = self.path(kind, key)?;
        match fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str(&raw)
                .map(Some)
                .map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn put(&self, kind: &str, key: &str, record: &Value) -> io::Result<()> {
        let path = self.path(kind, key)?;
        let parent = path.parent().expect("record path has a folder");
        create_private_dirs(parent)?;
        let tmp = path.with_extension("tmp");
        let mut body = Vec::new();
        let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
        let mut ser = serde_json::Serializer::with_formatter(&mut body, formatter);
        serde::Serialize::serialize(&sorted_keys(record), &mut ser).map_err(io::Error::other)?;
        {
            let mut file = private_file(&tmp)?;
            file.write_all(&body)?;
            file.sync_all()?;
        }
        fs::rename(&tmp, &path)
    }

    pub fn drop_record(&self, kind: &str, key: &str) -> io::Result<()> {
        match fs::remove_file(self.path(kind, key)?) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    pub fn all(&self, kind: &str) -> io::Result<Vec<Value>> {
        let folder = self.root.join(kind);
        if !folder.is_dir() {
            return Ok(Vec::new());
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(&folder)? {
            let name = entry?.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.ends_with(".json") && !name.starts_with('.') {
                names.push(name.to_owned());
            }
        }
        names.sort();
        let mut out = Vec::new();
        for name in names {
            let raw = fs::read_to_string(folder.join(&name))?;
            out.push(serde_json::from_str(&raw).map_err(io::Error::other)?);
        }
        Ok(out)
    }
}

#[cfg(unix)]
fn create_private_dirs(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_private_dirs(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)
}

#[cfg(unix)]
fn private_file(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn private_file(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Error,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
        }
    }
}

/// The migrator's log: kept for tests and, from the CLI, printed as 3.x's
/// `%(asctime)s %(levelname)s %(message)s` lines on stdout.
#[derive(Default)]
pub struct Log {
    pub lines: Vec<(Level, String)>,
    echo: bool,
}

impl Log {
    pub fn printing() -> Self {
        Self {
            lines: Vec::new(),
            echo: true,
        }
    }

    pub fn write(&mut self, level: Level, message: String) {
        if self.echo {
            println!("{} {} {message}", cli::asctime(), level.name());
        }
        self.lines.push((level, message));
    }
}

pub struct Migrator<'a, E: Engine> {
    engine: &'a E,
    state: State,
    image: String,
    project: String,
    self_id: String,
    pub failures: u32,
    pub warnings: u32,
    pub log: Log,
}

impl<'a, E: Engine> Migrator<'a, E> {
    pub fn new(
        engine: &'a E,
        state: State,
        image: impl Into<String>,
        project: impl Into<String>,
        self_id: impl Into<String>,
    ) -> Self {
        Self {
            engine,
            state,
            image: image.into(),
            project: project.into(),
            self_id: self_id.into(),
            failures: 0,
            warnings: 0,
            log: Log::default(),
        }
    }

    pub fn with_log(mut self, log: Log) -> Self {
        self.log = log;
        self
    }

    fn info(&mut self, m: String) {
        self.log.write(Level::Info, m);
    }

    fn fail(&mut self, m: String) {
        self.failures += 1;
        self.log.write(Level::Error, m);
    }

    fn warn(&mut self, m: String) {
        self.warnings += 1;
        self.log.write(Level::Warning, m);
    }

    // -- Docker primitives ---------------------------------------------------

    /// Run the helper once with `binds` and `cmd`; returns its exit status and its output.
    fn run_helper(
        &mut self,
        binds: Vec<String>,
        cmd: &[&str],
        caps: &[&str],
    ) -> Step<(Value, String)> {
        self.remove_helper()?;
        let body = json!({
            "Image": self.image,
            "Entrypoint": COPY_ENTRYPOINT,
            "Cmd": cmd,
            "User": "0:0",
            "Labels": {HELPER_LABEL: "copy"},
            "HostConfig": {
                "Binds": binds,
                "NetworkMode": "none",
                "CapDrop": ["ALL"],
                "CapAdd": caps,
                "SecurityOpt": ["no-new-privileges:true"],
            },
        });
        let helper = self.engine.create_container(HELPER_NAME, &body)?;
        self.engine.start(&helper)?;
        let outcome = self
            .engine
            .wait(&helper)
            .and_then(|status| Ok((status, self.engine.logs(&helper)?)));
        self.remove_helper()?;
        let (status, out) = outcome?;
        Ok((status, String::from_utf8_lossy(&out).trim().to_owned()))
    }

    /// Copy volume `source` into volume `target` (wiped first); returns the source digest.
    pub fn copy(&mut self, source: &str, target: &str) -> Step<Value> {
        let (status, out) = self.run_helper(
            vec![format!("{source}:/from:ro"), format!("{target}:/to:rw")],
            &[],
            &["CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID"],
        )?;
        if status.get("StatusCode").and_then(Value::as_i64) != Some(0) {
            return error(format!(
                "copying {source} into {target} failed: {}",
                tail(&out)
            ));
        }
        let Some(last) = out.lines().last() else {
            return error(format!("copying {source} into {target} printed no digest"));
        };
        let result: Value = serde_json::from_str(last).map_err(|e| {
            Fault::Error(format!(
                "copying {source} into {target} printed no digest: {e}"
            ))
        })?;
        let (Some(from), Some(to)) = (result.get("from"), result.get("to")) else {
            return error(format!(
                "copying {source} into {target} printed no digest: {result}"
            ));
        };
        if from != to {
            return error(format!(
                "the copy of {source} in {target} does not match it: {result}"
            ));
        }
        // 3.x reads `result["digest"]` and `result["files"]` next and fails without them; a copy
        // with no digest is never taken as verified.
        if from
            .get("digest")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            return error(format!(
                "copying {source} into {target} printed no digest: {result}"
            ));
        }
        Ok(from.clone())
    }

    /// The digest of volume `vol`, read through a read-only mount: nothing is written.
    pub fn digest(&mut self, vol: &str) -> Step<String> {
        let (status, out) = self.run_helper(
            vec![format!("{vol}:/from:ro")],
            &[DIGEST_MODE],
            &["DAC_OVERRIDE"],
        )?;
        if status.get("StatusCode").and_then(Value::as_i64) != Some(0) {
            return error(format!("reading {vol} failed: {}", tail(&out)));
        }
        let digest = out
            .lines()
            .last()
            .and_then(|l| serde_json::from_str::<Value>(l).ok())
            .and_then(|r| {
                r.get("from")
                    .and_then(|f| f.get("digest"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .filter(|d| !d.is_empty());
        match digest {
            Some(d) => Ok(d),
            None => error(format!("reading {vol} printed no digest: {}", tail(&out))),
        }
    }

    fn remove_helper(&mut self) -> Step<()> {
        match self.engine.container(HELPER_NAME) {
            Ok(helper) => match self.engine.remove_container(&id_of(&helper)) {
                Ok(()) | Err(EngineError::NotFound(_)) => Ok(()),
                Err(e) => Err(e.into()),
            },
            Err(EngineError::NotFound(_)) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn ours_containers(&self) -> Step<Vec<Value>> {
        Ok(self
            .engine
            .containers(true, &json!({"label": [OWNER_LABEL]}))?
            .into_iter()
            .filter(|c| ours(container_labels(c)))
            .collect())
    }

    fn current(&self, info: &Value) -> Step<Option<Value>> {
        match self.engine.container(text(info, "Id")) {
            Ok(c) => Ok(Some(c)),
            Err(EngineError::NotFound(_)) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    // -- the run ---------------------------------------------------------------

    /// Run every job; a failing job is counted and the next one still runs. Returns the exit code.
    /// `Err` only where 3.x lets the exception end the process (the first helper cleanup).
    pub fn run(&mut self, compose_volumes: &[(String, String)]) -> Step<i32> {
        self.remove_helper()?;
        let jobs: [Job<Self>; 4] = [
            |m, pairs| m.copy_compose_volumes(pairs),
            |m, _| m.remove_stale_helpers(),
            |m, _| m.migrate_networks(),
            |m, _| m.migrate_volumes(),
        ];
        for job in jobs {
            if let Err(fault) = job(self, compose_volumes) {
                self.fail(fault.message().to_owned());
            }
        }
        if self.failures > 0 {
            let n = self.failures;
            self.log.write(
                Level::Error,
                format!(
                    "Migration incomplete ({n} problem(s) above). An earner named above may be stopped or \
                     removed, but no data is lost: each volume it removed has a checked backup and each \
                     container it removed is recorded. Fix what is named, then run docker compose up -d \
                     again: it carries on from where this run stopped."
                ),
            );
            return Ok(1);
        }
        if self.warnings > 0 {
            let n = self.warnings;
            self.log.write(
                Level::Warning,
                format!("Migration done, with {n} thing(s) left as they were (above)."),
            );
        } else {
            self.info(format!(
                "Migration complete: everything the worker uses carries {OWNER_LABEL}={OWNER}."
            ));
        }
        Ok(0)
    }

    // -- compose volumes ---------------------------------------------------------

    fn compose_volume(&self, key: &str) -> Step<Option<Value>> {
        let found = self.engine.volumes(&[
            format!("com.docker.compose.project={}", self.project),
            format!("com.docker.compose.volume={key}"),
        ])?;
        Ok(found.into_iter().next())
    }

    /// Copy each renamed compose volume into its new name, once; the old one stays.
    pub fn copy_compose_volumes(&mut self, pairs: &[(String, String)]) -> Step<()> {
        for (old_key, new_key) in pairs {
            let Some(old) = self.compose_volume(old_key)? else {
                continue;
            };
            let Some(new) = self.compose_volume(new_key)? else {
                return error(format!(
                    "{new_key} does not exist; run this from docker compose up, which creates it"
                ));
            };
            let new_name = text(&new, "Name").to_owned();
            let old_name = text(&old, "Name").to_owned();
            if !owned(new.get("Labels")) {
                return error(format!(
                    "{new_name} does not carry {OWNER_LABEL}={OWNER}, so the worker could not use it. It was made \
                     by an older compose file or by hand: if it holds nothing of yours, remove it (docker volume \
                     rm {new_name}) and run docker compose up -d again, which creates it labelled."
                ));
            }
            if truthy(
                self.state
                    .get("compose", &new_name)?
                    .as_ref()
                    .and_then(|r| r.get("done")),
            ) {
                continue;
            }
            // The old worker may still be running on it; a key it wrote after the copy would
            // stay behind. Compose recreates it on the new volume next.
            self.stop_users(&old_name)?;
            let result = self.copy(&old_name, &new_name)?;
            self.state.put(
                "compose",
                &new_name,
                &json!({"done": true, "from": old_name, "digest": result}),
            )?;
            self.info(format!(
                "Copied {old_name} into {new_name} ({} files, sha256 {}). {old_name} is left as it was, as a backup.",
                result.get("files").unwrap_or(&Value::Null),
                text(&result, "digest"),
            ));
        }
        Ok(())
    }

    fn stop_users(&mut self, vol: &str) -> Step<()> {
        for c in self.engine.containers(false, &json!({"volume": [vol]}))? {
            if id_of(&c) == self.self_id || status_of(&c) != "running" {
                continue;
            }
            self.info(format!(
                "Stopping {}, which uses {vol}, before copying it; compose starts it again",
                name_of(&c)
            ));
            self.engine.stop(&id_of(&c))?;
        }
        Ok(())
    }

    // -- leftovers ---------------------------------------------------------------

    /// Stopped helper containers an older worker left behind and could no longer remove.
    pub fn remove_stale_helpers(&mut self) -> Step<()> {
        for kind in HELPER_KINDS {
            for c in self.engine.containers(true, &json!({"label": [kind]}))? {
                if !owned(container_labels(&c)) && status_of(&c) != "running" {
                    self.info(format!(
                        "Removing the leftover helper container {}",
                        name_of(&c)
                    ));
                    self.engine.remove_container(&id_of(&c))?;
                }
            }
        }
        Ok(())
    }

    // -- networks ------------------------------------------------------------------

    /// The LAN fence's network, and any network of the operator's that worker containers are on.
    /// Docker's own are left.
    pub fn migrate_networks(&mut self) -> Step<()> {
        let mut names: BTreeSet<String> = self
            .state
            .all("networks")?
            .iter()
            .filter(|r| !truthy(r.get("done")))
            .map(|r| text(r, "name").to_owned())
            .collect();
        for net in self.engine.networks(FENCE_LABEL)? {
            names.insert(text(&net, "Name").to_owned());
        }
        for c in self.ours_containers()? {
            names.extend(networks_of(&c).keys().cloned());
        }
        for name in names {
            if BUILTIN_NETWORKS.contains(&name.as_str()) {
                continue;
            }
            match self.network_step(&name) {
                Ok(()) => {}
                Err(Fault::Left(m)) => self.warn(format!("Network {name}: {m}")),
                Err(Fault::Error(m)) => self.fail(format!("Network {name}: {m}")),
            }
        }
        Ok(())
    }

    fn network_step(&mut self, name: &str) -> Step<()> {
        let record = self.state.get("networks", name)?;
        if truthy(record.as_ref().and_then(|r| r.get("done"))) {
            return Ok(());
        }
        if record.is_none() {
            match self.engine.network(name) {
                Ok(net) if owned(net.get("Labels")) => return Ok(()),
                Ok(_) => {}
                Err(EngineError::NotFound(_)) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
        self.migrate_network(name)
    }

    pub fn migrate_network(&mut self, name: &str) -> Step<()> {
        let mut record = match self.state.get("networks", name)? {
            Some(r) => r,
            None => {
                let attrs = self.engine.network(name)?;
                let mut members = Vec::new();
                for c in self.on_network(name)? {
                    if !ours(container_labels(&c)) {
                        let cname = name_of(&c);
                        return Err(Fault::Left(format!(
                            "{cname} is on it and was not deployed by the worker, so the network was left as it \
                             was, and the worker cannot put services on it. To move it, disconnect that container \
                             (docker network disconnect {name} {cname}) and run docker compose up -d again."
                        )));
                    }
                    members.push(member(&c, name));
                }
                let record = json!({
                    "name": name,
                    "driver": if truthy(attrs.get("Driver")) { attrs["Driver"].clone() } else { json!("bridge") },
                    "options": object(attrs.get("Options")),
                    "ipam": object(attrs.get("IPAM")),
                    "ipv6": truthy(attrs.get("EnableIPv6")),
                    "internal": truthy(attrs.get("Internal")),
                    "attachable": truthy(attrs.get("Attachable")),
                    "labels": object(attrs.get("Labels")),
                    "members": members,
                    "done": false,
                });
                self.state.put("networks", name, &record)?;
                record
            }
        };
        if truthy(record.get("done")) {
            return Ok(());
        }
        let mut net = match self.engine.network(name) {
            Ok(n) => Some(n),
            Err(EngineError::NotFound(_)) => None,
            Err(e) => return Err(e.into()),
        };
        if let Some(current) = net.as_ref().filter(|n| !owned(n.get("Labels"))) {
            // A retry: someone may have joined since the record was made.
            let known: BTreeSet<String> = record["members"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| text(m, "name").to_owned())
                .collect();
            for c in self.on_network(name)? {
                let cname = name_of(&c);
                // A recorded name proves nothing: whoever holds it now must be the worker's.
                if !ours(container_labels(&c)) {
                    // Leave it as it is, with the members an earlier run took off back on.
                    self.reconnect(current, &record)?;
                    self.state.drop_record("networks", name)?;
                    return Err(Fault::Left(format!(
                        "{cname} joined it since the last run and was not deployed by the worker, so the \
                         network was left as it was. To move it, disconnect that container (docker network \
                         disconnect {name} {cname}) and run docker compose up -d again."
                    )));
                }
                if known.contains(&cname) {
                    continue;
                }
                if let Some(members) = record["members"].as_array_mut() {
                    members.push(member(&c, name));
                }
            }
            self.state.put("networks", name, &record)?;
            let net_id = id_of(current);
            for c in self.on_network(name)? {
                self.engine.disconnect(&net_id, &id_of(&c))?;
            }
            self.engine.remove_network(&net_id)?;
            net = None;
        }
        let net = match net {
            Some(n) => n,
            None => self.create_network(&record).map_err(|e| {
                let n = record["members"].as_array().map_or(0, Vec::len);
                Fault::Error(format!(
                    "it was removed but could not be created again ({e}); its {n} container(s) are off it until \
                     it is. If another network took its subnet, remove or move that one and run docker compose \
                     up -d again: the settings and members are recorded."
                ))
            })?,
        };
        self.reconnect(&net, &record)?;
        record["done"] = json!(true);
        self.state.put("networks", name, &record)?;
        let n = record["members"].as_array().map_or(0, Vec::len);
        self.info(format!(
            "Recreated the network {name} with {OWNER_LABEL}={OWNER}; {n} container(s) back on it."
        ));
        Ok(())
    }

    /// Every container on the network, stopped ones included.
    fn on_network(&self, name: &str) -> Step<Vec<Value>> {
        Ok(self.engine.containers(true, &json!({"network": [name]}))?)
    }

    /// Put every recorded member that is off `net` back on it, pinned addresses first.
    fn reconnect(&mut self, net: &Value, record: &Value) -> Step<()> {
        let net = self.engine.network(text(net, "Id"))?;
        let net_id = id_of(&net);
        let record_name = text(record, "name");
        let mut members: Vec<&Value> = record["members"].as_array().into_iter().flatten().collect();
        members.sort_by_key(|m| !(truthy(m.get("ipv4")) || truthy(m.get("ipv6"))));
        for m in members {
            let mname = text(m, "name");
            let c = match self.engine.container(mname) {
                Ok(c) => c,
                Err(EngineError::NotFound(_)) => continue, // a volume plan recreates it on this network
                Err(e) => return Err(e.into()),
            };
            if !ours(container_labels(&c)) {
                // Another container took the recorded name; it is not the member, so it stays off.
                continue;
            }
            let endpoint = networks_of(&c)
                .get(record_name)
                .cloned()
                .filter(|e| !e.is_null());
            if let Some(ep) = endpoint {
                match ep.get("NetworkID") {
                    None | Some(Value::Null) => continue,
                    Some(Value::String(s)) if s.is_empty() || *s == net_id => continue,
                    _ => {}
                }
            }
            let aliases = m.get("aliases").filter(|a| truthy(Some(a)));
            let ep = endpoint_config(
                aliases,
                None,
                m.get("ipv4").and_then(Value::as_str),
                m.get("ipv6").and_then(Value::as_str),
                None,
                None,
                None,
            );
            // By the id just checked: the name could change hands before Docker resolves it.
            self.engine.connect(&net_id, &id_of(&c), &ep)?;
        }
        Ok(())
    }

    fn create_network(&self, record: &Value) -> Result<Value, EngineError> {
        let ipam = object(record.get("ipam"));
        let pools: Vec<Value> = ipam
            .get("Config")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|p| {
                json!({
                    "Subnet": p.get("Subnet").cloned().unwrap_or(Value::Null),
                    "IPRange": p.get("IPRange").cloned().unwrap_or(Value::Null),
                    "Gateway": p.get("Gateway").cloned().unwrap_or(Value::Null),
                    "AuxiliaryAddresses": p.get("AuxiliaryAddresses").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        let mut labels = object(record.get("labels"));
        labels.insert(OWNER_LABEL.into(), json!(OWNER));
        let mut body = json!({
            "Name": record["name"],
            "Driver": record["driver"],
            "Options": if truthy(record.get("options")) { record["options"].clone() } else { Value::Null },
            "IPAM": if pools.is_empty() {
                Value::Null
            } else {
                let driver = if truthy(ipam.get("Driver")) { ipam["Driver"].clone() } else { json!("default") };
                json!({"Driver": driver, "Config": pools, "Options": ipam.get("Options").cloned().unwrap_or(Value::Null)})
            },
            "Labels": labels,
        });
        if truthy(record.get("ipv6")) {
            body["EnableIPv6"] = json!(true);
        }
        if truthy(record.get("internal")) {
            body["Internal"] = json!(true);
        }
        if truthy(record.get("attachable")) {
            body["Attachable"] = json!(true);
        }
        let id = self.engine.create_network(&without_top_level_nulls(body))?;
        self.engine.network(&id)
    }

    // -- volumes of worker containers ---------------------------------------------

    pub fn migrate_volumes(&mut self) -> Step<()> {
        for plan in self.state.all("plans")? {
            if !truthy(plan.get("done")) {
                self.run_plan_logged(plan);
            }
        }
        for plan in self.new_plans()? {
            self.run_plan_logged(plan);
        }
        Ok(())
    }

    fn run_plan_logged(&mut self, mut plan: Value) {
        if let Err(fault) = self.run_plan(&mut plan) {
            let names: Vec<String> = plan["containers"]
                .as_array()
                .into_iter()
                .flatten()
                .map(name_of)
                .collect();
            self.fail(format!("{}: {}", names.join(", "), fault.message()));
        }
    }

    /// Groups of worker containers that share unlabelled volumes, one plan each. A "direct"
    /// container gets a plan even with no such volume: recreating it is the only way to give it
    /// the worker label.
    fn new_plans(&mut self) -> Step<Vec<Value>> {
        let workers = self.ours_containers()?;
        // A stored plan that did not finish already holds these, stopped by it.
        let mut held = BTreeSet::new();
        for p in self.state.all("plans")? {
            if truthy(p.get("done")) {
                continue;
            }
            for c in p["containers"].as_array().into_iter().flatten() {
                held.insert(id_of(c));
            }
        }
        let mut users: Vec<(String, BTreeSet<String>)> = Vec::new();
        let mut attrs: BTreeMap<String, Value> = BTreeMap::new();
        for c in &workers {
            let cid = id_of(c);
            if held.contains(&cid) {
                continue;
            }
            for mount in c
                .get("Mounts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if text(mount, "Type") != "volume" || text(mount, "Name").is_empty() {
                    continue;
                }
                let vname = text(mount, "Name");
                let vol = match self.engine.volume(vname) {
                    Ok(v) => v,
                    Err(EngineError::NotFound(_)) => continue,
                    Err(e) => return Err(e.into()),
                };
                if owned(vol.get("Labels")) {
                    continue;
                }
                match users.iter_mut().find(|(v, _)| v == vname) {
                    Some((_, ids)) => {
                        ids.insert(cid.clone());
                    }
                    None => users.push((vname.to_owned(), BTreeSet::from([cid.clone()]))),
                }
                attrs.insert(cid.clone(), c.clone());
            }
        }
        // Join containers that share a volume: they stop and come back together.
        let mut groups: Vec<(BTreeSet<String>, BTreeSet<String>)> = Vec::new();
        for (vol, cids) in users {
            let mut merged = (cids.clone(), BTreeSet::from([vol]));
            let mut kept = Vec::new();
            for group in groups {
                if group.0.intersection(&cids).next().is_some() {
                    merged.0.extend(group.0);
                    merged.1.extend(group.1);
                } else {
                    kept.push(group);
                }
            }
            kept.push(merged);
            groups = kept;
        }
        for c in &workers {
            let cid = id_of(c);
            if held.contains(&cid) || owned(container_labels(c)) {
                continue;
            }
            if !groups.iter().any(|g| g.0.contains(&cid)) {
                attrs.insert(cid.clone(), c.clone());
                groups.push((BTreeSet::from([cid]), BTreeSet::new()));
            }
        }
        let groups = self.with_joiners(groups, &mut attrs, &held)?;
        let mut plans = Vec::new();
        for (cids, vols) in groups {
            let label_of = |cid: &String| container_labels(&attrs[cid]).cloned();
            let mut strangers: Vec<String> = cids
                .iter()
                .filter(|cid| !ours(label_of(cid).as_ref()))
                .map(|cid| name_of(&attrs[cid]))
                .collect();
            strangers.sort();
            let vol_list: Vec<String> = vols.iter().cloned().collect();
            if !strangers.is_empty() {
                let mut mine: Vec<String> = cids
                    .iter()
                    .filter(|cid| ours(label_of(cid).as_ref()))
                    .map(|cid| name_of(&attrs[cid]))
                    .collect();
                mine.sort();
                let uses = if vol_list.is_empty() {
                    String::new()
                } else {
                    format!(", which uses {},", vol_list.join(", "))
                };
                let mine = if mine.is_empty() {
                    "a worker container".to_owned()
                } else {
                    mine.join(", ")
                };
                self.warn(format!(
                    "{} shares a network namespace with {mine}{uses} and was not deployed by the worker, so both \
                     were left alone. Move them by hand.",
                    strangers.join(", ")
                ));
                continue;
            }
            let outsiders = self.outside_users(&vols, &cids)?;
            if !outsiders.is_empty() {
                self.warn(format!(
                    "{} is also used by {}, which the worker did not deploy, so it was left alone. The worker \
                     cannot redeploy the services on it until it is moved by hand.",
                    vol_list.join(", "),
                    outsiders.join(", ")
                ));
                continue;
            }
            let unusual = self.unusual_volumes(&vols)?;
            if !unusual.is_empty() {
                self.warn(format!(
                    "{} uses a volume driver or driver options, so it was left alone: copying it could write into \
                     the folder or device behind it. Move it by hand.",
                    unusual.join(", ")
                ));
                continue;
            }
            let mut containers: Vec<Value> = cids.iter().map(|cid| attrs[cid].clone()).collect();
            containers.sort_by(|a, b| text(a, "Name").cmp(text(b, "Name")));
            let key = containers.iter().map(name_of).collect::<Vec<_>>().join("+");
            let running: Map<String, Value> = containers
                .iter()
                .map(|a| {
                    let up = a
                        .get("State")
                        .and_then(|s| s.get("Running"))
                        .is_some_and(|r| truthy(Some(r)));
                    (id_of(a), json!(up))
                })
                .collect();
            let plan = json!({
                "key": key,
                "containers": containers,
                "running": running,
                "volumes": vol_list,
                "done": false,
            });
            self.state.put("plans", &key, &plan)?;
            plans.push(plan);
        }
        Ok(plans)
    }

    /// Each group with the containers that share the network namespace of one of its own
    /// (`network_mode: container:<id>`, a proxied earner and its tunnel). They move together.
    fn with_joiners(
        &self,
        mut groups: Vec<(BTreeSet<String>, BTreeSet<String>)>,
        attrs: &mut BTreeMap<String, Value>,
        held: &BTreeSet<String>,
    ) -> Step<Vec<(BTreeSet<String>, BTreeSet<String>)>> {
        let everyone = self.engine.containers(true, &json!({}))?;
        let mut by_ref: BTreeMap<String, &Value> = BTreeMap::new();
        for c in &everyone {
            by_ref.insert(id_of(c), c);
        }
        for c in &everyone {
            by_ref.insert(name_of(c), c);
        }
        let mut joiners: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
        for c in &everyone {
            if let Some(owner) = namespace_of(c).and_then(|ns| by_ref.get(&ns).copied()) {
                joiners.entry(id_of(owner)).or_default().push(c);
            }
        }
        loop {
            let mut pull: Option<(usize, &Value)> = None;
            'find: for (gi, group) in groups.iter().enumerate() {
                for owner_id in &group.0 {
                    for joiner in joiners.get(owner_id).into_iter().flatten() {
                        let jid = id_of(joiner);
                        if !group.0.contains(&jid) && !held.contains(&jid) {
                            pull = Some((gi, joiner));
                            break 'find;
                        }
                    }
                }
            }
            let Some((gi, joiner)) = pull else {
                return Ok(groups);
            };
            let jid = id_of(joiner);
            attrs.insert(jid.clone(), joiner.clone());
            let (mut cids, mut vols) = groups.remove(gi);
            cids.insert(jid.clone());
            // The joiner's own group, if it has one, whichever came first: one plan, never two.
            let mut kept = Vec::new();
            for other in groups {
                if other.0.contains(&jid) {
                    cids.extend(other.0);
                    vols.extend(other.1);
                } else {
                    kept.push(other);
                }
            }
            kept.insert(gi.min(kept.len()), (cids, vols));
            groups = kept;
        }
    }

    fn outside_users(&self, vols: &BTreeSet<String>, cids: &BTreeSet<String>) -> Step<Vec<String>> {
        let mut found = BTreeSet::new();
        for vol in vols {
            for c in self.engine.containers(true, &json!({"volume": [vol]}))? {
                if !cids.contains(&id_of(&c)) {
                    found.insert(name_of(&c));
                }
            }
        }
        Ok(found.into_iter().collect())
    }

    fn unusual_volumes(&self, vols: &BTreeSet<String>) -> Step<Vec<String>> {
        let mut found = Vec::new();
        for vol in vols {
            let attrs = self.engine.volume(vol)?;
            let driver = if truthy(attrs.get("Driver")) {
                text(&attrs, "Driver")
            } else {
                "local"
            };
            if driver != "local" || truthy(attrs.get("Options")) {
                found.push(vol.clone());
            }
        }
        Ok(found)
    }

    pub fn run_plan(&mut self, plan: &mut Value) -> Step<()> {
        let containers: Vec<Value> = plan["containers"].as_array().cloned().unwrap_or_default();
        let names: Vec<String> = containers.iter().map(name_of).collect();
        let volumes: Vec<String> = plan["volumes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect();
        if volumes.is_empty() {
            self.info(format!(
                "Recreating {} with {OWNER_LABEL}={OWNER}, as the worker deploys it",
                names.join(", ")
            ));
        } else {
            self.info(format!(
                "Moving {} onto labelled volumes: {}",
                names.join(", "),
                volumes.join(", ")
            ));
        }
        // A container in another's namespace goes first and comes back last.
        let in_plan: BTreeMap<String, String> =
            containers.iter().map(|c| (id_of(c), name_of(c))).collect();
        let joined: Vec<Value> = containers
            .iter()
            .filter(|c| namespace_of(c).is_some_and(|ns| in_plan.contains_key(&ns)))
            .cloned()
            .collect();
        let owners: Vec<Value> = containers
            .iter()
            .filter(|c| !joined.contains(c))
            .cloned()
            .collect();
        let was_running = |info: &Value| truthy(plan["running"].get(text(info, "Id")));
        let cids: BTreeSet<String> = in_plan.keys().cloned().collect();
        // A saved plan skipped the fresh plan's check: another container may have taken a volume
        // since. Every volume the plan may still wipe or remove is checked, also once every earner
        // of the plan is gone; a volume already restored is only mounted again, so it is not.
        let mut open = BTreeSet::new();
        for vol in &volumes {
            let restored = self
                .state
                .get("volumes", vol)?
                .is_some_and(|r| truthy(r.get("backed_up")) && truthy(r.get("restored")));
            if !restored {
                open.insert(vol.clone());
            }
        }
        let outsiders = self.outside_users(&open, &cids)?;
        if !outsiders.is_empty() {
            let open: Vec<String> = open.into_iter().collect();
            let mut pending = false;
            for info in joined.iter().chain(&owners) {
                if self.current(info)?.is_some() {
                    pending = true;
                    break;
                }
            }
            // While an earner of the plan is still there, the plan is put back, and the fresh
            // plan warns.
            if pending && self.put_back(plan, &volumes, &owners, &joined) {
                self.info(format!(
                    "{} is used by {} as well now, so {} was put back as it was.",
                    open.join(", "),
                    outsiders.join(", "),
                    names.join(", ")
                ));
                return Ok(());
            }
            let replaced = if pending {
                ""
            } else {
                " The next run replaces what it holds with its backup, so first copy out anything that \
                 container wrote there."
            };
            return error(format!(
                "{} is also used by {}, which the worker did not deploy, so nothing more was removed or \
                 copied. The plan, the records and the backups are kept: move that container off it and \
                 run docker compose up -d again.{replaced}",
                open.join(", "),
                outsiders.join(", ")
            ));
        }
        for info in joined.iter().chain(&owners) {
            if let Some(old) = self.current(info)? {
                // No timeout: Docker uses the container's own.
                self.engine.stop(&id_of(&old))?;
            }
        }
        let backed_up = volumes
            .iter()
            .try_for_each(|vol| self.back_up(vol, &names, &cids));
        if let Err(fault) = backed_up {
            // Nothing is removed yet, so the earners go back to earning on their own volumes.
            self.put_back(plan, &volumes, &owners, &joined);
            return Err(fault);
        }
        for info in joined.iter().chain(&owners) {
            if let Some(old) = self.current(info)? {
                self.engine.remove_container(&id_of(&old))?;
            }
        }
        for vol in &volumes {
            self.restore(vol)?;
        }
        for info in &owners {
            self.recreate(info, was_running(info), None)?;
        }
        for info in &joined {
            // Into the new namespace, stopped: the worker starts a proxied earner only once its
            // tunnel's firewall is up.
            let ns = namespace_of(info).unwrap_or_default();
            let owner = self.engine.container(&in_plan[&ns])?;
            self.recreate(info, false, Some(&id_of(&owner)))?;
            self.left_for_the_worker(info);
        }
        plan["done"] = json!(true);
        self.state.put("plans", text(plan, "key"), plan)?;
        self.info(format!(
            "{} back as before, labelled for the worker.",
            names.join(", ")
        ));
        Ok(())
    }

    /// Undo a plan that removed nothing: restart the earners that were running and forget the
    /// backups, which are stale from now on, so the next run copies everything again. Whatever
    /// cannot be shown safe keeps its record and the plan: a volume whose original is not proven
    /// still there (its backup may be the only copy), and an earner that is missing or
    /// would not start. Every earner is still tried, and what fails here is logged, never
    /// returned, so the caller still reports its own error. Returns whether the plan was dropped.
    fn put_back(
        &mut self,
        plan: &Value,
        volumes: &[String],
        owners: &[Value],
        joined: &[Value],
    ) -> bool {
        let mut keep = false;
        let ids: BTreeSet<String> = owners.iter().chain(joined).map(id_of).collect();
        for vol in volumes {
            match self.original_present(vol, &ids) {
                Ok(true) => {
                    if let Err(e) = self.state.drop_record("volumes", vol) {
                        keep = true;
                        self.fail(format!(
                            "the stale backup record of {vol} could not be dropped ({e})"
                        ));
                    }
                }
                Ok(false) => keep = true,
                Err(fault) => {
                    keep = true;
                    self.fail(format!(
                        "{vol} could not be inspected ({fault}); its backup record and the plan are kept"
                    ));
                }
            }
        }
        for info in owners {
            let old = match self.current(info) {
                Ok(Some(old)) => old,
                Ok(None) => {
                    // Removed by an earlier run: only the plan still holds its settings.
                    keep = true;
                    continue;
                }
                Err(fault) => {
                    keep = true;
                    self.fail(format!(
                        "{} could not be inspected ({fault}); the next run retries it",
                        name_of(info)
                    ));
                    continue;
                }
            };
            if !truthy(plan["running"].get(text(info, "Id"))) || status_of(&old) == "running" {
                continue;
            }
            if let Err(exc) = self.engine.start(&id_of(&old)) {
                keep = true;
                self.fail(format!(
                    "{} did not start again ({exc}); the next run retries it",
                    name_of(info)
                ));
            }
        }
        for info in joined {
            if !matches!(self.current(info), Ok(Some(_))) {
                keep = true;
            }
            self.left_for_the_worker(info);
        }
        if !keep && let Err(e) = self.state.drop_record("plans", text(plan, "key")) {
            keep = true;
            self.fail(format!(
                "the plan of {} could not be dropped ({e}); the next run retries it",
                text(plan, "key")
            ));
        }
        !keep
    }

    fn left_for_the_worker(&mut self, info: &Value) {
        self.info(format!(
            "{} is left stopped: the worker starts it once its tunnel is ready again.",
            name_of(info)
        ));
    }

    /// Whether the unlabelled volume `attrs` at `vol` is proven to be the original the record was
    /// taken from (see [`Claim`]); with no record it is the original by definition. Docker stamps
    /// a volume when it makes it, so a known creation time other than the recorded one is another
    /// volume, whatever the record says. A 3.x record needs evidence: the same creation time, or
    /// a container of the plan, by the id it had, that still mounts `vol`. Docker keeps a volume
    /// that a container mounts, so that one cannot have been removed and replaced.
    fn proven_original(
        &self,
        vol: &str,
        record: Option<&Value>,
        attrs: &Value,
        ids: &BTreeSet<String>,
    ) -> Step<bool> {
        if owned(attrs.get("Labels")) {
            return Ok(false);
        }
        let Some(record) = record else {
            return Ok(true);
        };
        let recorded = text(record, "created");
        let times_known = !recorded.is_empty() && !text(attrs, "CreatedAt").is_empty();
        if times_known && recorded != text(attrs, "CreatedAt") {
            return Ok(false);
        }
        match claim(record) {
            Claim::Original => Ok(true),
            Claim::CutOver => Ok(false),
            Claim::Unknown if times_known => Ok(true),
            Claim::Unknown => Ok(!ids.is_empty()
                && self
                    .engine
                    .containers(true, &json!({"volume": [vol]}))?
                    .iter()
                    .any(|c| ids.contains(&id_of(c)))),
        }
    }

    /// The original volume is proven to be still there, so it still holds the data. `ids` are
    /// the plan's containers.
    fn original_present(&self, vol: &str, ids: &BTreeSet<String>) -> Step<bool> {
        let record = self.state.get("volumes", vol)?;
        match self.engine.volume(vol) {
            Ok(attrs) => self.proven_original(vol, record.as_ref(), &attrs, ids),
            Err(EngineError::NotFound(_)) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// The backup the record names is still the CashPilotClub backup of `vol` and still holds the
    /// recorded digest. Read-only; checked before anything is removed or copied.
    fn check_backup(&mut self, vol: &str, record: &Value, recorded: &str) -> Step<()> {
        let backup = text(record, "backup").to_owned();
        match self.engine.volume(&backup) {
            Ok(b) if backup_of(&b) == Some(vol) => {}
            Ok(_) => {
                return error(format!(
                    "{backup} is no longer the CashPilotClub backup of {vol}; {vol} was not touched."
                ));
            }
            Err(EngineError::NotFound(_)) => {
                return error(format!(
                    "the backup {backup} of {vol} is gone; {vol} was not touched."
                ));
            }
            Err(e) => return Err(e.into()),
        }
        if self.digest(&backup)? != recorded {
            return error(format!(
                "the backup {backup} no longer holds what was copied from {vol} (sha256 {recorded}). Nothing was \
                 removed or copied, and both are kept. The next run copies {vol} into it again only if it can \
                 show that {vol} is still the original."
            ));
        }
        Ok(())
    }

    /// Read-only: the backup and the unlabelled `vol`, which the record cannot tell from a volume
    /// that took the name, both still hold what the record says was copied. This is how a run cut
    /// short after the `cut_over` mark, with the original still there, carries on.
    fn holds_recorded(&mut self, vol: &str, record: &Value) -> Step<()> {
        let recorded = recorded_digest(record, vol)?;
        self.check_backup(vol, record, &recorded)?;
        if self.digest(vol)? != recorded {
            return Err(not_the_original(vol, text(record, "backup"), &recorded));
        }
        Ok(())
    }

    /// Copy `vol` into its backup and record the copy, marked `cut_over: false`: nothing is
    /// removed yet. `ids` are the plan's containers, by the ids they had.
    pub fn back_up(&mut self, vol: &str, used_by: &[String], ids: &BTreeSet<String>) -> Step<()> {
        let record = self
            .state
            .get("volumes", vol)?
            .filter(|r| truthy(r.get("backed_up")));
        // 3.x returns here whenever a record says backed up. While the original is still there,
        // its backup may have gone or changed since that record was made, and the original is
        // removed next, so it is copied and verified again. Once the original may be gone, the
        // record is the backup's only proof: it must hold the digest, and nothing is copied over
        // the backup. An inspect that fails says neither, so it stops here.
        let found = match self.engine.volume(vol) {
            Ok(attrs) => Ok(attrs),
            Err(e @ EngineError::NotFound(_)) => Err(e),
            Err(e) => return Err(e.into()),
        };
        let attrs = match (found, record) {
            (Ok(attrs), None) => attrs,
            (Ok(attrs), Some(record)) if !owned(attrs.get("Labels")) => {
                if !self.proven_original(vol, Some(&record), &attrs, ids)? {
                    return self.holds_recorded(vol, &record);
                }
                attrs
            }
            (_, Some(record)) => {
                recorded_digest(&record, vol)?;
                return Ok(());
            }
            (Err(e), None) => return Err(e.into()),
        };
        if owned(attrs.get("Labels")) {
            return error(format!(
                "{vol} already carries the label but no backup of it is recorded; not touching it"
            ));
        }
        let backup = backup_name(vol);
        match self.engine.volume(&backup) {
            Err(EngineError::NotFound(_)) => {
                self.engine
                    .create_volume(&backup, &json!({BACKUP_LABEL: vol}))?;
                // Docker answers a create of a name that exists with that volume, as it is.
                let created = self.engine.volume(&backup)?;
                if backup_of(&created) != Some(vol) {
                    return error(format!(
                        "{backup} appeared while the migration made it and is not a CashPilotClub backup of \
                         {vol}, so nothing was copied into it. Rename or remove it and run docker compose up -d \
                         again."
                    ));
                }
            }
            Ok(existing) => {
                // Ours from an interrupted run, or a volume of the operator's that only shares the
                // name: the copy wipes it, so only ever the first.
                if backup_of(&existing) != Some(vol) {
                    return error(format!(
                        "{backup}, where the backup of {vol} goes, already exists and is not a CashPilotClub \
                         backup of it, so nothing was copied into it. Rename or remove it and run docker compose \
                         up -d again."
                    ));
                }
            }
            Err(e) => return Err(e.into()),
        }
        self.info(format!("Copying {vol} into its backup {backup}"));
        let result = self.copy(vol, &backup)?;
        let record = json!({
            "volume": vol,
            "backup": backup,
            "used_by": used_by,
            "labels": object(attrs.get("Labels")),
            // Kept on the new volume, so a confirmed backup of this data stays confirmed.
            "created": attrs.get("CreatedAt").and_then(Value::as_str).unwrap_or(""),
            "digest": result,
            "backed_up": true,
            // Nothing is removed yet; the restore sets it just before it removes the original.
            "cut_over": false,
            "restored": false,
        });
        self.state.put("volumes", vol, &record)?;
        self.info(format!(
            "Backup {backup} holds the data of {vol}, used by {} ({} files, {} bytes, sha256 {}). It is never \
             deleted by CashPilotClub.",
            used_by.join(", "),
            result.get("files").unwrap_or(&Value::Null),
            result.get("bytes").unwrap_or(&Value::Null),
            text(&result, "digest"),
        ));
        Ok(())
    }

    pub fn restore(&mut self, vol: &str) -> Step<()> {
        let Some(mut record) = self
            .state
            .get("volumes", vol)?
            .filter(|r| truthy(r.get("backed_up")))
        else {
            return error(format!("{vol} has no verified backup; not removing it"));
        };
        if truthy(record.get("restored")) {
            return Ok(());
        }
        // Everything the restore needs is checked before anything is removed or copied, on every
        // path: the digest that verifies the copy back, and the backup still holding it. A
        // labelled volume at the name may hold a finished copy whose record was not saved, so it
        // is never emptied for a backup that changed since.
        let backup = text(&record, "backup").to_owned();
        let recorded = recorded_digest(&record, vol)?;
        self.check_backup(vol, &record, &recorded)?;
        let mut current = match self.engine.volume(vol) {
            Ok(v) => Some(v),
            Err(EngineError::NotFound(_)) => None,
            Err(e) => return Err(e.into()),
        };
        if let Some(original) = current.as_ref().filter(|c| !owned(c.get("Labels"))) {
            // Not proven the original, as after a removal cut short past the mark: it goes only
            // if it holds what the backup holds, so removing it loses nothing.
            if !self.proven_original(vol, Some(&record), original, &BTreeSet::new())?
                && self.digest(vol)? != recorded
            {
                return Err(not_the_original(vol, &backup, &recorded));
            }
            // Marked before the removal: from here the name alone no longer proves the original.
            record["cut_over"] = json!(true);
            self.state.put("volumes", vol, &record)?;
            self.engine.remove_volume(vol)?;
            current = None;
        }
        if current.is_none() {
            let mut labels = object(record.get("labels"));
            labels.insert(OWNER_LABEL.into(), json!(OWNER));
            let created = text(&record, "created").to_owned();
            if !created.is_empty() {
                // A label the old volume already had is the older, truer time.
                labels
                    .entry(LABEL_STATE_CREATED.to_owned())
                    .or_insert(json!(created));
            }
            self.engine.create_volume(vol, &Value::Object(labels))?;
            // Docker answers a create of a name that exists with that volume, as it is.
            if !owned(self.engine.volume(vol)?.get("Labels")) {
                return error(format!(
                    "{vol} appeared while the migration made it again and does not carry {OWNER_LABEL}={OWNER}, \
                     so nothing was copied into it. Its backup {backup} is kept: remove the new {vol} and run \
                     docker compose up -d again."
                ));
            }
        }
        let result = self.copy(&backup, vol)?;
        if text(&result, "digest") != recorded {
            return error(format!(
                "the backup {backup} no longer matches what was copied from {vol}; {vol} was not used. Both are \
                 kept."
            ));
        }
        record["restored"] = json!(true);
        self.state.put("volumes", vol, &record)?;
        self.info(format!(
            "{vol} carries the label now and holds the same data (sha256 {}).",
            text(&result, "digest")
        ));
        Ok(())
    }

    /// Create the container again from its recorded inspect, under its name.
    pub fn recreate(&mut self, info: &Value, running: bool, namespace: Option<&str>) -> Step<()> {
        let name = name_of(info);
        let mut existing = match self.engine.container(&name) {
            Ok(c) => Some(c),
            Err(EngineError::NotFound(_)) => None,
            Err(e) => return Err(e.into()),
        };
        if let Some(e) = &existing {
            if id_of(e) == text(info, "Id") {
                return error(format!(
                    "{name} still exists as it was; it should have been removed"
                ));
            }
            let from = container_labels(e)
                .and_then(|l| l.get(RECREATED_LABEL))
                .and_then(Value::as_str);
            if from != Some(text(info, "Id")) {
                return error(format!(
                    "another container took the name {name} after the migration removed the earner, so it was \
                     not recreated. Its settings are recorded: remove or rename that container and run docker \
                     compose up -d again."
                ));
            }
        }
        let mut body = self.create_body(info, namespace);
        // Engines before API 1.44 take one network at create; the rest are connected after.
        let endpoints = object(body["NetworkingConfig"].get("EndpointsConfig"));
        let mode = body["HostConfig"]
            .get("NetworkMode")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let first = if endpoints.contains_key(&mode) {
            Some(mode.clone())
        } else {
            let mut keys: Vec<&String> = endpoints.keys().collect();
            keys.sort();
            keys.first().map(|k| (*k).clone())
        };
        let mut later: Vec<(String, Value)> = endpoints
            .iter()
            .filter(|(net, _)| Some(*net) != first.as_ref())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        later.sort_by(|a, b| a.0.cmp(&b.0));
        body["NetworkingConfig"]["EndpointsConfig"] = match &first {
            Some(f) => json!({f.clone(): endpoints[f].clone()}),
            None => json!({}),
        };
        if existing.is_none() {
            let id = self
                .engine
                .create_container(&name, &without_top_level_nulls(body))?;
            existing = Some(self.engine.container(&id)?);
            self.info(format!("Recreated {name}"));
        }
        let existing = existing.expect("set above");
        let on = networks_of(&existing);
        let api = self.engine.api_version();
        for (net, ep) in later {
            if on.contains_key(&net) {
                continue;
            }
            let ipam = object(ep.get("IPAMConfig"));
            let mac = if version_gte(&api, "1.44") {
                ep.get("MacAddress").and_then(Value::as_str)
            } else {
                None
            };
            let endpoint = endpoint_config(
                ep.get("Aliases"),
                ep.get("Links"),
                ipam.get("IPv4Address").and_then(Value::as_str),
                ipam.get("IPv6Address").and_then(Value::as_str),
                ipam.get("LinkLocalIPs"),
                ep.get("DriverOpts"),
                mac,
            );
            self.engine.connect(&net, &id_of(&existing), &endpoint)?;
        }
        if running && status_of(&existing) != "running" {
            self.engine.start(&id_of(&existing))?;
        }
        Ok(())
    }

    pub fn create_body(&self, info: &Value, namespace: Option<&str>) -> Value {
        let mut config = object(info.get("Config"));
        let mut host = object(info.get("HostConfig"));
        if let Some(ns) = namespace {
            host.insert("NetworkMode".into(), json!(format!("container:{ns}")));
        }
        let mode = host
            .get("NetworkMode")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        // The same image, even if its tag moved since: by id when the tag points elsewhere now.
        let image_id = text(info, "Image").to_owned();
        let wanted = config
            .get("Image")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&image_id)
            .to_owned();
        match self.engine.image_id(&wanted) {
            Ok(id) if id == image_id => {}
            _ => {
                config.insert("Image".into(), json!(image_id));
            }
        }
        config.remove("MacAddress");
        if mode.starts_with("container:") {
            // Docker refuses a hostname in another container's namespace.
            config.remove("Hostname");
            config.remove("Domainname");
        }
        let mut labels = object(config.get("Labels"));
        labels.insert(OWNER_LABEL.into(), json!(OWNER));
        labels.insert(RECREATED_LABEL.into(), json!(text(info, "Id")));
        config.insert("Labels".into(), Value::Object(labels));
        // An image VOLUME the container got an anonymous volume for: name it, or the new container
        // would get an empty one. The same for an anonymous volume asked for as a Mount.
        let mut binds: Vec<Value> = host
            .get("Binds")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mounts: Vec<Value> = info
            .get("Mounts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let at: BTreeMap<String, String> = mounts
            .iter()
            .filter(|m| text(m, "Type") == "volume" && !text(m, "Name").is_empty())
            .map(|m| {
                (
                    text(m, "Destination").to_owned(),
                    text(m, "Name").to_owned(),
                )
            })
            .collect();
        let mut asked: Vec<Value> = host
            .get("Mounts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for m in &mut asked {
            if let Value::Object(mm) = m
                && mm.get("Type").and_then(Value::as_str) == Some("volume")
                && !truthy(mm.get("Source"))
                && let Some(name) = mm
                    .get("Target")
                    .and_then(Value::as_str)
                    .and_then(|t| at.get(t))
            {
                mm.insert("Source".into(), json!(name));
            }
        }
        if !asked.is_empty() {
            host.insert("Mounts".into(), Value::Array(asked.clone()));
        }
        let py_str = |v: Option<&Value>| match v {
            None | Some(Value::Null) => "None".to_owned(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
        };
        let mut named: BTreeSet<String> = binds
            .iter()
            .map(|b| {
                py_str(Some(b))
                    .split_once(':')
                    .map_or_else(|| py_str(Some(b)), |(src, _)| src.to_owned())
            })
            .collect();
        for m in &asked {
            if m.is_object() {
                named.insert(py_str(m.get("Source")));
            }
        }
        for mount in &mounts {
            let mname = text(mount, "Name");
            if text(mount, "Type") == "volume" && !mname.is_empty() && !named.contains(mname) {
                let rw = mount.get("RW").is_none_or(|v| truthy(Some(v)));
                binds.push(json!(format!(
                    "{mname}:{}{}",
                    text(mount, "Destination"),
                    if rw { "" } else { ":ro" }
                )));
            }
        }
        host.insert(
            "Binds".into(),
            if binds.is_empty() {
                Value::Null
            } else {
                Value::Array(binds)
            },
        );
        let mut endpoints = Map::new();
        if mode != "host" && mode != "none" && !mode.starts_with("container:") {
            let short = short_id(text(info, "Id")).to_owned();
            for (net, ep) in networks_of(info) {
                let mut keep = Map::new();
                for k in ["IPAMConfig", "Links", "DriverOpts", "MacAddress"] {
                    if truthy(ep.get(k)) {
                        keep.insert(k.into(), ep[k].clone());
                    }
                }
                let aliases: Vec<Value> = ep
                    .get("Aliases")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|a| a.as_str() != Some(short.as_str()))
                    .cloned()
                    .collect();
                if !aliases.is_empty() {
                    keep.insert("Aliases".into(), Value::Array(aliases));
                }
                endpoints.insert(net, Value::Object(keep));
            }
        }
        let mut body = config;
        body.insert("HostConfig".into(), Value::Object(host));
        body.insert(
            "NetworkingConfig".into(),
            json!({"EndpointsConfig": endpoints}),
        );
        Value::Object(body)
    }
}

/// `_member`: an address the operator pinned is kept; Docker's own picks are not.
fn member(c: &Value, name: &str) -> Value {
    let endpoint = networks_of(c).get(name).cloned().unwrap_or(Value::Null);
    let stat = object(endpoint.get("IPAMConfig"));
    let short = short_id(text(c, "Id")).to_owned();
    let aliases: Vec<Value> = endpoint
        .get("Aliases")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|a| a.as_str() != Some(short.as_str()))
        .cloned()
        .collect();
    let addr = |k: &str| match stat.get(k) {
        Some(v) if truthy(Some(v)) => v.clone(),
        _ => Value::Null,
    };
    json!({
        "name": name_of(c),
        "aliases": aliases,
        "ipv4": addr("IPv4Address"),
        "ipv6": addr("IPv6Address"),
    })
}
