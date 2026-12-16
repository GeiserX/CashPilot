//! Host firewall management for CashPilotClub Desktop (`cashpilot-desktop-firewall`).
//!
//! Owns B19e rows:
//! - **F09**: `AllowServerCommandsThroughFirewall`
//! - **F10**: `RetryServerCommandsFirewallRemoval`
//! - **F33**: `recoverServerCommandsFirewall` (startup firewall cleanup recovery)
//!
//! Implements [`cashpilot_desktop_app::Firewall`] via [`OsFirewall`] across Windows
//! (NetFirewall/PowerShell), macOS (`socketfilterfw`), and Linux (`nft`), while keeping
//! Go's parity rule that only Windows needs an inbound server-commands rule by default.

#![forbid(unsafe_code)]

pub mod linux;
pub mod macos;
pub mod windows;

use base64::Engine;
use cashpilot_desktop_app::{
    BoxFuture, Firewall, FirewallError, FirewallRuleGuard, FirewallRuleSpec, FirewallRuleState,
};
use cashpilot_desktop_runtime::config::{PAIRING_FILE, Pairing};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

fn write_private_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path)
}

/// Unique firewall rule ID for the server-commands API (matches Go `serverCommandsRuleID`).
pub const SERVER_COMMANDS_RULE_ID: &str = "CashPilot.Desktop.ServerCommands";

/// TCP port used by the server-commands worker API (matches Go `workerAPIPort`).
pub const WORKER_API_PORT: u16 = 8086;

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

