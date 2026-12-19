mod base_path;
#[cfg(feature = "demo")]
mod demo;

use axum::Router;
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, Redacted, ServerSettings, check};
use cashpilot_contracts::VersionInfo;
use cashpilot_health::{Server, run_disposable, version_routes};
use cashpilot_scheduler::Config as SchedulerConfig;
use cashpilot_scheduler_runtime::{driver_with_steps, system_clock};
use cashpilot_server_jobs::{
    IMPLEMENTED_JOBS, IMPLEMENTED_STARTUP_STEPS, ServerJobs, ServerStoreStamps,
};
use cashpilot_store_server::{
    FERNET_KEY_FILENAME, FernetKey, KEY_POLICY_FILENAME, OpenOptions, RecordedKeyPolicy,
    ServerStore, data_key_has_usable_copy, file_matches_fernet_key,
    read_recorded_key_policy_strict, restore_server_backup_keeping_live_where,
};
use ipnet::IpNet;
use std::num::NonZeroU32;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    if let Some(code) = cashpilot_socket_policy::fix_owner::maybe_run_cli() {
        return ExitCode::from(code);
    }
    let env = Env::from_process();
    if let Some(code) = check_command(&env, "") {
        return code;
    }
    if let Some(code) = restore_backup_command(&env) {
        return code;
    }
    if let Some(code) = serve_command(&env) {
        return code;
    }
    // Bare start without a subcommand stays gated so data_dir stays untouched until B18 default switch.
    if !std::env::args_os().skip(1).any(|a| a == "--disposable") {
        eprintln!("usage: cashpilot-server <check|restore-backup|serve|--disposable>");
        return ExitCode::from(64);
    }
    // The start runs the same evaluation as check, so both refuse alike.
    let (report, settings) = check::server(&env);
    for finding in report.startup_lines() {
        eprintln!("{finding}");
    }
    let Some(settings) = settings else {
        return ExitCode::FAILURE;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("start the runtime");
    let proxies = settings.base_path_proxies;
    let metrics = settings.metrics_enabled;
    match runtime
        .block_on(async { run_disposable::<Server>(configure(proxies, metrics).await).await })
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// `serve`: open the real `ServerStore` (keeping the store and its process-lifetime lock alive
/// for the entire process lifetime — never dropped), run all 18 startup steps, and drive the
/// durable 19-job scheduler until shutdown signal.
fn serve_command(env: &Env) -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "serve" {
        return None;
    }
    if args.next().is_some() {
        eprintln!("usage: cashpilot-server serve");
        return Some(ExitCode::from(64));
    }
    let (report, settings) = check::server(env);
    for finding in report.startup_lines() {
        eprintln!("{finding}");
    }
    let Some(settings) = settings else {
        return Some(ExitCode::FAILURE);
    };
    let data_dir = settings.common.data_dir.clone();
    let opts = OpenOptions {
        key_file_env: env.raw("CASHPILOT_ENCRYPTION_KEY_FILE"),
        key_env: env.raw("CASHPILOT_ENCRYPTION_KEY"),
        allow_ephemeral_key: settings.allow_ephemeral_key,
        accept_unreadable_credentials: settings.accept_unreadable_credentials,
    };
    let (store, _open_report) = match ServerStore::open(&data_dir, opts) {
        Ok(opened) => opened,
        Err(error) => {
            let msg = error.to_string();
            eprintln!(
                "server startup failed: {}",
                cashpilot_config::redact_message_naming_dir(&msg, &data_dir)
            );
            return Some(ExitCode::FAILURE);
        }
    };
    let interval_mins = u32::try_from(settings.collect_interval_minutes)
        .ok()
        .and_then(NonZeroU32::new)
        .unwrap_or_else(|| NonZeroU32::new(60).unwrap());
    let sched_cfg = SchedulerConfig {
        collection_interval_minutes: interval_mins,
        collection_timeout: settings
            .collect_timeout_seconds
            .filter(|s| s.is_finite() && *s > 0.0)
            .and_then(|s| Duration::try_from_secs_f64(s).ok()),
        updates_enabled: settings.update_check,
        enabled_jobs: Some(IMPLEMENTED_JOBS),
    };
    let stamps = ServerStoreStamps::new(store.clone());
    let jobs = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("start the runtime");
    let exit_code = runtime.block_on(async move {
        // Keep `store` alive across the entire serve loop so its process-lifetime MigrateLock is held.
        let _store_guard = store;
        // Register SIGTERM before startup steps emit readiness logs so a signal arriving
        // immediately after startup is always handled cleanly.
        #[cfg(unix)]
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        let (handle, owner) = driver_with_steps(
            sched_cfg,
            IMPLEMENTED_STARTUP_STEPS,
            jobs,
            stamps,
            system_clock(),
        );
        let mut owner_task = tokio::spawn(owner);
        #[cfg(unix)]
        let terminate = async {
            if let Some(ref mut sig) = sigterm {
                sig.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();
        let outcome = tokio::select! {
            res = &mut owner_task => res,
            _ = tokio::signal::ctrl_c() => {
                handle.shutdown();
                owner_task.await
            }
            _ = terminate => {
                handle.shutdown();
                owner_task.await
            }
        };
        match outcome {
            Ok(report) if report.failed_steps.is_empty() => ExitCode::SUCCESS,
            Ok(report) => {
                eprintln!("server startup steps failed: {:?}", report.failed_steps);
                ExitCode::FAILURE
            }
            Err(err) => {
                eprintln!("server scheduler task panicked: {err}");
                ExitCode::FAILURE
            }
        }
    });
    Some(exit_code)
}

/// `restore-backup <name>` (e.g. `restore-backup pre-4.0.0`).
/// Resolves `data_dir` through the same `ServerSettings` schema parser as normal startup.
fn restore_backup_command(env: &Env) -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "restore-backup" {
        return None;
    }
    let Some(name) = args.next().and_then(|s| s.into_string().ok()) else {
        eprintln!("usage: cashpilot-server restore-backup <backup-name>");
        return Some(ExitCode::from(64));
    };
    if args.next().is_some() {
        eprintln!("usage: cashpilot-server restore-backup <backup-name>");
        return Some(ExitCode::from(64));
    }
    let data_dir = ServerSettings::read(env).data_dir;
    let display_dir = data_dir.display().to_string();
    let key_file_env = std::env::var_os("CASHPILOT_ENCRYPTION_KEY_FILE");
    let key_env = std::env::var("CASHPILOT_ENCRYPTION_KEY").ok();
    let had_live_key_path = std::fs::symlink_metadata(data_dir.join(FERNET_KEY_FILENAME)).is_ok();
    let had_usable_live_key =
        data_key_has_usable_copy(&data_dir.join(FERNET_KEY_FILENAME)).unwrap_or(true);
    let policy = match key_policy(key_file_env.as_deref(), key_env.as_deref(), &data_dir) {
        Ok(policy) => policy,
        Err(msg) => {
            eprintln!(
                "restore-backup failed: {}",
                cashpilot_config::redact_message_naming_dir(&msg, &data_dir)
            );
            return Some(ExitCode::FAILURE);
        }
    };
    let active_key =
        match active_key_for_policy(policy, key_file_env.as_deref(), key_env.as_deref()) {
            Ok(key) => key,
            Err(msg) => {
                eprintln!(
                    "restore-backup failed: {}",
                    cashpilot_config::redact_message_naming_dir(&msg, &data_dir)
                );
                return Some(ExitCode::FAILURE);
            }
        };
    let keep_live: &[&str] = if policy.is_some() {
        &[FERNET_KEY_FILENAME]
    } else {
        &[]
    };
    match restore_server_backup_keeping_live_where(
        &data_dir,
        &name,
        keep_live,
        |_rel, backup_file| {
            active_key
                .as_ref()
                .is_some_and(|key| file_matches_fernet_key(backup_file, key))
        },
    ) {
        Ok(report) => {
            let key_violates_policy = if !had_live_key_path {
                !matches!(
                    std::fs::symlink_metadata(data_dir.join(FERNET_KEY_FILENAME)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound
                )
            } else if !had_usable_live_key {
                data_key_has_usable_copy(&data_dir.join(FERNET_KEY_FILENAME)).unwrap_or(true)
            } else {
                false
            };
            if policy.is_some() && key_violates_policy {
                eprintln!(
                    "restore-backup failed: {} is present after restore even though key separation policy requires it to remain absent",
                    FERNET_KEY_FILENAME
                );
                return Some(ExitCode::FAILURE);
            }
            let manifest = &report.manifest;
            println!(
                "Restored backup '{}' ({} files) into {}",
                name,
                manifest.files.len() - report.kept_live.len(),
                Redacted(&display_dir)
            );
            for kept in &report.kept_live {
                match policy {
                    Some(KeyPolicy::ExternalFile) => println!(
                        "Skipped {kept}: CASHPILOT_ENCRYPTION_KEY_FILE points outside the data directory, so the key stays there"
                    ),
                    Some(KeyPolicy::EnvironmentOnly) => println!(
                        "Skipped {kept}: CASHPILOT_ENCRYPTION_KEY supplies the key and the data directory has no {FERNET_KEY_FILENAME} copy, so restore does not add one"
                    ),
                    Some(KeyPolicy::Recorded(_)) => println!(
                        "Skipped {kept}: backups/{KEY_POLICY_FILENAME} records that this server keeps its encryption key outside the data directory, so restore does not add a copy"
                    ),
                    None => println!("Kept the live {kept}"),
                }
            }
            Some(ExitCode::SUCCESS)
        }
        Err(error) => {
            let msg = error.to_string();
            eprintln!(
                "restore-backup failed: {}",
                cashpilot_config::redact_message_naming_dir(&msg, &data_dir)
            );
            Some(ExitCode::FAILURE)
        }
    }
}

/// Where the operator keeps the encryption key instead of `<data_dir>/.fernet_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyPolicy {
    /// `CASHPILOT_ENCRYPTION_KEY_FILE` names a file outside the data directory.
    ExternalFile,
    /// `CASHPILOT_ENCRYPTION_KEY` holds a valid key and the data directory has no copy.
    EnvironmentOnly,
    /// No key env vars were passed to `restore-backup`, `<data_dir>/.fernet_key` is absent, and
    /// `backups/.key_policy` records that the server runs with its key outside the data folder.
    Recorded(RecordedKeyPolicy),
}

/// Classification of `CASHPILOT_ENCRYPTION_KEY_FILE` relative to `data_dir`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyFileLocation {
    /// Provably inside `data_dir`: restore puts the key back from the snapshot.
    InsideDataDir,
    /// Provably outside `data_dir`: restore must validate the external key file and keep copies out.
    OutsideDataDir,
    /// Path (or `data_dir`) could not be resolved (for example, a missing file whose parent folder
    /// is also missing, such as `/run/secrets/...` when the secret mount is absent). Fail closed.
    Unresolvable,
}

