//! Desktop `config.json`, 6-variable environment carry-over without a marker (§3.7),
//! dead settings removal (§7 #28), plain Settings labels (§7 #27), and Desktop 1.x
//! refusal (D5, matrix row 27).

use crate::crypto::{write_private_atomic, write_private_atomic_report_published};
use crate::keychain::{
    ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER, FALLBACK_PAIRING, FALLBACK_PAIRING_ALT,
    KEYRING_SERVICE, KeychainBackend, KeychainError, Secret, read_secret,
};
use cashpilot_config::secrets::{FileError, KEY_FILE_LIMIT, read_regular_file_bounded};
use cashpilot_config::{Redacted, Shown};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE: &str = "config.json";
pub const CONFIG_LOCK_FILE: &str = "config.json.lock";
pub const PAIRING_FILE: &str = "pairing.json";
pub const PAIRING_LOCK_FILE: &str = "pairing.json.lock";

/// An earlier Desktop version can leave these files empty after leaving a fleet.
/// Note: `server-commands-firewall.json` is NOT in this list because Desktop 2.3 keeps it
/// as `{}` when re-pairing (Go `internal/config/pairing.go:128-130,347-366`).
pub const LEGACY_1X_FILES: &[&str] = &[
    ".upstream_enrolment_key",
    ".upstream_worker_key",
    ".upstream_worker_key.generation",
];

/// Remove [`LEGACY_1X_FILES`] before a pairing that already has a revision changes again.
/// `config.json` names the new revision before `pairing.json` does. A stop between the two
/// must not leave these files, because the next start would take the folder for one of
/// Desktop 1.x ([`detect_desktop_1x`]) and never complete the change. So when this fails,
/// the change must not go on.
pub fn remove_old_pairing_files(app_dir: &Path) -> Result<(), String> {
    for name in LEGACY_1X_FILES {
        match fs::remove_file(app_dir.join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("cannot remove the old pairing file {name}: {e}"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The six advanced environment variables carried over into `config.json` when absent (§3.6, §3.7).
/// Collect the process environment for takeover and `--check` without panicking on a
/// non-Unicode entry: unrelated entries that are not Unicode are skipped, while a
/// `CASHPILOT_*` setting or a variable that locates the data folder must be Unicode.
/// The error names the variable, never its value.
pub fn env_map_from(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Result<BTreeMap<String, String>, String> {
    env_map_from_for_cli(vars, None)
}

/// Like [`env_map_from`], but when an explicit `--data-dir` CLI path is supplied,
/// excludes the superseded `CASHPILOT_DESKTOP_DATA_DIR` variable from Unicode
/// validation so `--data-dir` can rescue a shell with an undecodable override.
pub fn env_map_from_for_cli(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    cli_data_dir: Option<&Path>,
) -> Result<BTreeMap<String, String>, String> {
    const PATH_VARS: [&str; 4] = ["HOME", "APPDATA", "XDG_DATA_HOME", "USERPROFILE"];
    let skip_data_dir_env = cli_data_dir.is_some_and(|d| !d.to_string_lossy().trim().is_empty());
    let mut map = BTreeMap::new();
    for (key, value) in vars {
        let Ok(key) = key.into_string() else { continue };
        if skip_data_dir_env && key == crate::paths::DATA_DIR_ENV {
            continue;
        }
        match value.into_string() {
            Ok(value) => {
                map.insert(key, value);
            }
            Err(_) if key.starts_with("CASHPILOT_") || PATH_VARS.contains(&key.as_str()) => {
                return Err(format!(
                    "environment variable {key} is not valid Unicode; fix or unset it"
                ));
            }
            Err(_) => {}
        }
    }
    Ok(map)
}

/// [`env_map_from`] over the current process environment.
pub fn current_env_map() -> Result<BTreeMap<String, String>, String> {
    env_map_from(std::env::vars_os())
}

/// [`env_map_from_for_cli`] over the current process environment.
pub fn current_env_map_for_cli(
    cli_data_dir: Option<&Path>,
) -> Result<BTreeMap<String, String>, String> {
    env_map_from_for_cli(std::env::vars_os(), cli_data_dir)
}

pub const ENV_PROXIED_ONLY: &str = "CASHPILOT_PROXIED_ONLY";
pub const ENV_EARNER_SECRETS: &str = "CASHPILOT_EARNER_SECRETS";

/// How secrets reach an earner, "file" or "env", for a value of the setting (Go
/// `EarnerSecretsMode`). Capitals and spaces do not count, and nothing set is "env". The save,
/// the Settings screen and the deploy all take this answer.
pub fn earner_secrets_mode(value: Option<&str>) -> &'static str {
    match value {
        Some(v) if v.trim().eq_ignore_ascii_case("file") => "file",
        _ => "env",
    }
}

pub const ENV_PIDS_LIMIT: &str = "CASHPILOT_PIDS_LIMIT";
pub const ENV_TUNNEL_IMAGE: &str = "CASHPILOT_TUNNEL_IMAGE";
pub const ENV_EARNFM_KEY: &str = "CASHPILOT_EARNFM_SUPABASE_ANON_KEY";
pub const ENV_REPOCKET_KEY: &str = "CASHPILOT_REPOCKET_FIREBASE_KEY";

/// The variables [`carry_over_env_into_config`] reads.
pub const CARRIED_OVER_ENV: [&str; 6] = [
    ENV_PROXIED_ONLY,
    ENV_EARNER_SECRETS,
    ENV_PIDS_LIMIT,
    ENV_TUNNEL_IMAGE,
    ENV_EARNFM_KEY,
    ENV_REPOCKET_KEY,
];

/// Collector keys carried over into `config.json` (`collectorKeys`).
/// Never derives `Debug` so keys are never logged.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectorKeys {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earnfm_supabase_anon_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repocket_firebase_key: Option<String>,
}

impl CollectorKeys {
    /// Neither key is set: `collectorKeys` is left out of `config.json`. An explicitly
    /// empty key is kept, so a save does not turn it back into "not configured".
    pub fn is_unset(&self) -> bool {
        self.earnfm_supabase_anon_key.is_none() && self.repocket_firebase_key.is_none()
    }

    pub fn is_empty(&self) -> bool {
        self.earnfm_supabase_anon_key
            .as_deref()
            .is_none_or(|s| s.is_empty())
            && self
                .repocket_firebase_key
                .as_deref()
                .is_none_or(|s| s.is_empty())
    }
}

impl fmt::Debug for CollectorKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CollectorKeys")
            .field(
                "earnfm_supabase_anon_key",
                &self.earnfm_supabase_anon_key.as_deref().map(|s| {
                    if s.is_empty() {
                        "<cleared>"
                    } else {
                        "<hidden>"
                    }
                }),
            )
            .field(
                "repocket_firebase_key",
                &self.repocket_firebase_key.as_deref().map(|s| {
                    if s.is_empty() {
                        "<cleared>"
                    } else {
                        "<hidden>"
                    }
                }),
            )
            .finish()
    }
}

/// Persisted guided-setup journal (`config.json` `setupJournal`,
/// Go `internal/config/config.go:159, 209-224`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupJournal {
    pub flow: String,
    pub step: String,
    pub boot_time_before: String,
    pub exe_path: String,
    pub attempts: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub finish: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageUpdates {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub hour: i32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub offer: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_run: String,
}

/// Desktop 3.0 `config.json`, matching Go 2.x `AppConfig` JSON field names.
///
/// - Dead settings (`timezone`, `autoUpdate`, §7 #28) are NOT serialized on write
///   and accepted-and-dropped on read (via `read_legacy_fields` / `serde(skip_serializing)`).
/// - Legacy 1.x `fleetApiKey` is detected during 1.x refusal and never serialized.
/// - Never derives `Debug` because it holds `collector_keys` and may carry `upstream_url`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopConfig {
    #[serde(default)]
    pub first_run_complete: bool,
    #[serde(default = "default_display_currency")]
    pub display_currency: String,
    #[serde(default = "default_runtime_provider")]
    pub runtime_provider: String,
    #[serde(default = "default_hostname_prefix")]
    pub hostname_prefix: String,
    #[serde(default = "default_collect_interval")]
    pub collect_interval_minutes: i32,
    #[serde(default = "default_retention_days")]
    pub retention_days: i32,
    #[serde(default = "default_fleet_bind")]
    pub fleet_bind_address: String,
    #[serde(default = "default_fleet_port")]
    pub fleet_port: u16,
    #[serde(default)]
    pub metrics_enabled: bool,
    #[serde(default)]
    pub fleet_server_enabled: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub upstream_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub miners: String,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub upstream_interval_minutes: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub upstream_history_pushed_to: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub drift_warnings_off: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub drift_ignored: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub isolation: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub isolation_on: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub activity_enabled: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ip_checks: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_journal: Option<SetupJournal>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub server_commands_off: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub server_commands_chosen: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pairing_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_updates: Option<ImageUpdates>,

    // Six advanced settings carried over from the environment (§3.6, §3.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxied_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earner_secrets: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pids_limit: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_image: Option<String>,
    #[serde(default, skip_serializing_if = "CollectorKeys::is_unset")]
    pub collector_keys: CollectorKeys,

    // Read-only detection fields (never serialized back out):
    #[serde(default, skip_serializing)]
    pub legacy_fleet_api_key: Option<String>,
    #[serde(default, rename = "fleetApiKey", skip_serializing)]
    pub raw_fleet_api_key: String,
    #[serde(default, rename = "timezone", skip_serializing)]
    pub legacy_timezone: String,
    #[serde(default, rename = "autoUpdate", skip_serializing)]
    pub legacy_auto_update: bool,

    /// Preserve unknown fields (e.g., `setupJournal`, `sessionConsent`, future fields).
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// The join that turned the hub off, by its revision. A rollback of that join turns the hub on
/// again. It is in `extra`: an earlier version does not know it, and drops it when it saves.
const HUB_OFF_BY: &str = "fleetServerOffBy";

impl DesktopConfig {
    /// For the join `next`, in the write that names it: note whether the hub was on, and with
    /// `turn_off` turn it off. `live` is the revision in `pairing.json`. A join that this one
    /// replaces before it was proven passes its note on.
    pub fn hub_off_for_join(&mut self, live: &str, next: &str, turn_off: bool) {
        let marked = &self.pairing_revision;
        let mut was_on = marked != live && self.hub_off_by() == Some(marked);
        if turn_off {
            was_on |= self.fleet_server_enabled;
            self.fleet_server_enabled = false;
        }
        self.set_hub_note(was_on.then(|| next.into()));
    }

    /// The user turned the hub on while this computer is a member. That waits, and a rollback of
    /// the join gives it.
    pub fn hub_on_if_taken_back(&mut self) {
        let join = self.pairing_revision.clone();
        self.set_hub_note((!join.is_empty()).then(|| join.into()));
    }

    fn hub_off_by(&self) -> Option<&str> {
        self.extra.get(HUB_OFF_BY)?.as_str()
    }

    pub fn hub_note(&self) -> Option<serde_json::Value> {
        self.extra.get(HUB_OFF_BY).cloned()
    }

    pub fn set_hub_note(&mut self, note: Option<serde_json::Value>) {
        match note {
            Some(note) => self.extra.insert(HUB_OFF_BY.to_owned(), note),
            None => self.extra.remove(HUB_OFF_BY),
        };
    }
}

impl fmt::Debug for DesktopConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopConfig")
            .field("mode", &self.mode)
            .field("hostname_prefix", &self.hostname_prefix)
            .field("upstream_url", &Redacted(&self.upstream_url))
            .field("collector_keys", &self.collector_keys)
            .finish_non_exhaustive()
    }
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            first_run_complete: false,
            display_currency: default_display_currency(),
            runtime_provider: default_runtime_provider(),
            hostname_prefix: default_hostname_prefix(),
            collect_interval_minutes: default_collect_interval(),
            retention_days: default_retention_days(),
            fleet_bind_address: default_fleet_bind(),
            fleet_port: default_fleet_port(),
            metrics_enabled: false,
            fleet_server_enabled: false,
            upstream_url: String::new(),
            miners: String::new(),
            upstream_interval_minutes: 0,
            upstream_history_pushed_to: String::new(),
            drift_warnings_off: false,
            drift_ignored: BTreeMap::new(),
            isolation: String::new(),
            isolation_on: false,
            activity_enabled: false,
            ip_checks: String::new(),
            mode: String::new(),
            setup_journal: None,
            language: String::new(),
            server_commands_off: false,
            server_commands_chosen: false,
            pairing_revision: String::new(),
            image_updates: None,
            proxied_only: None,
            earner_secrets: None,
            pids_limit: None,
            tunnel_image: None,
            collector_keys: CollectorKeys::default(),
            legacy_fleet_api_key: None,
            raw_fleet_api_key: String::new(),
            legacy_timezone: String::new(),
            legacy_auto_update: false,
            extra: BTreeMap::new(),
        }
    }
}

