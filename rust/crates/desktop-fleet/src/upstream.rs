//! Upstream heartbeat loop (**F24**), cross-process config sync (**F25**), and
//! B19a [`cashpilot_desktop_app::UpstreamProvider`] implementation.
//!
//! Matches Go `upstream_client.go`:
//! - **F24**: Sends periodic heartbeats to `upstreamUrl`, enforces `MAX_HEARTBEAT_FOLLOW_UPS = 3`
//!   when `desktop_commands` toggles (with one extra send if the server withdrew the feature
//!   so a rolled-back server loses the command URL immediately).
//! - Suspends ONLY the pairing revision that sent a 401-refused heartbeat.
//! - Stops the previous loop BEFORE clearing cached `fleet_earnings` / `fleet_exits` so an
//!   in-flight heartbeat cannot race and write an old server's figures under a new server.
//! - Confirms `ClientIdentity` `new_client_id` merge only after server acknowledgement.
//! - **F25**: `ConfigSyncRunner` periodically reloads `config.json` and restarts/stops the
//!   upstream loop whenever `upstreamUrl` changes (keeping window and helper in step).

use crate::miners::MinerSnapshot;
use crate::mode::UpstreamHealthSnapshot;
use crate::pairing::{PairingStore, PairingStoreError};
use crate::protocol::{
    FailureExplanation, HeartbeatContainer, HeartbeatPayload, HeartbeatSystemInfo, TransportError,
    UpstreamTransport, auth_token, explain_error, parse_fleet_exits, server_host, takes_commands,
};
use crate::traffic::{LiveReading, ProxiedCopyInfo, apply_live_units_async};
use cashpilot_desktop_app::{
    BoxFuture, ContainerInfo, Keychain, SaveSettingsOutcome, UpstreamProvider,
};
use cashpilot_desktop_firewall::file_lock;
use cashpilot_desktop_runtime::client_id::{ClientIdentity, HeartbeatIdentity};
use cashpilot_desktop_runtime::config::{CONFIG_FILE, DesktopConfig};
use chrono::Utc;
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Bounds extra follow-up heartbeats when `desktop_commands` flips in a single turn.
pub const MAX_HEARTBEAT_FOLLOW_UPS: usize = 3;
pub const DEFAULT_UPSTREAM_INTERVAL_MINUTES: i32 = 1;
pub const DEFAULT_CONFIG_SYNC_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default)]
pub struct UpstreamSharedState {
    pub link_url: String,
    pub fleet_earnings: Option<Value>,
    pub fleet_earnings_at: String,
    pub fleet_exits: Vec<String>,
    pub fleet_exits_known: bool,
    pub stalls_judged: bool,
    pub takes_commands: bool,
    pub commands_known: bool,
    pub health: UpstreamHealthSnapshot,
}

/// Live host and container metadata attached to each outbound heartbeat (M7: F24, F27, F29).
#[derive(Debug, Clone, Default)]
pub struct HeartbeatExtras {
    /// Stored first-copy deployments used when live Docker units are unavailable.
    pub stored_containers: Vec<HeartbeatContainer>,
    /// Reads the live Docker containers with traffic counters. `Some` runs
    /// `traffic::apply_live_units`, which calls it under `heartbeat.lock`.
    pub live_containers: Option<LiveReading<ContainerInfo>>,
    /// Reads the live proxied copies with tunnel traffic counters, under the same lock.
    pub live_proxied: Option<LiveReading<ProxiedCopyInfo>>,
    /// This machine's public IPv4 egress address (empty when unknown).
    pub egress_ip: String,
    /// Release version string (empty on unstamped builds).
    pub version: String,
    /// GPU grants declared by this Desktop's catalog.
    pub gpu_grants: Option<Value>,
    /// Earner secret-delivery capability report.
    pub earner_secrets: Option<Value>,
    /// Latest LAN miner snapshot (`Some` sets `features: ["miner_read"]` + `miners`).
    pub miners: Option<MinerSnapshot>,
}