/// The key policy restore must keep, if any. A restore must not write the snapshot's
/// `.fernet_key` back when the operator moved the key out of the data directory on purpose,
/// either to an external file or to the environment variable alone (a restored file would
/// outrank the variable and put a key copy next to the database again). When the active key is
/// supplied via `CASHPILOT_ENCRYPTION_KEY_FILE` or `CASHPILOT_ENCRYPTION_KEY`, restore also
/// skips any custom-named copy of that key in the snapshot; when `restore-backup` runs offline
/// without key environment variables, `backups/.key_policy` carries the service's separation
/// policy forward for `.fernet_key` while `<data_dir>/.fernet_key` is absent (no key bytes are
/// available in that offline mode to match custom-named copies).
fn key_policy(
    key_file_env: Option<&std::ffi::OsStr>,
    key_env: Option<&str>,
    data_dir: &Path,
) -> Result<Option<KeyPolicy>, String> {
    let key_file = key_file_env
        .map(|raw| match raw.to_str() {
            Some(text) => std::path::PathBuf::from(text.trim()),
            None => std::path::PathBuf::from(raw),
        })
        .filter(|path| !path.as_os_str().is_empty());
    // A key file setting is explicit: the resolver reads that file and nothing else, so the
    // environment-only policy never applies beside it. Only a path that provably resolves inside
    // the data directory gets its key restored; an unresolvable path (e.g. missing parent folder
    // like `/run/secrets/...`) refuses before staging.
    if let Some(path) = key_file {
        return match classify_key_file_location(&path, data_dir) {
            KeyFileLocation::InsideDataDir => Ok(None),
            KeyFileLocation::OutsideDataDir => Ok(Some(KeyPolicy::ExternalFile)),
            KeyFileLocation::Unresolvable => Err(
                match cashpilot_config::secrets::read_key_file(&path) {
                    Err(e) => format!(
                        "CASHPILOT_ENCRYPTION_KEY_FILE could not be read before restore: {e}; provide or mount the secret file, or unset CASHPILOT_ENCRYPTION_KEY_FILE before running restore-backup"
                    ),
                    Ok(_) => "CASHPILOT_ENCRYPTION_KEY_FILE path could not be resolved against the data directory; provide a resolvable key file path, or unset CASHPILOT_ENCRYPTION_KEY_FILE before running restore-backup"
                        .to_owned(),
                },
            ),
        };
    }
    let live_copy = data_key_has_usable_copy(&data_dir.join(FERNET_KEY_FILENAME)).map_err(|e| {
        format!(
            "{FERNET_KEY_FILENAME} could not be read before restore ({e}); fix its permissions or remove it before running restore-backup"
        )
    })?;
    let trimmed_key_env = key_env.map(str::trim).filter(|k| !k.is_empty());
    if let Some(raw) = trimmed_key_env {
        if FernetKey::from_base64(raw).is_ok() {
            return Ok((!live_copy).then_some(KeyPolicy::EnvironmentOnly));
        }
        if !live_copy && read_recorded_key_policy_strict(data_dir)?.is_some() {
            return Err(format!(
                "CASHPILOT_ENCRYPTION_KEY is not a valid Fernet key, and backups/{KEY_POLICY_FILENAME} records that this server keeps its encryption key outside the data directory; fix CASHPILOT_ENCRYPTION_KEY or unset it before running restore-backup"
            ));
        }
        return Ok(None);
    }
    if !live_copy && let Some(recorded) = read_recorded_key_policy_strict(data_dir)? {
        return Ok(Some(KeyPolicy::Recorded(recorded)));
    }
    Ok(None)
}

