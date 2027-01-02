//! Host firewall management for CashPilotClub Desktop (`cashpilot-desktop-firewall`).
//!
//! Owns B19e rows:
//! - **F09**: `AllowServerCommandsThroughFirewall`
//! - **F10**: `RetryServerCommandsFirewallRemoval`
//! - **F33**: `recoverServerCommandsFirewall` (startup firewall cleanup recovery)
//!
//! Implements [`cashpilot_desktop_app::Firewall`] via [`OsFirewall`] on Windows
//! (NetFirewall/PowerShell), matching Go's parity rule that only Windows manages an
//! inbound server-commands firewall rule. The [`linux`] and [`macos`] modules are
//! unused command-builder/parser helpers, not live firewall support.

#![deny(unsafe_code)]

pub mod file_lock;
pub mod fs_atomic;
pub mod linux;
pub mod macos;
pub mod process;
pub mod windows;

use base64::Engine;
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{
    BoxFuture, Firewall, FirewallError, FirewallRuleGuard, FirewallRuleSpec, FirewallRuleState,
};
use cashpilot_desktop_runtime::config::{CONFIG_FILE, CONFIG_LOCK_FILE, PAIRING_FILE, Pairing};
use fs_atomic::write_private_atomic;
use std::fs::{self, OpenOptions};
use std::path::PathBuf;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Legacy prompt-state file retired whenever a new pairing revision is published
/// (matches Go `firewallPromptFile`).
const FIREWALL_PROMPT_FILE: &str = "server-commands-firewall.json";

/// Unique firewall rule ID for the server-commands API (matches Go `serverCommandsRuleID`).
pub const SERVER_COMMANDS_RULE_ID: &str = "CashPilot.Desktop.ServerCommands";

/// TCP port used by the server-commands worker API (matches Go `workerAPIPort`).
pub const WORKER_API_PORT: u16 = 8086;

/// How long to wait for `pairing.json.lock`. A probe holds it for one whole read of the
/// firewall rule and then waits for the config lock, so a shorter wait would report a
/// failure while nothing is wrong.
pub const PAIRING_LOCK_WAIT: Duration =
    Duration::from_secs(windows::READ_RULE_TIMEOUT.as_secs() + 2 * file_lock::LOCK_WAIT.as_secs());

/// Private LAN and Tailscale subnets allowed to reach the server-commands API.
pub const PRIVATE_SUBNETS: &[&str] = &[
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "100.64.0.0/10",
    "fc00::/7",
];

/// Display name of the server-commands firewall rule (matches Go `serverCommandsRuleName`).
pub fn server_commands_rule_name() -> String {
    format!("CashPilot: server commands (TCP {WORKER_API_PORT})")
}

/// Build the canonical [`FirewallRuleSpec`] for the server-commands inbound Allow rule.
pub fn server_commands_rule_spec(program: impl Into<String>) -> FirewallRuleSpec {
    FirewallRuleSpec {
        id: SERVER_COMMANDS_RULE_ID.to_owned(),
        display_name: server_commands_rule_name(),
        program: program.into(),
        port: WORKER_API_PORT,
        protocol: "TCP".to_owned(),
        direction: "Inbound".to_owned(),
        action: "Allow".to_owned(),
        profile: "Private".to_owned(),
        remote_subnets: PRIVATE_SUBNETS.iter().map(|s| (*s).to_owned()).collect(),
        remove_conflicting_blocks: true,
    }
}

/// Case-insensitive cleaned path comparison matching Go `sameProgram`.
pub fn same_program(a: &str, b: &str) -> bool {
    if a.trim().is_empty() || b.trim().is_empty() {
        return false;
    }
    clean_path_str(a).eq_ignore_ascii_case(&clean_path_str(b))
}

/// Whether `program`, which a rule of our name lets in, is this app: the program at `own`, or an
/// earlier copy of it. Its setup had another folder, and the one without a setup has another name.
pub fn is_this_app(program: &str, own: &str) -> bool {
    let cleaned = clean_path_str(program).to_ascii_lowercase();
    let file = cleaned.rsplit('/').next().unwrap_or_default();
    same_program(program, own)
        || file == "cashpilot desktop.exe"
        || (file.starts_with("cashpilot-desktop-windows-") && file.ends_with(".exe"))
}

