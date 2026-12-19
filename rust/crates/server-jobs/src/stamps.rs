//! Durable SQLite `Stamps` implementation backed directly by `ServerStore`.

use std::time::Duration;

use cashpilot_scheduler::Restored;
use cashpilot_scheduler_runtime::{Failed, Stamp, Stamps};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Datelike, SecondsFormat};

const VACUUM_KEY: &str = "_last_vacuum_at";
const PRIVACY_PURGE_KEY: &str = "_last_privacy_purge_at";

#[derive(Clone)]
pub struct ServerStoreStamps {
    store: ServerStore,
}

impl ServerStoreStamps {
    pub fn new(store: ServerStore) -> Self {
        Self { store }
    }
}

fn parse_time(raw: &str) -> Option<Duration> {
    let at = DateTime::parse_from_rfc3339(raw).ok()?.to_utc();
    if at.year() > 9999 || at.timestamp_subsec_nanos() >= 1_000_000_000 {
        return None;
    }
    Some(Duration::new(
        at.timestamp().try_into().ok()?,
        at.timestamp_subsec_nanos(),
    ))
}

fn format_time(at: Duration) -> Result<String, Failed> {
    let seconds = at.as_secs().try_into().map_err(|_| Failed)?;
    let time = DateTime::from_timestamp(seconds, at.subsec_nanos())
        .filter(|time| time.year() <= 9999)
        .ok_or(Failed)?;
    let precision = if at.subsec_micros() == 0 {
        SecondsFormat::Secs
    } else {
        SecondsFormat::Micros
    };
    Ok(time.to_rfc3339_opts(precision, false))
}

impl Stamps for ServerStoreStamps {
    async fn restore(&self) -> Restored {
        let last_vacuum_at = self
            .store
            .get_config(VACUUM_KEY)
            .ok()
            .flatten()
            .and_then(|raw| parse_time(&raw));
        let last_privacy_purge_at = self
            .store
            .get_config(PRIVACY_PURGE_KEY)
            .ok()
            .flatten()
            .and_then(|raw| parse_time(&raw));
        let last_collection_attempt = self.store.get_collection_succeeded().ok().flatten();
        let has_alerts_or_earnings = self.store.with_connection(|conn| {
            let earnings: bool = conn
                .query_row("SELECT EXISTS(SELECT 1 FROM earnings)", [], |r| r.get(0))
                .unwrap_or(false);
            let alerts: bool = conn
                .query_row("SELECT EXISTS(SELECT 1 FROM alerts)", [], |r| r.get(0))
                .unwrap_or(false);
            earnings || alerts
        });
        Restored {
            last_collection_attempt,
            has_alerts_or_earnings,
            last_vacuum_at,
            last_privacy_purge_at,
        }
    }

    async fn save(&self, stamp: Stamp) -> Result<(), Failed> {
        match stamp {
            Stamp::Attempt(_) => self
                .store
                .set_collection_succeeded(false)
                .map_err(|_| Failed),
            Stamp::Success => self
                .store
                .set_collection_succeeded(true)
                .map_err(|_| Failed),
            Stamp::Vacuum(at) => {
                let value = format_time(at)?;
                self.store
                    .set_config(VACUUM_KEY, &value)
                    .map_err(|_| Failed)
            }
            Stamp::PrivacyPurge(at) => {
                let value = format_time(at)?;
                self.store
                    .set_config(PRIVACY_PURGE_KEY, &value)
                    .map_err(|_| Failed)
            }
        }
    }
}