fn default_display_currency() -> String {
    "USD".to_owned()
}
fn default_runtime_provider() -> String {
    "existing-docker".to_owned()
}
fn default_hostname_prefix() -> String {
    "cashpilot".to_owned()
}
fn default_collect_interval() -> i32 {
    60
}
fn default_retention_days() -> i32 {
    400
}
fn default_fleet_bind() -> String {
    "127.0.0.1".to_owned()
}
fn default_fleet_port() -> u16 {
    8085
}
fn is_false(b: &bool) -> bool {
    !*b
}
fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

/// 2.x `pairing.json` (1.x carriers dropped per D5). The zero values of the last four
/// fields are left out, as Go's `omitempty` writes them (`internal/config/pairing.go:17-23`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pairing {
    pub revision: String,
    #[serde(default)]
    pub server_url: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub suspended: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub alternate: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub firewall_program: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub remove_firewall: bool,
}

/// `pairing.json` as Go's `savePairing` writes it: compact `json.Marshal` (`pairing.go:278`).
pub fn pairing_json(p: &Pairing) -> Vec<u8> {
    serde_json::to_vec(p).expect("a Pairing always serializes")
}

/// Whether a Desktop 1.x carry-over is waiting in this folder: Go `enrolSavedPairing`'s
/// `carry := enrol != "" || worker != ""` (`mode.go:431-441`), read the same way, from
/// the 1.x files and the two 1.x keychain accounts. `server_url` is the server
/// `config.json` names, which a versioned worker key must match.
///
/// The two keychain accounts count only when `shared_allowed` is set and this folder
/// has no live `pairing.json`. They are shared by every folder of the OS account. Every
/// publication deletes them, as Go does (`pairing.go:118-123`), but one from another
/// folder, or a 1.x save after a downgrade, can bring them back. Alone they are no
/// evidence that this folder's interrupted publication was a carry-over, so a caller
/// sets `shared_allowed` only when the publication itself staged a Go 2.x credential
/// for the marker's revision ([`staged_by_go`]): Go stages its credential before it
/// marks `config.json` (`pairing.go:97-106`). This folder's own 1.x files always count.
///
/// An error means the carry-over cannot be told apart from no carry-over (an
/// unreadable keychain, `pairing.json` or file, or a malformed worker key generation),
/// where Go waits for a later start. A caller then changes nothing.
pub fn legacy_1x_carry_over_present(
    app_dir: &Path,
    backend: &dyn KeychainBackend,
    server_url: &str,
    shared_allowed: bool,
) -> Result<bool, String> {
    let shared = shared_allowed && !live_pairing_file(app_dir)?;
    let enrol = legacy_enrolment_key(app_dir, backend, shared)?;
    let worker = legacy_worker_key_present(app_dir, backend, server_url, shared)?;
    Ok(!enrol.is_empty() || worker)
}

/// The answer both startup repairs give [`decide_interrupted_publication`]'s
/// `carry_over_source`. `go_staged` is whether the publication's staged slot holds a
/// credential Go 2.x wrote for the marker's revision ([`staged_by_go`]), `None` when the
/// slot cannot be checked now.
///
/// `Some(true)`: a 1.x carry-over is still waiting ([`legacy_1x_carry_over_present`]).
/// `Some(false)`: the publication was not one. `None`: change nothing, because
/// - the slot cannot be checked now, or
/// - Go staged the credential, this folder has no live `pairing.json`, and no 1.x key is
///   left. Another folder's publication deletes the shared 1.x accounts
///   (`pairing.go:118-124`), so their absence does not prove a failed first join. Go
///   keeps config.json as it is here and waits for the user to join or leave
///   (`mode.go:431-463`). The staged credential has no owner tag, so it is not adopted.
pub fn interrupted_carry_over(
    app_dir: &Path,
    backend: &dyn KeychainBackend,
    server_url: &str,
    go_staged: Option<bool>,
) -> Result<Option<bool>, String> {
    let Some(go_staged) = go_staged else {
        return Ok(None);
    };
    let waiting = legacy_1x_carry_over_present(app_dir, backend, server_url, go_staged)?;
    if !waiting && go_staged && !live_pairing_file(app_dir)? {
        return Ok(None);
    }
    Ok(Some(waiting))
}

/// The `origin` a pairing credential this build writes carries when it has no owner tag
/// (no client ID could be read or made for the folder). Go 2.x writes the credential
/// with neither field (`savePairingCredential`, `pairing.go:297-305`, which marshals
/// only `revision`, `worker` and `enrolment`), and Go's reader ignores fields it does not
/// know, so a record with neither is Go's and a record with either is this build's.
pub const UNTAGGED_CREDENTIAL_ORIGIN: &str = "desktop-4";

/// Whether `raw` is a pairing credential for `revision` that Go 2.x staged: no owner tag
/// and no [`UNTAGGED_CREDENTIAL_ORIGIN`]. Both startup repairs use it to tie the shared
/// 1.x keychain accounts to an interrupted publication ([`legacy_1x_carry_over_present`]).
/// A record that does not parse is not Go's: `worker` and `enrolment` must be strings,
/// as Go writes them (`pairing.go:26-30`, empty allowed), the same shape the app and
/// fleet credential readers require.
pub fn staged_by_go(raw: &str, revision: &str) -> bool {
    #[derive(Deserialize)]
    struct Staged {
        #[serde(default)]
        revision: String,
        #[serde(default)]
        #[allow(dead_code)]
        worker: String,
        #[serde(default)]
        #[allow(dead_code)]
        enrolment: String,
        #[serde(default)]
        owner: String,
        #[serde(default)]
        origin: String,
    }
    serde_json::from_str::<Staged>(raw)
        .is_ok_and(|s| s.revision == revision && s.owner.is_empty() && s.origin.is_empty())
}

/// A first publication reuses the alternate slot. If that file is the only evidence
/// for a pending carry-over, keep its exact bytes and the config fields a replacement
/// changes until both revisions agree. All calls hold the pairing and config locks.
/// This record contains a credential. Never derive Debug or report parser errors.
#[derive(Serialize, Deserialize)]
pub struct PendingCarryOver {
    #[serde(skip)]
    name: &'static str,
    revision: String,
    upstream_url: String,
    mode: String,
    fleet_server_enabled: bool,
    replacement: String,
    fallback: String,
}

impl PendingCarryOver {
    // An unreadable record or one still needed by another interrupted revision
    // stays untouched. A fresh replacement can still protect its own fallback.
    const FILES: [&str; 2] = [".pairing-carry-over.json", ".pairing-carry-over-next.json"];
    const LIMIT: u64 = 8 * cashpilot_config::secrets::KEY_FILE_LIMIT;

    fn read(dir: &Path, name: &str, limit: u64) -> Result<Option<String>, String> {
        use cashpilot_config::secrets::{FileError, read_regular_file_bounded};
        match read_regular_file_bounded(&dir.join(name), limit) {
            Ok(raw) => Ok(Some(raw)),
            Err(FileError::Io(std::io::ErrorKind::NotFound)) => Ok(None),
            Err(_) => Err(format!("cannot read {name}")),
        }
    }

    fn load(dir: &Path, name: &'static str) -> Result<Option<Self>, String> {
        let Some(raw) = Self::read(dir, name, Self::LIMIT)? else {
            return Ok(None);
        };
        let invalid = || format!("cannot reconcile {name}");
        let mut record: Self = serde_json::from_str(&raw).map_err(|_| invalid())?;
        if record.revision.is_empty()
            || record.replacement.is_empty()
            || record.revision == record.replacement
            || record.fallback.len() as u64 > cashpilot_config::secrets::KEY_FILE_LIMIT
            || !staged_by_go(&record.fallback, &record.revision)
        {
            return Err(invalid());
        }
        record.name = name;
        Ok(Some(record))
    }

