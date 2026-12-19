use cashpilot_notification_store::Store;
use cashpilot_notifications::DeviceMasks;
use cashpilot_scheduler::Restored;
use cashpilot_scheduler_runtime::{Failed, Stamp};
use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use rusqlite::Connection;
use std::time::Duration;
use tokio::sync::oneshot;

const VACUUM_KEY: &str = "_last_vacuum_at";
const PRIVACY_PURGE_KEY: &str = "_last_privacy_purge_at";

pub(super) fn restore(db: &mut Connection, masks: &DeviceMasks) -> Restored {
    let last_vacuum_at = db
        .query_row(
            "SELECT value FROM config WHERE key=?1",
            [VACUUM_KEY],
            |row| row.get::<_, String>(0),
        )
        .ok()
        .and_then(|raw| parse_time(&raw));
    let last_privacy_purge_at = db
        .query_row(
            "SELECT value FROM config WHERE key=?1",
            [PRIVACY_PURGE_KEY],
            |row| row.get::<_, String>(0),
        )
        .ok()
        .and_then(|raw| parse_time(&raw));
    let earnings = db
        .query_row("SELECT EXISTS(SELECT 1 FROM earnings)", [], |row| {
            row.get::<_, bool>(0)
        })
        .unwrap_or(false);
    let store = Store::new(db, masks).ok();
    let last_collection_attempt = store
        .as_ref()
        .and_then(|s| s.last_collection_attempt().ok().flatten());
    let has_alerts_or_earnings =
        earnings || store.is_some_and(|s| alert_evidence(&s, last_collection_attempt));
    Restored {
        last_collection_attempt,
        has_alerts_or_earnings,
        last_vacuum_at,
        last_privacy_purge_at,
    }
}

fn alert_evidence(store: &Store<'_>, attempt: Option<bool>) -> bool {
    // Without a status row, the viewer bell computes the legacy fallback,
    // including balance-based recovery. The clock and interval only affect
    // staleness and owner activity.
    if attempt.is_none() {
        return store
            .bell(false, DateTime::<Utc>::UNIX_EPOCH, 0, 60)
            .map_or_else(|_| eligible_history(store), |bell| bell.collected);
    }
    // A status row forces bell.collected to true independently of history.
    eligible_history(store)
}

fn eligible_history(store: &Store<'_>) -> bool {
    store.list_alerts(100).is_ok_and(|rows| {
        rows.iter().any(|row| {
            matches!(
                row.kind.as_str(),
                "collector"
                    | "payout"
                    | "flatline"
                    | "worker"
                    | "notice"
                    | "container"
                    | "missing"
                    | "account_disabled"
                    | "proxied"
                    | "docker"
                    | "stall"
            )
        })
    })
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

fn write(db: &mut Connection, masks: &DeviceMasks, stamp: Stamp) -> Result<(), Failed> {
    match stamp {
        Stamp::Attempt(_) | Stamp::Success => Store::new(db, masks)
            .and_then(|store| store.record_collection_attempt(stamp == Stamp::Success))
            .map_err(|_| Failed),
        Stamp::Vacuum(at) => {
            let value = format_time(at)?;
            db.execute(
                "INSERT INTO config (key,value,updated_at) VALUES (?1,?2,datetime('now'))
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
                [VACUUM_KEY, &value],
            ).map_err(|_| Failed)?;
            Ok(())
        }
        Stamp::PrivacyPurge(at) => {
            let value = format_time(at)?;
            db.execute(
                "INSERT INTO config (key,value,updated_at) VALUES (?1,?2,datetime('now'))
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
                [PRIVACY_PURGE_KEY, &value],
            ).map_err(|_| Failed)?;
            Ok(())
        }
    }
}

pub(super) fn save(
    db: &mut Connection,
    masks: &DeviceMasks,
    stamp: Stamp,
    reply: &oneshot::Sender<Result<(), Failed>>,
) -> Result<(), Failed> {
    // Store borrows &mut Connection, which rusqlite's Transaction cannot lend.
    // Keep the whole transaction on this thread, including rollback on timeout.
    db.execute_batch("BEGIN IMMEDIATE").map_err(|_| Failed)?;
    let result = if reply.is_closed() {
        Err(Failed)
    } else {
        write(db, masks, stamp).and_then(|()| {
            // A trigger can silently ignore an insert. That must never count
            // as a committed attempt or allow the collection to start.
            if reply.is_closed() || db.changes() != 1 {
                return Err(Failed);
            }
            db.execute_batch("COMMIT").map_err(|_| Failed)
        })
    };
    if result.is_err() && !db.is_autocommit() {
        db.execute_batch("ROLLBACK").map_err(|_| Failed)?;
    }
    result
}
