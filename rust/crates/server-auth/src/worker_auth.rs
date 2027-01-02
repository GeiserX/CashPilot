//! Real store-backed authentication for worker/fleet endpoints (8080 and 8443 TLS).
use std::{
    collections::BTreeSet,
    sync::{Mutex, PoisonError},
};

use cashpilot_config::secrets::Secret;
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, NaiveDateTime, Utc};
use ring::digest::{SHA256, digest};
use rusqlite::OptionalExtension;

use crate::bearer::{ct_eq_secret, latin1, parse_bearer};

/// Parse a UTC timestamp stored by either 3.x SQLite (`YYYY-MM-DD HH:MM:SS`)
/// or RFC 3339 / ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`). Never compares raw strings.
pub fn parse_utc_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(trimmed)
        .map(|dt| dt.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S")
                .map(|ndt| ndt.and_utc())
                .ok()
        })
        .or_else(|| {
            NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S%.f")
                .map(|ndt| ndt.and_utc())
                .ok()
        })
        .or_else(|| {
            NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S")
                .map(|ndt| ndt.and_utc())
                .ok()
        })
        .or_else(|| {
            NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%.f")
                .map(|ndt| ndt.and_utc())
                .ok()
        })
}

/// Authenticated worker credential provenance. Never inferred from the request body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerPrincipal {
    /// Authenticated with a specific worker row's per-worker key (`workers.api_key_enc`).
    OwnKey {
        worker_row_id: i64,
        client_id: String,
    },
    /// Authenticated with the shared fleet bootstrap key (`CASHPILOT_API_KEY` / `.fleet_key`).
    SharedFleetKey,
    /// Authenticated with an unrevoked enrollment token (`enrollment_tokens`).
    /// First claim and lost-reply reissue are atomically decided inside `BEGIN IMMEDIATE`.
    EnrollmentToken {
        token_id: i64,
        token_hash: String,
        upgrade_mode: String,
    },
}

/// Whether the last heartbeat of this worker said that it is a Desktop.
fn is_desktop(conn: &rusqlite::Connection, worker_row_id: i64) -> bool {
    conn.query_row(
        "SELECT system_info FROM workers WHERE id = ?1",
        [worker_row_id],
        |row| row.get::<_, String>(0),
    )
    .ok()
    .and_then(|info| serde_json::from_str::<serde_json::Value>(&info).ok())
    .is_some_and(|info| info["device_type"] == "desktop")
}

/// The log line for a worker whose stored key does not decrypt, or `None` when its key
/// reads or the line was already written. A key that reads again arms the line again.
fn unreadable_key_line(
    client_id: &str,
    readable: bool,
    desktop: impl FnOnce() -> bool,
) -> Option<String> {
    static REPORTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let mut reported = REPORTED.lock().unwrap_or_else(PoisonError::into_inner);
    if readable {
        reported.remove(client_id);
        return None;
    }
    reported.insert(client_id.to_owned()).then(|| {
        // A Desktop pauses its pairing at the first 401, and only a new join ends the pause.
        let advice = if desktop() {
            "This one is a CashPilot Club Desktop: it stops reporting at its first 401 and does \
             not start again on its own, not even with the original key. Remove it on the fleet \
             page, choose Switch to Run everything here in its Settings, and join it again."
        } else {
            "Until then this worker gets 401 for about 10 heartbeats, then it discards its key \
             and enrolls again on its own. To fix it now, delete /data/.worker_key on that host \
             and restart its container. If a one-time token enrolled it, that does not work: \
             remove it on the fleet page and add it again with a new token."
        };
        format!(
            "ERROR: The stored key of worker {client_id:?} cannot be decrypted. The \
             credential-encryption key (CASHPILOT_ENCRYPTION_KEY / /data/.fernet_key) is not the \
             one it was encrypted with. This is NOT CASHPILOT_SECRET_KEY, which only signs \
             sessions. Restore the original key to recover every stored credential. {advice}"
        )
    })
}