    pub fn preserve(
        dir: &Path,
        cfg: &DesktopConfig,
        replacement: &str,
    ) -> Result<Option<Self>, String> {
        if cfg.pairing_revision.is_empty() {
            return Ok(None);
        }
        let Some(fallback) = Self::read(
            dir,
            FALLBACK_PAIRING_ALT,
            cashpilot_config::secrets::KEY_FILE_LIMIT,
        )?
        else {
            return Ok(None);
        };
        if !staged_by_go(&fallback, &cfg.pairing_revision) {
            return Ok(None);
        }
        let name = Self::FILES
            .into_iter()
            .find(|name| match Self::load(dir, name) {
                Ok(None) => true,
                // Cleanup after a rollback failed, but this is the very same copy.
                Ok(Some(old)) => old.revision == cfg.pairing_revision && old.fallback == fallback,
                Err(_) => false,
            })
            .ok_or_else(|| {
                format!(
                    "cannot safely store a carry-over in {} or {}",
                    Self::FILES[0],
                    Self::FILES[1]
                )
            })?;
        let record = Self {
            name,
            revision: cfg.pairing_revision.clone(),
            upstream_url: cfg.upstream_url.clone(),
            mode: cfg.mode.clone(),
            fleet_server_enabled: cfg.fleet_server_enabled,
            replacement: replacement.to_owned(),
            fallback,
        };
        let bytes = serde_json::to_vec(&record).map_err(|_| format!("cannot encode {name}"))?;
        if bytes.len() as u64 > Self::LIMIT {
            return Err(format!("{name} would be too large"));
        }
        write_private_atomic(&dir.join(name), &bytes)
            .map_err(|e| format!("cannot preserve {name}: {e}"))?;
        Ok(Some(record))
    }

    /// A matching pair of revisions proves that later user action superseded
    /// the old credential. A lone, unrelated marker does not.
    pub fn committed(dir: &Path, revision: &str) {
        for name in Self::FILES {
            match Self::load(dir, name) {
                Ok(Some(record)) if record.revision != revision => record.finish(dir),
                Err(_) => eprintln!("Cannot check {name}. Pairing cleanup will retry later."),
                _ => {}
            }
        }
    }

    /// Reconcile before either startup repair examines the staged slot. A
    /// replacement marker alone still needs the normal ownership check. On
    /// read or restore failure the caller can defer rollback and continue.
    pub fn recover(dir: &Path, cfg: &DesktopConfig, paired: &str) -> Result<Option<Self>, String> {
        if !paired.is_empty() {
            if paired == cfg.pairing_revision {
                Self::committed(dir, paired);
            }
            return Ok(None);
        }
        let mut unreadable = None;
        for name in Self::FILES {
            let record = match Self::load(dir, name) {
                Ok(Some(record)) => record,
                Ok(None) => continue,
                Err(err) => {
                    unreadable = Some(err);
                    continue;
                }
            };
            if cfg.pairing_revision == record.replacement {
                return Ok(Some(record));
            }
            if cfg.pairing_revision == record.revision {
                record.restore(dir)?;
                return Ok(None);
            }
            if cfg.pairing_revision.is_empty() {
                // An earlier version dropped the marker. Keep its settings.
                // Only put the credential back in an empty slot or over this
                // transaction's own write, never over another user's choice.
                let slot = Self::read(
                    dir,
                    FALLBACK_PAIRING_ALT,
                    cashpilot_config::secrets::KEY_FILE_LIMIT,
                )?;
                if slot.as_ref().is_none_or(|raw| {
                    *raw == record.fallback
                        || serde_json::from_str::<PairingCredential>(raw)
                            .is_ok_and(|c| c.revision == record.replacement)
                }) {
                    record.restore(dir)?;
                }
            }
        }
        match unreadable {
            Some(err) => Err(err),
            None => Ok(None),
        }
    }

    /// No pairing.json exists and the marker still names the old revision.
    /// A different value here was staged but never committed. A stop between
    /// its write and its marker must not prevent restoration.
    pub fn restore(&self, dir: &Path) -> Result<(), String> {
        let restore = || -> Result<(), String> {
            crate::client_id::sync_dir(dir).map_err(|e| e.to_string())?;
            let raw = Self::read(
                dir,
                FALLBACK_PAIRING_ALT,
                cashpilot_config::secrets::KEY_FILE_LIMIT,
            )?;
            if raw.as_ref() != Some(&self.fallback) {
                write_private_atomic(&dir.join(FALLBACK_PAIRING_ALT), self.fallback.as_bytes())
                    .map_err(|e| format!("cannot write {FALLBACK_PAIRING_ALT}: {e}"))?;
            }
            Ok(())
        };
        restore().map_err(|e| format!("cannot restore {}: {e}", self.name))?;
        self.finish(dir);
        Ok(())
    }

    pub fn restore_config(&self, cfg: &mut DesktopConfig) {
        cfg.pairing_revision.clone_from(&self.revision);
        cfg.upstream_url.clone_from(&self.upstream_url);
        cfg.mode.clone_from(&self.mode);
        cfg.fleet_server_enabled = self.fleet_server_enabled;
    }

    fn finish(&self, dir: &Path) {
        if crate::client_id::sync_dir(dir)
            .and_then(|()| fs::remove_file(dir.join(self.name)))
            .and_then(|()| crate::client_id::sync_dir(dir))
            .is_err()
        {
            eprintln!(
                "Cannot remove {}. Pairing cleanup will retry later.",
                self.name
            );
        }
    }
}

/// The published revision, including the revision that records a Leave.
fn published_revision(app_dir: &Path) -> Result<Option<String>, String> {
    match read_regular_file_bounded(&app_dir.join(PAIRING_FILE), KEY_FILE_LIMIT) {
        Ok(raw) => serde_json::from_str::<Pairing>(&raw)
            .map(|p| Some(p.revision).filter(|r| !r.is_empty()))
            .map_err(|e| format!("invalid pairing.json, line {}", e.line())),
        Err(FileError::Io(std::io::ErrorKind::NotFound)) => Ok(None),
        Err(e) => Err(format!("failed to read pairing.json: {e}")),
    }
}

fn live_pairing_file(app_dir: &Path) -> Result<bool, String> {
    Ok(published_revision(app_dir)?.is_some())
}

/// One legacy keychain account, or `NotFound` when the shared accounts do not count.
fn legacy_keychain_get(
    backend: &dyn KeychainBackend,
    account: &str,
    shared: bool,
) -> Result<Secret, KeychainError> {
    if shared {
        backend.get(KEYRING_SERVICE, account)
    } else {
        Err(KeychainError::NotFound)
    }
}

/// Whether a keychain error hides an entry, as `read_secret` decides it: anything but
/// `NotFound`, except `Unavailable` where the store may be absent (headless Linux).
fn legacy_keychain_refuses(backend: &dyn KeychainBackend, err: &KeychainError) -> bool {
    match err {
        KeychainError::NotFound => false,
        KeychainError::Unavailable(_) => backend.is_always_present(),
        _ => true,
    }
}

/// Leave can clear a credential by writing an empty file. Keep that distinct from
/// a missing file because an empty enrolment file takes precedence over the keychain.
fn legacy_file(app_dir: &Path, name: &str) -> Result<Option<String>, FileError> {
    match read_regular_file_bounded(&app_dir.join(name), KEY_FILE_LIMIT) {
        Ok(value) => Ok(Some(value)),
        Err(FileError::Io(std::io::ErrorKind::NotFound)) => Ok(None),
        Err(err) => Err(err),
    }
}

/// Go `LegacyEnrolmentKey` (`internal/config/config.go:712-725`): the file when it can
/// be read, even empty, otherwise the `upstream-enrolment-key` keychain account. A file
/// that exists but cannot be read is an error, where Go falls through to the keychain:
/// this check only decides a rollback, and a source it cannot read leaves everything as
/// it is. Go never clears the server on this read; with no carry-over it returns and
/// retries on a later start (`mode.go:433-436`, `mode.go:461-462`).
fn legacy_enrolment_key(
    app_dir: &Path,
    backend: &dyn KeychainBackend,
    shared: bool,
) -> Result<String, String> {
    if let Some(value) = legacy_file(app_dir, LEGACY_1X_FILES[0])
        .map_err(|err| format!("cannot read the Desktop 1.x enrolment key file ({err})"))?
    {
        return Ok(value.trim().to_owned());
    }
    match legacy_keychain_get(backend, ACCOUNT_LEGACY_ENROL, shared) {
        Ok(secret) => Ok(secret.expose().trim().to_owned()),
        Err(err) if !legacy_keychain_refuses(backend, &err) => Ok(String::new()),
        Err(err) => Err(format!(
            "cannot read the Desktop 1.x enrolment key ({ACCOUNT_LEGACY_ENROL}): {err}"
        )),
    }
}

