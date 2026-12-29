//! E18: account history push. Go `upstream_accounts.go` and
//! `internal/store/account_import.go` at `9aeb83bc`; the store half is
//! `cashpilot-desktop-accounts`.
//!
//! The HTTP client, the pairing file and the refused-pairing suspension belong
//! to the upstream lane, behind [`AccountImporter`] and [`PairingGate`].

use crate::{EarningsApp, store};
use cashpilot_desktop_app::{BoxFuture, ERR_SETTINGS_LOCKED, address_without_login};
use cashpilot_desktop_runtime::config::{load_config, update_config};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::fs::{File, TryLockError};
use std::path::Path;
use std::time::Duration;
use tokio::time::{Instant, sleep};

/// Go `upstreamHistoryDays`.
pub const UPSTREAM_HISTORY_DAYS: u32 = 400;
/// Go `upstream.ImportChunk`.
pub const IMPORT_CHUNK: usize = 1000;
/// Go's lock file name in the data folder.
pub const IMPORT_LOCK_FILE: &str = "account-import.lock";
/// How long the note waits for the settings that another program keeps locked, as long as
/// `DesktopApp::reload_config_off_worker` does.
const SETTINGS_WAIT: Duration = Duration::from_secs(15);
/// The pause between two tries.
const SETTINGS_RETRY: Duration = Duration::from_millis(25);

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
    /// Go `upstream.ErrImportUnsupported`: the server has no such route.
    Unsupported,
    /// The server read the request and took nothing of it: one row that it does not accept is
    /// enough (HTTP 422).
    Invalid,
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
            // The server refuses the whole request for a balance that is no number.
            if slug.is_empty() || day.is_empty() || !b.balance.is_finite() {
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
    TooOld,
    ImportFailed(String),
    Incomplete {
        imported: usize,
        total: usize,
    },
    /// `later`: rows of a day after today that the server refused, and that stay here.
    Confirmed {
        through: i64,
        skipped: usize,
        later: usize,
    },
    ConfirmFailed(String),
    /// The rows without an account are all there. `skipped`: of services it does not know.
    /// `later`: as above, and not in `sent`.
    HandedOver {
        sent: usize,
        skipped: usize,
        later: usize,
    },
}

/// Inputs of one push, Go's parameters of `pushAccountHistory`.
pub struct PushRequest<'a> {
    pub data_dir: &'a Path,
    pub server_url: &'a str,
    pub client_id: &'a str,
    pub worker_key: &'a str,
    pub revision: &'a str,
}

/// The address without the login that one of an older version can hold: nothing here needs it, and
/// it would stay in the settings and in the database.
fn plain(url: &str) -> String {
    let url = address_without_login(url.trim());
    url.trim_end_matches('/').to_owned()
}

/// What the server did not keep of the rows that it answered for.
#[derive(Default)]
struct NotKept {
    /// Of services that the server does not know.
    skipped: usize,
    /// Of a day after today, which the server refused.
    later: usize,
}

/// Send `readings`. Anything that the server did not take or name is an error, so all of them go
/// out again later.
///
/// The server refuses a whole request for one row of a day after its own today. The clock here was
/// ahead when such a row was written, or it is behind now, and only the server can tell. So every
/// row goes out first, and a refused request goes out once more without the rows of a later day.
/// Those follow day by day, the oldest first, until the server refuses one: that day and the days
/// after it stay here.
async fn send(
    app: &EarningsApp,
    importer: &dyn AccountImporter,
    pairing: &dyn PairingGate,
    req: &PushRequest<'_>,
    target: &str,
    readings: &[ImportReading],
) -> Result<NotKept, PushOutcome> {
    let mut not_kept = NotKept::default();
    for chunk in chunk_readings(readings, IMPORT_CHUNK) {
        match send_chunk(app, importer, pairing, req, target, chunk).await {
            Ok(skipped) => not_kept.skipped += skipped,
            Err(NotSent::Stopped(end)) => return Err(end),
            Err(NotSent::Invalid) => {
                // Now, and not when the rows were read: the day can have changed since then.
                let today = chrono::DateTime::from_timestamp_millis(app.clock.now_ms());
                let today = today.unwrap_or_default().format("%Y-%m-%d").to_string();
                let (rest, mut later): (Vec<_>, Vec<_>) =
                    chunk.iter().cloned().partition(|r| r.date <= today);
                let refused = || PushOutcome::ImportFailed("HTTP 422".to_owned());
                if rest.len() == chunk.len() {
                    return Err(refused());
                }
                if !rest.is_empty() {
                    let again = send_chunk(app, importer, pairing, req, target, &rest).await;
                    not_kept.skipped += again.map_err(|e| match e {
                        NotSent::Stopped(end) => end,
                        NotSent::Invalid => refused(),
                    })?;
                }
                later.sort_by(|a, b| a.date.cmp(&b.date));
                let mut kept = 0;
                for day in later.chunk_by(|a, b| a.date == b.date) {
                    // The request that was refused already.
                    if day.len() == chunk.len() {
                        break;
                    }
                    match send_chunk(app, importer, pairing, req, target, day).await {
                        Ok(skipped) => not_kept.skipped += skipped,
                        Err(NotSent::Stopped(end)) => return Err(end),
                        Err(NotSent::Invalid) => break,
                    }
                    kept += day.len();
                }
                not_kept.later += later.len() - kept;
            }
        }
    }
    Ok(not_kept)
}

