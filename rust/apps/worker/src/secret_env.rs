//! Earner credentials outside Docker's container config (`CASHPILOT_EARNER_SECRETS=file`),
//! matching `app/secret_env.py`.
//!
//! Seam for `cashpilot-secret-shim`: the `shim_format` submodule isolates the env-file
//! path/name constants and NUL-delimited `NAME=value\0` wire format expected by
//! `cashpilot-env`, so switching to `cashpilot-secret-shim` once it lands on main is a
//! one-line import replacement.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use cashpilot_worker_runtime::{DockerClient, DockerError, MANAGED_LABEL};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    guards::{self, LABEL_PROXY, LABEL_SERVICE},
    state::WorkerState,
    tar::{FileEntry, write_files},
};

/// Seam matching `cashpilot-secret-shim` (`rust/crates/secret-shim`, `app/shim/cashpilot-env.c`).
pub mod shim_format {
    /// Directory inside the earner where the secret volume is mounted.
    pub const SECRET_DIR: &str = "/run/cashpilot-secret";
    /// Executable shim binary name inside `SECRET_DIR`.
    pub const SHIM_NAME: &str = "cashpilot-env";
    /// Full path to the shim entrypoint inside the earner.
    pub const SHIM_PATH: &str = "/run/cashpilot-secret/cashpilot-env";
    /// Secret environment file name inside `SECRET_DIR`.
    pub const ENV_NAME: &str = "env";
    /// Encode `(key, value)` pairs as `NAME=value\0` records for `cashpilot-env`.
    pub fn encode_env_records<'a>(
        records: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        for (key, value) in records {
            out.extend_from_slice(key.as_bytes());
            out.push(b'=');
            out.extend_from_slice(value.as_bytes());
            out.push(0);
        }
        out
    }
}

pub use shim_format::{ENV_NAME, SECRET_DIR, SHIM_NAME, SHIM_PATH};

pub const MODE_ENV: &str = "CASHPILOT_EARNER_SECRETS";
pub const MODE_FILE: &str = "file";
pub const MODE_ENV_VALUE: &str = "env";
pub const DEFAULT_SHIM_BINARY: &str = "/usr/local/lib/cashpilot/cashpilot-env";

/// Marker written in the worker's `/data` once it runs in `file` mode without
/// `CASHPILOT_EARNER_SECRETS` set (a new install, or after the owner switches).
pub const FILE_MARKER_NAME: &str = ".earner_secrets_file";
/// Mode origin when `CASHPILOT_EARNER_SECRETS` is explicitly set.
pub const SOURCE_SETTING: &str = "setting";
/// Mode origin when the worker chose the mode itself.
pub const SOURCE_DEFAULT: &str = "default";

pub const LABEL_KEYS: &str = "cashpilot.secret-env";
pub const LABEL_ENTRYPOINT_LEN: &str = "cashpilot.secret-env-entrypoint";
pub const VOLUME_LABEL: &str = "cashpilot.secret-env-for";
pub const VOLUME_PREFIX: &str = "cashpilot-secret-";

/// Parse an explicit `CASHPILOT_EARNER_SECRETS` value (`"file"` or `"env"`),
/// returning `None` when unset or blank so the worker can choose.
pub fn setting_from(raw: Option<&str>) -> Option<&'static str> {
    let trimmed = raw.map(str::trim).filter(|v| !v.is_empty())?;
    if trimmed.eq_ignore_ascii_case(MODE_FILE) {
        Some(MODE_FILE)
    } else {
        Some(MODE_ENV_VALUE)
    }
}

/// Effective mode for an explicit `CASHPILOT_EARNER_SECRETS` value (`secret_env.mode`).
pub fn mode_from(raw: Option<&str>) -> &'static str {
    setting_from(raw).unwrap_or(MODE_ENV_VALUE)
}

pub fn marker_path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE_MARKER_NAME)
}

pub fn remembered(data_dir: &Path) -> bool {
    marker_path(data_dir).is_file()
}

/// Record `file` mode in `<data_dir>/.earner_secrets_file`.
pub fn remember(data_dir: &Path) -> std::io::Result<()> {
    let path = marker_path(data_dir);
    if !path.is_file() {
        std::fs::create_dir_all(data_dir)?;
        std::fs::write(&path, "file\n")?;
    }
    Ok(())
}