/// Go `LegacyWorkerKey` (`internal/config/worker_key.go:16-50`), reduced to whether it
/// returns a key: a generation file pins the versioned `v1:` key that matches it and
/// the server; without one, a plain key counts. A generation with no matching key, a
/// generation that is not a number, or a store that cannot be read is an error, even
/// when the other store holds a key: this check only decides a rollback, and a source
/// it cannot read leaves everything as it is.
fn legacy_worker_key_present(
    app_dir: &Path,
    backend: &dyn KeychainBackend,
    server_url: &str,
    shared: bool,
) -> Result<bool, String> {
    const UNAVAILABLE: &str = "the saved Desktop 1.x worker key is unavailable";
    // Repair needs the exact generation. Only a missing file means unversioned.
    let generation: u64 = match legacy_file(app_dir, LEGACY_1X_FILES[2])
        .map_err(|err| format!("cannot read the Desktop 1.x worker key generation ({err})"))?
    {
        None => 0,
        Some(raw) if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) => raw
            .parse()
            .map_err(|_| "the Desktop 1.x worker key generation is out of range")?,
        Some(_) => return Err("the Desktop 1.x worker key generation is not a number".to_owned()),
    };
    let (stored, store_refused) = match legacy_keychain_get(backend, ACCOUNT_LEGACY_WORKER, shared)
    {
        Ok(secret) => (secret.expose().to_owned(), false),
        Err(err) => (String::new(), legacy_keychain_refuses(backend, &err)),
    };
    if store_refused {
        return Err(UNAVAILABLE.to_owned());
    }
    let fallback = legacy_file(app_dir, LEGACY_1X_FILES[1])
        .map_err(|_| UNAVAILABLE)?
        .unwrap_or_default();
    #[derive(Deserialize)]
    struct VersionedKey {
        #[serde(default)]
        key: Option<String>,
        #[serde(default)]
        generation: Option<u64>,
        #[serde(default)]
        server: Option<String>,
    }
    // The old writer used the fallback when the keychain kept an earlier key.
    for value in [fallback.as_str(), stored.as_str()] {
        let value = value.trim();
        if let Some(data) = value.strip_prefix("v1:") {
            if let Ok(key) = serde_json::from_str::<VersionedKey>(data) {
                let server = key.server.unwrap_or_default();
                if generation != 0
                    && key.generation.unwrap_or_default() == generation
                    && (server.is_empty() || server == server_url)
                {
                    return Ok(!key.key.unwrap_or_default().is_empty());
                }
            }
        } else if generation == 0 && !value.is_empty() {
            return Ok(true);
        }
    }
    if generation != 0 {
        return Err(UNAVAILABLE.to_owned());
    }
    Ok(false)
}

/// What the shared keychain entry of an interrupted publication's staged slot tells a
/// startup repair, read after this folder's fallback file for that slot
/// ([`staged_keychain_entry`]).
pub enum StagedKeychainEntry {
    /// The entry, to check as it is.
    Entry(Secret),
    /// Nothing for the check: no entry, or a keychain that is absent here while the
    /// fallback file is the store.
    Absent,
    /// The entry cannot be checked now: the change stays inactive until a later start.
    Unchecked,
}

/// The one policy both startup repairs follow for the keychain side of a staged slot:
/// the desktop app's (`complete_interrupted_publication_locked`) and the fleet's
/// (`PairingStore::repair_interrupted_publication`). `fallback_held` is whether this
/// folder's fallback file for the slot holds a value (whitespace only counts as none).
///
/// - An entry is checked as it is; `NotFound` holds nothing.
/// - `Unavailable` from a keychain that may be absent (Linux with no Secret Service):
///   - When the fallback file holds a value, that file is the store, and the repair has
///     already read it: a write puts the credential in the file only when the keychain
///     write fails, and a keychain write that works removes the file (Go `writeSecret`,
///     `internal/config/config.go:767-773`). So the entry holds nothing for the check.
///   - With no value in the fallback file (missing, or whitespace only), the staged
///     credential may sit in a keychain that is only down for now. `Unavailable` then
///     proves nothing either way, so it is neither proof nor a reason to roll back:
///     [`StagedKeychainEntry::Unchecked`]. The repair changes no file and the start
///     goes on with the pending change inactive. `config.json` keeps its marker, so
///     neither the marked revision (not in `pairing.json`) nor `pairing.json`'s
///     (superseded by the marker) hands out a credential, as Go leaves a superseded
///     pairing until the user joins or leaves (Go `mode.go:443-447`). Go never rolls
///     `config.json` back on a keychain read (`pairing.go:215-234`, `:328-338`). A later
///     start that can read the keychain completes or rolls back the change.
/// - Any other error, or `Unavailable` from a keychain that is always present (macOS,
///   Windows), is returned: the repair changes nothing and the start reports it.
pub fn staged_keychain_entry(
    backend: &dyn KeychainBackend,
    account: &str,
    fallback_held: bool,
) -> Result<StagedKeychainEntry, KeychainError> {
    match backend.get(KEYRING_SERVICE, account) {
        Ok(secret) => Ok(StagedKeychainEntry::Entry(secret)),
        Err(KeychainError::NotFound) => Ok(StagedKeychainEntry::Absent),
        Err(KeychainError::Unavailable(_)) if !backend.is_always_present() => {
            Ok(if fallback_held {
                StagedKeychainEntry::Absent
            } else {
                StagedKeychainEntry::Unchecked
            })
        }
        Err(err) => Err(err),
    }
}

/// What a start does with a publication that marked `config.json` but never wrote
/// `pairing.json` (a process stopped between Go `pairing.go:106` and `:110`).
/// No `Debug`: a rollback holds a `DesktopConfig`, which never derives it.
#[derive(Clone, PartialEq, Eq)]
pub enum InterruptedPublication {
    /// Write this `pairing.json`: a Leave, which stages no credential and so adopts
    /// none, or a join whose staged credential proves it.
    Complete(Pairing),
    /// Write this `config.json` instead: the marker, server and mode go back to where
    /// the publication started, as Go's rollback does (`markPairing`'s unmark,
    /// `pairing.go:178-182`).
    RollBack(Box<DesktopConfig>),
    /// Change nothing: what the publication was cannot be told. Either the staged slot
    /// cannot be checked now ([`staged_keychain_entry`]), and the change stays inactive
    /// until a later start, or Go staged it and its 1.x key is gone
    /// ([`interrupted_carry_over`]), and it stays inactive until the user joins or leaves.
    Unchecked,
}

/// The one decision both startup repairs (the desktop app's and the fleet's) make for
/// an interrupted publication. `cfg` holds the marker, `current` is `pairing.json`
/// (`None` when there is none), and `join_proven` is asked, only for a join, whether
/// the staged credential proves the pairing to be written.
///
/// A rolled-back publication returns to `pairing.json`'s revision, server and mode, and to the
/// hub that the join turned off.
/// With no `pairing.json` the folder was not joined, so it returns to no marker, no
/// server and the mode Go infers for that (`config.go:237-249`: lead once first run
/// is done). While a 1.x carry-over is still waiting (`carry_over_source`, see
/// [`interrupted_carry_over`]), the publication was that carry-over, so only its
/// marker goes. `carry_over_source` is asked with the pairing the publication was
/// writing, whose staged slot ties shared 1.x evidence to it. An error from either check
/// stops the decision, and nothing changes. A check that returns `None` cannot tell: it
/// could not read the staged slot ([`staged_keychain_entry`]), or it found a credential
/// Go staged whose 1.x key is gone. The decision is then
/// [`InterruptedPublication::Unchecked`].
pub fn decide_interrupted_publication<E>(
    cfg: &DesktopConfig,
    current: Option<&Pairing>,
    firewall_needed: bool,
    carry_over_source: impl FnOnce(&Pairing) -> Result<Option<bool>, E>,
    join_proven: impl FnOnce(&Pairing) -> Result<Option<bool>, E>,
) -> Result<InterruptedPublication, E> {
    let left = cfg.upstream_url.is_empty() && current.is_some_and(|p| !p.server_url.is_empty());
    // Go `PublishPairing` (`pairing.go:83-88`), with Leave's `left && firewallRuleNeeded`
    // (`mode.go:356`).
    let next = Pairing {
        revision: cfg.pairing_revision.clone(),
        server_url: cfg.upstream_url.clone(),
        suspended: false,
        alternate: !current.is_some_and(|p| p.alternate),
        firewall_program: String::new(),
        remove_firewall: (left && firewall_needed)
            || current.is_some_and(|p| p.remove_firewall || !p.firewall_program.is_empty()),
    };
    if next.server_url.is_empty() {
        return Ok(InterruptedPublication::Complete(next));
    }
    match join_proven(&next)? {
        Some(true) => return Ok(InterruptedPublication::Complete(next)),
        Some(false) => {}
        None => return Ok(InterruptedPublication::Unchecked),
    }
    let mut back = cfg.clone();
    // The join did not happen, so the hub that it turned off is on again.
    if cfg.hub_off_by() == Some(&cfg.pairing_revision) {
        back.fleet_server_enabled = true;
    }
    back.set_hub_note(None);
    // Read only now: a Leave or a proven join never waits on the 1.x sources.
    let Some(carry_over) = carry_over_source(&next)? else {
        return Ok(InterruptedPublication::Unchecked);
    };
    if carry_over {
        // A 1.x carry-over republishes the server config.json already names (Go
        // `mode.go:431-462`), so it started from this same config with no marker. Only
        // the marker goes: the 1.x server and mode stay, and the carry-over can run
        // again (Go `mode.go:411-464`).
        back.pairing_revision.clear();
        return Ok(InterruptedPublication::RollBack(Box::new(back)));
    }
    match current.filter(|p| !p.revision.is_empty()) {
        Some(p) => {
            back.pairing_revision = p.revision.clone();
            back.upstream_url = p.server_url.clone();
            back.mode = if p.server_url.is_empty() {
                "lead"
            } else {
                "follower"
            }
            .to_owned();
        }
        None => {
            back.pairing_revision.clear();
            back.upstream_url.clear();
            back.mode = if cfg.first_run_complete { "lead" } else { "" }.to_owned();
        }
    }
    Ok(InterruptedPublication::RollBack(Box::new(back)))
}

/// Decoded pairing credential from keychain (`upstream-pairing` / `upstream-pairing-alt`).
/// Never derives `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCredential {
    pub revision: String,
    #[serde(default)]
    pub worker: String,
    #[serde(default)]
    pub enrolment: String,
}

impl fmt::Debug for PairingCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingCredential")
            .field("revision", &self.revision)
            .field("worker", &"<hidden>")
            .field("enrolment", &"<hidden>")
            .finish()
    }
}

