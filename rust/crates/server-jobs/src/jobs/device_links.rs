//! Job 2: `retry_device_links` — retries due ProxyRack device registrations with backoff
//! (`app/main.py:3915`).

use cashpilot_collectors_live::DeviceRegisterOutcome;
use cashpilot_collectors_live::providers::proxyrack::register_device;
use cashpilot_scheduler::Outcome;
use chrono::{Duration, Utc};
use rusqlite::params;

use crate::ServerJobs;

pub async fn run_retry_device_links(jobs: &ServerJobs) -> Outcome {
    let now = Utc::now();
    let now_iso = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let Ok(due) = jobs.store.list_due_device_links(&now_iso) else {
        return Outcome::Failed;
    };
    if due.is_empty() {
        return Outcome::Success;
    }
    let Ok(config) = jobs.store.get_all_config() else {
        return Outcome::Failed;
    };

    for link in due {
        if link.slug != "proxyrack" {
            continue;
        }
        let Some(api_key) = config
            .get("proxyrack_api_key")
            .filter(|s| !s.trim().is_empty())
        else {
            continue;
        };
        let outcome = register_device(
            api_key,
            &link.device_id,
            &link.name,
            &jobs.client,
            &jobs.overrides,
        )
        .await;
        match outcome {
            DeviceRegisterOutcome::Registered => {
                jobs.store.with_connection(|conn| {
                    let _ = conn.execute(
                        "DELETE FROM pending_device_links WHERE slug = ?1 AND device_id = ?2",
                        params![link.slug, link.device_id],
                    );
                });
            }
            DeviceRegisterOutcome::RetryLater | DeviceRegisterOutcome::Failed => {
                let attempts = link.attempts + 1;
                let gave_up = attempts >= 24;
                let next_at = (now + Duration::minutes((attempts * 5).min(60)))
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string();
                jobs.store.with_connection(|conn| {
                    let _ = conn.execute(
                        "UPDATE pending_device_links
                         SET attempts = ?1, next_at = ?2, gave_up = ?3
                         WHERE slug = ?4 AND device_id = ?5",
                        params![
                            attempts,
                            next_at,
                            i32::from(gave_up),
                            link.slug,
                            link.device_id
                        ],
                    );
                });
            }
        }
    }
    Outcome::Success
}
