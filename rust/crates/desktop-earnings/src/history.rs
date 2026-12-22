//! E18: account history push. Go `upstream_accounts.go` and
//! `internal/store/account_import.go` at `9aeb83bc`; the store half is
//! `cashpilot-desktop-accounts`.
//!
//! The HTTP client, the pairing file and the refused-pairing suspension belong
//! to the upstream lane, behind [`AccountImporter`] and [`PairingGate`].

use crate::EarningsApp;
use cashpilot_desktop_app::BoxFuture;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Go `upstreamHistoryDays`.
pub const UPSTREAM_HISTORY_DAYS: u32 = 400;
/// Go `upstream.ImportChunk`.
pub const IMPORT_CHUNK: usize = 1000;
/// Go's lock file name in the data folder.
pub const IMPORT_LOCK_FILE: &str = "account-import.lock";

/// Go `upstream.ImportReading`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportReading {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account_id: String,
    pub slug: String,
    pub balance: f64,
    pub date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub currency: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rate_usd: Option<f64>,
}

/// Go `upstream.ImportPayload`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportPayload {
    pub client_id: String,
    pub readings: Vec<ImportReading>,
}

/// Go `upstream.ImportResponse`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImportResponse {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub imported: usize,
    #[serde(default)]
    pub skipped: Option<Vec<String>>,
    #[serde(default)]
    pub source: String,
}

/// Why an import request failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportError {
    /// Go `upstream.ErrUnauthorized`: the server refused this pairing.
    Unauthorized,
    Other(String),
}

/// Go `upstream.Client.Import`.
pub trait AccountImporter: Send + Sync {
    fn import<'a>(
        &'a self,
        server_url: &'a str,
        token: &'a str,
        payload: &'a ImportPayload,
    ) -> BoxFuture<'a, Result<ImportResponse, ImportError>>;
}

/// The pairing checks around each batch.
pub trait PairingGate: Send + Sync {
    /// Go: `cfg.Pairing()` read without error, not suspended, same revision.
    fn still_current(&self, revision: &str) -> bool;
    /// Go `suspendRefusedPairing` after an unauthorized answer.
    fn refused(&self, revision: &str, server_url: &str);
}

/// Go `historyReadings`.
pub fn history_readings(balances: &[cashpilot_desktop_accounts::Balance]) -> Vec<ImportReading> {
    balances
        .iter()
        .filter_map(|b| {
            let slug = b.platform.trim();
            let day = b.day.trim();
            if slug.is_empty() || day.is_empty() {
                return None;
            }
            Some(ImportReading {
                account_id: b.account_id.clone(),
                fx_rate_usd: b.fx_rate_usd,
                slug: slug.to_owned(),
                balance: b.balance,
                date: day.to_owned(),
                currency: b.currency.trim().to_owned(),
            })
        })
        .collect()
}

/// Go `upstream.ChunkReadings`.
pub fn chunk_readings(readings: &[ImportReading], size: usize) -> Vec<&[ImportReading]> {
    let size = if size == 0 { IMPORT_CHUNK } else { size };
    readings.chunks(size).collect()
}

/// How one push ended; Go logs these, so tests read them here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushOutcome {
    LockBusy,
    ReadFailed(String),
    NothingPending,
    PairingChanged,
    Refused,
    ImportFailed(String),
    Incomplete { imported: usize, total: usize },
    Confirmed { through: i64, skipped: usize },
    ConfirmFailed(String),
}

/// Inputs of one push, Go's parameters of `pushAccountHistory`.
pub struct PushRequest<'a> {
    pub data_dir: &'a Path,
    pub server_url: &'a str,
    pub client_id: &'a str,
    pub worker_key: &'a str,
    pub revision: &'a str,
}

impl EarningsApp {
    /// E18: Go `pushAccountHistory` (`upstream_accounts.go:16-64`).
    pub async fn push_account_history(
        &self,
        importer: &dyn AccountImporter,
        pairing: &dyn PairingGate,
        req: &PushRequest<'_>,
    ) -> PushOutcome {
        let lock = match std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(req.data_dir.join(IMPORT_LOCK_FILE))
        {
            Ok(f) => f,
            Err(_) => return PushOutcome::LockBusy,
        };
        if lock.try_lock_exclusive().is_err() {
            return PushOutcome::LockBusy;
        }
        let out = self.push_locked(importer, pairing, req).await;
        let _ = FileExt::unlock(&lock);
        out
    }

    async fn push_locked(
        &self,
        importer: &dyn AccountImporter,
        pairing: &dyn PairingGate,
        req: &PushRequest<'_>,
    ) -> PushOutcome {
        let target = req.server_url.trim().trim_end_matches('/').to_owned();
        let now = self.clock.now_unix();
        let batch = self.app.with_store(|s| {
            cashpilot_desktop_accounts::pending(
                s.connection(),
                &target,
                req.client_id,
                UPSTREAM_HISTORY_DAYS,
                now,
            )
            .map_err(|e| e.to_string())
        });
        let batch = match batch {
            Ok(Ok(b)) => b,
            Ok(Err(e)) | Err(e) => return PushOutcome::ReadFailed(e),
        };
        if batch.through == 0 {
            return PushOutcome::NothingPending;
        }
        let readings = history_readings(&batch.rows);
        let mut skipped_total = 0;
        for chunk in chunk_readings(&readings, IMPORT_CHUNK) {
            if !pairing.still_current(req.revision) || self.app.cancellation_token().is_cancelled()
            {
                return PushOutcome::PairingChanged;
            }
            let payload = ImportPayload {
                client_id: req.client_id.to_owned(),
                readings: chunk.to_vec(),
            };
            let resp = match importer.import(&target, req.worker_key, &payload).await {
                Err(ImportError::Unauthorized) => {
                    pairing.refused(req.revision, req.server_url);
                    return PushOutcome::Refused;
                }
                Err(ImportError::Other(e)) => return PushOutcome::ImportFailed(e),
                Ok(r) => r,
            };
            let names = resp.skipped.clone().unwrap_or_default();
            let skipped = chunk.iter().filter(|r| names.contains(&r.slug)).count();
            skipped_total += skipped;
            if resp.status != "ok" || resp.imported + skipped != chunk.len() {
                return PushOutcome::Incomplete {
                    imported: resp.imported,
                    total: chunk.len(),
                };
            }
        }
        // `desktop_accounts::confirm` wants a bare connection; the store writes
        // through its retrying transaction, so the same statement runs there.
        let through = batch.through;
        let confirmed = self.app.with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO main.earnings_imports(target, client, through_id) VALUES(?1, ?2, ?3) \
                     ON CONFLICT(target, client) DO UPDATE SET through_id = MAX(through_id, excluded.through_id)",
                    rusqlite::params![target, req.client_id, through],
                )?;
                Ok(())
            })
            .map_err(|e| e.to_string())
        });
        match confirmed {
            Ok(Ok(())) => PushOutcome::Confirmed {
                through: batch.through,
                skipped: skipped_total,
            },
            Ok(Err(e)) | Err(e) => PushOutcome::ConfirmFailed(e),
        }
    }
}