/// Read `pairing.json` and its matching credential from the 2.x keychain slot.
pub fn read_pairing(
    app_dir: &Path,
    backend: &dyn KeychainBackend,
) -> Result<Option<(Pairing, Option<PairingCredential>)>, String> {
    let path = app_dir.join(PAIRING_FILE);
    let raw = match crate::crypto::read_regular_file_nonblocking(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed to read pairing.json: {e}")),
    };
    let pairing: Pairing = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid pairing.json, line {}", e.line()))?;
    if pairing.revision.is_empty() {
        return Err("pairing.json has an empty revision".to_owned());
    }
    let (account, fallback) = if pairing.alternate {
        (crate::keychain::ACCOUNT_PAIRING_ALT, FALLBACK_PAIRING_ALT)
    } else {
        (crate::keychain::ACCOUNT_PAIRING, FALLBACK_PAIRING)
    };
    let secret: Option<Secret> = read_secret(backend, app_dir, account, fallback)
        .map_err(|e| format!("failed to read pairing credential: {e}"))?;
    let cred = match secret {
        Some(s) => match serde_json::from_str::<PairingCredential>(s.expose()) {
            Ok(parsed) if parsed.revision == pairing.revision => Some(parsed),
            // A shared value that does not parse is no proof either way: try this
            // folder's fallback, as Go's ReadPairingCredential does, and keep the
            // redacted error only when the fallback has no matching credential.
            Err(_) => Some(
                matching_fallback_credential(app_dir, fallback, &pairing.revision)?
                    .ok_or_else(|| "invalid pairing credential JSON".to_owned())?,
            ),
            Ok(_) => {
                // The shared keychain entry holds another generation (an older one, or
                // another data folder's). The publisher may have committed this
                // revision to this folder's fallback file while the keychain was down,
                // so the credential is the one whose revision matches, in either store.
                // An unreadable or malformed fallback is an error, never absence.
                matching_fallback_credential(app_dir, fallback, &pairing.revision)?
            }
        },
        None => None,
    };
    Ok(Some((pairing, cred)))
}

/// This folder's fallback pairing credential, when it reads and carries `revision`.
/// Distinguishes a genuinely missing fallback (`Ok(None)`) from an unreadable or
/// malformed fallback (`Err`).
fn matching_fallback_credential(
    app_dir: &Path,
    fallback: &str,
    revision: &str,
) -> Result<Option<PairingCredential>, String> {
    let raw = match cashpilot_config::secrets::read_key_file(&app_dir.join(fallback)) {
        Ok(raw) => raw,
        Err(cashpilot_config::secrets::FileError::Io(std::io::ErrorKind::NotFound)) => {
            return Ok(None);
        }
        Err(cashpilot_config::secrets::FileError::NotRegular) => {
            return Err(format!("failed to read {fallback}: not a regular file"));
        }
        Err(cashpilot_config::secrets::FileError::TooLarge) => {
            return Err(format!("failed to read {fallback}: exceeds 64 KiB limit"));
        }
        Err(cashpilot_config::secrets::FileError::Io(kind)) => {
            return Err(format!("failed to read {fallback}: {kind}"));
        }
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed: PairingCredential = serde_json::from_str(trimmed)
        .map_err(|_| format!("invalid pairing credential JSON in {fallback}"))?;
    Ok((parsed.revision == revision).then_some(parsed))
}

/// Detect whether `app_dir` looks like a Desktop 1.x install (D5, matrix row 27).
/// Returns `Some(reason)` if Desktop 1.x is detected and must be refused.
pub fn detect_desktop_1x(app_dir: &Path, cfg: &DesktopConfig) -> Option<String> {
    if !cfg.raw_fleet_api_key.trim().is_empty() {
        return Some(
            "Desktop 1.x configuration detected (legacy plaintext fleetApiKey in config.json); \
             install Desktop 2.3.0 first, open it once, then upgrade to 4.0."
                .to_owned(),
        );
    }
    // Desktop 2.3 publishes the revision before it tries to remove the old files.
    // With matching markers it never uses them again, even after leaving the server.
    let current = !cfg.pairing_revision.trim().is_empty()
        && published_revision(app_dir).is_ok_and(|rev| rev.as_ref() == Some(&cfg.pairing_revision));
    if !current {
        for name in LEGACY_1X_FILES {
            let cleared = legacy_file(app_dir, name)
                .is_ok_and(|value| value.is_none_or(|s| s.trim().is_empty()));
            if !cleared {
                return Some(format!(
                    "Desktop 1.x pairing file detected ({name}); \
                     install Desktop 2.3.0 first, open it once, then upgrade to 4.0."
                ));
            }
        }
    }
    if !cfg.upstream_url.trim().is_empty() {
        let pairing_path = app_dir.join(PAIRING_FILE);
        // Desktop 1.x never writes `pairingRevision`. A config that names a revision but
        // has no pairing.json is a 2.x/4.0 first pairing cut between its config marker and
        // pairing.json; Desktop completes that publication at startup.
        if !pairing_path.exists() && cfg.pairing_revision.trim().is_empty() {
            return Some(
                "Desktop 1.x pairing detected (upstreamUrl without pairing.json); \
                 install Desktop 2.3.0 first, open it once, then upgrade to 4.0."
                    .to_owned(),
            );
        }
        if cfg.pairing_revision.trim().is_empty() {
            return Some(
                "Desktop 1.x modified config.json after pairing (missing pairingRevision); \
                 install Desktop 2.3.0 first, open it once, then upgrade to 4.0."
                    .to_owned(),
            );
        }
    }
    if cfg.first_run_complete && cfg.mode.trim().is_empty() {
        return Some(
            "Desktop 1.x configuration detected (firstRunComplete without mode); \
             install Desktop 2.3.0 first, open it once, then upgrade to 4.0."
                .to_owned(),
        );
    }
    None
}

/// A single environment carry-over event (§3.7). Uses `Shown` so secrets never leak.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CarryOverEvent {
    pub env_var: &'static str,
    pub config_field: &'static str,
    pub displayed_value: Shown,
}

/// Copy any of the six advanced environment variables into `cfg` when the
/// corresponding `config.json` field is absent (§3.6, §3.7).
///
/// No marker file is written, so after a rollback to 2.3 (which drops unknown
/// fields) and re-upgrade to 3.0, the values carry over cleanly again.
pub fn carry_over_env_into_config(
    cfg: &mut DesktopConfig,
    env: &BTreeMap<String, String>,
) -> Vec<CarryOverEvent> {
    let mut events = Vec::new();

    if cfg.proxied_only.is_none()
        && let Some(raw) = non_empty_env(env, ENV_PROXIED_ONLY)
        && let Some(parsed) = parse_bool_uniform(raw)
    {
        cfg.proxied_only = Some(parsed);
        events.push(CarryOverEvent {
            env_var: ENV_PROXIED_ONLY,
            config_field: "proxiedOnly",
            displayed_value: Shown::from(if parsed { "true" } else { "false" }),
        });
    }

    if cfg.earner_secrets.is_none()
        && let Some(raw) = non_empty_env(env, ENV_EARNER_SECRETS)
    {
        let norm = raw.to_ascii_lowercase();
        if matches!(norm.as_str(), "env" | "file") {
            cfg.earner_secrets = Some(norm.clone());
            events.push(CarryOverEvent {
                env_var: ENV_EARNER_SECRETS,
                config_field: "earnerSecrets",
                displayed_value: Shown::from(if norm == "file" { "file" } else { "env" }),
            });
        }
    }

    if cfg.pids_limit.is_none()
        && let Some(raw) = non_empty_env(env, ENV_PIDS_LIMIT)
        // The worker's own number grammar (surrounding spaces, `_` between digits).
        && let Some(limit) = cashpilot_config::number::<i64>(raw)
        && limit > 0
    {
        cfg.pids_limit = Some(limit);
        events.push(CarryOverEvent {
            env_var: ENV_PIDS_LIMIT,
            config_field: "pidsLimit",
            displayed_value: cashpilot_config::shown!("{}", limit),
        });
    }

    if cfg.tunnel_image.is_none()
        && let Some(raw) = non_empty_env(env, ENV_TUNNEL_IMAGE)
    {
        cfg.tunnel_image = Some(raw.to_owned());
        events.push(CarryOverEvent {
            env_var: ENV_TUNNEL_IMAGE,
            config_field: "tunnelImage",
            displayed_value: Shown::from("set"),
        });
    }

    if cfg.collector_keys.earnfm_supabase_anon_key.is_none()
        && let Some(raw) = non_empty_env(env, ENV_EARNFM_KEY)
    {
        cfg.collector_keys.earnfm_supabase_anon_key = Some(raw.to_owned());
        events.push(CarryOverEvent {
            env_var: ENV_EARNFM_KEY,
            config_field: "collectorKeys.earnfmSupabaseAnonKey",
            displayed_value: Shown::from("<hidden>"),
        });
    }

    if cfg.collector_keys.repocket_firebase_key.is_none()
        && let Some(raw) = non_empty_env(env, ENV_REPOCKET_KEY)
    {
        cfg.collector_keys.repocket_firebase_key = Some(raw.to_owned());
        events.push(CarryOverEvent {
            env_var: ENV_REPOCKET_KEY,
            config_field: "collectorKeys.repocketFirebaseKey",
            displayed_value: Shown::from("<hidden>"),
        });
    }

    events
}

fn non_empty_env<'a>(env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    env.get(key).map(|s| s.trim()).filter(|s| !s.is_empty())
}

fn parse_bool_uniform(raw: &str) -> Option<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Load `config.json` from `app_dir`, returning defaults if the file does not exist yet.
pub fn load_config(app_dir: &Path) -> Result<(DesktopConfig, bool), String> {
    ConfigSnapshot::read(app_dir).map(|found| (found.config, found.raw.is_some()))
}

/// `config.json` as one read found it. A decision about these settings and the save that
/// follows it use the same snapshot, so settings that nobody looked at are never replaced.
pub struct ConfigSnapshot {
    raw: Option<String>,
    pub config: DesktopConfig,
}

impl ConfigSnapshot {
    pub fn read(app_dir: &Path) -> Result<Self, String> {
        Self::of(read_raw_config(app_dir)?)
    }

    /// `None`: there is no file.
    pub(crate) fn of(raw: Option<String>) -> Result<Self, String> {
        let config = match &raw {
            None => DesktopConfig::default(),
            Some(raw) => serde_json::from_str(raw).map_err(|_| {
                "failed to parse config.json: invalid JSON format or field type".to_owned()
            })?,
        };
        Ok(Self { raw, config })
    }

    pub fn existed(&self) -> bool {
        self.raw.is_some()
    }

    /// `Err` when the file is no longer the one that was read.
    pub fn check_unchanged(&self, app_dir: &Path) -> Result<(), String> {
        if read_raw_config(app_dir)? == self.raw {
            return Ok(());
        }
        Err("another program changed config.json meanwhile, and nothing was written to it".into())
    }

    /// Save `cfg` in the place of this snapshot, and of nothing else. The caller holds
    /// `config.json.lock`.
    pub fn replace_with(&self, app_dir: &Path, cfg: &DesktopConfig) -> Result<(), String> {
        self.check_unchanged(app_dir)?;
        write_config_unlocked(app_dir, cfg)
    }
}