/// Resolve the active key bytes for content-based key copy skipping during restore, when
/// available in the restore process's environment.
///
/// For `KeyPolicy::ExternalFile`, a missing, unreadable, empty, or invalid key file fails before
/// staging so a snapshot with a custom-named copy of the active key cannot silently write it back
/// beside the database. For `KeyPolicy::Recorded`, no key environment was supplied and `Ok(None)`
/// preserves the documented `.fernet_key`-only offline behavior.
fn active_key_for_policy(
    policy: Option<KeyPolicy>,
    key_file_env: Option<&std::ffi::OsStr>,
    key_env: Option<&str>,
) -> Result<Option<FernetKey>, String> {
    let Some(policy) = policy else {
        return Ok(None);
    };
    match policy {
        KeyPolicy::ExternalFile => {
            let path = key_file_env
                .map(|raw| match raw.to_str() {
                    Some(text) => std::path::PathBuf::from(text.trim()),
                    None => std::path::PathBuf::from(raw),
                })
                .filter(|path| !path.as_os_str().is_empty())
                .ok_or_else(|| "CASHPILOT_ENCRYPTION_KEY_FILE is empty".to_owned())?;
            let raw = cashpilot_config::secrets::read_key_file(&path).map_err(|e| {
                format!(
                    "CASHPILOT_ENCRYPTION_KEY_FILE could not be read before restore: {e}; provide or mount the secret file, or unset CASHPILOT_ENCRYPTION_KEY_FILE before running restore-backup"
                )
            })?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(
                    "CASHPILOT_ENCRYPTION_KEY_FILE is empty; refusing restore before staging. Provide a valid key file or unset CASHPILOT_ENCRYPTION_KEY_FILE before running restore-backup"
                        .to_owned(),
                );
            }
            let key = FernetKey::from_base64(trimmed).map_err(|_| {
                "CASHPILOT_ENCRYPTION_KEY_FILE does not contain a valid Fernet key; refusing restore before staging. Fix the key file or unset CASHPILOT_ENCRYPTION_KEY_FILE before running restore-backup"
                    .to_owned()
            })?;
            Ok(Some(key))
        }
        KeyPolicy::EnvironmentOnly => Ok(key_env
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .and_then(|k| FernetKey::from_base64(k).ok())),
        KeyPolicy::Recorded(_) => Ok(None),
    }
}