/// Remove `<data_dir>/.earner_secrets_file` when an explicit `CASHPILOT_EARNER_SECRETS=env`
/// is active so unsetting it later stays on `env` while any earner keeps a secret in config.
pub fn forget(data_dir: &Path) {
    let path = marker_path(data_dir);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not remove {} ({err}).",
                path.display()
            );
        }
    }
}

/// Explicit setting on `state`: `CASHPILOT_EARNER_SECRETS` if set, or a test override
/// assigned directly to `state.earner_secrets_mode`.
pub fn explicit_setting(state: &WorkerState) -> Option<&'static str> {
    setting_from(state.earner_secrets_setting.as_deref()).or_else(|| {
        setting_from(
            (!state.earner_secrets_mode.is_empty()).then_some(state.earner_secrets_mode.as_str()),
        )
    })
}

/// Origin of this worker's mode: `"setting"` when `CASHPILOT_EARNER_SECRETS` decides it,
/// `"default"` when the worker chooses.
pub fn source(state: &WorkerState) -> &'static str {
    if explicit_setting(state).is_some() {
        SOURCE_SETTING
    } else {
        SOURCE_DEFAULT
    }
}

/// Effective mode for `state` without calling Docker.
pub fn effective_mode(state: &WorkerState) -> &'static str {
    if let Some(chosen) = explicit_setting(state) {
        return chosen;
    }
    if remembered(&state.data_dir) {
        return MODE_FILE;
    }
    if state
        .earner_secrets_resolved
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        == Some(MODE_FILE)
    {
        return MODE_FILE;
    }
    MODE_ENV_VALUE
}

/// Whether the mode is settled without inspecting earners: an explicit setting or the
/// `.earner_secrets_file` marker on disk. Explicit `env` removes the marker.
pub fn decided(state: &WorkerState) -> bool {
    let chosen = explicit_setting(state);
    if chosen == Some(MODE_ENV_VALUE) {
        forget(&state.data_dir);
    }
    chosen.is_some() || remembered(&state.data_dir)
}

/// Whether a managed container keeps a non-empty catalog secret in Docker's `Config.Env`.
/// An optional secret left blank (`KEY=`) does not count, because `plan()` would not move it.
pub fn in_config(attrs: &Value, service: Option<&Value>) -> bool {
    let Some(slug) = guards::label(attrs, LABEL_SERVICE).filter(|s| !s.is_empty()) else {
        return false;
    };
    if is_shimmed(attrs) || !covers(service, slug) {
        return false;
    }
    let keys: BTreeSet<String> = secret_keys(service).into_iter().collect();
    if keys.is_empty() {
        return false;
    }
    attrs
        .pointer("/Config/Env")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|item| {
            item.split_once('=')
                .is_some_and(|(k, v)| keys.contains(k) && !v.is_empty())
        })
}

/// Inspect each listed managed container when its list entry omits `Config` (real Docker
/// `/containers/json` omits `Config.Env` and `Config.Entrypoint`).
async fn inspect_managed_containers(state: &WorkerState) -> Result<Vec<Value>, DockerError> {
    let filters = json!({
        "label": [format!("{MANAGED_LABEL}=true")]
    });
    let listed = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_docker_result(&listed);
    let listed = listed?;
    let mut full = Vec::with_capacity(listed.len());
    for entry in listed {
        if entry.get("Config").and_then(Value::as_object).is_some() {
            full.push(entry);
            continue;
        }
        let id = guards::id_of(&entry);
        if id.is_empty() {
            continue;
        }
        let res = state.docker.inspect_container(id).await;
        state.record_docker_result(&res);
        match res {
            Ok(inspected) => full.push(inspected),
            Err(DockerError::NotFound(_)) => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(full)
}

/// Decide the mode when `CASHPILOT_EARNER_SECRETS` is unset, from the worker's managed
/// containers. Never panics or errors: when Docker cannot answer, the marker is NOT written
/// and the mode stays as it was (`"env"` until resolved).
pub async fn resolve_for_state(state: &WorkerState) -> &'static str {
    if decided(state) {
        return effective_mode(state);
    }
    let containers = match inspect_managed_containers(state).await {
        Ok(c) => c,
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not list the earners to choose where their credentials go: {err}"
            );
            return effective_mode(state);
        }
    };
    if decided(state) {
        return effective_mode(state);
    }
    let legacy = containers.iter().any(|attrs| {
        let slug = guards::label(attrs, LABEL_SERVICE).unwrap_or("");
        in_config(attrs, guards::service_data(state, slug))
    });
    if legacy {
        let switched = {
            let mut resolved = state
                .earner_secrets_resolved
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if decided(state) {
                true
            } else {
                *resolved = Some(MODE_ENV_VALUE.to_owned());
                false
            }
        };
        return if switched {
            effective_mode(state)
        } else {
            MODE_ENV_VALUE
        };
    }
    if let Err(err) = remember(&state.data_dir) {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not record the earner credentials mode in {} ({err}). Make /data \
             writable: until then this worker would go back to keeping credentials in Docker's \
             config once it has earners.",
            marker_path(&state.data_dir).display()
        );
    }
    *state
        .earner_secrets_resolved
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(MODE_FILE.to_owned());
    MODE_FILE
}