pub(crate) fn read_raw_config(app_dir: &Path) -> Result<Option<String>, String> {
    match crate::crypto::read_regular_file_nonblocking(&app_dir.join(CONFIG_FILE)) {
        Ok(raw) => Ok(Some(raw)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("failed to read config.json: {e}")),
    }
}

/// What saving `cfg` writes into `config.json`.
pub(crate) fn config_text(cfg: &DesktopConfig) -> Result<String, String> {
    serde_json::to_string_pretty(cfg).map_err(|e| format!("failed to serialize config.json: {e}"))
}

/// Like [`write_config_unlocked`], but on error returns `(published, err)` where
/// `published == true` means `config.json` was already renamed into place on disk
/// before a post-rename durability step (such as parent directory fsync) failed.
/// Caller must already hold `config.json.lock`.
pub fn write_config_unlocked_report_published(
    app_dir: &Path,
    cfg: &DesktopConfig,
) -> Result<(), (bool, String)> {
    let path = app_dir.join(CONFIG_FILE);
    let text = config_text(cfg).map_err(|e| (false, e))?;
    write_private_atomic_report_published(&path, text.as_bytes())
        .map_err(|(published, e)| (published, format!("failed to write config.json: {e}")))
}

/// Write `config.json` atomically with owner-only permissions (0600 on Unix, protected
/// owner-only DACL on Windows). Caller must already hold `config.json.lock`.
pub fn write_config_unlocked(app_dir: &Path, cfg: &DesktopConfig) -> Result<(), String> {
    write_config_unlocked_report_published(app_dir, cfg).map_err(|(_, e)| e)
}

/// Save `config.json` atomically while holding `config.json.lock` (matching Go `config.go:496`).
pub fn save_config(app_dir: &Path, cfg: &DesktopConfig) -> Result<(), String> {
    fs::create_dir_all(app_dir).map_err(|e| format!("failed to create app dir: {e}"))?;
    let lock_path = app_dir.join(CONFIG_LOCK_FILE);
    let lock_file = crate::crypto::open_regular_lock_file(&lock_path, true)
        .map_err(|e| format!("failed to open config.json.lock: {e}"))?;
    lock_file
        .lock()
        .map_err(|e| format!("failed to lock config.json.lock: {e}"))?;

    let res = write_config_unlocked(app_dir, cfg);
    let _ = lock_file.unlock();
    res
}

/// Read `config.json`, let `change` edit it, and write it back when `change` returns
/// `true`, all while holding `config.json.lock`, so no other writer lands between the
/// read and the write. `change` also gets whether the file existed. `lock` takes the
/// opened lock file and returns `false` when it gave up waiting; nothing is read or
/// written then, and the result is `None`. Otherwise the result is whether it was
/// written. Every successful return syncs the folder under the lock, so a write whose
/// rename landed before its folder sync failed is made durable by the next call, even
/// when that call finds the value already in place.
pub fn update_config<F>(
    app_dir: &Path,
    lock: &dyn Fn(&fs::File) -> Result<bool, String>,
    change: F,
) -> Result<Option<bool>, String>
where
    F: FnOnce(&mut DesktopConfig, bool) -> bool,
{
    fs::create_dir_all(app_dir).map_err(|e| format!("failed to create app dir: {e}"))?;
    let lock_path = app_dir.join(CONFIG_LOCK_FILE);
    let lock_file = crate::crypto::open_regular_lock_file(&lock_path, true)
        .map_err(|e| format!("failed to open config.json.lock: {e}"))?;
    if !lock(&lock_file)? {
        return Ok(None);
    }
    let res = update_config_locked(app_dir, change);
    let _ = lock_file.unlock();
    res.map(Some)
}

fn update_config_locked<F>(app_dir: &Path, change: F) -> Result<bool, String>
where
    F: FnOnce(&mut DesktopConfig, bool) -> bool,
{
    let (mut cfg, existed) = load_config(app_dir)?;
    if !change(&mut cfg, existed) {
        crate::client_id::sync_dir(app_dir)
            .map_err(|e| format!("failed to sync the config.json folder: {e}"))?;
        return Ok(false);
    }
    let bytes = serde_json::to_vec_pretty(&cfg)
        .map_err(|e| format!("failed to serialize config.json: {e}"))?;
    write_private_atomic(&app_dir.join(CONFIG_FILE), &bytes)
        .map_err(|e| format!("failed to write config.json: {e}"))?;
    Ok(true)
}

/// A Settings UI row with plain human-readable labels (§3.7, §7 #27, #28).
/// Never exposes `CASHPILOT_*` variable names, `CASHPILOT_DATA_DIR`, `timezone`, or `autoUpdate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsRow {
    pub key: &'static str,
    pub label: &'static str,
    pub value: String,
    pub read_only: bool,
}

/// Build the Desktop 3.0 Settings rows with plain labels and dead settings removed.
pub fn settings_rows(cfg: &DesktopConfig, app_dir: &Path) -> Vec<SettingsRow> {
    vec![
        SettingsRow {
            key: "dataDir",
            label: "Data folder",
            value: app_dir.display().to_string(),
            read_only: true,
        },
        SettingsRow {
            key: "hostnamePrefix",
            label: "Hostname prefix",
            value: cfg.hostname_prefix.clone(),
            read_only: false,
        },
        SettingsRow {
            key: "collectIntervalMinutes",
            label: "Collection interval (minutes)",
            value: cfg.collect_interval_minutes.to_string(),
            read_only: false,
        },
        SettingsRow {
            key: "displayCurrency",
            label: "Display currency",
            value: cfg.display_currency.clone(),
            read_only: false,
        },
        SettingsRow {
            key: "runtimeProvider",
            label: "Runtime provider",
            value: cfg.runtime_provider.clone(),
            read_only: false,
        },
        SettingsRow {
            key: "proxiedOnly",
            label: "Only proxied earners",
            value: cfg.proxied_only.unwrap_or(false).to_string(),
            read_only: false,
        },
        SettingsRow {
            key: "earnerSecrets",
            label: "Earner secrets delivery",
            value: earner_secrets_mode(cfg.earner_secrets.as_deref()).to_owned(),
            read_only: false,
        },
        SettingsRow {
            key: "pidsLimit",
            label: "Container process limit",
            value: cfg
                .pids_limit
                .map(|n| n.to_string())
                .unwrap_or_else(|| "default".to_owned()),
            read_only: false,
        },
        SettingsRow {
            key: "tunnelImage",
            label: "Proxy tunnel image",
            value: cfg
                .tunnel_image
                .clone()
                .unwrap_or_else(|| "default".to_owned()),
            read_only: false,
        },
        SettingsRow {
            key: "driftWarningsOff",
            label: "Drift warnings",
            value: if cfg.drift_warnings_off { "off" } else { "on" }.to_owned(),
            read_only: false,
        },
        SettingsRow {
            key: "isolation",
            label: "LAN isolation",
            value: if cfg.isolation.is_empty() {
                "auto".to_owned()
            } else {
                cfg.isolation.clone()
            },
            read_only: false,
        },
    ]
}

pub fn config_path(app_dir: &Path) -> PathBuf {
    app_dir.join(CONFIG_FILE)
}

#[cfg(all(test, unix))]
mod r18_config_sync {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// CodeRabbit #1434 config.rs:628 (r18): an update that finds the value already in
    /// place (an earlier write renamed it but failed its folder sync) still syncs the
    /// folder. A folder that cannot be opened for the sync makes that visible as an
    /// error; before the fix the declined update returned `Ok(false)` without a sync.
    #[test]
    fn a_declined_update_still_syncs_the_folder() {
        let tmp = tempfile::TempDir::new().unwrap();
        let app = tmp.path().join("app");
        save_config(&app, &DesktopConfig::default()).unwrap();
        let lock = |f: &fs::File| f.lock().map(|()| true).map_err(|e| e.to_string());
        assert_eq!(update_config(&app, &lock, |_, _| false), Ok(Some(false)));
        // Search but no read: the config and its lock still open, the folder does not.
        fs::set_permissions(&app, fs::Permissions::from_mode(0o300)).unwrap();
        if fs::File::open(&app).is_ok() {
            // Running as root: the folder still opens, so the failure cannot be made.
            fs::set_permissions(&app, fs::Permissions::from_mode(0o700)).unwrap();
            return;
        }
        let declined = update_config(&app, &lock, |_, _| false);
        fs::set_permissions(&app, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            declined
                .as_ref()
                .is_err_and(|e| e.contains("failed to sync the config.json folder")),
            "{declined:?}"
        );
    }

    /// Review 6413216066, config.rs:104: an explicitly empty collector key survives a
    /// save of an unrelated setting, so the next launch does not carry the environment
    /// value over it.
    #[test]
    fn r19_an_empty_collector_key_survives_a_save() {
        let tmp = tempfile::TempDir::new().unwrap();
        let app = tmp.path().join("app");
        fs::create_dir_all(&app).unwrap();
        fs::write(
            app.join(CONFIG_FILE),
            r#"{"collectorKeys":{"earnfmSupabaseAnonKey":""}}"#,
        )
        .unwrap();
        let (cfg, _) = load_config(&app).unwrap();
        save_config(&app, &cfg).unwrap();
        let (again, _) = load_config(&app).unwrap();
        assert_eq!(
            again.collector_keys.earnfm_supabase_anon_key.as_deref(),
            Some("")
        );
        let env = BTreeMap::from([(ENV_EARNFM_KEY.to_owned(), "from-env".to_owned())]);
        let mut carried = again;
        let _ = carry_over_env_into_config(&mut carried, &env);
        assert_eq!(
            carried.collector_keys.earnfm_supabase_anon_key.as_deref(),
            Some(""),
            "the explicit empty key is not replaced by the environment"
        );
        // Control: an unconfigured object is still left out.
        save_config(&app, &DesktopConfig::default()).unwrap();
        let raw = fs::read_to_string(app.join(CONFIG_FILE)).unwrap();
        assert!(!raw.contains("collectorKeys"), "{raw}");
    }

