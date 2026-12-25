//! Job: `RetryDeviceLinks` — retry pending provider device registrations with
//! exponential backoff, delete rows for devices no longer deployed, record
//! `device_linked` health events on success, and give up after 24 hours with a
//! masked `notice` alert in the user's language.
//!
//! Port of `app/main.py:_retry_device_links` (`:2330-2378`),
//! `_device_still_deployed` (`:2309-2326`), and `_try_register` (`:2266-2283`).

use std::collections::BTreeSet;
use std::time::Duration;

use cashpilot_collectors_live::{DeviceRegisterOutcome, providers::proxyrack};
use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_notifications::mask_device_id;
use cashpilot_scheduler::Outcome;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use shake::{ExtendableOutput, Shake256, Update, XofReader};

use crate::ServerJobs;
use crate::notify::{background_locale, device_masks, spawn_push_alert, translate};
use crate::startup::parse_timestamp;

/// First retry delay (`app/main.py:DEVICE_LINK_FIRST_RETRY = timedelta(minutes=6)`).
pub const DEVICE_LINK_FIRST_RETRY_SECS: i64 = 6 * 60;
/// Maximum backoff cap (`DEVICE_LINK_MAX_RETRY = timedelta(hours=4)`).
pub const DEVICE_LINK_MAX_RETRY_SECS: i64 = 4 * 3600;
/// Give-up window (`DEVICE_LINK_GIVE_UP = timedelta(hours=24)`).
pub const DEVICE_LINK_GIVE_UP_SECS: i64 = 24 * 3600;
/// Per-registration HTTP timeout (`main.py:2277`, 20 seconds).
const REGISTER_TIMEOUT: Duration = Duration::from_secs(20);
/// Cap response body size from provider registration endpoints.
const REGISTER_MAX_BODY: usize = 256 * 1024;

pub(crate) fn db_time(when: DateTime<Utc>) -> String {
    when.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Port of `app/proxies.py:copy_device_id` (`derive_device_id(original, f"p{proxy_id}")`).
pub fn copy_device_id(device_id: &str, proxy_id: i64) -> Option<String> {
    if device_id.is_empty() {
        return None;
    }
    let all_lower = device_id
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let all_upper = device_id
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b));
    if !all_lower && !all_upper {
        return None;
    }
    let seed = format!("{device_id}-p{proxy_id}");
    let mut hasher = Shake256::default();
    hasher.update(seed.as_bytes());
    let mut reader = hasher.finalize_xof();
    let byte_len = device_id.len().div_ceil(2);
    let mut buf = vec![0u8; byte_len];
    reader.read(&mut buf);
    let mut hex = String::with_capacity(byte_len * 2);
    for b in buf {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex.truncate(device_id.len());
    if device_id.chars().any(|c| c.is_ascii_uppercase()) {
        hex.make_ascii_uppercase();
    }
    Some(hex)
}