/// Log only fixed mode/origin literals (never a raw env value or secret).
pub fn log_resolved_mode(state: &WorkerState, mode: &str) {
    let _ = writeln!(
        std::io::stderr(),
        "INFO: Earner credentials: {} ({})",
        if mode == MODE_FILE {
            "in a file"
        } else {
            "in Docker's config"
        },
        if source(state) == SOURCE_SETTING {
            MODE_ENV
        } else {
            "chosen by the worker"
        }
    );
}

#[derive(Debug)]
pub enum SwitchError {
    Refused(String),
    Io(std::io::Error),
    Docker(DockerError),
}

/// One-click switch to `file` mode on an upgraded worker (`POST /api/earner-secrets`).
pub fn switch_to_file(state: &WorkerState) -> Result<(), SwitchError> {
    if let Some(chosen) = explicit_setting(state) {
        if chosen == MODE_FILE {
            return Ok(());
        }
        let raw = state
            .earner_secrets_setting
            .as_deref()
            .unwrap_or(&state.earner_secrets_mode)
            .trim();
        return Err(SwitchError::Refused(format!(
            "This worker has {MODE_ENV}={raw}. Remove that setting and recreate the worker's \
             container (docker compose up -d), or set it to file, then try again."
        )));
    }
    if !shim_available(&state.shim_binary) {
        return Err(SwitchError::Refused(format!(
            "This worker image has no {}, so it cannot keep credentials in a file. Update the \
             worker first.",
            state.shim_binary.display()
        )));
    }
    remember(&state.data_dir).map_err(SwitchError::Io)?;
    *state
        .earner_secrets_resolved
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(MODE_FILE.to_owned());
    Ok(())
}

/// Report this worker's mode, origin, and the earners that still keep a credential in
/// Docker's config (`orchestrator.earner_secrets_report`).
pub async fn report(state: &WorkerState) -> Result<Value, DockerError> {
    let containers = inspect_managed_containers(state).await?;
    let mut running: BTreeSet<String> = BTreeSet::new();
    let mut stopped: BTreeSet<String> = BTreeSet::new();
    let mut copies: BTreeSet<String> = BTreeSet::new();
    let mut has_stopped: BTreeSet<String> = BTreeSet::new();

    for attrs in &containers {
        let slug = guards::label(attrs, LABEL_SERVICE).unwrap_or("");
        let proxied = guards::label(attrs, LABEL_PROXY).is_some_and(|p| !p.is_empty());
        let status = guards::status_of(attrs);
        if !proxied && status != "running" && !slug.is_empty() {
            has_stopped.insert(slug.to_owned());
        }
        if !in_config(attrs, guards::service_data(state, slug)) {
            continue;
        }
        if proxied {
            copies.insert(guards::name_of(attrs));
        } else if status == "running" {
            running.insert(slug.to_owned());
        } else {
            stopped.insert(slug.to_owned());
        }
    }

    let movable: Vec<String> = running.difference(&has_stopped).cloned().collect();
    let movable_set: BTreeSet<&str> = movable.iter().map(String::as_str).collect();
    let in_config_stopped: Vec<String> = stopped
        .union(&running)
        .filter(|s| !movable_set.contains(s.as_str()))
        .cloned()
        .collect();
    let in_config_copies: Vec<String> = copies.into_iter().collect();

    Ok(json!({
        "mode": if shim_available(&state.shim_binary) { effective_mode(state) } else { "unavailable" },
        "source": source(state),
        "in_config": movable,
        "in_config_stopped": in_config_stopped,
        "in_config_copies": in_config_copies,
    }))
}

