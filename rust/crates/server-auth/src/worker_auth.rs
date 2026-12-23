//! Real store-backed authentication for worker/fleet endpoints (8080 and 8443 TLS).
use cashpilot_config::secrets::Secret;
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, NaiveDateTime, Utc};
use ring::digest::{SHA256, digest};

use crate::bearer::{latin1, matches as bearer_matches, parse_bearer};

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

/// Authenticate a worker request's `Authorization: Bearer <token>` against:
/// 1. Per-worker encrypted keys in `workers.api_key_enc` (decrypted via `store.fernet()`),
/// 2. The shared fleet key,
/// 3. Active unrevoked, unused, unexpired `enrollment_tokens` (by SHA-256 hex digest).
pub fn authenticate_worker_headers(
    headers: &axum::http::HeaderMap,
    store: &ServerStore,
    fleet_key: Option<&Secret>,
) -> Option<WorkerPrincipal> {
    let mut iter = headers.get_all(axum::http::header::AUTHORIZATION).iter();
    let first = iter.next()?;
    if iter.next().is_some() {
        return None;
    }
    let raw = latin1(first.as_bytes());

    // 1. Check per-worker keys stored in `workers.api_key_enc`
    let fernet = store.fernet();
    let own_match = store.with_connection(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT id, client_id, api_key_enc FROM workers WHERE api_key_enc IS NOT NULL AND api_key_enc != ''",
            )
            .ok()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .ok()?;
        for row in rows.flatten() {
            let (id, client_id, enc) = row;
            let decrypted = fernet.decrypt_value(&enc).ok();
            if let Some(plain) = decrypted
                && bearer_matches(Some(&raw), &plain)
            {
                return Some(WorkerPrincipal::OwnKey {
                    worker_row_id: id,
                    client_id,
                });
            }
        }
        None
    });
    if let Some(principal) = own_match {
        return Some(principal);
    }

    // 2. Check shared fleet key
    if let Some(fk) = fleet_key
        && bearer_matches(Some(&raw), fk.expose())
    {
        return Some(WorkerPrincipal::SharedFleetKey);
    }

    // 3. Check unrevoked enrollment tokens by SHA-256 hex digest.
    let token = parse_bearer(&raw)?;
    // Parse expires_at as UTC DateTime (supports both 3.x `YYYY-MM-DD HH:MM:SS` and RFC 3339);
    // never compare timestamp strings. Used tokens are forwarded to atomic `claim_enrollment_token`
    // so lost-reply reissue for the same client_id inside the confirm window works even after
    // the token's 1-hour TTL, while any other reuse fails closed with 401.
    let token_hash = hex::encode(digest(&SHA256, token.as_bytes()).as_ref());
    store.with_connection(|conn| {
        let row: Option<(i64, String, Option<String>, String)> = conn
            .query_row(
                "SELECT id, COALESCE(upgrade_mode, ''), used_at, expires_at \
                 FROM enrollment_tokens \
                 WHERE token_hash = ?1 AND revoked_at IS NULL",
                rusqlite::params![&token_hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .ok();
        let (token_id, upgrade_mode, used_at, expires_at) = row?;
        if used_at.is_none() {
            let exp = parse_utc_timestamp(&expires_at)?;
            // Read the clock after the row: a wait on the store mutex must not stretch the TTL.
            if exp <= Utc::now() {
                return None;
            }
        }
        Some(WorkerPrincipal::EnrollmentToken {
            token_id,
            token_hash,
            upgrade_mode,
        })
    })
}