    /// Review 6413216066, config.rs:504: the process limit is carried over with the
    /// worker's number grammar, so a value the worker accepts is not dropped.
    #[test]
    fn r19_pids_limit_carry_over_uses_the_worker_grammar() {
        for (raw, want) in [
            ("1024", Some(1024)),
            (" 1024 ", Some(1024)),
            ("1_024", Some(1024)),
            ("1__024", None),
            ("_1024", None),
            ("0", None),
            ("-5", None),
        ] {
            let env = BTreeMap::from([(ENV_PIDS_LIMIT.to_owned(), raw.to_owned())]);
            let mut cfg = DesktopConfig::default();
            let _ = carry_over_env_into_config(&mut cfg, &env);
            assert_eq!(cfg.pids_limit, want, "{raw:?}");
        }
    }

    /// A lock that gives up reads and writes nothing.
    #[test]
    fn a_lock_that_gives_up_changes_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let app = tmp.path().join("app");
        let give_up = |_: &fs::File| Ok(false);
        let called = std::cell::Cell::new(false);
        let res = update_config(&app, &give_up, |_, _| {
            called.set(true);
            true
        });
        assert_eq!(res, Ok(None));
        assert!(!called.get());
        assert!(!app.join(CONFIG_FILE).exists());
    }
}

#[cfg(test)]
mod pairing_shape {
    use super::*;