/// Authenticate a worker request's `Authorization: Bearer <token>` against:
/// 1. Per-worker encrypted keys in `workers.api_key_enc` (decrypted via `store.fernet()`),
/// 2. The shared fleet key,
/// 3. Active unrevoked, unused, unexpired `enrollment_tokens` (by SHA-256 hex digest).
///
/// `Ok(None)` means no credential matched. A database read that failed is an `Err`: a worker
/// drops its key when it is told the key is unknown, so the two must stay apart. One stored
/// key that cannot be read does not stop the other workers; it is an `Err` only when nothing
/// else matched.
pub fn authenticate_worker_headers(
    headers: &axum::http::HeaderMap,
    store: &ServerStore,
    fleet_key: Option<&Secret>,
) -> rusqlite::Result<Option<WorkerPrincipal>> {
    let mut iter = headers.get_all(axum::http::header::AUTHORIZATION).iter();
    let (Some(first), None) = (iter.next(), iter.next()) else {
        return Ok(None);
    };
    let raw = latin1(first.as_bytes());
    let Some(token) = parse_bearer(&raw) else {
        return Ok(None);
    };

    // 1. Check per-worker keys stored in `workers.api_key_enc`
    let fernet = store.fernet();
    let mut unreadable = None;
    let own_match = store.with_connection(|conn| -> rusqlite::Result<_> {
        let mut stmt = conn
            .prepare(
                "SELECT id, client_id, api_key_enc FROM workers WHERE api_key_enc IS NOT NULL AND api_key_enc != ''",
            )?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
        for row in rows {
            let (id, client_id, enc) = match row {
                Ok(row) => row,
                Err(e) => {
                    unreadable = Some(e);
                    continue;
                }
            };
            let decrypted = fernet.decrypt_value(&enc).ok();
            if let Some(line) =
                unreadable_key_line(&client_id, decrypted.is_some(), || is_desktop(conn, id))
            {
                eprintln!("{line}");
            }
            if let Some(plain) = decrypted
                && ct_eq_secret(token, &plain)
            {
                return Ok(Some(WorkerPrincipal::OwnKey {
                    worker_row_id: id,
                    client_id,
                }));
            }
        }
        Ok(None)
    })?;
    if own_match.is_some() {
        return Ok(own_match);
    }

    // 2. Check shared fleet key
    if let Some(fk) = fleet_key
        && ct_eq_secret(token, fk.expose())
    {
        return Ok(Some(WorkerPrincipal::SharedFleetKey));
    }

    // 3. Check unrevoked enrollment tokens by SHA-256 hex digest.
    // Parse expires_at as UTC DateTime (supports both 3.x `YYYY-MM-DD HH:MM:SS` and RFC 3339);
    // never compare timestamp strings. Used tokens are forwarded to atomic `claim_enrollment_token`
    // so lost-reply reissue for the same client_id inside the confirm window works even after
    // the token's 1-hour TTL, while any other reuse fails closed with 401.
    let token_hash = hex::encode(digest(&SHA256, token.as_bytes()).as_ref());
    let enrolling = store.with_connection(|conn| -> rusqlite::Result<_> {
        let row: Option<(i64, String, Option<String>, String)> = conn
            .query_row(
                "SELECT id, COALESCE(upgrade_mode, ''), used_at, expires_at \
                 FROM enrollment_tokens \
                 WHERE token_hash = ?1 AND revoked_at IS NULL",
                rusqlite::params![&token_hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((token_id, upgrade_mode, used_at, expires_at)) = row else {
            return Ok(None);
        };
        // Read the clock after the row: a wait on the store mutex must not stretch the TTL.
        if used_at.is_none() && parse_utc_timestamp(&expires_at).is_none_or(|exp| exp <= Utc::now())
        {
            return Ok(None);
        }
        Ok(Some(WorkerPrincipal::EnrollmentToken {
            token_id,
            token_hash,
            upgrade_mode,
        }))
    })?;
    match (enrolling, unreadable) {
        (None, Some(e)) => Err(e),
        (found, _) => Ok(found),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, header::AUTHORIZATION};
    use cashpilot_store_server::OpenOptions;

    #[test]
    fn a_worker_key_that_does_not_decrypt_is_reported_once_with_the_fix() {
        let line = unreadable_key_line("text", false, || false).unwrap();
        for part in [
            r#"worker "text""#,
            "CASHPILOT_ENCRYPTION_KEY",
            ".fernet_key",
            "NOT CASHPILOT_SECRET_KEY",
            "Restore the original key",
            "401",
            "/data/.worker_key",
            "one-time token",
            "new token",
        ] {
            assert!(line.contains(part), "{part}: {line}");
        }

        // A request reports the worker with the bad key only, and only the first request.
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let good = store.fernet().encrypt_value("good-worker-key").unwrap();
        store.with_connection(|c| {
            c.execute(
                "INSERT INTO workers (client_id, name, api_key_enc, key_confirmed) \
                 VALUES ('bad-key', 'a', 'enc:not-a-token', 1), ('good-key', 'b', ?1, 1)",
                [good],
            )
            .unwrap()
        });
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, "Bearer good-worker-key".parse().unwrap());
        authenticate_worker_headers(&headers, &store, None)
            .unwrap()
            .unwrap();
        assert_eq!(unreadable_key_line("bad-key", false, || false), None);
        assert!(unreadable_key_line("good-key", false, || false).is_some());
        // Restored and lost again: reported again.
        assert_eq!(unreadable_key_line("bad-key", true, || false), None);
        assert!(unreadable_key_line("bad-key", false, || false).is_some());
    }

    #[test]
    fn a_desktop_with_an_unreadable_key_gets_its_own_advice() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        store.with_connection(|c| {
            for (id, info) in [
                (1, r#"{"device_type": "desktop"}"#),
                (2, r#"{"os": "Linux"}"#),
                (3, "not json"),
            ] {
                c.execute(
                    "INSERT INTO workers (id, client_id, name, system_info)
                     VALUES (?1, ?1, ?1, ?2)",
                    rusqlite::params![id, info],
                )
                .unwrap();
            }
            assert_eq!(
                [1, 2, 3, 4].map(|id| is_desktop(c, id)),
                [true, false, false, false]
            );
        });
        let desktop = unreadable_key_line("advice-desktop", false, || true).unwrap();
        let worker = unreadable_key_line("advice-worker", false, || false).unwrap();
        for line in [&desktop, &worker] {
            assert!(line.contains("Restore the original key"), "{line}");
        }
        assert!(
            desktop.contains("Switch to Run everything here"),
            "{desktop}"
        );
        for only_worker in ["10 heartbeats", "on its own. To fix", "/data/.worker_key"] {
            assert!(worker.contains(only_worker), "{worker}");
            assert!(!desktop.contains(only_worker), "{desktop}");
        }
    }
}
