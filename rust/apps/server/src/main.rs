use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, Redacted, ServerSettings, check};
use cashpilot_health::{Server, run_disposable};
use cashpilot_scheduler::Config as SchedulerConfig;
use cashpilot_scheduler_runtime::{Report as SchedulerReport, driver_with_steps, system_clock};
use cashpilot_server::{captcha, configure, listener};
use cashpilot_server_jobs::{
    IMPLEMENTED_JOBS, IMPLEMENTED_STARTUP_STEPS, NotifyConfig, ServerJobs, ServerStoreStamps,
};
use cashpilot_store_server::{
    FERNET_KEY_FILENAME, FernetKey, KEY_POLICY_FILENAME, OpenOptions, RecordedKeyPolicy,
    ServerStore, data_key_has_usable_copy, file_matches_fernet_key,
    read_recorded_key_policy_strict, restore_server_backup_keeping_live_where,
};
use std::ffi::OsString;
use std::net::IpAddr;
use std::num::NonZeroU32;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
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
    if let Some(code) = cashpilot_server::users_cli::maybe_run_cli(&env) {
        return code;
    }
    if let Some(code) = backup_command() {
        return code;
    }
    let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let is_serve = raw_args.first().and_then(|a| a.to_str()) == Some("serve");
    let is_disposable = !is_serve && raw_args.iter().any(|a| a == "--disposable");

    // Bare start without a subcommand stays gated so data_dir stays untouched until B18 default switch.
    if !is_disposable && !is_serve {
        eprintln!(
            "usage: cashpilot-server <serve [--host IP] [--port PORT]|check|restore-backup|users|backup|--disposable>"
        );
        return ExitCode::from(64);
    }

    let serve_bind = if is_serve {
        match parse_serve_args(&raw_args) {
            Ok(pair) => Some(pair),
            Err(msg) => {
                eprintln!("{msg}");
                return ExitCode::from(64);
            }
        }
    } else {
        None
    };

    // The start runs the same evaluation as check, so both refuse alike.
    let (report, settings) = check::server(&env);
    for finding in report.startup_lines() {
        eprintln!("{finding}");
    }
    let Some(settings) = settings else {
        return ExitCode::FAILURE;
    };
    // 3.x `captcha.check_startup()` (app/main.py:3847-3849): `check` already
    // refused a provider without both keys; a setting that still cannot build
    // a working check refuses here, never starts without it.
    match captcha::Config::from_settings(&settings) {
        Ok(config) => captcha::install(config),
        Err(error) => {
            eprintln!("server startup refused: {error}");
            return ExitCode::FAILURE;
        }
    }

    cashpilot_server::store_bridge::install_release(&settings.common.version);
    if is_disposable {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("start the runtime");
        let proxies = settings.base_path_proxies;
        let metrics = settings.metrics_enabled;
        return match runtime.block_on(async {
            install_sighup_ignore();
            run_disposable::<Server>(configure(proxies, metrics).await).await
        }) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }

    let (bind_ip, ui_port) = serve_bind.expect("serve arguments parsed");
    run_serve(env, settings, bind_ip, ui_port)
}

fn backup_command() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "backup" {
        return None;
    }
    let rest: Vec<String> = match args.map(|a| a.into_string()).collect() {
        Ok(v) => v,
        Err(_) => {
            eprintln!("usage: cashpilot-server backup <keygen | decrypt BUNDLE --out DIR>");
            return Some(ExitCode::from(2));
        }
    };
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    let mut reader = cashpilot_socket_policy::priv_drop::read_secret_line;
    let code = cashpilot_backup::cli::run(&rest, &mut stdout, &mut stderr, &mut reader);
    Some(ExitCode::from(code))
}