/// Whether the rule of our name that was read is there and is one of this app, at `own` or an
/// earlier copy. When its program cannot be read, that is not known, and it still has to go.
pub fn is_rule_to_go(rule: &FirewallRuleState, own: &str) -> bool {
    rule.found && (rule.made_for.trim().is_empty() || is_this_app(&rule.made_for, own))
}

fn clean_path_str(raw: &str) -> String {
    let normalized = raw.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    let leading_slash = normalized.starts_with('/');
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if leading_slash {
        format!("/{joined}")
    } else {
        joined
    }
}

/// Production [`Firewall`] engine (Windows NetFirewall/PowerShell only, matching Go;
/// non-Windows platforms return `rule_needed() == false` and perform no firewall calls).
#[derive(Debug, Default, Clone, Copy)]
pub struct OsFirewall;

impl Firewall for OsFirewall {
    fn rule_needed(&self) -> bool {
        cfg!(target_os = "windows")
    }

    fn read_rule<'a>(
        &'a self,
        id: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<FirewallRuleState, FirewallError>> {
        Box::pin(async move {
            #[cfg(target_os = "windows")]
            {
                let (port, subnets) = if id == SERVER_COMMANDS_RULE_ID {
                    (Some(WORKER_API_PORT), Some(PRIVATE_SUBNETS))
                } else {
                    (None, None)
                };
                windows::read_rule_os(id, port, subnets, cancel).await
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = (id, cancel);
                Err(FirewallError::Unsupported(
                    "host firewall management is only required on Windows".to_owned(),
                ))
            }
        })
    }

    fn ensure_rule<'a>(
        &'a self,
        spec: &'a FirewallRuleSpec,
        guard: Option<&'a FirewallRuleGuard>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        Box::pin(async move {
            #[cfg(target_os = "windows")]
            {
                windows::ensure_rule_os(spec, guard, cancel).await
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = (spec, guard, cancel);
                Err(FirewallError::Unsupported(
                    "host firewall management is only required on Windows".to_owned(),
                ))
            }
        })
    }

    fn remove_rule<'a>(
        &'a self,
        id: &'a str,
        guard: Option<&'a FirewallRuleGuard>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        Box::pin(async move {
            #[cfg(target_os = "windows")]
            {
                windows::remove_rule_os(id, guard, cancel).await
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = (id, guard, cancel);
                Err(FirewallError::Unsupported(
                    "host firewall management is only required on Windows".to_owned(),
                ))
            }
        })
    }
}

/// Firewall readiness status reported on the Server Commands card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirewallStatus {
    /// OS does not need a firewall rule (macOS/Linux).
    NotNeeded,
    /// Rule could not be inspected or pairing could not be read.
    Unknown,
    /// Rule is not installed.
    Absent,
    /// Pairing has `remove_firewall = true` and the rule is still present.
    RemovalPending,
    /// Rule is installed and matches both `this_program` and `pairing.firewall_program`.
    Ready,
    /// Rule is installed but points to a different program or was edited.
    Different,
}

impl FirewallStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotNeeded => "",
            Self::Unknown => "unknown",
            Self::Absent => "absent",
            Self::RemovalPending => "removal-pending",
            Self::Ready => "ready",
            Self::Different => "different",
        }
    }
}

/// Cleanup message for `ModeState.firewallCleanup` (matches Go `firewallCleanupStatus`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirewallCleanupStatus {
    None,
    Unknown,
    QueryFailed,
    Pending,
}

impl FirewallCleanupStatus {
    pub fn as_message(&self) -> String {
        match self {
            Self::None => String::new(),
            Self::Unknown => say("go.app.firewall.cleanupUnknown", &[]),
            Self::QueryFailed => say("go.app.firewall.cleanupQueryFailed", &[]),
            Self::Pending => say("go.app.firewall.cleanupPending", &[]),
        }
    }
}