pub(crate) fn device_still_deployed(
    jobs: &ServerJobs,
    slug: &str,
    device_id: &str,
) -> Result<bool, String> {
    let Some(svc) = jobs.catalog.get(slug) else {
        return Ok(false);
    };
    if svc.is_discontinued() {
        return Ok(false);
    }
    let Some(id_env) = svc
        .data()
        .get("device_link")
        .and_then(|v| v.get("id_env"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };
    let blobs: Vec<String> = jobs
        .store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT spec_encrypted FROM deployment_specs
                 WHERE slug = ?1 AND worker_id IN (SELECT id FROM workers)",
            )?;
            let rows = stmt.query_map([slug], |row| row.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok::<_, rusqlite::Error>(out)
        })
        .map_err(|e| e.to_string())?;
    let mut deployed = BTreeSet::new();
    let mut had_unreadable = false;
    for blob in blobs {
        let Some(parsed) = jobs.store.decode_spec(&blob) else {
            had_unreadable = true;
            continue;
        };
        if let Some(env) = parsed.get("env").and_then(Value::as_object)
            && let Some(val) = env.get(id_env)
        {
            let text = match val {
                Value::String(s) => s.trim().to_owned(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            if !text.is_empty() {
                deployed.insert(text);
            }
        }
    }
    if deployed.contains(device_id) {
        return Ok(true);
    }
    let copies = jobs
        .store
        .list_proxied_copies()
        .map_err(|e| e.to_string())?;
    for copy in copies {
        if copy.slug != slug || copy.removing_since.is_some() {
            continue;
        }
        for original in &deployed {
            if copy_device_id(original, copy.proxy_id).as_deref() == Some(device_id) {
                return Ok(true);
            }
        }
    }
    if had_unreadable {
        return Err(format!("unreadable deployment spec for {slug}"));
    }
    Ok(false)
}

/// Port of `app/main.py:_try_register` (`:2266-2283`).
async fn try_register(
    jobs: &ServerJobs,
    slug: &str,
    device_id: &str,
    name: &str,
) -> DeviceRegisterOutcome {
    let store = jobs.store.clone();
    let Ok(Ok(config)) = tokio::task::spawn_blocking(move || store.get_all_config()).await else {
        return DeviceRegisterOutcome::Failed;
    };
    match slug {
        "proxyrack" => {
            let api_key = config
                .get("proxyrack_api_key")
                .map(|s| s.trim())
                .unwrap_or_default();
            if api_key.is_empty() {
                return DeviceRegisterOutcome::Failed;
            }
            let client = jobs
                .client
                .clone()
                .with_timeout(REGISTER_TIMEOUT)
                .with_max_body(REGISTER_MAX_BODY);
            tokio::time::timeout(
                REGISTER_TIMEOUT,
                proxyrack::register_device(api_key, device_id, name, &client, &jobs.overrides),
            )
            .await
            .unwrap_or(DeviceRegisterOutcome::Failed)
        }
        _ => DeviceRegisterOutcome::Failed,
    }
}

fn give_up_notice_texts(
    jobs: &ServerJobs,
    locale: &str,
    slug: &str,
    device_id: &str,
) -> (String, String) {
    let svc_name = jobs
        .catalog
        .get(slug)
        .and_then(|s| s.data().get("name").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .unwrap_or(slug)
        .to_owned();
    let masked = mask_device_id(device_id);
    let base_msg = translate(
        locale,
        "alert.device.gave_up",
        &[("name", json!(svc_name)), ("device", json!(masked))],
    );
    let in_bell = translate(locale, "alert.device.in_bell", &[]);
    let message = if in_bell.is_empty() || in_bell == "alert.device.in_bell" {
        base_msg
    } else {
        format!("{base_msg} {in_bell}")
    };
    let title = translate(locale, "alert.title.device", &[("name", json!(svc_name))]);
    (title, message)
}

pub async fn run_retry_device_links(jobs: &ServerJobs) -> Outcome {
    run_retry_device_links_at(jobs, Utc::now()).await
}

/// Deterministic entry point for tests.
pub async fn run_retry_device_links_at(jobs: &ServerJobs, now: DateTime<Utc>) -> Outcome {
    let now_str = db_time(now);
    let rows = {
        let store = jobs.store.clone();
        let now_s = now_str.clone();
        tokio::task::spawn_blocking(move || store.list_due_device_links(&now_s))
            .await
            .ok()
            .and_then(Result::ok)
    };
    let Some(rows) = rows else {
        return Outcome::Failed;
    };
    let locale = background_locale(jobs);
    let mut had_error = false;

    for row in rows {
        if row.gave_up || row.next_at > now_str {
            continue;
        }
        let still_deployed = {
            let jobs_c = jobs.clone();
            let slug = row.slug.clone();
            let device_id = row.device_id.clone();
            tokio::task::spawn_blocking(move || device_still_deployed(&jobs_c, &slug, &device_id))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r)
        };
        let skip_register = match still_deployed {
            Ok(true) => false,
            Ok(false) => {
                let store = jobs.store.clone();
                let slug = row.slug.clone();
                let device_id = row.device_id.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    store.delete_pending_device_link(&slug, &device_id)
                })
                .await;
                continue;
            }
            Err(err) => {
                // Failed DB read or unreadable deployment spec must never count as
                // "no longer deployed"; keep the pending row before 24 h, report the
                // error, and still apply the 24 h give-up so it never retries forever.
                eprintln!(
                    "RetryDeviceLinks could not verify deployment for {}: {err}",
                    row.slug
                );
                had_error = true;
                let first = parse_timestamp(Some(&row.first_at)).unwrap_or(now);
                if (now - first).num_seconds() < DEVICE_LINK_GIVE_UP_SECS {
                    continue;
                }
                true
            }
        };

        if !skip_register {
            let outcome = try_register(jobs, &row.slug, &row.device_id, &row.name).await;
            if outcome == DeviceRegisterOutcome::Registered {
                let store = jobs.store.clone();
                let slug = row.slug.clone();
                let device_id = row.device_id.clone();
                let detail = format!("{} added to the account", row.device_id);
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = store.delete_pending_device_link(&slug, &device_id);
                    let _ = store.record_health_event(&slug, "device_linked", &detail, None, None);
                })
                .await;
                continue;
            }
        }

        let attempts = row.attempts + 1;
        let first = parse_timestamp(Some(&row.first_at)).unwrap_or(now);
        if (now - first).num_seconds() >= DEVICE_LINK_GIVE_UP_SECS {
            let (title, message) = give_up_notice_texts(jobs, &locale, &row.slug, &row.device_id);
            let recorded: Result<Option<i64>, String> = {
                let store = jobs.store.clone();
                let catalog = jobs.catalog.clone();
                let slug = row.slug.clone();
                let msg = message.clone();
                tokio::task::spawn_blocking(move || {
                    let masks = device_masks(&catalog, None);
                    store
                        .with_connection_mut(|conn| {
                            let mut ns = NotificationStore::new(conn, &masks)?;
                            ns.record_alert(&StoreAlert::new("notice", &slug, &msg), now)
                        })
                        .map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r)
            };
            let alert_id = match recorded {
                Ok(id) => id,
                Err(err) => {
                    // Never mark gave_up=true when recording the notice fails, so recovery retries.
                    eprintln!(
                        "RetryDeviceLinks could not record give-up notice for {}: {err}",
                        row.slug
                    );
                    had_error = true;
                    continue;
                }
            };
            let persisted = {
                let store = jobs.store.clone();
                let slug = row.slug.clone();
                let device_id = row.device_id.clone();
                let next_at = row.next_at.clone();
                tokio::task::spawn_blocking(move || {
                    store.update_pending_device_link(&slug, &device_id, attempts, &next_at, true)
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()))
            };
            if let Err(err) = persisted {
                // The notice is stored, so it still goes out once; the next run gives up again.
                eprintln!(
                    "RetryDeviceLinks could not persist give-up state for {}: {err}",
                    row.slug
                );
                had_error = true;
            }
            if let Some(alert_id) = alert_id {
                spawn_push_alert(
                    jobs, "notice", &row.slug, &title, &message, alert_id, None, now,
                );
            }
            continue;
        }

        let shift = u32::try_from(attempts.clamp(0, 30)).unwrap_or(30);
        let factor = 1i64.checked_shl(shift).unwrap_or(i64::MAX);
        let wait_secs = DEVICE_LINK_FIRST_RETRY_SECS
            .saturating_mul(factor)
            .min(DEVICE_LINK_MAX_RETRY_SECS);
        let next_at = db_time(now + ChronoDuration::seconds(wait_secs));
        let store = jobs.store.clone();
        let slug = row.slug.clone();
        let device_id = row.device_id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            store.update_pending_device_link(&slug, &device_id, attempts, &next_at, false)
        })
        .await;
    }

    if had_error {
        jobs.mark_job_error_logged(cashpilot_scheduler::Job::RetryDeviceLinks);
        Outcome::Failed
    } else {
        Outcome::Success
    }
}