fn parse_serve_args(raw_args: &[OsString]) -> Result<(IpAddr, u16), String> {
    const SERVE_USAGE: &str = "usage: cashpilot-server serve [--host IP] [--port PORT]";
    let args: Vec<String> = raw_args
        .iter()
        .map(|arg| arg.clone().into_string())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| SERVE_USAGE.to_owned())?;
    let mut bind_ip = listener::default_bind_ip();
    let mut port = listener::DEFAULT_UI_PORT;
    let mut i = 0;
    if args.first().map(String::as_str) == Some("serve") {
        i = 1;
    }
    while i < args.len() {
        match args[i].as_str() {
            "--host" => {
                let raw = args.get(i + 1).ok_or_else(|| SERVE_USAGE.to_owned())?;
                bind_ip = raw
                    .parse::<IpAddr>()
                    .map_err(|_| format!("invalid --host IP address: {raw}"))?;
                i += 2;
            }
            "--port" => {
                let raw = args.get(i + 1).ok_or_else(|| SERVE_USAGE.to_owned())?;
                port = raw
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --port value: {raw}"))?;
                i += 2;
            }
            other => {
                return Err(format!("unknown argument {other:?}; {SERVE_USAGE}"));
            }
        }
    }
    Ok((bind_ip, port))
}

#[cfg(unix)]
struct ShutdownSignals {
    sigterm: Option<tokio::signal::unix::Signal>,
    sigint: Option<tokio::signal::unix::Signal>,
}

/// Ignore SIGHUP on Unix so `kill -HUP` does not terminate the server under `init: true`
/// (in 3.x SIGHUP was harmless; in 4.0 the catalog is compiled in).
fn install_sighup_ignore() {
    #[cfg(unix)]
    if let Ok(mut sighup) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) {
        tokio::spawn(async move { while sighup.recv().await.is_some() {} });
    }
}

#[cfg(unix)]
impl ShutdownSignals {
    fn install() -> Self {
        install_sighup_ignore();
        Self {
            sigterm: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok(),
            sigint: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok(),
        }
    }