/// Publishes the pairing revision that asks a leftover firewall rule to go (Go
/// `a.cfg.PublishPairing("", "", true, config.PairingCredential{})`,
/// `worker_api_firewall.go:267` and `:328`).
///
/// The pairing store that owns the credential slots implements it (desktop-fleet's
/// `PairingStore`), so this crate takes the same path as every other publication.
///
/// It is async so that its lock waits run on the async timer: a Leave on a
/// current-thread runtime must not block the thread another lock holder needs.
pub trait RemovalPublisher: Send + Sync {
    fn publish_removal<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// Coordinator for the server-commands firewall lifecycle (F09, F10, F33).
pub struct ServerCommandsFirewall<'a> {
    app_dir: PathBuf,
    firewall: &'a dyn Firewall,
    program_path: String,
    publisher: Option<&'a dyn RemovalPublisher>,
}

impl<'a> ServerCommandsFirewall<'a> {
    pub fn new(
        app_dir: impl Into<PathBuf>,
        firewall: &'a dyn Firewall,
        program_path: impl Into<String>,
    ) -> Self {
        Self {
            app_dir: app_dir.into(),
            firewall,
            program_path: program_path.into(),
            publisher: None,
        }
    }

    /// Publish removal revisions through `publisher` (the keychain-owning pairing store).
    pub fn with_publisher(mut self, publisher: &'a dyn RemovalPublisher) -> Self {
        self.publisher = Some(publisher);
        self
    }

    pub fn pairing_path(&self) -> PathBuf {
        self.app_dir.join(PAIRING_FILE)
    }

    fn read_pairing_file(&self) -> Result<Option<Pairing>, String> {
        let path = self.pairing_path();
        match fs::read_to_string(&path) {
            Ok(raw) => {
                let p: Pairing =
                    serde_json::from_str(&raw).map_err(|e| format!("invalid pairing.json: {e}"))?;
                if p.revision.is_empty() {
                    return Err("invalid pairing revision".to_owned());
                }
                Ok(Some(p))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("failed to read pairing.json: {e}")),
        }
    }

    /// Take `pairing.json.lock`, then this folder's `config.json.lock`, both on the
    /// async timer (lock order: pairing, then config, as Go `PublishPairing` takes them).
    ///
    /// Every write of `pairing.json` here holds the config lock too. The desktop app
    /// publishes a pairing while it holds the config lock alone, so a write here that
    /// skipped it could interleave with that publication and overwrite its revision.
    async fn lock_pairing_and_config(
        &self,
        cancel: &CancellationToken,
    ) -> Result<(fs::File, fs::File), String> {
        let pairing = file_lock::acquire(
            &self.app_dir.join(format!("{PAIRING_FILE}.lock")),
            PAIRING_LOCK_WAIT,
            cancel,
        )
        .await
        .map_err(|e| format!("could not lock pairing: {e}"))?;
        match lock_config(&self.app_dir, cancel).await {
            Ok(config) => Ok((pairing, config)),
            Err(e) => {
                let _ = pairing.unlock();
                Err(e)
            }
        }
    }

    async fn update_pairing_file(
        &self,
        expected_revision: &str,
        cancel: &CancellationToken,
        mutate: impl FnOnce(&mut Pairing) -> Result<(), String>,
    ) -> Result<Pairing, String> {
        let path = self.pairing_path();
        let (lock_file, config_lock) = self.lock_pairing_and_config(cancel).await?;

        let result = (|| {
            let current = self
                .read_pairing_file()?
                .ok_or_else(|| "the pairing changed".to_owned())?;
            if expected_revision.is_empty() || current.revision != expected_revision {
                return Err("the pairing changed".to_owned());
            }
            let mut next = current.clone();
            mutate(&mut next)?;
            if next != current {
                let bytes = serde_json::to_vec(&next)
                    .map_err(|e| format!("failed to encode pairing.json: {e}"))?;
                write_private_atomic(&path, &bytes)
                    .map_err(|e| format!("failed to write pairing.json: {e}"))?;
            }
            Ok(next)
        })();

        let _ = config_lock.unlock();
        let _ = lock_file.unlock();
        result
    }