pub fn default_shim_path() -> PathBuf {
    std::env::var("CASHPILOT_SHIM_BINARY")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SHIM_BINARY))
}

pub fn shim_available(path: &Path) -> bool {
    path.is_file()
}

/// How one earner is created with its secrets in the file (`secret_env.Plan`).
/// Custom `Debug` ensures no secret bytes ever appear in debug output.
pub struct Plan {
    pub env: BTreeMap<String, String>,
    pub entrypoint: Vec<String>,
    pub command: Vec<String>,
    pub keys: Vec<String>,
    pub entrypoint_len: usize,
    shim_bytes: Vec<u8>,
    env_bytes: Vec<u8>,
    pub uid: u64,
    pub mode: u32,
    pub volume: String,
}

impl fmt::Debug for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretEnvPlan")
            .field("keys", &self.keys)
            .field("entrypoint_len", &self.entrypoint_len)
            .field("uid", &self.uid)
            .field("mode", &format_args!("{:#o}", self.mode))
            .field("volume", &self.volume)
            .finish()
    }
}

impl Plan {
    pub fn labels(&self) -> Vec<(String, String)> {
        vec![
            (LABEL_KEYS.to_owned(), self.keys.join(",")),
            (
                LABEL_ENTRYPOINT_LEN.to_owned(),
                self.entrypoint_len.to_string(),
            ),
        ]
    }

    pub fn mount_json(&self) -> Value {
        json!({
            "Type": "volume",
            "Source": self.volume,
            "Target": SECRET_DIR,
            "ReadOnly": false,
        })
    }

    /// The two files as a tar for `put_archive` (`secret_env.archive`).
    pub fn archive(&self) -> Vec<u8> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        write_files(&[
            FileEntry {
                name: SHIM_NAME,
                data: &self.shim_bytes,
                mode: 0o555,
                uid: 0,
                gid: 0,
                mtime: now,
            },
            FileEntry {
                name: ENV_NAME,
                data: &self.env_bytes,
                mode: self.mode,
                uid: self.uid,
                gid: self.uid,
                mtime: now,
            },
        ])
    }
}

/// The catalog's secret variables of a service, in catalog order (`secret_env.secret_keys`).
pub fn secret_keys(service: Option<&Value>) -> Vec<String> {
    service
        .and_then(|s| s.get("docker"))
        .and_then(|d| d.get("env"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|var| var.get("secret").and_then(Value::as_bool) == Some(true))
        .filter_map(|var| var.get("key").and_then(Value::as_str))
        .filter(|k| !k.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Whether file-mode secrets apply to this service (`secret_env.covers`).
pub fn covers(service: Option<&Value>, slug: &str) -> bool {
    let Some(svc) = service else {
        return false;
    };
    if slug.starts_with("custom-") {
        return false;
    }
    if svc
        .pointer("/docker/secrets_in_file")
        .and_then(Value::as_bool)
        == Some(false)
    {
        return false;
    }
    !secret_keys(Some(svc)).is_empty()
}

fn owner(user: &str) -> (u64, u32) {
    let name = user.split(':').next().unwrap_or("").trim();
    if matches!(name, "" | "root" | "0") {
        return (0, 0o400);
    }
    if !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_digit())
        && let Ok(uid) = name.parse::<u64>()
    {
        return (uid, 0o400);
    }
    (0, 0o444)
}

/// Replace each secret value with `${NAME}` in one pass, longest value first (`secret_env._hide`).
fn hide(token: &str, values: &BTreeMap<String, String>) -> String {
    let mut ordered: Vec<(&str, &str)> = values
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (v.as_str(), k.as_str()))
        .collect();
    ordered.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.1.cmp(b.1)));

    let mut out = String::with_capacity(token.len());
    let mut i = 0;
    while i < token.len() {
        let rest = &token[i..];
        let mut matched = false;
        for &(val, key) in &ordered {
            if rest.starts_with(val) {
                out.push_str("${");
                out.push_str(key);
                out.push('}');
                i += val.len();
                matched = true;
                break;
            }
        }
        if !matched {
            if let Some(ch) = rest.chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    out
}

/// POSIX shell-style command split matching Python `shlex.split`.
pub fn shlex_split(input: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\t' | '\r' | '\n' => {
                if in_token {
                    out.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            '\'' => {
                in_token = true;
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '\'' {
                        closed = true;
                        break;
                    }
                    cur.push(c);
                }
                if !closed {
                    return None;
                }
            }
            '"' => {
                in_token = true;
                let mut closed = false;
                while let Some(c) = chars.next() {
                    if c == '"' {
                        closed = true;
                        break;
                    }
                    if c == '\\' {
                        if let Some(&next) = chars.peek()
                            && matches!(next, '"' | '\\')
                        {
                            chars.next();
                            cur.push(next);
                            continue;
                        }
                        cur.push('\\');
                    } else {
                        cur.push(c);
                    }
                }
                if !closed {
                    return None;
                }
            }
            '\\' => {
                in_token = true;
                let next = chars.next()?;
                cur.push(next);
            }
            other => {
                in_token = true;
                cur.push(other);
            }
        }
    }
    if in_token {
        out.push(cur);
    }
    Some(out)
}