enum NotSent {
    /// [`ImportError::Invalid`].
    Invalid,
    Stopped(PushOutcome),
}

/// One request. It counts the rows of services that the server does not know.
async fn send_chunk(
    app: &EarningsApp,
    importer: &dyn AccountImporter,
    pairing: &dyn PairingGate,
    req: &PushRequest<'_>,
    target: &str,
    chunk: &[ImportReading],
) -> Result<usize, NotSent> {
    if !pairing.still_current(req.revision) || app.app.cancellation_token().is_cancelled() {
        return Err(NotSent::Stopped(PushOutcome::PairingChanged));
    }
    let payload = ImportPayload {
        client_id: req.client_id.to_owned(),
        readings: chunk.to_vec(),
    };
    let sent = importer.import(target, req.worker_key, &payload).await;
    let resp = sent.map_err(|e| match e {
        ImportError::Invalid => NotSent::Invalid,
        ImportError::Unauthorized => {
            pairing.refused(req.revision, req.server_url);
            NotSent::Stopped(PushOutcome::Refused)
        }
        ImportError::Unsupported => NotSent::Stopped(PushOutcome::TooOld),
        ImportError::Other(e) => NotSent::Stopped(PushOutcome::ImportFailed(e)),
    })?;
    let names = resp.skipped.unwrap_or_default();
    let skipped = chunk.iter().filter(|r| names.contains(&r.slug)).count();
    if resp.status != "ok" || resp.imported + skipped != chunk.len() {
        return Err(NotSent::Stopped(PushOutcome::Incomplete {
            imported: resp.imported,
            total: chunk.len(),
        }));
    }
    Ok(skipped)
}

/// Another window or the background helper has it while it sends.
struct ImportLock(File);

impl ImportLock {
    fn take(data_dir: &Path) -> Option<Self> {
        let mut options = File::options();
        let options = options.create(true).truncate(false).read(true).write(true);
        let file = options.open(data_dir.join(IMPORT_LOCK_FILE)).ok()?;
        FileExt::try_lock_exclusive(&file).ok()?;
        Some(Self(file))
    }
}

impl Drop for ImportLock {
    /// Closing the file is not enough: a program that starts right now has a copy of it.
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

impl EarningsApp {
    /// Hand the server what this computer recorded before it joined: once the rows without an
    /// account (Go `pushHistoryOnce`), and with `accounts` those with one that it does not have
    /// yet. No row here changes, and the server replaces a day that it has already.
    pub async fn push_history(
        &self,
        importer: &dyn AccountImporter,
        pairing: &dyn PairingGate,
        req: &PushRequest<'_>,
        accounts: bool,
    ) -> Vec<PushOutcome> {
        let Some(_lock) = ImportLock::take(req.data_dir) else {
            return vec![PushOutcome::LockBusy];
        };
        let first = self.push_unnamed(importer, pairing, req).await;
        let ends = matches!(
            first,
            PushOutcome::PairingChanged | PushOutcome::Refused | PushOutcome::TooOld
        );
        let mut done = vec![first];
        if accounts && !ends {
            done.push(self.push_locked(importer, pairing, req).await);
        }
        done
    }

