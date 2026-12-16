//! Device-link retry job (**F28**).
//!
//! Matches Go `app_device_links.go`:
//! - First retry at 6 minutes (`FIRST_RETRY`), doubling each attempt up to 4 hours (`MAX_RETRY`).
//! - Gives up at 24 hours (`GIVE_UP`) from `first_at`, marking `gave_up = true`.
//! - Forgets rows for services no longer deployed here without contacting the provider.
//! - Leaves rows whose `device_id` no longer matches saved credentials untouched.
//! - On `RegisterOutcome::Added`, deletes the pending row and records a `device_linked` event.
//! - Emits a warning notification for each `gave_up` row still running here and reported unlinked.

use crate::store_fleet::{
    PendingDeviceLinkRow, delete_pending_device_link, has_deployment, list_pending_device_links,
    record_runtime_event, update_pending_device_link,
};
use cashpilot_desktop_app::{BoxFuture, Notification};
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const DEVICE_LINK_FIRST_RETRY: Duration = Duration::from_secs(6 * 60);
pub const DEVICE_LINK_MAX_RETRY: Duration = Duration::from_secs(4 * 60 * 60);
pub const DEVICE_LINK_GIVE_UP: Duration = Duration::from_secs(24 * 60 * 60);
pub const DEVICE_LINK_TICK: Duration = Duration::from_secs(3 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterOutcome {
    Added,
    RetryLater,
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

/// Run one retry pass over `pending_device_links` at Unix timestamp `now_unix` (F28).
pub async fn retry_device_links_once(
    conn: &Connection,
    specs: &BTreeMap<String, DeviceLinkSpec>,
    credentials: &BTreeMap<String, BTreeMap<String, String>>,
    registrar: &dyn DeviceLinkRegistrar,
    now_unix: i64,
    cancel: CancellationToken,
) -> Result<Vec<String>, String> {
    let rows = list_pending_device_links(conn)?;
    let mut linked = Vec::new();

    for row in rows {
        if cancel.is_cancelled() {
            break;
        }
        let Some(spec) = specs.get(&row.slug) else {
            continue;
        };
        if !has_deployment(conn, &row.slug)? {
            delete_pending_device_link(conn, &row.slug, &row.device_id)?;
            continue;
        }
        let Some(creds) = credentials.get(&row.slug) else {
            continue;
        };
        let current_id = creds.get(&spec.id_env).map(|s| s.trim()).unwrap_or("");
        if current_id != row.device_id || row.gave_up || row.next_at > now_unix {
            continue;
        }

        let outcome = registrar
            .register_device(&row.slug, creds, cancel.clone())
            .await;
        if outcome == RegisterOutcome::Added {
            delete_pending_device_link(conn, &row.slug, &row.device_id)?;
            record_runtime_event(
                conn,
                &row.slug,
                "device_linked",
                &format!("{} added to the account", row.device_id),
            )?;
            linked.push(format!("{}:{}", row.slug, row.device_id));
            continue;
        }

        let attempts = row.attempts + 1;
        if now_unix.saturating_sub(row.first_at) >= DEVICE_LINK_GIVE_UP.as_secs() as i64 {
            update_pending_device_link(
                conn,
                &row.slug,
                &row.device_id,
                attempts,
                row.next_at,
                true,
            )?;
            continue;
        }
        let wait = next_retry_wait(attempts);
        let next_at = now_unix.saturating_add(wait.as_secs() as i64);
        update_pending_device_link(conn, &row.slug, &row.device_id, attempts, next_at, false)?;
    }

    Ok(linked)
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