/// Classify `key_file` relative to `data_dir`. The key resolver reads a relative path against
/// the current directory, so this does too (an empty parent is the current directory). Dangling
/// symlinks are followed by target rather than classified by their parent folder. When either
/// path cannot be resolved (for example, both the file and its parent folder are missing), this
/// returns `KeyFileLocation::Unresolvable` so `restore-backup` fails closed.
fn classify_key_file_location(key_file: &Path, data_dir: &Path) -> KeyFileLocation {
    if key_file.as_os_str().is_empty() {
        return KeyFileLocation::Unresolvable;
    }
    let resolve = |p: &Path| {
        if let Ok(canon) = std::fs::canonicalize(p) {
            return Some(canon);
        }
        let mut current = p.to_path_buf();
        for _ in 0..40 {
            match std::fs::symlink_metadata(&current) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let parent = current
                        .parent()
                        .filter(|d| !d.as_os_str().is_empty())
                        .unwrap_or(Path::new("."));
                    return Some(
                        std::fs::canonicalize(parent)
                            .ok()?
                            .join(current.file_name()?),
                    );
                }
                Ok(meta) if meta.file_type().is_symlink() => {
                    let target = std::fs::read_link(&current).ok()?;
                    current = if target.is_absolute() {
                        target
                    } else {
                        current
                            .parent()
                            .filter(|d| !d.as_os_str().is_empty())
                            .unwrap_or(Path::new("."))
                            .join(target)
                    };
                    if let Ok(canon) = std::fs::canonicalize(&current) {
                        return Some(canon);
                    }
                }
                _ => return None,
            }
        }
        None
    };
    match (resolve(key_file), std::fs::canonicalize(data_dir).ok()) {
        (Some(key), Some(data)) if key.starts_with(&data) => KeyFileLocation::InsideDataDir,
        (Some(_), Some(_)) => KeyFileLocation::OutsideDataDir,
        _ => KeyFileLocation::Unresolvable,
    }
}