    /// Go `PublishPairing("", "", true, {})` (`internal/config/pairing.go:72-133`).
    ///
    /// Without a [`RemovalPublisher`], this crate publishes itself with Go's order and
    /// locks, but cannot reach the keychain to clear credential slots.
    async fn publish_removal_revision(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Pairing, String> {
        if let Some(publisher) = self.publisher {
            publisher.publish_removal(cancel.clone()).await?;
            return self
                .read_pairing_file()?
                .ok_or_else(|| "the pairing changed".to_owned());
        }
        let path = self.pairing_path();
        // The config lock stays held from the marker through the pairing write, so no
        // other publication can land between the two.
        let (lock_file, config_lock) = self.lock_pairing_and_config(cancel).await?;

        let result = (|| {
            if self.read_pairing_file()?.is_some() {
                return Err("the pairing changed".to_owned());
            }
            // :84-88: `Alternate: !current.Alternate`, and there is no current pairing.
            let next = Pairing {
                revision: random_revision()?,
                server_url: String::new(),
                suspended: false,
                alternate: true,
                firewall_program: String::new(),
                remove_firewall: true,
            };
            // A config.json that cannot be read stops the publication below; check it
            // first, so it also leaves the legacy prompt record as it is.
            read_config_object(&self.app_dir.join(CONFIG_FILE))?;
            // :89-95: retire the legacy prompt state before anything is published.
            let prompt_path = self.app_dir.join(FIREWALL_PROMPT_FILE);
            if prompt_path.exists() {
                write_private_atomic(&prompt_path, b"{}")
                    .map_err(|e| format!("could not retire the firewall prompt: {e}"))?;
            }
            // :101-109: mark config.json first; on a failed pairing write, put back the
            // three marker fields only.
            let was = mark_config_locked(&self.app_dir, &next.revision)?;
            let bytes = serde_json::to_vec(&next)
                .map_err(|e| format!("failed to encode pairing.json: {e}"))?;
            if let Err(err) = write_private_atomic(&path, &bytes) {
                unmark_config_locked(&self.app_dir, was);
                return Err(format!("failed to write pairing.json: {err}"));
            }
            let _ = fs::remove_file(&prompt_path);
            Ok(next)
        })();

        let _ = config_lock.unlock();
        let _ = lock_file.unlock();
        result
    }

    /// Finish a Leave that marked `config.json` and stopped before it wrote
    /// `pairing.json`.
    ///
    /// The marker then names a newer revision in lead mode with no server, while
    /// `pairing.json` still holds the follower pairing it replaced, firewall program
    /// included and without a pending removal. Credential reads refuse that record as
    /// superseded, and nothing else would queue the rule's removal. This writes the
    /// removal revision the Leave meant to write (Go `PublishPairing(current, "", left,
    /// {})`, `pairing.go:72-133`): the marker's revision, the other slot, and
    /// `removeFirewall` set from the old record as a publication sets it. Only this
    /// folder's own fallback copy of the old credential is removed; the shared keychain
    /// entries are not touched.
    async fn complete_interrupted_leave(&self, cancel: &CancellationToken) -> Result<(), String> {
        let path = self.pairing_path();
        let (lock_file, config_lock) = self.lock_pairing_and_config(cancel).await?;
        let result = (|| {
            let Some(old) = self.read_pairing_file()? else {
                return Ok(());
            };
            let cfg = read_config_object(&self.app_dir.join(CONFIG_FILE))?;
            let text = |key: &str| cfg.get(key).and_then(|v| v.as_str()).unwrap_or("");
            let marker = text("pairingRevision");
            let left = !marker.is_empty()
                && marker != old.revision
                && text("upstreamUrl").is_empty()
                && text("mode") == "lead"
                && !old.server_url.is_empty();
            if !left {
                return Ok(());
            }
            let next = Pairing {
                revision: marker.to_owned(),
                server_url: String::new(),
                suspended: false,
                alternate: !old.alternate,
                firewall_program: String::new(),
                remove_firewall: self.firewall.rule_needed()
                    || old.remove_firewall
                    || !old.firewall_program.is_empty(),
            };
            let bytes = serde_json::to_vec(&next)
                .map_err(|e| format!("failed to encode pairing.json: {e}"))?;
            write_private_atomic(&path, &bytes)
                .map_err(|e| format!("failed to write pairing.json: {e}"))?;
            let fallback = if old.alternate {
                cashpilot_desktop_runtime::keychain::FALLBACK_PAIRING_ALT
            } else {
                cashpilot_desktop_runtime::keychain::FALLBACK_PAIRING
            };
            let _ = fs::remove_file(self.app_dir.join(fallback));
            Ok(())
        })();
        let _ = config_lock.unlock();
        let _ = lock_file.unlock();
        result
    }

    pub async fn status_for(&self, pairing: &Pairing, cancel: CancellationToken) -> FirewallStatus {
        if !self.firewall.rule_needed() {
            return FirewallStatus::NotNeeded;
        }
        let actual = match self
            .firewall
            .read_rule(SERVER_COMMANDS_RULE_ID, cancel)
            .await
        {
            Ok(state) => state,
            Err(_) => return FirewallStatus::Unknown,
        };
        if !actual.found {
            return FirewallStatus::Absent;
        }
        if pairing.remove_firewall {
            return FirewallStatus::RemovalPending;
        }
        if same_program(&actual.program, &self.program_path)
            && same_program(&pairing.firewall_program, &self.program_path)
        {
            FirewallStatus::Ready
        } else {
            FirewallStatus::Different
        }
    }

    /// Probe whether the firewall rule is still present under the pairing lock.
    ///
    /// Matches Go `probeFirewallRemoval`: holds the pairing lock across the firewall read
    /// and pairing update so a failed read retains `remove_firewall = true`, and ONLY a
    /// confirmed absent rule, or one of another program, clears `remove_firewall`.
    pub async fn probe_removal(
        &self,
        revision: &str,
        cancel: CancellationToken,
    ) -> Result<bool, String> {
        let path = self.pairing_path();
        let lock_path = self.app_dir.join(format!("{PAIRING_FILE}.lock"));
        // The lock is held across the firewall read below: wait for it with the async
        // timer, so a second probe on the same runtime cannot block the thread this
        // holder needs to finish its read.
        let lock_file = file_lock::acquire(&lock_path, PAIRING_LOCK_WAIT, &cancel)
            .await
            .map_err(|e| format!("could not lock pairing: {e}"))?;

        let cancel_for_config = cancel.clone();
        let actual_res = self
            .firewall
            .read_rule(SERVER_COMMANDS_RULE_ID, cancel)
            .await;
        let (pending, read_err) = match actual_res {
            Ok(state) => (is_rule_to_go(&state, &self.program_path), None),
            Err(e) => (true, Some(e.to_string())),
        };

        // The write below holds the config lock too (see `lock_pairing_and_config`).
        let config_lock = match lock_config(&self.app_dir, &cancel_for_config).await {
            Ok(l) => l,
            Err(e) => {
                let _ = lock_file.unlock();
                return Err(match read_err {
                    Some(re) => format!("{e}; {re}"),
                    None => e,
                });
            }
        };
        let update_res: Result<Pairing, String> = (|| {
            let current = self
                .read_pairing_file()?
                .ok_or_else(|| "the pairing changed".to_owned())?;
            if revision.is_empty() || current.revision != revision {
                return Err("the pairing changed".to_owned());
            }
            let mut next = current.clone();
            if !next.server_url.is_empty() && !next.remove_firewall {
                return Err("the pairing changed".to_owned());
            }
            next.remove_firewall = pending;
            if next != current {
                let bytes = serde_json::to_vec(&next)
                    .map_err(|e| format!("failed to encode pairing.json: {e}"))?;
                write_private_atomic(&path, &bytes)
                    .map_err(|e| format!("failed to write pairing.json: {e}"))?;
            }
            Ok(next)
        })();

        let _ = config_lock.unlock();
        let _ = lock_file.unlock();
        match (update_res, read_err) {
            (Ok(_), None) => Ok(pending),
            (Ok(_), Some(re)) => Err(re),
            (Err(ue), None) => Err(ue),
            (Err(ue), Some(re)) => Err(format!("{ue}; {re}")),
        }
    }

    /// **F09**: `AllowServerCommandsThroughFirewall`.
    ///
    /// Saves `firewall_program` on the active pairing revision before invoking the
    /// elevated firewall write, passes a [`FirewallRuleGuard`] so a stale elevation
    /// prompt cannot race a newer pairing, and confirms the installed rule matches
    /// `self.program_path` afterwards.
    pub async fn allow_through_firewall(
        &self,
        has_worker_key: bool,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        if !self.firewall.rule_needed() {
            return Err("this system does not need a firewall rule for server commands".to_owned());
        }
        if self.program_path.trim().is_empty() {
            return Err("could not determine current executable path".to_owned());
        }
        let allow_lock_path = self.app_dir.join(format!("{PAIRING_FILE}.firewall-allow"));
        let allow_lock = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&allow_lock_path)
            .map_err(|e| format!("could not open firewall allow lock: {e}"))?;
        allow_lock
            .try_lock()
            .map_err(|_| "another firewall change is already in progress".to_owned())?;

        let result = self
            .allow_through_firewall_locked(has_worker_key, cancel)
            .await;
        let _ = allow_lock.unlock();
        result
    }