/// Manages the upstream heartbeat loop (F24), config sync (F25), and implements B19a's
/// [`UpstreamProvider`] trait.
pub struct DesktopUpstreamManager {
    app_dir: PathBuf,
    worker_name: String,
    keychain: Arc<dyn Keychain>,
    transport: Arc<dyn UpstreamTransport>,
    state: Arc<Mutex<UpstreamSharedState>>,
    fleet_listen_addr: Arc<Mutex<Option<String>>>,
    command_url_fn: Arc<dyn Fn(&str) -> String + Send + Sync>,
    extras_fn: Arc<dyn Fn() -> HeartbeatExtras + Send + Sync>,
    /// Go `upstreamState.run`: serialises [`Self::start_upstream`] and
    /// [`Self::stop_upstream`], so a config sync and a join or a Settings save that
    /// restart the loop at the same moment cannot leave two loops running.
    ///
    /// It also holds the running loop's handle until that loop has exited. A stop that
    /// is itself cancelled while it waits leaves the handle here, and the next start or
    /// stop waits for the same loop again before it goes on.
    run: tokio::sync::Mutex<Option<(CancellationToken, JoinHandle<()>)>>,
    /// The revision whose heartbeat the server refused (401) when the suspension could
    /// not be saved. No heartbeat goes out for it again from this manager; each turn
    /// retries the suspension. A newer revision is not affected.
    refused: Mutex<Option<String>>,
}

impl DesktopUpstreamManager {
    pub fn new(
        app_dir: impl Into<PathBuf>,
        worker_name: impl Into<String>,
        keychain: Arc<dyn Keychain>,
        transport: Arc<dyn UpstreamTransport>,
    ) -> Self {
        Self {
            app_dir: app_dir.into(),
            worker_name: worker_name.into(),
            keychain,
            transport,
            state: Arc::new(Mutex::new(UpstreamSharedState::default())),
            fleet_listen_addr: Arc::new(Mutex::new(None)),
            command_url_fn: Arc::new(|_| String::new()),
            extras_fn: Arc::new(HeartbeatExtras::default),
            run: tokio::sync::Mutex::new(None),
            refused: Mutex::new(None),
        }
    }

    pub fn with_command_url_fn(mut self, f: Arc<dyn Fn(&str) -> String + Send + Sync>) -> Self {
        self.command_url_fn = f;
        self
    }

    pub fn with_extras_fn(mut self, f: Arc<dyn Fn() -> HeartbeatExtras + Send + Sync>) -> Self {
        self.extras_fn = f;
        self
    }

    pub fn set_fleet_listen_addr(&self, addr: Option<String>) {
        *self.fleet_listen_addr.lock().unwrap() = addr;
    }

    pub fn snapshot(&self) -> UpstreamSharedState {
        self.state.lock().unwrap().clone()
    }

    /// Perform one heartbeat turn (including up to `MAX_HEARTBEAT_FOLLOW_UPS` follow-ups when
    /// `desktop_commands` toggles, plus one final send if withdrawn).
    pub async fn send_turn(
        &self,
        server_url: &str,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        let mut again = self.send_once(server_url, cancel.clone()).await;
        let mut follow_ups = 0usize;
        while again && follow_ups < MAX_HEARTBEAT_FOLLOW_UPS && !cancel.is_cancelled() {
            again = self.send_once(server_url, cancel.clone()).await;
            follow_ups += 1;
        }
        if again && !cancel.is_cancelled() {
            let withdrawn = !self.state.lock().unwrap().takes_commands;
            if withdrawn {
                let _ = self.send_once(server_url, cancel).await;
            }
        }
        Ok(())
    }

