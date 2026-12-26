//! Device-link retry job (**F28**).
//!
//! Matches Go `app_device_links.go`:
//! - First retry at 6 minutes (`FIRST_RETRY`), doubling each attempt up to 4 hours (`MAX_RETRY`).
//! - Gives up at 24 hours (`GIVE_UP`) from `first_at`, marking `gave_up = true`.
//! - Forgets rows for services no longer deployed here without contacting the provider.
//! - Leaves rows whose `device_id` no longer matches saved credentials untouched.
//! - On `RegisterOutcome::Added`, deletes the pending row and records a `device_linked` event.
//! - Emits a warning notification for each `gave_up` row still running here and reported unlinked.
//! - [`DeviceLinkRetry`] runs the pass at once and then every [`DEVICE_LINK_TICK`] until it
//!   is stopped, and its stop waits for the pass in flight.

use crate::db::{self, FleetDb};
use crate::store_fleet::{
    PendingDeviceLinkRow, delete_pending_device_link, delete_pending_device_link_attempt,
    has_deployment, list_pending_device_links, record_runtime_event,
    update_pending_device_link_attempt,
};
use cashpilot_desktop_app::{BoxFuture, Notification};
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub const DEVICE_LINK_FIRST_RETRY: Duration = Duration::from_secs(6 * 60);
pub const DEVICE_LINK_MAX_RETRY: Duration = Duration::from_secs(4 * 60 * 60);
pub const DEVICE_LINK_GIVE_UP: Duration = Duration::from_secs(24 * 60 * 60);
pub const DEVICE_LINK_TICK: Duration = Duration::from_secs(3 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterOutcome {
    Added,
    RetryLater,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceLinkSpec {
    pub slug: String,
    pub service_name: String,
    pub id_env: String,
    pub url_template: String,
    pub steps: String,
}

/// Narrow seam for provider device registration (supplied by collectors / B19d in production).
pub trait DeviceLinkRegistrar: Send + Sync {
    fn register_device<'a>(
        &'a self,
        slug: &'a str,
        creds: &'a BTreeMap<String, String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, RegisterOutcome>;

    fn unlinked_devices(&self, slug: &str) -> Vec<String>;
}

/// Callback invoked to query unlinked devices for a slug from shared collector state.
pub type UnlinkedDevicesFn = Arc<dyn Fn(&str) -> Vec<String> + Send + Sync>;

/// Update the current device and its last confirmed linkage state: `(slug, device, credentials
/// of the registration, linked)`.
pub type DeviceStateUpdateFn =
    Arc<dyn Fn(&str, &str, &BTreeMap<String, String>, Option<bool>) + Send + Sync>;

/// Register a ProxyRack device and track its linkage for the desktop.
pub struct LiveDeviceLinkRegistrar {
    client: cashpilot_collectors_live::HttpClient,
    overrides: cashpilot_collectors_live::EndpointOverrides,
    unlinked: Option<UnlinkedDevicesFn>,
    on_state: Option<DeviceStateUpdateFn>,
}

impl Default for LiveDeviceLinkRegistrar {
    fn default() -> Self {
        Self::new(
            cashpilot_collectors_live::HttpClient::default(),
            cashpilot_collectors_live::EndpointOverrides::new(),
        )
    }
}

impl LiveDeviceLinkRegistrar {
    pub fn new(
        client: cashpilot_collectors_live::HttpClient,
        overrides: cashpilot_collectors_live::EndpointOverrides,
    ) -> Self {
        Self {
            client: client.desktop_reads(),
            overrides,
            unlinked: None,
            on_state: None,
        }
    }

    pub fn with_unlinked_fn(mut self, f: UnlinkedDevicesFn) -> Self {
        self.unlinked = Some(f);
        self
    }

    pub fn with_state_update_fn(mut self, f: DeviceStateUpdateFn) -> Self {
        self.on_state = Some(f);
        self
    }
}

fn first_cred(creds: &BTreeMap<String, String>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(v) = creds.get(*key) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    String::new()
}

impl DeviceLinkRegistrar for LiveDeviceLinkRegistrar {
    fn register_device<'a>(
        &'a self,
        slug: &'a str,
        creds: &'a BTreeMap<String, String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, RegisterOutcome> {
        Box::pin(async move {
            if slug != "proxyrack" {
                return RegisterOutcome::Failed;
            }
            let api_key = first_cred(creds, &["API_KEY", "PROXYRACK_API_KEY", "api_key"]);
            let uuid = creds.get("UUID").map(|s| s.trim()).unwrap_or("");
            if api_key.is_empty() || uuid.is_empty() {
                return RegisterOutcome::Failed;
            }
            let raw_name = creds.get("DEVICE_NAME").map(|s| s.trim()).unwrap_or("");
            let name = if raw_name.is_empty() || raw_name.contains("${") {
                let prefix: String = uuid.chars().take(8).collect();
                format!("cashpilot-{prefix}")
            } else {
                raw_name.to_owned()
            };
            if let Some(cb) = &self.on_state {
                cb("proxyrack", uuid, creds, None);
            }
            let request = cashpilot_collectors_live::providers::proxyrack::register_device(
                &api_key,
                uuid,
                &name,
                &self.client,
                &self.overrides,
            );
            let Some(outcome) = cancel.run_until_cancelled(request).await else {
                return RegisterOutcome::RetryLater;
            };
            match outcome {
                cashpilot_collectors_live::providers::proxyrack::DeviceRegisterOutcome::Registered => {
                    if let Some(cb) = &self.on_state {
                        cb("proxyrack", uuid, creds, Some(true));
                    }
                    RegisterOutcome::Added
                }
                cashpilot_collectors_live::DeviceRegisterOutcome::RetryLater=>RegisterOutcome::RetryLater,
                cashpilot_collectors_live::DeviceRegisterOutcome::Failed=>RegisterOutcome::Failed,
            }
        })
    }

    fn unlinked_devices(&self, slug: &str) -> Vec<String> {
        self.unlinked.as_ref().map(|f| f(slug)).unwrap_or_default()
    }
}

/// Compute the next backoff delay for `attempts` (1-based after increment, matching Go
/// `min(deviceLinkFirstRetry << attempts, deviceLinkMaxRetry)`).
pub fn next_retry_wait(attempts: i64) -> Duration {
    if attempts < 0 {
        return DEVICE_LINK_FIRST_RETRY;
    }
    if attempts >= 16 {
        return DEVICE_LINK_MAX_RETRY;
    }
    let shifted = DEVICE_LINK_FIRST_RETRY
        .as_secs()
        .saturating_mul(1u64 << (attempts as u32));
    Duration::from_secs(shifted.min(DEVICE_LINK_MAX_RETRY.as_secs()))
}

/// Go gives each provider call of a retry pass this long (app_device_links.go:120).
pub const DEVICE_LINK_CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// Reads the saved credentials of one service, see [`retry_device_links_once`].
pub type DeviceLinkCredentialsFn =
    dyn Fn(&Connection, &str) -> Option<BTreeMap<String, String>> + Send + Sync;

/// Run one retry pass over `pending_device_links` at Unix timestamp `now_unix` (F28, Go
/// `retryDeviceLinks`, app_device_links.go:93-145).
///
/// The store is never held across the provider call, so a pass can run on the retry loop's
/// own task ([`DeviceLinkRetry`]). Each provider call gets
/// [`DEVICE_LINK_CALL_TIMEOUT`]; a call that runs out counts as a refusal to retry.
///
/// `credentials` reads the saved credentials of one service on the given connection, or
/// `None` when there are none or they cannot be read. It runs before each provider call
/// and again when the answer is written, so an answer for a replaced login changes nothing.
pub async fn retry_device_links_once(
    db: &(impl FleetDb + ?Sized),
    specs: &BTreeMap<String, DeviceLinkSpec>,
    credentials: &DeviceLinkCredentialsFn,
    registrar: &dyn DeviceLinkRegistrar,
    now_unix: i64,
    cancel: CancellationToken,
) -> Result<Vec<String>, String> {
    let rows = db::read(db, list_pending_device_links)?;
    let mut linked = Vec::new();

    for row in rows {
        if cancel.is_cancelled() {
            break;
        }
        let Some(spec) = specs.get(&row.slug) else {
            continue;
        };
        if !db::read(db, |c| has_deployment(c, &row.slug))? {
            db::write(db, |c| {
                if has_deployment(c, &row.slug)? {
                    return Ok(());
                }
                delete_pending_device_link(c, &row.slug, &row.device_id)
            })?;
            continue;
        }
        let creds = db::read(db, |c| Ok(credentials(c, &row.slug)))?;
        let Some(creds) = creds else {
            continue;
        };
        let current_id = creds.get(&spec.id_env).map(|s| s.trim()).unwrap_or("");
        if current_id != row.device_id || row.gave_up || row.next_at > now_unix {
            continue;
        }

        let call = cancel.child_token();
        let outcome = tokio::time::timeout(
            DEVICE_LINK_CALL_TIMEOUT,
            registrar.register_device(&row.slug, &creds, call.clone()),
        )
        .await
        .unwrap_or(RegisterOutcome::RetryLater);
        call.cancel();
        // A stop during the call is no answer from the provider: the attempt is not
        // counted, and the next pass asks again.
        if cancel.is_cancelled() {
            break;
        }
        // One write step, so no login can be saved between the check and the update.
        let added = db::write(db, |c| {
            // The answer came for the login that asked. After a change the row stays due, and
            // the next pass asks again with the new login.
            if credentials(c, &row.slug).as_ref() != Some(&creds) {
                return Ok(false);
            }
            // The provider result belongs to the attempt that started the call: a redeploy
            // that reset this row meanwhile keeps its own row and schedule.
            // Failed also covers temporary outages. Only a confirmed addition ends retries
            // early.
            if outcome == RegisterOutcome::Added {
                if !delete_pending_device_link_attempt(c, &row)? {
                    return Ok(false);
                }
                record_runtime_event(
                    c,
                    &row.slug,
                    "device_linked",
                    &format!("{} added to the account", row.device_id),
                )?;
                return Ok(true);
            }
            let attempts = row.attempts + 1;
            let gave_up =
                now_unix.saturating_sub(row.first_at) >= DEVICE_LINK_GIVE_UP.as_secs() as i64;
            let next_at = if gave_up {
                row.next_at
            } else {
                now_unix.saturating_add(next_retry_wait(attempts).as_secs() as i64)
            };
            update_pending_device_link_attempt(c, &row, attempts, next_at, gave_up)?;
            Ok(false)
        })?;
        if added {
            linked.push(format!("{}:{}", row.slug, row.device_id));
        }
    }

    Ok(linked)
}

/// One retry pass of the loop, at Unix time `now_unix`, that stops early once `cancel`
/// fires. The shell builds it over [`retry_device_links_once`] with the store, the
/// catalog's device links, the saved credentials and the collectors' registrar of the
/// moment, as Go `retryDeviceLinks` reads them on each pass.
pub type DeviceLinkPassFn = dyn Fn(i64, CancellationToken) -> BoxFuture<'static, ()> + Send + Sync;

/// The device-link retry loop (Go `startDeviceLinkRetry` and `stopDeviceLinkRetry`,
/// app_device_links.go:149-182).
pub struct DeviceLinkRetry {
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

impl DeviceLinkRetry {
    /// Run `pass` at once, then on every `tick` ([`DEVICE_LINK_TICK`] in the app), until
    /// `parent` ends or [`DeviceLinkRetry::stop`]. A pass that runs past a tick is
    /// followed by one pass at once and the rest of the missed ticks are dropped, as Go's
    /// `time.Ticker` drops them.
    pub fn start(parent: &CancellationToken, tick: Duration, pass: Arc<DeviceLinkPassFn>) -> Self {
        let cancel = parent.child_token();
        let loop_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + tick, tick);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                pass(chrono::Utc::now().timestamp(), loop_cancel.clone()).await;
                tokio::select! {
                    _ = loop_cancel.cancelled() => return,
                    _ = ticker.tick() => {}
                }
            }
        });
        Self { cancel, task }
    }

    /// The loop, for who waits until it ends with `parent`.
    pub fn into_task(self) -> JoinHandle<()> {
        self.task
    }

    /// Stop the loop and wait for it, so the app never closes the store under a retry
    /// being written (Go `stopDeviceLinkRetry`).
    pub async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