    async fn allow_through_firewall_locked(
        &self,
        has_worker_key: bool,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        // A call cancelled before it starts saves no install marker: a marker for an
        // install that never ran would make the next publication queue a removal.
        if cancel.is_cancelled() {
            return Err(FirewallError::Cancelled.to_string());
        }
        let mut pairing = self.read_pairing_file()?.ok_or_else(|| {
            "join a CashPilot Club server before allowing server commands".to_owned()
        })?;
        if pairing.remove_firewall {
            self.probe_removal(&pairing.revision, cancel.clone())
                .await?;
            pairing = self
                .read_pairing_file()?
                .ok_or_else(|| "the pairing changed".to_owned())?;
        }
        let prog = self.program_path.clone();
        let cancelled = cancel.clone();
        pairing = self
            .update_pairing_file(&pairing.revision, &cancel, |next| {
                if cancelled.is_cancelled() {
                    return Err(FirewallError::Cancelled.to_string());
                }
                if !has_worker_key || next.suspended || next.remove_firewall {
                    return Err(
                        "join a CashPilot Club server before allowing server commands".to_owned(),
                    );
                }
                next.firewall_program = prog.clone();
                Ok(())
            })
            .await?;

        let spec = server_commands_rule_spec(&self.program_path);
        let guard = FirewallRuleGuard {
            pairing_path: self.pairing_path(),
            pairing_revision: pairing.revision.clone(),
        };
        let run_err = self
            .firewall
            .ensure_rule(&spec, Some(&guard), cancel.clone())
            .await
            .err();

        // Confirm the rule after elevation under the pairing revision check.
        let confirm_actual = self
            .firewall
            .read_rule(SERVER_COMMANDS_RULE_ID, cancel.clone())
            .await;
        let confirm_res = self
            .update_pairing_file(&pairing.revision, &cancel, |next| {
                if next.suspended
                    || next.remove_firewall
                    || next.firewall_program != self.program_path
                {
                    return Err("the pairing changed".to_owned());
                }
                match &confirm_actual {
                    Ok(actual)
                        if actual.found && same_program(&actual.program, &self.program_path) =>
                    {
                        Ok(())
                    }
                    Ok(_) => Err("the Windows Firewall rule was not confirmed".to_owned()),
                    Err(e) => Err(e.to_string()),
                }
            })
            .await;

        match (run_err, confirm_res) {
            (None, Ok(_)) => Ok(()),
            (Some(re), Ok(_)) => Err(format!(
                "could not add firewall rule \"{}\": {re}",
                server_commands_rule_name()
            )),
            (None, Err(ce)) => Err(format!(
                "could not add firewall rule \"{}\": {ce}",
                server_commands_rule_name()
            )),
            (Some(re), Err(ce)) => Err(format!(
                "could not add firewall rule \"{}\": {re}; {ce}",
                server_commands_rule_name()
            )),
        }
    }