    /// Send a single heartbeat to `server_url` and return `true` if a follow-up should be sent
    /// immediately because `takes_commands` changed and a `command_url` is available.
    pub async fn send_once(&self, server_url: &str, cancel: CancellationToken) -> bool {
        let pairing_store = PairingStore::new(&self.app_dir, self.keychain.as_ref());
        // A refused revision whose suspension did not save sends nothing until the
        // suspension is saved. This comes before the credential read: a failed
        // suspension also removes this folder's key, and the retry must not wait on a
        // key that is gone.
        let refused = self.refused.lock().unwrap().clone();
        if let Some(revision) = refused {
            match pairing_store.read_pairing() {
                Ok(Some(cur)) if cur.revision == revision && !cur.suspended => {
                    if self
                        .suspend_refused(&pairing_store, &revision, &cancel)
                        .await
                    {
                        *self.refused.lock().unwrap() = None;
                    }
                    return false;
                }
                // Unreadable: nothing is proven to have moved on; send nothing.
                Err(_) => return false,
                // Replaced, removed or saved as suspended: that revision cannot send.
                Ok(_) => *self.refused.lock().unwrap() = None,
            }
        }
        let (pairing, cred) = match pairing_store
            .read_pairing_credential_async(true, &cancel)
            .await
        {
            Ok(pair) => pair,
            Err(PairingStoreError::Superseded(_)) => return false,
            Err(_) => {
                self.record_pairing(
                    server_url,
                    FailureExplanation {
                        code: "keychain".to_owned(),
                        message: "Could not read the pairing key from the keychain.".to_owned(),
                    },
                );
                return false;
            }
        };
        // A server in config.json with no pairing.json: Go finds no key to send, says so
        // and sends nothing (upstream_client.go:321-328). Desktop 1.x keys are not read
        // here; a 1.x folder does not start.
        if pairing.revision.is_empty() {
            self.record_pairing(
                server_url,
                FailureExplanation {
                    code: "no-key".to_owned(),
                    message: cashpilot_desktop_app::i18n::t(
                        &cashpilot_desktop_app::i18n::current(),
                        "go.app.pairing.noKey",
                        &[],
                    ),
                },
            );
            return false;
        }
        if pairing.suspended || pairing.server_url != server_url {
            return false;
        }
        let token = auth_token(&cred.worker, &cred.enrolment).to_owned();
        if token.is_empty() {
            self.record_pairing(
                server_url,
                FailureExplanation {
                    code: "no-key".to_owned(),
                    message: "No pairing key is saved for this server.".to_owned(),
                },
            );
            return false;
        }

        // Without a readable client ID, report under the worker name with no merge.
        let mut client_identity = load_client_identity(&self.app_dir, &cancel).await;
        if cancel.is_cancelled() {
            return false;
        }
        let hb_id = client_identity.as_ref().map_or_else(
            || HeartbeatIdentity {
                client_id: self.worker_name.clone(),
                new_client_id: None,
            },
            ClientIdentity::heartbeat_identity,
        );

        let command_url = if !cred.worker.trim().is_empty() {
            (self.command_url_fn)(server_url)
        } else {
            String::new()
        };
        let prev_takes_commands = self.state.lock().unwrap().takes_commands;
        let extras = (self.extras_fn)();
        let (features, miners_val) = match extras.miners {
            Some(snap) => (
                vec!["miner_read".to_owned()],
                serde_json::to_value(snap).ok(),
            ),
            None => (Vec::new(), None),
        };
        let mut payload = HeartbeatPayload {
            name: self.worker_name.clone(),
            url: if prev_takes_commands {
                command_url.clone()
            } else {
                String::new()
            },
            client_id: hb_id.client_id,
            new_client_id: hb_id.new_client_id.clone(),
            containers: extras.stored_containers,
            apps: Vec::new(),
            system_info: HeartbeatSystemInfo {
                os: crate::protocol::go_os(std::env::consts::OS).to_owned(),
                arch: crate::protocol::go_arch(std::env::consts::ARCH).to_owned(),
                hostname: self.worker_name.clone(),
                device_type: "desktop".to_owned(),
                version: extras.version,
                egress_ip: extras.egress_ip,
                containers_listed: None,
                proxied: None,
                gpu_grants: extras.gpu_grants,
                earner_secrets: extras.earner_secrets,
                features,
                miners: miners_val,
            },
        };
        let _turn = match extras.live_containers {
            Some(list) => {
                let proxied = extras.live_proxied;
                Some(
                    apply_live_units_async(
                        &self.app_dir.join("heartbeat.lock"),
                        Duration::from_secs(2),
                        &cancel,
                        &mut payload,
                        || list.read(),
                        // No reader is no reading: `proxied` stays unknown (null), not an
                        // empty list the server would take as complete.
                        || {
                            proxied
                                .map_or_else(|| Err("no proxied reader".to_owned()), |p| p.read())
                        },
                    )
                    .await,
                )
            }
            None => None,
        };

        // Re-check revision right before sending. A publication marks config.json
        // before it writes pairing.json, so a marker that moved on means this
        // revision is being replaced even while pairing.json still names it.
        match pairing_store.read_pairing() {
            Ok(Some(cur))
                if cur.revision == pairing.revision
                    && !cur.suspended
                    && !pairing_store.is_superseded(&cur) => {}
            _ => return false,
        }

        let resp = match self
            .transport
            .send_heartbeat(server_url, &token, &payload, cancel.clone())
            .await
        {
            Ok(r) => r,
            Err(err) => {
                {
                    let mut st = self.state.lock().unwrap();
                    st.takes_commands = false;
                    st.commands_known = false;
                }
                if matches!(err, TransportError::Status { code: 401, .. }) {
                    // Go `suspendRefusedPairing` (upstream_client.go:424-443): suspend ONLY
                    // the revision that sent this request. Nothing is recorded by URL: the
                    // suspended pairing itself is what Settings shows (mode.go:68-76), and a
                    // refusal of a revision that was replaced meanwhile says nothing about
                    // the new one.
                    if !self
                        .suspend_refused(&pairing_store, &pairing.revision, &cancel)
                        .await
                    {
                        *self.refused.lock().unwrap() = Some(pairing.revision.clone());
                    }
                    return false;
                }
                if cancel.is_cancelled() {
                    return false;
                }
                // Go upstream_client.go:375-378: a failure belongs to the revision that
                // sent it. After a leave or a re-pair it is not this pairing's to show.
                match pairing_store.read_pairing() {
                    Ok(Some(cur)) if cur.revision == pairing.revision && !cur.suspended => {}
                    _ => return false,
                }
                self.record_pairing(
                    server_url,
                    explain_error(&err, &server_host(server_url), &self.worker_name),
                );
                return false;
            }
        };

        // Re-check revision after receiving response so a concurrent leave/re-pair is not
        // overwritten, including one that has marked config.json but not yet written
        // pairing.json (as before the send).
        if !still_current(&pairing_store, &pairing.revision) {
            return false;
        }

        // A worker key issued after the join (the join reply had none) is saved for this
        // revision only, and only while no worker key is stored; see
        // `PairingStore::save_issued_worker_key_async`. A failed save is retried on the
        // next heartbeat, which carries the key again.
        if cred.worker.trim().is_empty() && !resp.worker_key.trim().is_empty() {
            let _ = pairing_store
                .save_issued_worker_key_async(&pairing.revision, &resp.worker_key, &cancel)
                .await;
            // The save waited for the pairing locks, and a Leave or a new pairing may
            // have landed meanwhile. The reply is then the old server's, and none of it
            // is applied. A save that failed for the still-current revision does not
            // stop the rest of the reply.
            if !still_current(&pairing_store, &pairing.revision) {
                return false;
            }
        }

        if hb_id.new_client_id.is_some()
            && resp.client_id_merged
            && let Some(identity) = client_identity.take()
        {
            confirm_client_merge(&self.app_dir, identity, &cancel).await;
        }

        let (exits, exits_known, judged) = parse_fleet_exits(&resp.fleet_exits);
        let takes = takes_commands(&resp.features);
        {
            let mut st = self.state.lock().unwrap();
            st.stalls_judged = judged;
            st.takes_commands = takes;
            st.commands_known = true;
            if exits_known {
                st.fleet_exits = exits;
                st.fleet_exits_known = true;
            }
            if let Some(earnings) = resp.earnings {
                st.fleet_earnings = Some(earnings);
                st.fleet_earnings_at = Utc::now().to_rfc3339();
            }
        }
        self.record_pairing(server_url, FailureExplanation::default());
        takes != prev_takes_commands && !command_url.is_empty()
    }