/// `check [--upgrade] [--json]`. Reads the arguments as OS strings, so one
/// that is not UTF-8 is a usage error, and leaves every other command line to
/// its own parser.
fn check_command(env: &Env, hostname: &str) -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "check" {
        return None;
    }
    let code = match args
        .map(|arg| arg.into_string())
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(args) => {
            let (output, code) = check::run(check::Role::Server, &args, env, hostname);
            print!("{output}");
            code
        }
        Err(_) => {
            eprintln!("usage: cashpilot-server check [--upgrade] [--json]");
            64
        }
    };
    Some(ExitCode::from(code))
}

async fn configure(proxies: Vec<IpNet>, metrics: bool) -> impl FnOnce(Router) -> Router {
    #[cfg(feature = "demo")]
    let demo = demo::routes().await;
    let version = version_routes(VersionInfo::server(
        env!("CARGO_PKG_VERSION"),
        vec!["protocol_v1".into()],
    ));
    move |routes: Router| {
        let routes = routes.merge(version);
        #[cfg(feature = "demo")]
        let routes = routes.merge(demo);
        base_path::apply(routes, proxies, metrics)
    }
}

#[cfg(all(test, not(feature = "demo")))]
#[tokio::test]
async fn default_build_serves_only_health() {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use tower::ServiceExt;

    let health = cashpilot_health::routes(|| async { None::<(Server, _)> });
    let wrap = configure(Vec::new(), false).await;
    let app = wrap(health);
    for (path, status) in [
        ("/api/health", StatusCode::SERVICE_UNAVAILABLE),
        ("/api/version", StatusCode::OK),
        ("/_demo", StatusCode::NOT_FOUND),
        ("/_demo/dashboard.json", StatusCode::NOT_FOUND),
        ("/_demo/api/earnings/summary", StatusCode::NOT_FOUND),
        ("/_demo/api/earnings/daily", StatusCode::NOT_FOUND),
        ("/_demo/api/earnings/breakdown", StatusCode::NOT_FOUND),
        ("/_demo/api/earnings/history", StatusCode::NOT_FOUND),
        ("/_demo/api/earnings/income.csv", StatusCode::NOT_FOUND),
        ("/api/earnings/summary", StatusCode::NOT_FOUND),
        ("/api/earnings/daily", StatusCode::NOT_FOUND),
        ("/api/earnings/breakdown", StatusCode::NOT_FOUND),
        ("/api/earnings/history", StatusCode::NOT_FOUND),
        ("/api/earnings/income.csv", StatusCode::NOT_FOUND),
    ] {
        let request = Request::get(path)
            .header(header::COOKIE, "cp-lang=ar")
            .header(header::ACCEPT_LANGUAGE, "de")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), status, "{path}");
        assert!(!response.headers().contains_key(header::CONTENT_LANGUAGE));
        assert!(!response.headers().contains_key(header::VARY));
        if path == "/api/version" {
            let body = axum::body::to_bytes(response.into_body(), 1024 * 64)
                .await
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["features"], serde_json::json!(["protocol_v1"]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{KeyFileLocation, KeyPolicy, classify_key_file_location, key_policy};
    use std::path::Path;

    /// A bare relative key file name that does not exist yet resolves against the current
    /// directory, like the key resolver; one whose parent is also missing is `Unresolvable`
    /// and causes `key_policy` to fail closed. Every data and key folder is made here, so the
    /// answer never depends on the checkout location.
    #[test]
    fn key_file_resolves_like_the_key_resolver() {
        let cwd = std::env::current_dir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let data = base.path().join("data");
        let keys = base.path().join("keys");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&keys).unwrap();
        assert_eq!(
            classify_key_file_location(Path::new("no-such-key-file-1451"), &cwd),
            KeyFileLocation::InsideDataDir
        );
        assert_eq!(
            classify_key_file_location(Path::new("/no/such/parent/1451/key.txt"), &data),
            KeyFileLocation::Unresolvable
        );
        let unresolvable_err = key_policy(
            Some(std::ffi::OsStr::new("/no/such/parent/1451/key.txt")),
            None,
            &data,
        )
        .unwrap_err();
        assert!(
            unresolvable_err.contains("CASHPILOT_ENCRYPTION_KEY_FILE")
                && unresolvable_err.contains("unset"),
            "unexpected error: {unresolvable_err}"
        );
        // The same bare name, read against the current directory, is outside a new folder.
        assert_eq!(
            classify_key_file_location(Path::new("no-such-key-file-1451"), &data),
            KeyFileLocation::OutsideDataDir
        );
        // Control: a key file in a sibling folder is outside; one in the data folder is not.
        assert_eq!(
            classify_key_file_location(&keys.join("key-1451.txt"), &data),
            KeyFileLocation::OutsideDataDir
        );
        assert_eq!(
            classify_key_file_location(&data.join("key-1451.txt"), &data),
            KeyFileLocation::InsideDataDir
        );
    }

    /// CodeRabbit (#1451, main.rs:129): a dangling symlink is classified by where it points,
    /// never by its parent folder. One that points at the data folder's missing key is inside,
    /// so restore puts the key back where the configured path reads it.
    #[cfg(unix)]
    #[test]
    fn dangling_symlink_is_not_classified_by_its_parent() {
        let base = tempfile::tempdir().unwrap();
        let data = base.path().join("data");
        let secrets = base.path().join("secrets");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&secrets).unwrap();
        let link = secrets.join("key");
        std::os::unix::fs::symlink(data.join(".fernet_key"), &link).unwrap();
        assert_eq!(
            classify_key_file_location(&link, &data),
            KeyFileLocation::InsideDataDir
        );
        // Control: once the target exists the link resolves, and it is inside.
        std::fs::write(data.join(".fernet_key"), b"k").unwrap();
        assert_eq!(
            classify_key_file_location(&link, &data),
            KeyFileLocation::InsideDataDir
        );
        // Control: a link to a real file outside is outside.
        std::fs::write(secrets.join("real"), b"k").unwrap();
        let outside = secrets.join("outside");
        std::os::unix::fs::symlink(secrets.join("real"), &outside).unwrap();
        assert_eq!(
            classify_key_file_location(&outside, &data),
            KeyFileLocation::OutsideDataDir
        );
        // Control: a dangling link whose target parent is missing is unresolvable (fail closed).
        let broken = secrets.join("broken");
        std::os::unix::fs::symlink(Path::new("/no/such/parent/1451/key.txt"), &broken).unwrap();
        assert_eq!(
            classify_key_file_location(&broken, &data),
            KeyFileLocation::Unresolvable
        );
    }

    /// CodeRabbit (#1451, architecture Minor): with the key only in CASHPILOT_ENCRYPTION_KEY
    /// and no copy in the data folder, restore keeps it that way. A live copy, a blank or an
    /// invalid value restores the key as before.
    #[test]
    fn environment_only_key_policy_is_kept() {
        let base = tempfile::tempdir().unwrap();
        let data = base.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let key = "A".repeat(43) + "=";
        assert_eq!(
            key_policy(None, Some(&format!(" {key}\n")), &data),
            Ok(Some(KeyPolicy::EnvironmentOnly))
        );
        assert_eq!(key_policy(None, Some("   "), &data), Ok(None));
        assert_eq!(key_policy(None, Some("not-a-key"), &data), Ok(None));
        assert_eq!(key_policy(None, None, &data), Ok(None));
        std::fs::write(data.join(".fernet_key"), &key).unwrap();
        assert_eq!(key_policy(None, Some(&key), &data), Ok(None));
        // The external file wins over the environment, as in the key resolver.
        let external = base.path().join("key.txt");
        assert_eq!(
            key_policy(Some(external.as_os_str()), Some(&key), &data),
            Ok(Some(KeyPolicy::ExternalFile))
        );
    }

    /// Round 3 review (blocker 3): a key file setting inside the data directory beside a valid
    /// CASHPILOT_ENCRYPTION_KEY still selects that file, which the resolver then requires, so
    /// restore must put the key back. The same holds for a dangling link to the internal key.
    /// A blank file setting counts as unset.
    #[cfg(unix)]
    #[test]
    fn key_file_setting_beside_the_environment_key_restores_the_key() {
        let base = tempfile::tempdir().unwrap();
        let data = base.path().join("data");
        let secrets = base.path().join("secrets");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&secrets).unwrap();
        let key = "A".repeat(43) + "=";
        let internal = data.join(".fernet_key");
        assert_eq!(
            key_policy(Some(internal.as_os_str()), Some(&key), &data),
            Ok(None)
        );
        let link = secrets.join("key");
        std::os::unix::fs::symlink(&internal, &link).unwrap();
        assert_eq!(
            key_policy(Some(link.as_os_str()), Some(&key), &data),
            Ok(None)
        );
        assert_eq!(
            key_policy(Some(std::ffi::OsStr::new("  ")), Some(&key), &data),
            Ok(Some(KeyPolicy::EnvironmentOnly))
        );
    }
}