/// Build a file-mode secret plan, or `None` to keep the plain environment (`secret_env.plan`).
/// Never panics or errors: a fallback logs a warning without any secret value.
#[allow(clippy::too_many_arguments)]
pub fn plan(
    mode: &str,
    shim_path: &Path,
    slug: &str,
    service: Option<&Value>,
    env: &BTreeMap<String, String>,
    command: Option<&str>,
    entrypoint: Option<&[String]>,
    image_config: &Value,
    user: Option<&str>,
) -> Option<Plan> {
    if mode != MODE_FILE || !covers(service, slug) {
        return None;
    }
    let keys: Vec<String> = secret_keys(service)
        .into_iter()
        .filter(|k| env.get(k).is_some_and(|v| !v.is_empty()))
        .collect();
    if keys.is_empty() {
        return None;
    }
    if !shim_available(shim_path) {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: {MODE_ENV}=file is set, but {} is missing from this worker image; {slug} keeps its credentials in its environment",
            shim_path.display()
        );
        return None;
    }
    let shim_bytes = match std::fs::read(shim_path) {
        Ok(b) => b,
        Err(exc) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: {} could not be read ({exc}); {slug} keeps its credentials in its environment",
                shim_path.display()
            );
            return None;
        }
    };
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    for k in &keys {
        if let Some(v) = env.get(k) {
            if v.contains('\0') {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: A credential of {slug} holds a NUL byte; it keeps its credentials in its environment"
                );
                return None;
            }
            values.insert(k.clone(), v.clone());
        }
    }
    for (k, other) in env {
        if !values.contains_key(k) && values.values().any(|v| !v.is_empty() && other.contains(v)) {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: A variable of {slug} holds a credential; it keeps its credentials in its environment"
            );
            return None;
        }
    }

    let mut base: Vec<String> = match entrypoint {
        Some(ep) if !ep.is_empty() => ep.to_vec(),
        _ => image_config
            .get("Entrypoint")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    };
    if entrypoint.is_some() && base == [""] {
        base.clear();
    }
    let image_cmd: Vec<String> = if entrypoint.is_some() {
        Vec::new()
    } else {
        image_config
            .get("Cmd")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let tokens = match command.filter(|c| !c.is_empty()) {
        Some(cmd) => match shlex_split(cmd) {
            Some(t) => t,
            None => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: The command of {slug} cannot be split; it keeps its credentials in its environment"
                );
                return None;
            }
        },
        None => image_cmd,
    };
    for token in base.iter().chain(tokens.iter()) {
        if keys.iter().any(|k| token.contains(&format!("${{{k}}}"))) {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: The command of {slug} already holds a placeholder for a credential; it keeps its credentials in its environment"
            );
            return None;
        }
    }
    if base
        .iter()
        .any(|token| values.values().any(|v| token.contains(v.as_str())))
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: The entrypoint of {slug} holds a credential; it keeps its credentials in its environment"
        );
        return None;
    }
    let hidden_tokens: Vec<String> = tokens.iter().map(|t| hide(t, &values)).collect();
    let mut argv = Vec::with_capacity(base.len() + hidden_tokens.len());
    let entrypoint_len = base.len();
    argv.extend(base);
    argv.extend(hidden_tokens);
    if argv.is_empty() {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: {slug} has no entrypoint or command to start; it keeps its credentials in its environment"
        );
        return None;
    }

    let eff_user = user
        .or_else(|| image_config.get("User").and_then(Value::as_str))
        .unwrap_or("");
    let (uid, file_mode) = owner(eff_user);
    let env_bytes = shim_format::encode_env_records(
        keys.iter()
            .filter_map(|k| values.get(k).map(|v| (k.as_str(), v.as_str()))),
    );
    let clean_env: BTreeMap<String, String> = env
        .iter()
        .filter(|(k, _)| !values.contains_key(*k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let hex_id = Uuid::new_v4().simple().to_string();
    Some(Plan {
        env: clean_env,
        entrypoint: vec![SHIM_PATH.to_owned()],
        command: argv,
        keys,
        entrypoint_len,
        shim_bytes,
        env_bytes,
        uid,
        mode: file_mode,
        volume: format!("{VOLUME_PREFIX}{}", &hex_id[..16]),
    })
}

pub async fn create_volume(
    docker: &DockerClient,
    p: &Plan,
    container_name: &str,
) -> Result<(), cashpilot_worker_runtime::DockerError> {
    let labels = json!({ VOLUME_LABEL: container_name });
    docker.create_volume(&p.volume, &labels).await?;
    Ok(())
}

/// Write the shim and env file into the created, unstarted earner (`secret_env.provision`).
pub async fn provision(docker: &DockerClient, container_id: &str, p: &Plan) -> Result<(), String> {
    let tar = Bytes::from(p.archive());
    docker
        .put_archive(container_id, SECRET_DIR, tar)
        .await
        .map_err(|_| "Docker did not take the credentials file".to_owned())
}

pub async fn remove_volume(docker: &DockerClient, name: Option<&str>) {
    if let Some(name) = name.filter(|n| !n.is_empty()) {
        let _ = docker.remove_volume_strict(name).await;
    }
}

/// True when the inspected container runs through the `cashpilot-env` shim and carries
/// the secret-key label (`secret_env.is_shimmed`).
pub fn is_shimmed(attrs: &Value) -> bool {
    let Some(config) = attrs.get("Config").and_then(Value::as_object) else {
        return false;
    };
    let entrypoint_is_shim = config
        .get("Entrypoint")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.len() == 1 && arr[0].as_str() == Some(SHIM_PATH));
    if !entrypoint_is_shim {
        return false;
    }
    config
        .get("Labels")
        .and_then(Value::as_object)
        .is_some_and(|labels| labels.contains_key(LABEL_KEYS))
}