    /// Save the suspension of `revision`. `true` when it is saved, or when the pairing
    /// moved on, so `revision` can never send again anyway.
    async fn suspend_refused(
        &self,
        store: &PairingStore<'_>,
        revision: &str,
        cancel: &CancellationToken,
    ) -> bool {
        match store
            .update_pairing_async(revision, cancel, |p| {
                p.suspended = true;
                Ok(())
            })
            .await
        {
            Ok(_) | Err(PairingStoreError::Changed) => true,
            Err(_) => false,
        }
    }

    fn record_pairing(&self, server_url: &str, failure: FailureExplanation) {
        let now = Utc::now().to_rfc3339();
        let mut st = self.state.lock().unwrap();
        if st.health.status_url != server_url {
            st.health.status_url = server_url.to_owned();
            st.health.last_heartbeat.clear();
        }
        st.health.last_attempt = now.clone();
        if failure.code.is_empty() {
            st.health.last_heartbeat = now;
        }
        st.health.last_failure = failure;
    }

    /// Stop the running upstream loop and WAIT for it to exit BEFORE clearing cached
    /// `fleet_earnings` / `fleet_exits` (prevents stale figures from overwriting a new server).
    pub async fn stop_upstream(&self) {
        let mut run = self.run.lock().await;
        self.stop_upstream_locked(&mut run).await;
    }