/// Build warning notifications for gave-up device links still running and unlinked.
pub fn gave_up_notifications(
    conn: &Connection,
    specs: &BTreeMap<String, DeviceLinkSpec>,
    credentials: &BTreeMap<String, BTreeMap<String, String>>,
    registrar: &dyn DeviceLinkRegistrar,
) -> Result<Vec<Notification>, String> {
    let rows = list_pending_device_links(conn)?;
    let mut out = Vec::new();
    for row in rows {
        if !row.gave_up {
            continue;
        }
        let Some(spec) = specs.get(&row.slug) else {
            continue;
        };
        if !has_deployment(conn, &row.slug)? {
            continue;
        }
        let current_id = credentials
            .get(&row.slug)
            .and_then(|c| c.get(&spec.id_env))
            .map(|s| s.trim())
            .unwrap_or("");
        if current_id != row.device_id {
            continue;
        }
        let unlinked = registrar.unlinked_devices(&row.slug);
        if !unlinked.iter().any(|id| id == &row.device_id) {
            continue;
        }
        let url = spec
            .url_template
            .replace(&format!("${{{}}}", spec.id_env), &row.device_id);
        out.push(Notification {
            level: "warning".to_owned(),
            title: format!("{}: device not linked", spec.service_name),
            message: format!(
                "{} device {} could not be linked automatically after 24 hours. {} {}",
                spec.service_name,
                row.device_id,
                spec.steps.trim(),
                url
            )
            .trim()
            .to_owned(),
            runtime: false,
            reminder: None,
            dynamic: None,
        });
    }
    Ok(out)
}

/// Drop pending device links for `slug` other than `keep_device_id` (e.g. after redeploy).
pub fn drop_other_device_links(
    conn: &Connection,
    slug: &str,
    keep_device_id: &str,
) -> Result<(), String> {
    for row in list_pending_device_links(conn)? {
        if row.slug == slug && row.device_id != keep_device_id {
            delete_pending_device_link(conn, &row.slug, &row.device_id)?;
        }
    }
    Ok(())
}

/// Helper to create an initial pending device link row at `now_unix`.
pub fn new_pending_device_link(slug: &str, device_id: &str, now_unix: i64) -> PendingDeviceLinkRow {
    PendingDeviceLinkRow {
        slug: slug.to_owned(),
        device_id: device_id.to_owned(),
        attempts: 0,
        first_at: now_unix,
        next_at: now_unix + DEVICE_LINK_FIRST_RETRY.as_secs() as i64,
        gave_up: false,
    }
}