    /// **F10**: `RetryServerCommandsFirewallRemoval` / `removeServerCommandsRule`.
    pub async fn remove_rule_for_leave(
        &self,
        joined: bool,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        if !self.firewall.rule_needed() {
            return Ok(());
        }
        let mut pairing = match self.read_pairing_file()? {
            Some(p) => p,
            None if !joined => self.publish_removal_revision(&cancel).await?,
            None => return Ok(()),
        };
        let pending = self
            .probe_removal(&pairing.revision, cancel.clone())
            .await
            .map_err(|e| {
                format!(
                    "could not remove firewall rule \"{}\": {e}",
                    server_commands_rule_name()
                )
            })?;
        if !pending {
            return Ok(());
        }
        // Reload to ensure latest state before elevated removal.
        if let Some(fresh) = self.read_pairing_file()? {
            pairing = fresh;
        }
        let guard = FirewallRuleGuard {
            pairing_path: self.pairing_path(),
            pairing_revision: pairing.revision.clone(),
        };
        let run_err = self
            .firewall
            .remove_rule(SERVER_COMMANDS_RULE_ID, Some(&guard), cancel.clone())
            .await
            .err();
        let after = self.probe_removal(&pairing.revision, cancel).await;
        match (run_err, after) {
            (None, Ok(false)) => Ok(()),
            (None, Ok(true)) => Err(format!(
                "could not remove firewall rule \"{}\": the firewall rule is still present",
                server_commands_rule_name()
            )),
            (Some(re), Ok(false)) => Err(format!(
                "could not remove firewall rule \"{}\": {re}",
                server_commands_rule_name()
            )),
            (Some(re), Ok(true)) => Err(format!(
                "could not remove firewall rule \"{}\": {re}",
                server_commands_rule_name()
            )),
            (None, Err(ae)) => Err(format!(
                "could not remove firewall rule \"{}\": {ae}",
                server_commands_rule_name()
            )),
            (Some(re), Err(ae)) => Err(format!(
                "could not remove firewall rule \"{}\": {re}; {ae}",
                server_commands_rule_name()
            )),
        }
    }