/// Production [`Firewall`] engine dispatching to the current OS backend
/// (Windows NetFirewall/PowerShell, macOS `socketfilterfw`, Linux `nft`).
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
            #[cfg(target_os = "macos")]
            {
                macos::read_rule_os(id, cancel).await
            }
            #[cfg(target_os = "linux")]
            {
                linux::read_rule_os(id, cancel).await
            }
            #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
            {
                let _ = (id, cancel);
                Err(FirewallError::Unsupported(
                    "host firewall management is unsupported on this OS".to_owned(),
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
            #[cfg(target_os = "macos")]
            {
                let _ = guard;
                macos::ensure_rule_os(spec, cancel).await
            }
            #[cfg(target_os = "linux")]
            {
                let _ = guard;
                linux::ensure_rule_os(spec, cancel).await
            }
            #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
            {
                let _ = (spec, guard, cancel);
                Err(FirewallError::Unsupported(
                    "host firewall management is unsupported on this OS".to_owned(),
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
            #[cfg(target_os = "macos")]
            {
                let _ = guard;
                macos::remove_rule_os(id, cancel).await
            }
            #[cfg(target_os = "linux")]
            {
                let _ = guard;
                linux::remove_rule_os(id, cancel).await
            }
            #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
            {
                let _ = (id, guard, cancel);
                Err(FirewallError::Unsupported(
                    "host firewall management is unsupported on this OS".to_owned(),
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
            Self::Unknown => {
                "Could not check whether the Windows Firewall rule for server commands was removed."
                    .to_owned()
            }
            Self::QueryFailed => {
                "Could not query Windows Firewall to confirm the server-commands rule was removed."
                    .to_owned()
            }
            Self::Pending => {
                "The Windows Firewall rule for server commands is still present. Retry removal to clean it up."
                    .to_owned()
            }
        }
    }
}

/// Coordinator for the server-commands firewall lifecycle (F09, F10, F33).
pub struct ServerCommandsFirewall<'a> {
    app_dir: PathBuf,
    firewall: &'a dyn Firewall,
    program_path: String,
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
        }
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

    fn update_pairing_file(
        &self,
        expected_revision: &str,
        mutate: impl FnOnce(&mut Pairing) -> Result<(), String>,
    ) -> Result<Pairing, String> {
        let path = self.pairing_path();
        let lock_path = self.app_dir.join(format!("{PAIRING_FILE}.lock"));
        let lock_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("could not open pairing lock: {e}"))?;
        lock_file
            .lock()
            .map_err(|e| format!("could not lock pairing: {e}"))?;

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

        let _ = lock_file.unlock();
        result
    }

    fn publish_removal_revision(&self) -> Result<Pairing, String> {
        let path = self.pairing_path();
        let lock_path = self.app_dir.join(format!("{PAIRING_FILE}.lock"));
        let lock_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("could not open pairing lock: {e}"))?;
        lock_file
            .lock()
            .map_err(|e| format!("could not lock pairing: {e}"))?;

        let result = (|| {
            if self.read_pairing_file()?.is_some() {
                return Err("the pairing changed".to_owned());
            }
            let next = Pairing {
                revision: random_revision(),
                server_url: String::new(),
                suspended: false,
                alternate: true,
                firewall_program: String::new(),
                remove_firewall: true,
            };
            let bytes = serde_json::to_vec(&next)
                .map_err(|e| format!("failed to encode pairing.json: {e}"))?;
            write_private_atomic(&path, &bytes)
                .map_err(|e| format!("failed to write pairing.json: {e}"))?;
            Ok(next)
        })();

        let _ = lock_file.unlock();
        result
    }

    /// Compute the current firewall status for `pairing` (matches Go `firewallStatusFor`).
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
    /// Matches Go `probeFirewallRemoval`: a failed read retains `remove_firewall = true`,
    /// and ONLY a confirmed absent rule clears `remove_firewall`.
    pub async fn probe_removal(
        &self,
        revision: &str,
        cancel: CancellationToken,
    ) -> Result<bool, String> {
        let actual_res = self
            .firewall
            .read_rule(SERVER_COMMANDS_RULE_ID, cancel)
            .await;
        let (pending, read_err) = match actual_res {
            Ok(state) => (state.found, None),
            Err(e) => (true, Some(e.to_string())),
        };
        let update_res = self.update_pairing_file(revision, |next| {
            if !next.server_url.is_empty() && !next.remove_firewall {
                return Err("the pairing changed".to_owned());
            }
            next.remove_firewall = pending;
            Ok(())
        });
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
        let mut pairing = self.read_pairing_file()?.ok_or_else(|| {
            "join a CashPilotClub server before allowing server commands".to_owned()
        })?;
        if pairing.remove_firewall {
            self.probe_removal(&pairing.revision, cancel.clone())
                .await?;
            pairing = self
                .read_pairing_file()?
                .ok_or_else(|| "the pairing changed".to_owned())?;
        }
        let prog = self.program_path.clone();
        pairing = self.update_pairing_file(&pairing.revision, |next| {
            if !has_worker_key || next.suspended || next.remove_firewall {
                return Err(
                    "join a CashPilotClub server before allowing server commands".to_owned(),
                );
            }
            next.firewall_program = prog.clone();
            Ok(())
        })?;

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
            .read_rule(SERVER_COMMANDS_RULE_ID, cancel)
            .await;
        let confirm_res = self.update_pairing_file(&pairing.revision, |next| {
            if next.suspended || next.remove_firewall || next.firewall_program != self.program_path
            {
                return Err("the pairing changed".to_owned());
            }
            match &confirm_actual {
                Ok(actual) if actual.found && same_program(&actual.program, &self.program_path) => {
                    Ok(())
                }
                Ok(_) => Err("the Windows Firewall rule was not confirmed".to_owned()),
                Err(e) => Err(e.to_string()),
            }
        });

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
            None if !joined => self.publish_removal_revision()?,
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
        let mut pairing = self.read_pairing_file()?;
        if pairing.is_none() && is_lead_mode {
            let needs_cleanup = match self
                .firewall
                .read_rule(SERVER_COMMANDS_RULE_ID, cancel.clone())
                .await
            {
                Ok(state) => state.found,
                Err(_) => true,
            };
            if needs_cleanup {
                pairing = Some(self.publish_removal_revision()?);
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

fn random_revision() -> String {
    let mut buf = [0u8; 16];
    // Best-effort OS randomness via SystemTime + PID fallback if getrandom isn't needed here.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id() as u128;
    let mixed = now ^ (pid << 64);
    buf.copy_from_slice(&mixed.to_be_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}
