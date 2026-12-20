//! Automated and on-demand container image updates (S28, S29, S30, S31).
//!
//! Mirrors Go `app_image_updates.go` and `internal/imageupdates`:
//! - `get_image_updates` (S28): returns normalized settings, deployed apps, history, and running state.
//! - `save_image_updates` (S29): validates and persists mode/hour/per-app overrides under `config.json.lock`.
//! - `run_image_updates` (S30): non-overlapping check/update run with in-process + file lock (`image_updates.lock`).
//! - `start_image_updates` (S31): daily background ticker cancellable via `CancellationToken`.

use cashpilot_desktop_app::DesktopApp;
use cashpilot_desktop_runtime::config::{CONFIG_FILE, CONFIG_LOCK_FILE, ImageUpdates, load_config};
use chrono::{DateTime, Local, Timelike};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const MODE_OFF: &str = "off";
pub const MODE_NOTIFY: &str = "notify";
pub const MODE_AUTO: &str = "auto";

/// Go `config.ImageUpdatesDefaultHour` (`config.go:201`).
pub const DEFAULT_HOUR: i32 = 4;
/// How long the new container is watched before the old one goes (Go
/// `imageupdates.SettleSeconds`, `imageupdates.go:49-50`).
pub const DEFAULT_SETTLE_SECONDS: u32 = 120;
/// The pause after an update deploy, so two apps never restart at once (Go `Gap`).
pub const UPDATE_GAP: std::time::Duration = std::time::Duration::from_secs(60);
pub const IMAGE_UPDATE_HISTORY_LIMIT: usize = 200;

pub const RESULT_CURRENT: &str = "current";
pub const RESULT_AVAILABLE: &str = "available";
pub const RESULT_UPDATED: &str = "updated";
/// Go `imageupdates.Skipped`: a new build is out, but it was not installed.
pub const RESULT_SKIPPED: &str = "skipped";
/// Go `imageupdates.RolledBack`: the new build failed its check and the old container is back.
pub const RESULT_ROLLED_BACK: &str = "rolled_back";
pub const RESULT_FAILED: &str = "failed";
/// Outcomes that are not history rows (Go `UpdateService`'s return values).
pub const RESULT_UNKNOWN: &str = "unknown";
pub const RESULT_HELD: &str = "held";
pub const RESULT_ERROR: &str = "error";
pub const RESULT_PINNED: &str = "pinned";
pub const RESULT_OFF: &str = "off";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageUpdateApp {
    pub slug: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageUpdateRow {
    pub id: i64,
    pub at: i64,
    pub slug: String,
    pub name: String,
    pub result: String,
    pub old_image: String,
    pub new_image: String,
    pub old_digest: String,
    pub new_digest: String,
    pub detail: String,
    pub cleared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageUpdatesView {
    pub settings: ImageUpdates,
    pub settle_seconds: u32,
    pub apps: Vec<ImageUpdateApp>,
    pub history: Vec<ImageUpdateRow>,
    pub running: bool,
}

/// Normalize optional `ImageUpdates` settings from `config.json`: an unknown mode is off,
/// an hour outside 0-23 is the default hour, and no settings at all is off (Go
/// `imageupdates.Normalize`, `imageupdates.go:55-78`).
pub fn normalize(raw: Option<&ImageUpdates>) -> ImageUpdates {
    let Some(raw) = raw else {
        return ImageUpdates {
            mode: MODE_OFF.to_owned(),
            hour: DEFAULT_HOUR,
            ..ImageUpdates::default()
        };
    };
    let mut cfg = raw.clone();
    if !matches!(cfg.mode.as_str(), MODE_OFF | MODE_NOTIFY | MODE_AUTO) {
        cfg.mode = MODE_OFF.to_owned();
    }
    cfg.services.retain(|slug, _| !slug.is_empty());
    if !(0..=23).contains(&cfg.hour) {
        cfg.hour = DEFAULT_HOUR;
    }
    cfg.services
        .retain(|_, m| matches!(m.as_str(), MODE_OFF | MODE_NOTIFY | MODE_AUTO));
    cfg
}

/// Validate and build updated `ImageUpdates` settings, preserving `last_run` and ending `offer`.
pub fn validate_and_merge(
    current: &ImageUpdates,
    mode: &str,
    hour: i32,
    apps: &BTreeMap<String, String>,
) -> Result<ImageUpdates, String> {
    let mode = mode.trim();
    if !matches!(mode, MODE_OFF | MODE_NOTIFY | MODE_AUTO) {
        return Err(format!("invalid image updates mode {mode:?}"));
    }
    if !(0..=23).contains(&hour) {
        return Err(format!("image updates hour must be 0..=23, got {hour}"));
    }
    let mut services = BTreeMap::new();
    for (slug, app_mode) in apps {
        let m = app_mode.trim();
        if m.is_empty() {
            continue;
        }
        if !matches!(m, MODE_OFF | MODE_NOTIFY | MODE_AUTO) {
            return Err(format!("invalid mode {m:?} for service {slug:?}"));
        }
        services.insert(slug.clone(), m.to_owned());
    }
    Ok(ImageUpdates {
        mode: mode.to_owned(),
        hour,
        services,
        offer: false,
        last_run: current.last_run.clone(),
    })
}

/// Effective mode for `slug`.
pub fn effective_mode<'a>(settings: &'a ImageUpdates, slug: &str) -> &'a str {
    settings
        .services
        .get(slug)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(settings.mode.as_str())
}