    /// **F33**: `recoverServerCommandsFirewall` — startup recovery job.
    ///
    /// On Windows:
    /// - If in lead mode with no pairing revision yet, checks whether a leftover rule
    ///   exists (or read failed) and publishes a removal revision if so.
    /// - If the pairing has `remove_firewall == true`, probes the firewall and clears
    ///   the flag only once confirmed absent.
    pub async fn recover_at_start(
        &self,
        is_lead_mode: bool,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        if !self.firewall.rule_needed() {
            return Ok(());
        }
        self.complete_interrupted_leave(&cancel).await?;
        let mut pairing = self.read_pairing_file()?;
        if pairing.is_none() && is_lead_mode {
            let needs_cleanup = match self
                .firewall
                .read_rule(SERVER_COMMANDS_RULE_ID, cancel.clone())
                .await
            {
                Ok(state) => is_rule_to_go(&state, &self.program_path),
                // A read stopped by cancellation learned nothing about the rule: the
                // app is stopping, and the next start inspects it again. Only a read
                // that failed on its own takes the conservative path below.
                Err(FirewallError::Cancelled) => return Ok(()),
                Err(_) => true,
            };
            if cancel.is_cancelled() {
                return Ok(());
            }
            if needs_cleanup {
                pairing = Some(self.publish_removal_revision(&cancel).await?);
            }
        }
        if let Some(p) = pairing
            && p.remove_firewall
        {
            let _ = self.probe_removal(&p.revision, cancel).await?;
        }
        Ok(())
    }