/// The earner's own entrypoint and the secret variable names stored in its credentials file,
/// for drift-comparison shape reporting (`secret_env.logical_view`).
pub fn logical_view(attrs: &Value) -> (Option<Vec<String>>, Vec<String>) {
    let config = attrs.get("Config").and_then(Value::as_object);
    let labels = config
        .and_then(|c| c.get("Labels"))
        .and_then(Value::as_object);
    let n = labels
        .and_then(|l| l.get(LABEL_ENTRYPOINT_LEN))
        .and_then(Value::as_str)
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let cmd: Vec<String> = config
        .and_then(|c| c.get("Cmd"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|v| match v.as_str() {
                    Some(s) => s.to_owned(),
                    None => v.to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    let entrypoint = if n == 0 || cmd.is_empty() {
        None
    } else {
        Some(cmd.into_iter().take(n).collect())
    };
    let keys: Vec<String> = labels
        .and_then(|l| l.get(LABEL_KEYS))
        .and_then(Value::as_str)
        .unwrap_or("")
        .split(',')
        .filter(|k| !k.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    (entrypoint, keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tar;

    #[test]
    fn hides_secrets_from_env_and_command_and_packs_tar() {
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("cashpilot-env");
        std::fs::write(&shim, b"\x7fELFshim").unwrap();

        let svc = json!({
            "docker": {
                "env": [
                    {"key": "EMAIL", "secret": false},
                    {"key": "PASS", "secret": true},
                    {"key": "TOKEN", "secret": true}
                ]
            }
        });
        let mut env = BTreeMap::new();
        env.insert("EMAIL".into(), "a@example.com".into());
        env.insert("PASS".into(), "super-secret-pass".into());
        env.insert("TOKEN".into(), "super".into());

        let img = json!({"Entrypoint": ["/bin/earner"], "User": "1000:1000"});
        let p = plan(
            MODE_FILE,
            &shim,
            "honeygain",
            Some(&svc),
            &env,
            Some("-email a@example.com -pass super-secret-pass -tok super"),
            None,
            &img,
            None,
        )
        .expect("plan should build");

        assert_eq!(
            p.env.get("EMAIL").map(String::as_str),
            Some("a@example.com")
        );
        assert!(!p.env.contains_key("PASS"));
        assert!(!p.env.contains_key("TOKEN"));
        assert_eq!(p.entrypoint, vec![SHIM_PATH]);
        assert_eq!(
            p.command,
            vec![
                "/bin/earner",
                "-email",
                "a@example.com",
                "-pass",
                "${PASS}",
                "-tok",
                "${TOKEN}"
            ]
        );
        assert_eq!(p.uid, 1000);
        assert_eq!(p.mode, 0o400);

        let archive = p.archive();
        let members = tar::members(&archive, false).unwrap();
        assert_eq!(members.len(), 2);
        assert_eq!(members[0].name, SHIM_NAME);
        assert_eq!(members[0].mode, 0o555);
        assert_eq!(tar::data(&archive, &members[0]).unwrap(), b"\x7fELFshim");
        assert_eq!(members[1].name, ENV_NAME);
        assert_eq!(members[1].mode, 0o400);
        assert_eq!(members[1].uid, 1000);
        assert_eq!(
            tar::data(&archive, &members[1]).unwrap(),
            b"PASS=super-secret-pass\0TOKEN=super\0"
        );
    }

    /// Every `None` leaves the credentials where they were, so the earner still starts.
    #[test]
    fn a_service_the_file_cannot_serve_keeps_its_environment() {
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("cashpilot-env");
        std::fs::write(&shim, b"shim").unwrap();
        let missing = dir.path().join("missing");
        let service =
            json!({"docker": {"env": [{"key": "NAME"}, {"key": "PASS", "secret": true}]}});
        let mut opted_out = service.clone();
        opted_out["docker"]["secrets_in_file"] = json!(false);
        let mut asked_for = service.clone();
        asked_for["docker"]["secrets_in_file"] = json!(true);
        let image = json!({"Entrypoint": ["/app/earner"], "Cmd": ["-h"]});
        let try_plan = |shim: &Path,
                        slug: &str,
                        service: &Value,
                        env: [(&str, &str); 2],
                        command,
                        entrypoint,
                        image| {
            let env = env.map(|(k, v)| (k.to_owned(), v.to_owned())).into();
            plan(
                MODE_FILE,
                shim,
                slug,
                Some(service),
                &env,
                command,
                entrypoint,
                image,
                None,
            )
        };
        let env = [("NAME", "box"), ("PASS", "hunter2")];
        let empty = [String::new()];

        for (why, shim, slug, service, env, command, entrypoint, image, covered) in [
            (
                "covered",
                &shim,
                "honeygain",
                &service,
                env,
                None,
                None,
                &image,
                true,
            ),
            (
                "says yes itself",
                &shim,
                "honeygain",
                &asked_for,
                env,
                None,
                None,
                &image,
                true,
            ),
            (
                "opted out",
                &shim,
                "honeygain",
                &opted_out,
                env,
                None,
                None,
                &image,
                false,
            ),
            (
                "custom service",
                &shim,
                "custom-foo",
                &service,
                env,
                None,
                None,
                &image,
                false,
            ),
            (
                "no shim",
                &missing,
                "honeygain",
                &service,
                env,
                None,
                None,
                &image,
                false,
            ),
            (
                "no value",
                &shim,
                "honeygain",
                &service,
                [("NAME", "box"), ("PASS", "")],
                None,
                None,
                &image,
                false,
            ),
            (
                "the password is in another variable too",
                &shim,
                "honeygain",
                &service,
                [("NAME", "box-hunter2"), ("PASS", "hunter2")],
                None,
                None,
                &image,
                false,
            ),
            (
                "a command that cannot be split",
                &shim,
                "honeygain",
                &service,
                env,
                Some("-p 'hunter2"),
                None,
                &image,
                false,
            ),
            (
                "the placeholder is there already",
                &shim,
                "honeygain",
                &service,
                env,
                Some("-p ${PASS}"),
                None,
                &image,
                false,
            ),
            // Docker reads [""] as no entrypoint, and then drops the image's command.
            (
                "no program left",
                &shim,
                "honeygain",
                &service,
                env,
                None,
                Some(&empty[..]),
                &image,
                false,
            ),
        ] {
            let got = try_plan(shim, slug, service, env, command, entrypoint, image);
            assert_eq!(got.is_some(), covered, "{why}");
        }
        let cleared = try_plan(
            &shim,
            "honeygain",
            &service,
            env,
            Some("/run -p hunter2"),
            Some(&empty),
            &image,
        )
        .unwrap();
        assert_eq!(cleared.command, ["/run", "-p", "${PASS}"]);
        assert_eq!(cleared.entrypoint_len, 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_shim_that_cannot_be_read_keeps_the_environment() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("cashpilot-env");
        std::fs::write(&shim, b"shim").unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o0)).unwrap();
        if std::fs::read(&shim).is_ok() {
            return; // Root reads it anyway.
        }
        let service = json!({"docker": {"env": [{"key": "PASS", "secret": true}]}});
        let env = BTreeMap::from([("PASS".to_owned(), "hunter2".to_owned())]);
        let image = json!({"Entrypoint": ["/app/earner"]});
        let got = plan(
            MODE_FILE,
            &shim,
            "honeygain",
            Some(&service),
            &env,
            None,
            None,
            &image,
            None,
        );
        assert!(got.is_none());
    }

    /// The image's user has to read the file. A name has no number here, so that file is
    /// open to everyone inside the container.
    #[test]
    fn the_credentials_file_belongs_to_the_user_that_reads_it() {
        for (user, want) in [
            ("", (0, 0o400)),
            ("root", (0, 0o400)),
            ("0:0", (0, 0o400)),
            ("1000", (1000, 0o400)),
            ("1000:1000", (1000, 0o400)),
            ("node", (0, 0o444)),
            ("node:node", (0, 0o444)),
        ] {
            assert_eq!(owner(user), want, "{user}");
        }
    }

    #[test]
    fn is_shimmed_and_logical_view_match_3x() {
        let shimmed = json!({
            "Config": {
                "Entrypoint": [SHIM_PATH],
                "Cmd": ["/usr/bin/earner", "--flag", "val"],
                "Labels": {
                    LABEL_KEYS: "EARNFM_TOKEN,API_SECRET",
                    LABEL_ENTRYPOINT_LEN: "1"
                }
            }
        });
        assert!(is_shimmed(&shimmed));
        let (ep, keys) = logical_view(&shimmed);
        assert_eq!(ep, Some(vec!["/usr/bin/earner".to_owned()]));
        assert_eq!(
            keys,
            vec!["EARNFM_TOKEN".to_owned(), "API_SECRET".to_owned()]
        );

        let no_ep = json!({
            "Config": {
                "Entrypoint": [SHIM_PATH],
                "Cmd": ["--arg"],
                "Labels": {
                    LABEL_KEYS: "TOKEN",
                    LABEL_ENTRYPOINT_LEN: "0"
                }
            }
        });
        assert!(is_shimmed(&no_ep));
        assert_eq!(logical_view(&no_ep), (None, vec!["TOKEN".to_owned()]));

        let plain = json!({
            "Config": {
                "Entrypoint": ["/usr/bin/earner"],
                "Labels": {
                    "cashpilot.secrets-file": "true"
                }
            }
        });
        assert!(!is_shimmed(&plain));
    }
}