    async fn wait(&mut self) {
        let term = async {
            if let Some(ref mut sig) = self.sigterm {
                sig.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let int = async {
            if let Some(ref mut sig) = self.sigint {
                sig.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = term => {}
            _ = int => {}
        }
    }
}

/// Windows: the Ctrl-C listener is registered in `install()` (called under
/// `runtime.enter()` before `ServerStore::open`), so a Ctrl-C during open is caught
/// by the clean-exit path instead of the console default handler. `tokio::signal::ctrl_c()`
/// would register only on its first poll, after open returns.
#[cfg(windows)]
struct ShutdownSignals {
    ctrl_c: Option<tokio::signal::windows::CtrlC>,
}

#[cfg(windows)]
impl ShutdownSignals {
    fn install() -> Self {
        Self {
            ctrl_c: tokio::signal::windows::ctrl_c().ok(),
        }
    }

    async fn wait(&mut self) {
        match self.ctrl_c {
            Some(ref mut ctrl_c) => {
                ctrl_c.recv().await;
            }
            None => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
struct ShutdownSignals;

#[cfg(not(any(unix, windows)))]
impl ShutdownSignals {
    fn install() -> Self {
        Self
    }

    async fn wait(&mut self) {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn check_scheduler_outcome(
    outcome: Result<SchedulerReport, tokio::task::JoinError>,
    require_clean_start: bool,
) -> ExitCode {
    match outcome {
        Ok(report) if report.failed_steps.is_empty() => {
            if require_clean_start {
                eprintln!("server scheduler exited before startup completed");
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Ok(report) => {
            eprintln!("server startup steps failed: {:?}", report.failed_steps);
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("server scheduler task panicked: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Endpoint overrides for the server's jobs. A release build has none: the quote jobs
/// always reach the real CoinGecko and Frankfurter hosts, and no setting, flag or
/// environment variable can redirect or disable them. Only a binary compiled with the
/// `test-endpoints` feature in a debug build, which this package's own integration tests
/// enable through a dev-dependency on itself, reads `CASHPILOT_TEST_QUOTES_BASE` so a spawned
/// test server talks to a local mock instead of the internet; it says so on stderr. A release
/// build never compiles the redirect, with or without the feature (`--all-features` and
/// `cargo test --release` included), so a release artifact cannot carry it.
fn quote_endpoints() -> EndpointOverrides {
    #[cfg(all(feature = "test-endpoints", debug_assertions))]
    {
        use cashpilot_server_jobs::jobs::exchange_rates::{OVERRIDE_CRYPTO_KEY, OVERRIDE_FIAT_KEY};
        if let Some(base) = std::env::var_os("CASHPILOT_TEST_QUOTES_BASE") {
            let base = base.to_string_lossy().into_owned();
            eprintln!("cashpilot-server: test-endpoints build, quotes from {base}");
            return EndpointOverrides::new()
                .with_base(OVERRIDE_CRYPTO_KEY, &base)
                .with_base(OVERRIDE_FIAT_KEY, &base);
        }
    }
    EndpointOverrides::new()
}

/// Bound runtime teardown after `block_on` returns so an unfinished blocking task (such as
/// building `ipgeo.sqlite.tmp`) cannot stall exit past Docker's 10 s stop grace period.
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(750);

fn shutdown_runtime(runtime: tokio::runtime::Runtime) {
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
}

/// `serve`: open the real `ServerStore` once (keeping the store and its process-lifetime lock
/// alive for the entire process lifetime), install signal handlers, run `IMPLEMENTED_STARTUP_STEPS`
/// and start the durable scheduler (`IMPLEMENTED_JOBS`), bind the authenticated HTTP UI and Fleet
/// TLS listeners sharing the same store, announce readiness, and run both until shutdown.
fn run_serve(env: Env, settings: ServerSettings, bind_ip: IpAddr, ui_port: u16) -> ExitCode {
    let data_dir = settings.common.data_dir.clone();
    if let Err(error) = std::fs::create_dir_all(&data_dir) {
        let msg = format!("create data_dir: {error}");
        eprintln!(
            "server startup failed: {}",
            cashpilot_config::redact_message_naming_dir(&msg, &data_dir)
        );
        return ExitCode::FAILURE;
    }

    // Build the runtime and install SIGTERM/SIGINT handlers BEFORE `ServerStore::open`
    // (which may run migrations/backups) so a signal arriving during open is caught and
    // exits 0 with the MigrateLock released rather than dying with exit code 143.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("start the runtime");
    let mut signals = {
        let _guard = runtime.enter();
        ShutdownSignals::install()
    };

    let opts = OpenOptions {
        key_file_env: env.raw("CASHPILOT_ENCRYPTION_KEY_FILE"),
        key_env: env.raw("CASHPILOT_ENCRYPTION_KEY"),
        allow_ephemeral_key: settings.allow_ephemeral_key,
        accept_unreadable_credentials: settings.accept_unreadable_credentials,
    };
    #[cfg(debug_assertions)]
    if let Some(delay_ms) = std::env::var("_TEST_STORE_OPEN_DELAY_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&ms| ms > 0)
    {
        eprintln!("cashpilot-server test: opening store (delay {delay_ms}ms)");
        std::thread::sleep(Duration::from_millis(delay_ms));
    }
    let (store, _open_report) = match ServerStore::open(&data_dir, opts) {
        Ok(opened) => opened,
        Err(error) => {
            let msg = error.to_string();
            eprintln!(
                "server startup failed: {}",
                cashpilot_config::redact_message_naming_dir(&msg, &data_dir)
            );
            return ExitCode::FAILURE;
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
        quote_endpoints(),
    )
    .with_notify(NotifyConfig::from_env(&env));
    let shared_settings = jobs.settings.clone();
    if let Err(err) =
        listener::bind_worker_caller(&env, &shared_settings, Arc::new(store.clone()), &jobs)
    {
        eprintln!("Warning: could not pre-bind worker caller: {err}");
    }

    let code = runtime.block_on(async move {
        // Keep `store` alive across the entire serve loop so its process-lifetime MigrateLock is held.
        let _store_guard = store.clone();

        // If SIGTERM/SIGINT arrived while `ServerStore::open` was running, exit cleanly now
        // (dropping `_store_guard` releases the MigrateLock).
        let signalled_during_open = tokio::select! {
            biased;
            _ = signals.wait() => true,
            _ = tokio::task::yield_now() => false,
        };
        if signalled_during_open {
            return ExitCode::SUCCESS;
        }

        let (handle, owner) = driver_with_steps(
            sched_cfg,
            IMPLEMENTED_STARTUP_STEPS,
            jobs.clone(),
            stamps,
            system_clock(),
        );
        let mut owner_task = tokio::spawn(owner);

        // Wait for all startup steps to complete and the scheduler loop to start.
        // Poll `owner_task` directly alongside `handle.snapshot()` so a failed startup step
        // or early scheduler exit is observed immediately without depending on channel drop.
        let startup_ok = tokio::select! {
            biased;
            _ = signals.wait() => {
                handle.shutdown();
                return check_scheduler_outcome(owner_task.await, false);
            }
            outcome = &mut owner_task => {
                return check_scheduler_outcome(outcome, true);
            }
            snap = handle.snapshot() => snap.is_ok(),
        };
        if !startup_ok {
            return check_scheduler_outcome(owner_task.await, true);
        }

        // Prepare and bind the HTTP UI + Fleet TLS listeners on the shared ServerStore
        // before emitting the readiness line.
        let prepared = match listener::prepare_with_store(
            &env,
            &shared_settings,
            Arc::new(store),
            bind_ip,
            ui_port,
            handle.clone(),
            &jobs,
        )
        .await
        {
            Ok(prepared) => prepared,
            Err(error) => {
                eprintln!("{error}");
                handle.shutdown();
                let _ = owner_task.await;
                return ExitCode::FAILURE;
            }
        };

        // A SIGTERM/SIGINT that arrived while the listeners were prepared (Fleet identity
        // load can wait) must not be followed by a readiness line: stop the prepared
        // listeners, stop the scheduler and exit cleanly instead.
        let shutdown_pending = tokio::select! {
            biased;
            _ = signals.wait() => true,
            _ = std::future::ready(()) => false,
        };
        if shutdown_pending {
            let _ = prepared.run(std::future::ready(())).await;
            handle.shutdown();
            return check_scheduler_outcome(owner_task.await, false);
        }

        eprintln!("cashpilot-server ready on {}", prepared.local_addr());

        #[cfg(debug_assertions)]
        if std::env::var_os("_TEST_SCHEDULER_END_WHILE_SERVING").is_some() {
            let test_handle = handle.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                test_handle.shutdown();
            });
        }

        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let mut http_task = tokio::spawn(prepared.run(async move {
            let _ = shutdown_rx.wait_for(|&stopped| stopped).await;
        }));

        let (http_res, owner_res) = tokio::select! {
            biased;
            _ = signals.wait() => {
                let _ = shutdown_tx.send(true);
                handle.shutdown();
                // A second SIGTERM/SIGINT during drain forces immediate exit. The OS releases
                // the process-held flock as the process terminates.
                let http_abort = http_task.abort_handle();
                let owner_abort = owner_task.abort_handle();
                tokio::select! {
                    biased;
                    _ = signals.wait() => {
                        http_abort.abort();
                        owner_abort.abort();
                        std::process::exit(1);
                    }
                    joined = async { tokio::join!(http_task, owner_task) } => joined,
                }
            }
            http_res = &mut http_task => {
                handle.shutdown();
                (http_res, owner_task.await)
            }
            owner_res = &mut owner_task => {
                let _ = shutdown_tx.send(true);
                // Nothing asked the scheduler to stop, so a clean return here is still a failure.
                if matches!(&owner_res, Ok(report) if report.failed_steps.is_empty()) {
                    eprintln!("server scheduler stopped unexpectedly while serving");
                    if tokio::time::timeout(
                        listener::DRAIN_TIMEOUT + Duration::from_millis(500),
                        &mut http_task,
                    )
                    .await
                    .is_err()
                    {
                        http_task.abort();
                    }
                    return ExitCode::FAILURE;
                }
                (http_task.await, owner_res)
            }
        };

        let http_ok = match http_res {
            Ok(Ok(())) => true,
            Ok(Err(error)) => {
                eprintln!("{error}");
                false
            }
            Err(err) => {
                eprintln!("server listener task panicked: {err}");
                false
            }
        };
        let owner_code = check_scheduler_outcome(owner_res, false);
        if http_ok && owner_code == ExitCode::SUCCESS {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    });
    shutdown_runtime(runtime);
    code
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

    #[test]
    fn shutdown_runtime_bounds_wait_for_blocking_tasks() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        runtime.spawn_blocking(move || {
            let _ = started_tx.send(());
            std::thread::sleep(std::time::Duration::from_secs(30));
        });
        started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("blocking task should start");
        let started = std::time::Instant::now();
        super::shutdown_runtime(runtime);
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(3),
            "bounded runtime shutdown should not wait for a 30s blocking task, took {elapsed:?}"
        );
    }
}