/// Whether any app or the default mode is enabled (`notify` or `auto`).
pub fn anything_on(settings: &ImageUpdates) -> bool {
    settings.mode != MODE_OFF || settings.services.values().any(|m| m != MODE_OFF)
}

/// Local calendar date string (`YYYY-MM-DD`).
pub fn today_str(now: DateTime<Local>) -> String {
    now.format("%Y-%m-%d").to_string()
}

/// Whether the daily image-update run is due at `now`.
pub fn is_due(settings: &ImageUpdates, now: DateTime<Local>) -> bool {
    if !anything_on(settings) {
        return false;
    }
    let today = today_str(now);
    if settings.last_run == today {
        return false;
    }
    now.hour() as i32 >= settings.hour
}

/// Process-local + file-lock guard ensuring window and daemon never overlap an image-update run.
#[derive(Debug, Default, Clone)]
pub struct ImageUpdateGuard {
    in_process: Arc<Mutex<bool>>,
}

pub struct ActiveUpdateRun {
    in_process: Arc<Mutex<bool>>,
    _lock_file: std::fs::File,
}

impl Drop for ActiveUpdateRun {
    fn drop(&mut self) {
        let _ = self._lock_file.unlock();
        if let Ok(mut g) = self.in_process.lock() {
            *g = false;
        }
    }
}

impl ImageUpdateGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_running(&self) -> bool {
        self.in_process.lock().map(|g| *g).unwrap_or(false)
    }

    pub fn try_acquire(&self, app_dir: &Path) -> Result<Option<ActiveUpdateRun>, String> {
        let mut g = self
            .in_process
            .lock()
            .map_err(|_| "image update lock poisoned".to_owned())?;
        if *g {
            return Ok(None);
        }
        std::fs::create_dir_all(app_dir)
            .map_err(|e| format!("create app dir {}: {e}", app_dir.display()))?;
        let lock_path = app_dir.join("image_updates.lock");
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("open image_updates.lock: {e}"))?;
        if file.try_lock().is_err() {
            return Ok(None);
        }
        *g = true;
        Ok(Some(ActiveUpdateRun {
            in_process: Arc::clone(&self.in_process),
            _lock_file: file,
        }))
    }
}

/// Resolve the app directory from `DesktopApp` (`logs_dir`'s parent).
pub fn app_dir_of(app: &DesktopApp) -> Result<PathBuf, String> {
    let logs = app.logs_dir()?;
    logs.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "cannot resolve app directory".to_owned())
}