    /// `pairing.json` bytes as Go's `json.Marshal` writes them (`pairing.go:17-23`,
    /// `:278`): struct order, compact, zero `omitempty` fields left out.
    #[test]
    fn pairing_json_matches_go_omitempty_bytes() {
        let join = Pairing {
            revision: "a1b2c3d4e5f60718".to_owned(),
            server_url: "http://192.168.1.20:8080".to_owned(),
            ..Pairing::default()
        };
        let all = Pairing {
            revision: "0f1e2d3c4b5a6978".to_owned(),
            server_url: String::new(),
            suspended: true,
            alternate: true,
            firewall_program: r"C:\Program Files\CashPilotClub\cashpilot.exe".to_owned(),
            remove_firewall: true,
        };
        let vectors = [
            (Pairing::default(), r#"{"revision":"","serverUrl":""}"#),
            (
                join.clone(),
                r#"{"revision":"a1b2c3d4e5f60718","serverUrl":"http://192.168.1.20:8080"}"#,
            ),
            (
                Pairing {
                    alternate: true,
                    ..join
                },
                r#"{"revision":"a1b2c3d4e5f60718","serverUrl":"http://192.168.1.20:8080","alternate":true}"#,
            ),
            (
                all,
                r#"{"revision":"0f1e2d3c4b5a6978","serverUrl":"","suspended":true,"alternate":true,"firewallProgram":"C:\\Program Files\\CashPilotClub\\cashpilot.exe","removeFirewall":true}"#,
            ),
        ];
        for (pairing, go) in vectors {
            assert_eq!(serde_json::to_string(&pairing).unwrap(), go);
            assert_eq!(pairing_json(&pairing), go.as_bytes());
            assert_eq!(serde_json::from_str::<Pairing>(go).unwrap(), pairing);
        }
    }

    /// The decision both startup repairs share: a Leave completes without asking for
    /// proof, a proven join completes, and an unproven join goes back to where its
    /// publication started.
    #[test]
    fn interrupted_publication_decision() {
        let live = Pairing {
            revision: "rev-old".to_owned(),
            server_url: "http://192.168.1.10:8080".to_owned(),
            alternate: true,
            ..Pairing::default()
        };
        let marked = |url: &str, mode: &str| DesktopConfig {
            pairing_revision: "rev-new".to_owned(),
            upstream_url: url.to_owned(),
            mode: mode.to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        let never = |_: &Pairing| -> Result<Option<bool>, ()> { panic!("a Leave needs no proof") };
        let no_carry = |_: &Pairing| -> Result<Option<bool>, ()> { Ok(Some(false)) };
        let carry = |_: &Pairing| -> Result<Option<bool>, ()> { Ok(Some(true)) };
        let carry_unread =
            |_: &Pairing| -> Result<Option<bool>, ()> { panic!("only an unproven join reads 1.x") };

        // A Leave completes, with `left && firewallRuleNeeded` (Go `mode.go:356`).
        let InterruptedPublication::Complete(next) = decide_interrupted_publication(
            &marked("", "lead"),
            Some(&live),
            true,
            carry_unread,
            never,
        )
        .unwrap() else {
            panic!("a Leave must complete");
        };
        assert_eq!(
            pairing_json(&next),
            br#"{"revision":"rev-new","serverUrl":"","removeFirewall":true}"#
        );

        // A proven join completes in the other slot.
        let join = marked("http://192.168.1.20:8080", "follower");
        let proven = |p: &Pairing| -> Result<Option<bool>, ()> { Ok(Some(!p.alternate)) };
        assert!(matches!(
            decide_interrupted_publication(&join, Some(&live), false, carry_unread, proven),
            Ok(InterruptedPublication::Complete(ref p)) if p.revision == "rev-new"
        ));

        // An unproven join goes back to pairing.json's revision, server and mode.
        let unproven = |_: &Pairing| -> Result<Option<bool>, ()> { Ok(Some(false)) };
        let Ok(InterruptedPublication::RollBack(back)) =
            decide_interrupted_publication(&join, Some(&live), false, no_carry, unproven)
        else {
            panic!("an unproven join must roll back");
        };
        assert_eq!(
            (
                back.pairing_revision.as_str(),
                back.upstream_url.as_str(),
                back.mode.as_str()
            ),
            ("rev-old", "http://192.168.1.10:8080", "follower")
        );

        // With no pairing.json, to the not-joined state Go infers (`config.go:237-249`).
        for (done, mode) in [(true, "lead"), (false, "")] {
            let first = DesktopConfig {
                first_run_complete: done,
                ..join.clone()
            };
            let Ok(InterruptedPublication::RollBack(back)) =
                decide_interrupted_publication(&first, None, false, no_carry, unproven)
            else {
                panic!("an unproven first join must roll back");
            };
            assert_eq!(
                (
                    back.pairing_revision.as_str(),
                    back.upstream_url.as_str(),
                    back.mode.as_str()
                ),
                ("", "", mode)
            );
        }

        // An unproven 1.x carry-over keeps the 1.x server and mode, with or without a
        // pairing.json, so the carry-over can run again.
        for current in [Some(&live), None] {
            let Ok(InterruptedPublication::RollBack(back)) =
                decide_interrupted_publication(&join, current, false, carry, unproven)
            else {
                panic!("an unproven carry-over must roll back");
            };
            assert_eq!(
                (
                    back.pairing_revision.as_str(),
                    back.upstream_url.as_str(),
                    back.mode.as_str()
                ),
                ("", "http://192.168.1.20:8080", "follower")
            );
        }

        // A store that cannot be read stops the decision, and so do 1.x sources that
        // cannot be read: Go waits for a later start (`mode.go:432-439`).
        let unreadable = |_: &Pairing| -> Result<Option<bool>, ()> { Err(()) };
        assert!(
            decide_interrupted_publication(&join, Some(&live), false, no_carry, unreadable)
                .is_err()
        );
        let carry_failed = |_: &Pairing| -> Result<Option<bool>, ()> { Err(()) };
        for current in [Some(&live), None] {
            assert!(
                decide_interrupted_publication(&join, current, false, carry_failed, unproven)
                    .is_err()
            );
        }

        // A staged slot that cannot be checked now leaves everything as it is, whether
        // the join's proof or the carry-over's staged credential could not be read
        // (`staged_keychain_entry`).
        let unchecked = |_: &Pairing| -> Result<Option<bool>, ()> { Ok(None) };
        assert!(matches!(
            decide_interrupted_publication(&join, Some(&live), false, carry_unread, unchecked),
            Ok(InterruptedPublication::Unchecked)
        ));
        for current in [Some(&live), None] {
            assert!(matches!(
                decide_interrupted_publication(&join, current, false, unchecked, unproven),
                Ok(InterruptedPublication::Unchecked)
            ));
        }
    }

    /// The staged-slot keychain policy both startup repairs share
    /// (`staged_keychain_entry`): an absent Secret Service proves nothing when the
    /// fallback file holds no value, and is no entry when the fallback is the store.
    #[test]
    fn staged_keychain_entry_policy() {
        use crate::keychain::ACCOUNT_PAIRING;
        let kc =
            |always_present: bool, entry: Option<Result<String, KeychainError>>| LegacyKeychain {
                entries: entry
                    .map(|e| BTreeMap::from([(ACCOUNT_PAIRING, e)]))
                    .unwrap_or_default(),
                always_present,
            };
        let down = || {
            Some(Err(KeychainError::Unavailable(
                "no Secret Service".to_owned(),
            )))
        };
        let check = |backend: &LegacyKeychain, fallback_held: bool| {
            staged_keychain_entry(backend, ACCOUNT_PAIRING, fallback_held)
        };
        assert!(matches!(
            check(&kc(false, down()), true),
            Ok(StagedKeychainEntry::Absent)
        ));
        assert!(matches!(
            check(&kc(false, down()), false),
            Ok(StagedKeychainEntry::Unchecked)
        ));
        assert!(check(&kc(true, down()), false).is_err());
        assert!(check(&kc(true, down()), true).is_err());
        let locked = || Some(Err(KeychainError::LockedOrDenied("locked".to_owned())));
        assert!(check(&kc(false, locked()), false).is_err());
        assert!(matches!(
            check(&kc(false, Some(Ok("staged".to_owned()))), false),
            Ok(StagedKeychainEntry::Entry(ref s)) if s.expose() == "staged"
        ));
        assert!(matches!(
            check(&kc(true, None), false),
            Ok(StagedKeychainEntry::Absent)
        ));
    }

    /// A keychain double for the two 1.x accounts. Values are built at run time.
    struct LegacyKeychain {
        entries: BTreeMap<&'static str, Result<String, KeychainError>>,
        always_present: bool,
    }

    impl KeychainBackend for LegacyKeychain {
        fn get(&self, _: &str, account: &str) -> Result<Secret, KeychainError> {
            match self.entries.get(account) {
                Some(Ok(v)) => Ok(Secret::new(v.clone())),
                Some(Err(e)) => Err(e.clone()),
                None => Err(KeychainError::NotFound),
            }
        }
        fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
            unreachable!("the carry-over check never writes")
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
            unreachable!("the carry-over check never deletes")
        }
        fn is_always_present(&self) -> bool {
            self.always_present
        }
    }

    #[test]
    fn legacy_repair_stops_when_either_key_file_cannot_be_trusted() {
        let backend = LegacyKeychain {
            entries: BTreeMap::new(),
            always_present: true,
        };
        for name in LEGACY_1X_FILES {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(name);
            let check = || legacy_1x_carry_over_present(dir.path(), &backend, "", true);
            for bytes in [vec![0xff], vec![b' '; KEY_FILE_LIMIT as usize + 1]] {
                fs::write(&path, bytes).unwrap();
                assert!(check().is_err(), "{name}");
            }
            #[cfg(unix)]
            {
                fs::remove_file(&path).unwrap();
                let other = dir.path().join("other");
                fs::write(&other, "0").unwrap();
                std::os::unix::fs::symlink(other, &path).unwrap();
                assert!(check().is_err(), "{name}");
            }
        }
    }

    /// The carry-over check is Go's `enrol != "" || worker != ""` (`mode.go:431-441`)
    /// over `LegacyEnrolmentKey` (`config.go:712-725`) and `LegacyWorkerKey`
    /// (`worker_key.go:16-50`): values, not file names, and the keychain counts.
    #[test]
    fn legacy_1x_carry_over_reads_values_as_go_does() {
        const SERVER: &str = "http://192.168.1.20:8080";
        let value = |tag: &str| ["legacy", tag, "value"].join("-");
        let versioned = |generation: u64, server: &str| {
            format!(
                "v1:{}",
                serde_json::json!({"key": value("worker"), "generation": generation, "server": server})
            )
        };
        let kc = |entries: Vec<(&'static str, Result<String, KeychainError>)>, always: bool| {
            LegacyKeychain {
                entries: entries.into_iter().collect(),
                always_present: always,
            }
        };
        let locked = || Err(KeychainError::LockedOrDenied("locked".to_owned()));
        let absent = || Err(KeychainError::Unavailable("no Secret Service".to_owned()));
        let files = |list: &[(&str, &str)]| {
            let dir = tempfile::TempDir::new().unwrap();
            for (name, body) in list {
                fs::write(dir.path().join(name), body).unwrap();
            }
            dir
        };
        let check = |dir: &tempfile::TempDir, kc: &LegacyKeychain| {
            legacy_1x_carry_over_present(dir.path(), kc, SERVER, true)
        };
        let enrol_file = LEGACY_1X_FILES[0];
        let worker_file = LEGACY_1X_FILES[1];
        let generation_file = LEGACY_1X_FILES[2];

        // Nothing at all.
        assert_eq!(check(&files(&[]), &kc(vec![], true)), Ok(false));
        // Keychain only: the enrolment key, or a plain worker key.
        assert_eq!(
            check(
                &files(&[]),
                &kc(vec![(ACCOUNT_LEGACY_ENROL, Ok(value("enrol")))], true)
            ),
            Ok(true)
        );
        assert_eq!(
            check(
                &files(&[]),
                &kc(vec![(ACCOUNT_LEGACY_WORKER, Ok(value("worker")))], false)
            ),
            Ok(true)
        );
        // A file with a value.
        assert_eq!(
            check(
                &files(&[(enrol_file, value("enrol").as_str())]),
                &kc(vec![], true)
            ),
            Ok(true)
        );
        // An empty enrolment file is no key, and Go reads no keychain behind a file it
        // could read.
        assert_eq!(
            check(&files(&[(enrol_file, "  \n")]), &kc(vec![], true)),
            Ok(false)
        );
        assert_eq!(
            check(
                &files(&[(enrol_file, "")]),
                &kc(vec![(ACCOUNT_LEGACY_ENROL, Ok(value("enrol")))], true)
            ),
            Ok(false)
        );
        // Go cannot repair a publication when the generation exists but is not a number.
        for body in ["", " \n", "x7", "+3", "3\n", "-1", "99999999999999999999"] {
            assert!(
                check(&files(&[(generation_file, body)]), &kc(vec![], true)).is_err(),
                "{body:?}"
            );
        }
        // A generation with no matching versioned key fails closed, as does one for
        // another server or another generation.
        assert!(check(&files(&[(generation_file, "3")]), &kc(vec![], true)).is_err());
        assert!(
            check(
                &files(&[
                    (generation_file, "3"),
                    (worker_file, versioned(3, "http://other:8080").as_str())
                ]),
                &kc(vec![], true)
            )
            .is_err()
        );
        assert!(
            check(
                &files(&[(generation_file, "3")]),
                &kc(
                    vec![(ACCOUNT_LEGACY_WORKER, Ok(versioned(2, SERVER)))],
                    true
                )
            )
            .is_err()
        );
        // The matching versioned key, from the file or the keychain, or with no server.
        assert_eq!(
            check(
                &files(&[
                    (generation_file, "3"),
                    (worker_file, versioned(3, SERVER).as_str())
                ]),
                &kc(vec![], true)
            ),
            Ok(true)
        );
        assert_eq!(
            check(
                &files(&[(generation_file, "3")]),
                &kc(vec![(ACCOUNT_LEGACY_WORKER, Ok(versioned(3, "")))], true)
            ),
            Ok(true)
        );
        // A keychain that cannot be read fails closed, for either account, even when a
        // file already holds a key (Go reads both before it decides).
        assert!(
            check(
                &files(&[]),
                &kc(vec![(ACCOUNT_LEGACY_ENROL, locked())], false)
            )
            .is_err()
        );
        assert!(
            check(
                &files(&[(enrol_file, value("enrol").as_str())]),
                &kc(vec![(ACCOUNT_LEGACY_WORKER, locked())], false)
            )
            .is_err()
        );
        assert!(
            check(
                &files(&[]),
                &kc(vec![(ACCOUNT_LEGACY_ENROL, absent())], true)
            )
            .is_err()
        );
        // A store that cannot be read fails closed even when the other holds a key.
        assert!(
            check(
                &files(&[(worker_file, value("worker").as_str())]),
                &kc(vec![(ACCOUNT_LEGACY_WORKER, locked())], false)
            )
            .is_err()
        );
        let unreadable_fallback = files(&[]);
        fs::create_dir(unreadable_fallback.path().join(worker_file)).unwrap();
        assert!(
            check(
                &unreadable_fallback,
                &kc(vec![(ACCOUNT_LEGACY_WORKER, Ok(value("worker")))], true)
            )
            .is_err()
        );
        // An enrolment file that exists but cannot be read fails closed too, even when
        // the keychain holds a key: an inconclusive check must not clear the server.
        let unreadable_enrol = files(&[]);
        fs::create_dir(unreadable_enrol.path().join(enrol_file)).unwrap();
        assert!(check(&unreadable_enrol, &kc(vec![], true)).is_err());
        assert!(
            check(
                &unreadable_enrol,
                &kc(vec![(ACCOUNT_LEGACY_ENROL, Ok(value("enrol")))], true)
            )
            .is_err()
        );
        // Next to a live pairing.json the shared accounts are no evidence: they may be
        // another folder's, or back after a downgrade. The folder's files still are, and
        // an unreadable pairing.json fails closed.
        let live = |extra: &[(&str, &str)]| {
            let dir = files(extra);
            fs::write(
                dir.path().join(PAIRING_FILE),
                br#"{"revision":"rev-live","serverUrl":"http://192.168.1.10:8080"}"#,
            )
            .unwrap();
            dir
        };
        let shared_only = || {
            kc(
                vec![
                    (ACCOUNT_LEGACY_ENROL, Ok(value("enrol"))),
                    (ACCOUNT_LEGACY_WORKER, Ok(value("worker"))),
                ],
                true,
            )
        };
        assert_eq!(check(&live(&[]), &shared_only()), Ok(false));
        assert_eq!(
            check(
                &live(&[]),
                &kc(vec![(ACCOUNT_LEGACY_ENROL, locked())], true)
            ),
            Ok(false)
        );
        assert_eq!(
            check(
                &live(&[(enrol_file, value("enrol").as_str())]),
                &shared_only()
            ),
            Ok(true)
        );
        assert_eq!(check(&files(&[]), &shared_only()), Ok(true));
        // Unless the interrupted publication staged an untagged credential, the shared
        // accounts are another folder's leftovers and are not read at all; this
        // folder's own files still count.
        let unbound = |dir: &tempfile::TempDir, kc: &LegacyKeychain| {
            legacy_1x_carry_over_present(dir.path(), kc, SERVER, false)
        };
        assert_eq!(unbound(&files(&[]), &shared_only()), Ok(false));
        assert_eq!(
            unbound(
                &files(&[]),
                &kc(vec![(ACCOUNT_LEGACY_ENROL, locked())], true)
            ),
            Ok(false)
        );
        assert_eq!(
            unbound(
                &files(&[(enrol_file, value("enrol").as_str())]),
                &shared_only()
            ),
            Ok(true)
        );
        assert!(check(&files(&[(PAIRING_FILE, "{")]), &shared_only()).is_err());
        // Where the store may be absent (headless Linux), no store is no key.
        assert_eq!(
            check(
                &files(&[]),
                &kc(
                    vec![
                        (ACCOUNT_LEGACY_ENROL, absent()),
                        (ACCOUNT_LEGACY_WORKER, absent())
                    ],
                    false
                )
            ),
            Ok(false)
        );
    }
}

#[cfg(test)]
mod broken_pairing_tests {
    use super::*;

    /// serde's own text repeats the value it does not like, and that can be a password.
    #[test]
    fn an_error_names_the_line_and_repeats_no_value() {
        let dir = tempfile::tempdir().unwrap();
        let word = format!("example-{}", std::process::id());
        let broken = format!("{{\n  \"revision\": \"r\",\n  \"suspended\": \"{word}\"\n}}");
        assert!(
            serde_json::from_str::<Pairing>(&broken)
                .unwrap_err()
                .to_string()
                .contains(&word)
        );
        std::fs::write(dir.path().join(PAIRING_FILE), broken).unwrap();
        // The file fails first, so the keychain is never asked.
        let backend = crate::keychain::OsKeychain;
        for error in [
            live_pairing_file(dir.path()).unwrap_err(),
            read_pairing(dir.path(), &backend).unwrap_err(),
        ] {
            assert!(error.contains("line 3") && !error.contains(&word));
        }
    }
}