    async fn push_unnamed(
        &self,
        importer: &dyn AccountImporter,
        pairing: &dyn PairingGate,
        req: &PushRequest<'_>,
    ) -> PushOutcome {
        let target = plain(req.server_url);
        let logs = self.app.logs_dir();
        let dir = logs.and_then(|l| Ok(l.parent().ok_or("no app folder")?.to_owned()));
        // From the file, because another process can have joined or sent.
        let saved = dir.and_then(|dir| Ok((load_config(&dir)?.0, dir)));
        let (config, dir) = match saved {
            Ok(saved) => saved,
            Err(e) => return PushOutcome::ReadFailed(e),
        };
        if plain(&config.upstream_history_pushed_to) == target {
            return PushOutcome::NothingPending;
        }
        let days = i64::from(UPSTREAM_HISTORY_DAYS);
        let now = self.clock.now_ms();
        let read = self.app.with_store(|s| {
            store::daily_balances(s.connection(), days, now).map_err(|e| e.to_string())
        });
        let rows = match read {
            Ok(Ok(rows)) => rows,
            Ok(Err(e)) | Err(e) => return PushOutcome::ReadFailed(e),
        };
        let readings: Vec<ImportReading> = rows
            .into_iter()
            // The server would put a row of an account among those without one.
            .filter(|b| b.account_id.is_empty())
            .map(|b| ImportReading {
                account_id: String::new(),
                slug: b.platform.trim().to_owned(),
                balance: b.balance,
                date: b.day.trim().to_owned(),
                currency: b.currency.trim().to_owned(),
                fx_rate_usd: b.fx_rate_usd,
            })
            .filter(|r| !r.slug.is_empty() && !r.date.is_empty() && r.balance.is_finite())
            .collect();
        let not_kept = match send(self, importer, pairing, req, &target, &readings).await {
            Ok(not_kept) => not_kept,
            Err(stopped) => return stopped,
        };
        // Also when there was nothing to send.
        if let Err(stopped) = self.note_sent(pairing, req, &dir, &target).await {
            return stopped;
        }
        // The next look at the settings has it too, if this one cannot.
        let _ = self.app.reload_config_off_worker().await;
        PushOutcome::HandedOver {
            sent: readings.len() - not_kept.later,
            skipped: not_kept.skipped,
            later: not_kept.later,
        }
    }

    /// Note in the settings that the server at `target` has the rows without an account. Only this
    /// value changes, because the user can have saved other settings meanwhile, and only for the
    /// join that these rows went out for.
    ///
    /// Another program can keep the settings locked. This tries again for [`SETTINGS_WAIT`], or
    /// until the link or the app ends. Without the note all rows go out again later.
    async fn note_sent(
        &self,
        pairing: &dyn PairingGate,
        req: &PushRequest<'_>,
        dir: &Path,
        target: &str,
    ) -> Result<(), PushOutcome> {
        let lock = |f: &File| match f.try_lock() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(e)) => Err(e.to_string()),
        };
        let cancel = self.app.cancellation_token();
        let until = Instant::now() + SETTINGS_WAIT;
        loop {
            let noted = update_config(dir, &lock, |config, _| {
                let same = config.pairing_revision == req.revision;
                if same {
                    config.upstream_history_pushed_to = target.to_owned();
                }
                same
            });
            match noted {
                Ok(Some(true)) => return Ok(()),
                Ok(Some(false)) => return Err(PushOutcome::PairingChanged),
                Err(e) => return Err(PushOutcome::ConfirmFailed(e)),
                Ok(None) => {}
            }
            if cancel.is_cancelled() || !pairing.still_current(req.revision) {
                return Err(PushOutcome::PairingChanged);
            }
            if Instant::now() >= until {
                return Err(PushOutcome::ConfirmFailed(ERR_SETTINGS_LOCKED.to_owned()));
            }
            sleep(SETTINGS_RETRY).await;
        }
    }

    /// E18: Go `pushAccountHistory` (`upstream_accounts.go:16-64`).
    pub async fn push_account_history(
        &self,
        importer: &dyn AccountImporter,
        pairing: &dyn PairingGate,
        req: &PushRequest<'_>,
    ) -> PushOutcome {
        let Some(_lock) = ImportLock::take(req.data_dir) else {
            return PushOutcome::LockBusy;
        };
        self.push_locked(importer, pairing, req).await
    }

    async fn push_locked(
        &self,
        importer: &dyn AccountImporter,
        pairing: &dyn PairingGate,
        req: &PushRequest<'_>,
    ) -> PushOutcome {
        let target = plain(req.server_url);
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
        let not_kept = match send(self, importer, pairing, req, &target, &readings).await {
            Ok(not_kept) => not_kept,
            Err(stopped) => return stopped,
        };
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
                // An older version noted the address with a login in it. That note is not found
                // again, so everything went out once more, and the login goes away here.
                let mut noted = tx.prepare("SELECT DISTINCT target FROM main.earnings_imports")?;
                let noted = noted.query_map([], |r| r.get::<_, String>(0))?;
                let noted: Vec<String> = noted.collect::<Result<_, _>>()?;
                for old in noted.iter().filter(|t| address_without_login(t) != **t) {
                    tx.execute("DELETE FROM main.earnings_imports WHERE target = ?1", [old])?;
                }
                Ok(())
            })
            .map_err(|e| e.to_string())
        });
        match confirmed {
            Ok(Ok(())) => PushOutcome::Confirmed {
                through: batch.through,
                skipped: not_kept.skipped,
                later: not_kept.later,
            },
            Ok(Err(e)) | Err(e) => PushOutcome::ConfirmFailed(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ImportLock;

    #[test]
    fn the_lock_is_free_again_while_another_program_has_a_copy_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let lock = ImportLock::take(dir.path()).unwrap();
        assert!(ImportLock::take(dir.path()).is_none(), "control");
        let _copy = lock.0.try_clone().unwrap();
        drop(lock);
        assert!(ImportLock::take(dir.path()).is_some());
    }
}