/// Read-modify-write `config.json` under `config.json.lock`.
pub fn update_config_locked<T>(
    app_dir: &Path,
    f: impl FnOnce(&mut cashpilot_desktop_runtime::config::DesktopConfig) -> Result<T, String>,
) -> Result<T, String> {
    std::fs::create_dir_all(app_dir)
        .map_err(|e| format!("create app dir {}: {e}", app_dir.display()))?;
    let lock_path = app_dir.join(CONFIG_LOCK_FILE);
    let lock_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("open config.json.lock: {e}"))?;
    lock_file
        .lock()
        .map_err(|e| format!("lock config.json.lock: {e}"))?;
    let (mut cfg, _) = load_config(app_dir).map_err(|e| format!("load config.json: {e}"))?;
    let result = f(&mut cfg);
    if result.is_ok() {
        let bytes =
            serde_json::to_vec_pretty(&cfg).map_err(|e| format!("serialize config.json: {e}"))?;
        write_config_atomic(&app_dir.join(CONFIG_FILE), &bytes)
            .map_err(|e| format!("write config.json: {e}"))?;
    }
    let _ = lock_file.unlock();
    result
}

fn write_config_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    // std::fs::rename uses rename(2) on Unix and MoveFileExW(MOVEFILE_REPLACE_EXISTING) on Windows
    // so there is no delete-before-rename window. On Windows, retry up to 50 × 10 ms to ride out
    // transient sharing violations when another process reads config.json (Go internal/config/config.go:557-564).
    let mut last_err = None;
    let attempts = if cfg!(windows) { 50 } else { 1 };
    for i in 0..attempts {
        match std::fs::rename(&tmp, path) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(err) => {
                last_err = Some(err);
                if i + 1 < attempts {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
    }
    if let Some(err) = last_err {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Record one row in `image_updates`.
#[allow(clippy::too_many_arguments)]
pub fn record_image_update(
    app: &DesktopApp,
    slug: &str,
    result: &str,
    old_image: &str,
    new_image: &str,
    old_digest: &str,
    new_digest: &str,
    detail: &str,
) -> Result<(), String> {
    let now = chrono::Utc::now().timestamp();
    app.with_store_mut(|store| {
        store
            .connection()
            .execute(
                "INSERT INTO image_updates (at, slug, result, old_image, new_image, old_digest, new_digest, detail, cleared)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)",
                params![now, slug, result, old_image, new_image, old_digest, new_digest, detail],
            )
            .map_err(|e| format!("insert image_updates: {e}"))?;
        Ok(())
    })?
}

/// One history row (Go `imageupdates.Record`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageUpdateRecord {
    pub slug: String,
    pub result: String,
    pub old_image: String,
    pub new_image: String,
    pub old_digest: String,
    pub new_digest: String,
    pub detail: String,
}

/// Write `rec` as one row.
pub fn record(app: &DesktopApp, rec: &ImageUpdateRecord) -> Result<(), String> {
    record_image_update(
        app,
        &rec.slug,
        &rec.result,
        &rec.old_image,
        &rec.new_image,
        &rec.old_digest,
        &rec.new_digest,
        &rec.detail,
    )
}

/// Whether a row with one of `results` already names `new_image` for `slug`; a cleared row
/// counts only for `rolled_back` (Go `Store.ImageUpdateSeen`, `store/image_updates.go:67-80`).
pub fn image_update_seen(
    app: &DesktopApp,
    slug: &str,
    new_image: &str,
    results: &[&str],
) -> Result<bool, String> {
    app.with_store(|store| {
        for result in results {
            let n: i64 = store
                .connection()
                .query_row(
                    "SELECT COUNT(*) FROM image_updates WHERE slug = ?1 AND new_image = ?2 AND result = ?3
                     AND (cleared = 0 OR result = 'rolled_back')",
                    params![slug, new_image, result],
                    |row| row.get(0),
                )
                .map_err(|e| format!("read image_updates: {e}"))?;
            if n > 0 {
                return Ok(true);
            }
        }
        Ok(false)
    })?
}

/// Clear active image-update notices for `slug`.
pub fn clear_image_updates(app: &DesktopApp, slug: &str) -> Result<(), String> {
    app.with_store_mut(|store| {
        store
            .connection()
            .execute(
                "UPDATE image_updates SET cleared = 1 WHERE slug = ?1 AND cleared = 0",
                [slug],
            )
            .map_err(|e| format!("clear image_updates: {e}"))?;
        Ok(())
    })?
}

/// List recent `image_updates` history rows.
pub fn list_image_updates(
    app: &DesktopApp,
    limit: usize,
    name_fn: impl Fn(&str) -> String,
) -> Result<Vec<ImageUpdateRow>, String> {
    app.with_store(|store| {
        let mut stmt = store
            .connection()
            .prepare(
                "SELECT id, at, slug, result, old_image, new_image, old_digest, new_digest, detail, cleared
                 FROM image_updates ORDER BY id DESC LIMIT ?1",
            )
            .map_err(|e| format!("prepare list image_updates: {e}"))?;
        let rows = stmt
            .query_map([limit as i64], |row| {
                let slug: String = row.get(2)?;
                Ok(ImageUpdateRow {
                    id: row.get(0)?,
                    at: row.get(1)?,
                    name: name_fn(&slug),
                    slug,
                    result: row.get(3)?,
                    old_image: row.get(4)?,
                    new_image: row.get(5)?,
                    old_digest: row.get(6)?,
                    new_digest: row.get(7)?,
                    detail: row.get(8)?,
                    cleared: row.get::<_, i64>(9)? != 0,
                })
            })
            .map_err(|e| format!("query image_updates: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("read image_updates row: {e}"))
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn normalize_and_save_preserve_last_run_and_validate_hour() {
        let norm = normalize(None);
        // Go imageupdates.Normalize(nil) is off at hour 4 (imageupdates.go:57-60).
        assert_eq!(norm.mode, MODE_OFF);
        assert_eq!(norm.hour, 4);
        let bogus = ImageUpdates {
            mode: "bogus".to_owned(),
            hour: 99,
            ..ImageUpdates::default()
        };
        assert_eq!(normalize(Some(&bogus)).mode, MODE_OFF);
        assert_eq!(normalize(Some(&bogus)).hour, 4);
        assert_eq!(norm.hour, DEFAULT_HOUR);

        let mut current = norm;
        current.last_run = "2026-12-16".to_owned();
        current.offer = true;

        let mut apps = BTreeMap::new();
        apps.insert("pawns".to_owned(), MODE_AUTO.to_owned());
        apps.insert("honeygain".to_owned(), String::new());
        let saved = validate_and_merge(&current, MODE_NOTIFY, 4, &apps).unwrap();
        assert_eq!(saved.last_run, "2026-12-16");
        assert!(!saved.offer);
        assert_eq!(
            saved.services.get("pawns").map(String::as_str),
            Some(MODE_AUTO)
        );
        assert!(!saved.services.contains_key("honeygain"));

        assert!(validate_and_merge(&current, MODE_AUTO, 24, &apps).is_err());
        assert!(validate_and_merge(&current, "bogus", 3, &apps).is_err());
    }

    #[test]
    fn due_checks_hour_and_last_run_date() {
        let mut settings = normalize(None);
        settings.mode = MODE_AUTO.to_owned();
        settings.hour = 4;

        let early = Local.with_ymd_and_hms(2026, 12, 16, 3, 59, 0).unwrap();
        assert!(!is_due(&settings, early));

        let on_time = Local.with_ymd_and_hms(2026, 12, 16, 4, 0, 0).unwrap();
        assert!(is_due(&settings, on_time));

        settings.last_run = "2026-12-16".to_owned();
        assert!(!is_due(&settings, on_time));
    }

    #[test]
    fn update_config_locked_completes_without_self_deadlock() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = update_config_locked(&dir, |cfg| {
                cfg.drift_ignored
                    .insert("pawns".to_owned(), "0123456789abcdef".to_owned());
                Ok(cfg.drift_ignored.clone())
            });
            let _ = tx.send(res);
        });
        let saved = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("update_config_locked deadlocked on config.json.lock")
            .unwrap();
        assert_eq!(
            saved.get("pawns").map(String::as_str),
            Some("0123456789abcdef")
        );
        let (reloaded, existed) = load_config(tmp.path()).unwrap();
        assert!(existed);
        assert_eq!(
            reloaded.drift_ignored.get("pawns").map(String::as_str),
            Some("0123456789abcdef")
        );
    }

    #[test]
    fn guard_prevents_overlapping_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let guard = ImageUpdateGuard::new();
        let run1 = guard.try_acquire(tmp.path()).unwrap();
        assert!(run1.is_some());
        assert!(guard.is_running());

        let run2 = guard.try_acquire(tmp.path()).unwrap();
        assert!(run2.is_none());

        drop(run1);
        assert!(!guard.is_running());
        assert!(guard.try_acquire(tmp.path()).unwrap().is_some());
    }
}