    /// Go `stopUpstreamLocked`: the caller holds `run`. The handle leaves `run` only
    /// once its loop has exited.
    async fn stop_upstream_locked(&self, run: &mut Option<(CancellationToken, JoinHandle<()>)>) {
        if let Some((token, join)) = run.as_mut() {
            token.cancel();
            let _ = join.await;
        }
        *run = None;
        clear_server_state(&mut self.state.lock().unwrap());
    }

    /// Start (or restart) the upstream heartbeat loop for the current `config.json` (F24).
    pub async fn start_upstream(self: &Arc<Self>, interval_override: Option<Duration>) {
        let mut run = self.run.lock().await;
        self.stop_upstream_locked(&mut run).await;
        let cfg = read_config(&self.app_dir);
        let server_url = cfg.upstream_url.trim().to_owned();
        {
            self.state.lock().unwrap().link_url = server_url.clone();
        }
        if server_url.is_empty() {
            return;
        }
        let interval = interval_override.unwrap_or_else(|| {
            let mins = if cfg.upstream_interval_minutes <= 0 {
                DEFAULT_UPSTREAM_INTERVAL_MINUTES
            } else {
                cfg.upstream_interval_minutes
            };
            Duration::from_secs((mins as u64) * 60)
        });

        let token = CancellationToken::new();
        let child_token = token.clone();
        let mgr = Arc::clone(self);
        let url_owned = server_url.clone();
        let join = tokio::spawn(async move {
            let _ = mgr.send_turn(&url_owned, child_token.clone()).await;
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await; // consume immediate tick
            loop {
                tokio::select! {
                    _ = child_token.cancelled() => return,
                    _ = ticker.tick() => {
                        if read_config(&mgr.app_dir).upstream_url.trim() != url_owned {
                            // No loop runs for any address now: the next config sync
                            // starts one, even when the address came back meanwhile.
                            // What the old server said goes too, as on a stop.
                            clear_server_state(&mut mgr.state.lock().unwrap());
                            return;
                        }
                        let _ = mgr.send_turn(&url_owned, child_token.clone()).await;
                    }
                }
            }
        });
        *run = Some((token, join));
    }

    /// **F25**: One pass of config sync between the window and background helper.
    ///
    /// Re-reads `config.json` and starts/stops the upstream loop whenever `upstreamUrl`
    /// differs from the loop's active `link_url`. Returns `true` if the loop was resynced.
    pub async fn sync_config_once(self: &Arc<Self>, interval_override: Option<Duration>) -> bool {
        let want = read_config(&self.app_dir).upstream_url.trim().to_owned();
        let have = self.state.lock().unwrap().link_url.clone();
        if want != have {
            self.start_upstream(interval_override).await;
            true
        } else {
            false
        }
    }

    /// **F25**: Spawn the background config-sync loop.
    pub fn spawn_config_sync(
        self: &Arc<Self>,
        sync_interval: Duration,
        heartbeat_interval_override: Option<Duration>,
        cancel: CancellationToken,
    ) -> JoinHandle<()> {
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(sync_interval);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = ticker.tick() => {
                        let _ = mgr.sync_config_once(heartbeat_interval_override).await;
                    }
                }
            }
        })
    }
}

impl UpstreamProvider for DesktopUpstreamManager {
    fn fleet_listen_addr(&self) -> Option<String> {
        self.fleet_listen_addr.lock().unwrap().clone()
    }

    fn on_settings_saved<'a>(
        &'a self,
        outcome: &'a SaveSettingsOutcome,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Ok(());
            }
            if outcome.pairing_left {
                self.stop_upstream().await;
                self.state.lock().unwrap().link_url.clear();
            }
            Ok(())
        })
    }
}

/// Go `stopUpstreamLocked`'s reset (`upstream_client.go:281-298`), and the address the
/// loop ran for: no loop runs now, for any address, so the next config sync starts one
/// even when `upstreamUrl` is unchanged. A start sets the address it runs for.
fn clear_server_state(st: &mut UpstreamSharedState) {
    st.link_url.clear();
    st.fleet_earnings = None;
    st.fleet_earnings_at.clear();
    st.fleet_exits.clear();
    st.fleet_exits_known = false;
    st.stalls_judged = false;
    st.takes_commands = false;
    st.commands_known = false;
}