    /// Compute the cleanup status shown in `ModeState.firewallCleanup` (matches Go `firewallCleanupStatus`).
    pub async fn cleanup_status(&self, cancel: CancellationToken) -> FirewallCleanupStatus {
        if !self.firewall.rule_needed() {
            return FirewallCleanupStatus::None;
        }
        let pairing = match self.read_pairing_file() {
            Ok(Some(p)) => p,
            Ok(None) => return FirewallCleanupStatus::None,
            Err(_) => return FirewallCleanupStatus::Unknown,
        };
        if !pairing.server_url.is_empty() && !pairing.remove_firewall {
            return FirewallCleanupStatus::None;
        }
        match self.probe_removal(&pairing.revision, cancel).await {
            Ok(true) => FirewallCleanupStatus::Pending,
            Ok(false) => FirewallCleanupStatus::None,
            Err(_) => FirewallCleanupStatus::QueryFailed,
        }
    }
}

/// The three `config.json` fields `markPairing` sets, as they were (`None` = absent).
type ConfigMarker = [(&'static str, Option<serde_json::Value>); 3];

async fn lock_config(
    app_dir: &std::path::Path,
    cancel: &CancellationToken,
) -> Result<fs::File, String> {
    file_lock::acquire(
        &app_dir.join(CONFIG_LOCK_FILE),
        file_lock::LOCK_WAIT,
        cancel,
    )
    .await
    .map_err(|e| format!("could not lock config: {e}"))
}

fn read_config_object(
    path: &std::path::Path,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    match fs::read(path) {
        Ok(raw) => match serde_json::from_slice(&raw) {
            Ok(serde_json::Value::Object(obj)) => Ok(obj),
            Ok(_) => Err("config.json is not a JSON object".to_owned()),
            Err(e) => Err(format!("invalid config.json: {e}")),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Map::new()),
        Err(e) => Err(format!("failed to read config.json: {e}")),
    }
}

/// Go `markPairing` (`internal/config/pairing.go:153-183`) for a removal revision: the
/// caller holds `config.json.lock`. Reload the file (a file that cannot be read stops
/// the publication before anything is written) and set `pairingRevision`,
/// `upstreamUrl` and `mode`. Returns the three fields as they were.
fn mark_config_locked(app_dir: &std::path::Path, revision: &str) -> Result<ConfigMarker, String> {
    (|| {
        let path = app_dir.join(CONFIG_FILE);
        let mut obj = read_config_object(&path)?;
        let was = [
            ("pairingRevision", obj.get("pairingRevision").cloned()),
            ("upstreamUrl", obj.get("upstreamUrl").cloned()),
            ("mode", obj.get("mode").cloned()),
        ];
        obj.insert("pairingRevision".into(), revision.into());
        // Go `AppConfig.UpstreamURL` is `json:"upstreamUrl,omitempty"` (`config.go:91`).
        obj.remove("upstreamUrl");
        obj.insert("mode".into(), "lead".into());
        let bytes = serde_json::to_vec_pretty(&obj)
            .map_err(|e| format!("failed to encode config.json: {e}"))?;
        write_private_atomic(&path, &bytes)
            .map_err(|e| format!("failed to write config.json: {e}"))?;
        Ok(was)
    })()
}

/// Go `markPairing`'s `unmark`: put back the three fields only, over the file as it is
/// now; the caller holds the config lock (best effort, as Go's `m.Update`).
fn unmark_config_locked(app_dir: &std::path::Path, was: ConfigMarker) {
    let path = app_dir.join(CONFIG_FILE);
    if let Ok(mut obj) = read_config_object(&path) {
        for (key, value) in was {
            match value {
                Some(v) => obj.insert(key.to_owned(), v),
                None => obj.remove(key),
            };
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&obj) {
            let _ = write_private_atomic(&path, &bytes);
        }
    }
}

fn random_revision() -> Result<String, String> {
    let mut buf = [0u8; 20];
    getrandom::fill(&mut buf).map_err(|e| format!("failed to generate pairing revision: {e}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf))
}