/// Whether `revision` is still this folder's live pairing: `pairing.json` names it, it
/// is not suspended, and `config.json`'s marker has not moved on to a publication in
/// progress.
fn still_current(store: &PairingStore<'_>, revision: &str) -> bool {
    matches!(
        store.read_pairing(),
        Ok(Some(cur)) if cur.revision == revision && !cur.suspended && !store.is_superseded(&cur)
    )
}

/// This folder's client identity for a heartbeat, `None` when it cannot be had.
///
/// A missing `data/.client_id` is created, and one this process has not synced yet is
/// synced, under `data/.client_id.lock`, and that lock wait observes nothing. It runs
/// off the executor here ([`bounded_client_id_job`]), so a stop of the loop is never
/// held by another process's lock. The heartbeat then reports under the worker name, as
/// it does for an unreadable identity.
async fn load_client_identity(
    app_dir: &Path,
    cancel: &CancellationToken,
) -> Option<ClientIdentity> {
    let dir = app_dir.to_path_buf();
    bounded_client_id_job(app_dir, cancel, move || {
        ClientIdentity::load_or_init(&dir, None).ok()
    })
    .await
}

/// Save the server's confirmation of this folder's client ID merge. The save holds
/// `data/.client_id.lock`, and that wait observes nothing either, so it runs with the
/// same bounds as [`load_client_identity`]. A save that did not run or did not finish
/// is retried: the next heartbeat sends the merge again until it is saved.
async fn confirm_client_merge(
    app_dir: &Path,
    mut identity: ClientIdentity,
    cancel: &CancellationToken,
) {
    let dir = app_dir.to_path_buf();
    let _ = bounded_client_id_job(app_dir, cancel, move || {
        let _ = identity.confirm_merge(&dir);
        Some(())
    })
    .await;
}

/// Folders with a client-ID job still running off the executor.
fn client_id_jobs() -> &'static Mutex<HashSet<PathBuf>> {
    static JOBS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    JOBS.get_or_init(Default::default)
}

/// A folder's claim on its one client-ID job; released when the job itself ends.
struct ClientIdJobSlot(PathBuf);

impl Drop for ClientIdJobSlot {
    fn drop(&mut self) {
        if let Ok(mut jobs) = client_id_jobs().lock() {
            jobs.remove(&self.0);
        }
    }
}

/// Run one blocking `data/.client_id.lock` job for `app_dir` off the executor. The
/// caller stops waiting on `cancel` or after [`file_lock::LOCK_WAIT`], but the job keeps
/// waiting for the lock, so at most one job per folder is outstanding: while one is,
/// another caller gets `None` at once instead of queuing a second wait behind the
/// same lock holder.
async fn bounded_client_id_job<T, F>(
    app_dir: &Path,
    cancel: &CancellationToken,
    job: F,
) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> Option<T> + Send + 'static,
{
    let slot = {
        let mut jobs = client_id_jobs().lock().ok()?;
        if !jobs.insert(app_dir.to_path_buf()) {
            return None;
        }
        ClientIdJobSlot(app_dir.to_path_buf())
    };
    let run = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        job()
    });
    tokio::select! {
        _ = cancel.cancelled() => None,
        _ = tokio::time::sleep(file_lock::LOCK_WAIT) => None,
        got = run => got.ok().flatten(),
    }
}

fn read_config(app_dir: &Path) -> DesktopConfig {
    let raw = match fs::read_to_string(app_dir.join(CONFIG_FILE)) {
        Ok(s) => s,
        Err(_) => return DesktopConfig::default(),
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    /// A client-ID job whose lock is held elsewhere keeps running after its caller
    /// gives up. Later turns then get no second job for the same folder; once the job
    /// ends, the next turn runs one again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_outstanding_client_id_job_per_folder() {
        let dir = tempfile::tempdir().unwrap();
        let started = Arc::new(AtomicUsize::new(0));
        let (release, wait) = mpsc::channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        let gave_up = CancellationToken::new();
        gave_up.cancel();
        for _ in 0..3 {
            let started = Arc::clone(&started);
            let wait = Arc::clone(&wait);
            let got = bounded_client_id_job(dir.path(), &gave_up, move || {
                started.fetch_add(1, Ordering::SeqCst);
                let _ = wait.lock().unwrap().recv();
                Some(())
            })
            .await;
            assert!(got.is_none());
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(started.load(Ordering::SeqCst), 1, "jobs piled up");

        drop(release);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let got =
                bounded_client_id_job(dir.path(), &CancellationToken::new(), || Some(7)).await;
            if got == Some(7) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the slot never freed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}
