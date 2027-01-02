use cashpilot_backup::{
    WORKER_4_1_FILENAMES, WORKER_RESTORE_RECORD_FILENAME, restore_worker_backup,
};
use cashpilot_config::{Env, Redacted, WorkerSettings, check};
use cashpilot_health::{Worker, run_disposable};
use cashpilot_socket_policy::{Profile, digest, patch_compose, policy, write_digest_file};
use cashpilot_worker_runtime::{
    DEFAULT_DOCKER_HOST, WorkerRuntime, WorkerRuntimeError, digest_path_for_endpoint, owner_migrate,
};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

fn main() -> ExitCode {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "gvisor-probe")
    {
        return gvisor_probe();
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "fence-helper")
    {
        let action = std::env::args().nth(2).unwrap_or_default();
        return cashpilot_worker::fence_helper::run_cli(&action);
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "isolation-probe")
    {
        let mode = std::env::args().nth(2).unwrap_or_default();
        return cashpilot_worker::isolation_probe::run_cli(&mode);
    }
    if let Some(code) = probe_health_command() {
        return code;
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "activity-probe")
    {
        return activity_probe_cli();
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "stun-ports")
    {
        let args: Vec<String> = std::env::args().skip(2).collect();
        return cashpilot_worker::stun_ports::run_cli(&args);
    }
    if let Some(code) = cashpilot_socket_policy::fix_owner::maybe_run_cli() {
        return ExitCode::from(code);
    }
    if let Some(code) = policy_command() {
        return code;
    }
    let env = Env::from_process();
    let hostname = check::hostname();
    if let Some(code) = check_command(&env, &hostname) {
        return code;
    }
    if let Some(code) = restore_backup_command(&env, &hostname) {
        return code;
    }
    if let Some(code) = migrate_owners_command() {
        return code;
    }
    if let Some(code) = backup_command() {
        return code;
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "retire")
    {
        return cashpilot_worker::retire::run_cli(&env, &hostname);
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "unpair")
    {
        return unpair_command(&env, &hostname);
    }
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let is_serve = raw_args.first().and_then(|a| a.to_str()) == Some("serve");
    let is_disposable = !is_serve && raw_args.iter().any(|a| a == "--disposable");

    if !is_disposable && !is_serve {
        eprintln!(
            "usage: cashpilot <serve|check|restore-backup|migrate-owners|policy|backup|retire|unpair|probe-health|--disposable>"
        );
        return ExitCode::from(64);
    }

    let serve_bind = if is_serve {
        let args: Vec<String> = match raw_args.into_iter().map(|a| a.into_string()).collect() {
            Ok(v) => v,
            Err(_) => {
                eprintln!(
                    "usage: cashpilot <serve|check|restore-backup|migrate-owners|policy|--disposable>"
                );
                return ExitCode::from(64);
            }
        };
        match parse_serve_args(&args) {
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
    let (report, settings) = check::worker(&env, &hostname);
    for finding in report.startup_lines() {
        eprintln!("{finding}");
    }
    let Some(settings) = settings else {
        return ExitCode::FAILURE;
    };

    if is_disposable {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("start the runtime");
        return match runtime.block_on(async {
            install_sighup_ignore();
            run_disposable::<Worker>(std::convert::identity).await
        }) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }

    let (bind_ip, port) = serve_bind.expect("serve args validated above");
    // The HTTP listener needs its own settings value; the same environment gives the same result.
    let Some(http_settings) = check::worker(&env, &hostname).1 else {
        return ExitCode::FAILURE;
    };
    let data_dir = settings.common.data_dir.clone();
    let docker_host = env
        .raw("DOCKER_HOST")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_DOCKER_HOST)
        .to_owned();
    let proxy_digest_override = env
        .raw("CP_PROXY_DIGEST_PATH")
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("start the runtime");
    run_to_end(
        runtime,
        run_serve(
            move || WorkerRuntime::start(settings, &docker_host),
            &data_dir,
            proxy_digest_override.as_deref(),
            cashpilot_worker::bind(&env, http_settings, bind_ip, port),
        ),
    )
}

/// As in the server: a name lookup that gets no answer goes on after its request gave up, and a
/// plain drop of the runtime waits for it without a limit. Docker kills the worker after 10 s.
/// A write on a blocking thread holds a cleanup task, so `run_serve` has waited for it already.
const RUNTIME_SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(750);

fn run_to_end<T>(runtime: tokio::runtime::Runtime, work: impl Future<Output = T>) -> T {
    let done = runtime.block_on(work);
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    done
}

/// `probe-health --port PORT`: the container's health check. It asks this container's own worker
/// for `GET /api/health`, which answers plain HTTP before and after pairing and holds no secret.
fn probe_health_command() -> Option<ExitCode> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first()? != "probe-health" {
        return None;
    }
    let port = match &args[1..] {
        [] => Some(cashpilot_worker::DEFAULT_WORKER_PORT),
        [flag, port] if flag == "--port" => port.to_str().and_then(|port| port.parse().ok()),
        _ => None,
    };
    let Some(port) = port else {
        eprintln!("usage: cashpilot probe-health [--port PORT]");
        return Some(ExitCode::from(64));
    };
    Some(match probe_health(port) {
        Ok(status) if status.contains(" 200 ") => ExitCode::SUCCESS,
        Ok(status) => {
            eprintln!("The worker is not healthy: {}", status.trim());
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("The worker does not answer on port {port}: {err}");
            ExitCode::FAILURE
        }
    })
}

/// The status line of the health answer.
fn probe_health(port: u16) -> io::Result<String> {
    use std::{io::BufRead, net::TcpStream, time::Duration};
    let limit = Duration::from_secs(3);
    let mut tcp = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), limit)?;
    tcp.set_read_timeout(Some(limit))?;
    tcp.set_write_timeout(Some(limit))?;
    tcp.write_all(b"GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")?;
    let mut line = String::new();
    io::BufReader::new(tcp).take(256).read_line(&mut line)?;
    Ok(line)
}

/// `unpair`: forget the pinned server, so this worker accepts plain HTTP again.
fn unpair_command(env: &Env, hostname: &str) -> ExitCode {
    let data_dir = WorkerSettings::read(env, hostname).data_dir;
    match cashpilot_worker::heartbeat::link::unpair(&data_dir) {
        Ok(true) => {
            println!(
                "Unpaired. The running worker notices within seconds. If its server still shows \
                 it as Pinned, press Back to Legacy there too."
            );
            ExitCode::SUCCESS
        }
        Ok(false) => {
            println!("This worker is not paired.");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("Could not unpair this worker: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Ignore SIGHUP on Unix so `kill -HUP` does not terminate the worker under `init: true`.
fn install_sighup_ignore() {
    #[cfg(unix)]
    if let Ok(mut sighup) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) {
        tokio::spawn(async move { while sighup.recv().await.is_some() {} });
    }
}

fn backup_command() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "backup" {
        return None;
    }
    let rest: Vec<String> = match args.map(|a| a.into_string()).collect() {
        Ok(v) => v,
        Err(_) => {
            eprintln!("usage: cashpilot backup <keygen | decrypt BUNDLE --out DIR>");
            return Some(ExitCode::from(2));
        }
    };
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    let mut reader = cashpilot_socket_policy::priv_drop::read_secret_line;
    let code = cashpilot_backup::cli::run(&rest, &mut stdout, &mut stderr, &mut reader);
    Some(ExitCode::from(code))
}

fn parse_serve_args(args: &[String]) -> Result<(std::net::IpAddr, u16), String> {
    let mut bind_ip = cashpilot_worker::default_bind_ip();
    let mut port = cashpilot_worker::DEFAULT_WORKER_PORT;
    let mut i = 0;
    if args.first().map(String::as_str) == Some("serve") {
        i = 1;
    }
    while i < args.len() {
        match args[i].as_str() {
            "--host" => {
                let raw = args.get(i + 1).ok_or_else(|| {
                    "usage: cashpilot [serve] [--host IP] [--port PORT]".to_owned()
                })?;
                bind_ip = raw
                    .parse()
                    .map_err(|_| format!("invalid --host IP address: {raw}"))?;
                i += 2;
            }
            "--port" => {
                let raw = args.get(i + 1).ok_or_else(|| {
                    "usage: cashpilot [serve] [--host IP] [--port PORT]".to_owned()
                })?;
                port = raw
                    .parse()
                    .map_err(|_| format!("invalid --port value: {raw}"))?;
                i += 2;
            }
            other => {
                return Err(format!(
                    "unknown argument {other:?}; usage: cashpilot <serve|check|restore-backup|migrate-owners|policy|--disposable>"
                ));
            }
        }
    }
    Ok((bind_ip, port))
}

/// `restore-backup <name>` (e.g. `restore-backup pre-4.0.0`).
/// Resolves `data_dir` through the same `WorkerSettings` schema parser as normal startup.
fn restore_backup_command(env: &Env, hostname: &str) -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "restore-backup" {
        return None;
    }
    let Some(name) = args.next().and_then(|s| s.into_string().ok()) else {
        eprintln!("usage: cashpilot restore-backup <backup-name>");
        return Some(ExitCode::from(64));
    };
    if args.next().is_some() {
        eprintln!("usage: cashpilot restore-backup <backup-name>");
        return Some(ExitCode::from(64));
    }
    let data_dir = WorkerSettings::read(env, hostname).data_dir;
    let display_dir = data_dir.display().to_string();
    match restore_worker_backup(&data_dir, &name) {
        Ok(report) => {
            let manifest = &report.manifest;
            println!(
                "Restored worker backup '{}' ({} files) into {}",
                name,
                manifest.files.len() - report.kept_live.len(),
                Redacted(&display_dir)
            );
            for kept in &report.kept_live {
                let live = data_dir.join(kept).exists();
                if kept.eq_ignore_ascii_case(WORKER_RESTORE_RECORD_FILENAME) {
                    if live {
                        println!(
                            "Kept the live {kept}: it holds services whose volume restore did not finish, and restoring /data does not roll volumes back"
                        );
                    } else {
                        println!(
                            "Did not restore {kept}: there is no live copy, so no volume restore is unfinished now, and restoring /data does not roll volumes back"
                        );
                    }
                } else if WORKER_4_1_FILENAMES
                    .iter()
                    .any(|name| kept.eq_ignore_ascii_case(name))
                {
                    println!(
                        "Did not restore {kept}: a pairing with the server never comes back from a backup"
                    );
                } else if live {
                    println!(
                        "Kept the live {kept}: it records the current Docker containers, and restoring /data does not roll containers back"
                    );
                } else {
                    println!(
                        "Did not restore {kept}: there is no live copy, so the current Docker containers have no such record, and restoring /data does not roll containers back"
                    );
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

/// `policy render [--profile default|ha] [--out <dir>] [--unraid-stderr]`
/// `policy digest`
/// `policy compose-patch [--passes 1|2]`
fn policy_command() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "policy" {
        return None;
    }
    let rest: Vec<String> = match args.map(|a| a.into_string()).collect() {
        Ok(v) => v,
        Err(_) => {
            eprintln!(
                "usage: cashpilot policy <render [--profile default|ha] [--out DIR] [--unraid-stderr] | digest | compose-patch [--passes 1|2]>"
            );
            return Some(ExitCode::from(64));
        }
    };
    let Some(sub) = rest.first().map(String::as_str) else {
        eprintln!(
            "usage: cashpilot policy <render [--profile default|ha] [--out DIR] [--unraid-stderr] | digest | compose-patch [--passes 1|2]>"
        );
        return Some(ExitCode::from(64));
    };

    let code = match sub {
        "digest" => {
            if rest.len() != 1 {
                eprintln!("usage: cashpilot policy digest");
                64
            } else {
                match digest() {
                    Ok(d) => {
                        println!("{d}");
                        0
                    }
                    Err(err) => {
                        eprintln!("cashpilot-worker policy digest: {err}");
                        1
                    }
                }
            }
        }
        "render" => run_policy_render(&rest[1..]),
        "compose-patch" => run_policy_compose_patch(&rest[1..]),
        other => {
            eprintln!(
                "unknown policy subcommand {other:?}; expected render, digest, or compose-patch"
            );
            64
        }
    };
    Some(ExitCode::from(code))
}

fn run_policy_render(args: &[String]) -> u8 {
    let mut profile = Profile::Default;
    let mut out_dir: Option<PathBuf> = None;
    let mut unraid_stderr = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("--profile requires a value (default or ha)");
                    return 64;
                };
                match Profile::parse(val) {
                    Ok(p) => profile = p,
                    Err(err) => {
                        eprintln!("{err}");
                        return 64;
                    }
                }
                i += 2;
            }
            "--out" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("--out requires a directory path");
                    return 64;
                };
                out_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--unraid-stderr" => {
                unraid_stderr = true;
                i += 1;
            }
            other => {
                eprintln!("unknown option {other:?}");
                return 64;
            }
        }
    }

    let rendered = match policy(profile) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("cashpilot-worker policy render: {err}");
            return 1;
        }
    };
    let fingerprint = match digest() {
        Ok(d) => d,
        Err(err) => {
            eprintln!("cashpilot-worker policy render: {err}");
            return 1;
        }
    };

    if let Some(dir) = out_dir {
        if let Err(err) = fs::create_dir_all(&dir) {
            eprintln!("failed to create {}: {err}", dir.display());
            return 1;
        }
        let yaml_path = dir.join("sockguard.yaml");
        if let Err(err) = fs::write(&yaml_path, &rendered) {
            eprintln!("failed to write {}: {err}", yaml_path.display());
            return 1;
        }
        let digest_path = dir.join("policy.digest");
        if let Err(err) = write_digest_file(&digest_path, &fingerprint) {
            eprintln!("failed to write {}: {err}", digest_path.display());
            return 1;
        }
        return 0;
    }

    if let Err(err) = io::stdout().write_all(rendered.as_bytes()) {
        eprintln!("failed to write policy: {err}");
        return 1;
    }
    if unraid_stderr {
        eprintln!("Proxy policy fingerprint: {fingerprint}");
    }
    0
}

fn run_policy_compose_patch(args: &[String]) -> u8 {
    let passes = match args {
        [] => None,
        [flag, val] if flag == "--passes" && (val == "1" || val == "2") => {
            Some(val.parse::<u32>().unwrap())
        }
        _ => {
            eprintln!("usage: python -m app.socket_policy [--passes 1|2] < compose.yml");
            return 2;
        }
    };
    let mut input = String::new();
    if let Err(err) = io::stdin().read_to_string(&mut input) {
        eprintln!("failed to read compose file from stdin: {err}");
        return 1;
    }
    match patch_compose(&input, passes) {
        Ok(output) => {
            if let Err(err) = io::stdout().write_all(output.as_bytes()) {
                eprintln!("failed to write patched compose file: {err}");
                return 1;
            }
            0
        }
        Err(err) => {
            eprintln!("{err}; take the compose file of this release instead");
            1
        }
    }
}

/// `migrate-owners`: the one-shot owner-label migration (3.x `python -m app.owner_migrate`), and
/// `migrate-copy`, the copy helper it starts in a throwaway container. `migrate-owners` ignores
/// further arguments, as 3.x does; `migrate-copy` takes `digest` for a read-only digest and
/// nothing after it.
fn migrate_owners_command() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    let code = match args.next()?.to_str()? {
        "migrate-owners" => owner_migrate::cli::migrate_owners(),
        "migrate-copy" => {
            let mode = args.next();
            if let Some(extra) = args.next() {
                eprintln!(
                    "migrate-copy: unknown argument {:?}",
                    extra.to_string_lossy()
                );
                return Some(ExitCode::from(1));
            }
            match mode.as_deref().map(|m| m.to_str()) {
                Some(None) => owner_migrate::cli::migrate_copy(Some("")),
                Some(Some(m)) => owner_migrate::cli::migrate_copy(Some(m)),
                None => owner_migrate::cli::migrate_copy(None),
            }
        }
        _ => return None,
    };
    Some(ExitCode::from(code))
}

/// `serve`: open the real `WorkerStore` (keeping the store and its process-lifetime lock alive
/// for the entire serve loop — never dropped), ping Docker, verify `policy.digest` when proxied
/// (warn only, never refuse), run initial container inventory, bind the HTTP socket, announce
/// readiness, and exit cleanly on SIGTERM or Ctrl-C.
async fn run_serve<F, B>(
    start_rt: F,
    data_dir: &Path,
    proxy_digest_override: Option<&str>,
    bind_http: B,
) -> ExitCode
where
    F: FnOnce() -> Result<WorkerRuntime, WorkerRuntimeError>,
    B: std::future::Future<Output = Result<cashpilot_worker::BoundWorker, String>>,
{
    // Install SIGHUP ignore (3.x handled SIGHUP harmlessly; under `init: true` an unhandled
    // SIGHUP would terminate the worker) and SIGTERM before `WorkerRuntime::start`.
    install_sighup_ignore();
    #[cfg(unix)]
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("install SIGTERM handler");

    // Keep `worker_rt` (and its `WorkerStore` + process-lifetime lock) alive until shutdown.
    let worker_rt = match start_rt() {
        Ok(rt) => rt,
        Err(err) => {
            let msg = err.to_string();
            eprintln!(
                "worker startup failed: {}",
                cashpilot_config::redact_message_naming_dir(&msg, data_dir)
            );
            return ExitCode::FAILURE;
        }
    };
    let digest_path = digest_path_for_endpoint(worker_rt.docker.endpoint(), proxy_digest_override);

    #[cfg(unix)]
    let summary_res = tokio::select! {
        biased;
        _ = sigterm.recv() => {
            drop(worker_rt);
            return ExitCode::SUCCESS;
        }
        res = worker_rt.startup_check(digest_path.as_deref()) => res,
    };
    #[cfg(not(unix))]
    let summary_res = worker_rt.startup_check(digest_path.as_deref()).await;

    let summary = match summary_res {
        Ok(summary) => Some(summary),
        // 3.x keeps serving the worker API in monitor-only mode when Docker is unreachable
        // (app/worker_api.py lifespan); only store and policy errors stop startup.
        Err(WorkerRuntimeError::Docker(err)) => {
            let msg = err.to_string();
            eprintln!(
                "Docker: monitor-only ({})",
                cashpilot_config::redact_message_naming_dir(&msg, data_dir)
            );
            None
        }
        Err(err) => {
            let msg = err.to_string();
            eprintln!(
                "worker startup failed: {}",
                cashpilot_config::redact_message_naming_dir(&msg, data_dir)
            );
            return ExitCode::FAILURE;
        }
    };
    let ready = match summary {
        Some(summary) => {
            if let Some(path) = digest_path.as_deref()
                && let Some(warning) = summary.policy.warning_message(path)
            {
                eprintln!("{warning}");
            }
            format!(
                "cashpilot-worker ready (managed containers: {})",
                summary.managed_containers
            )
        }
        None => "cashpilot-worker ready (Docker: monitor-only)".to_owned(),
    };
    // Bind before announcing readiness, so a port already in use never prints "ready" first.
    // A SIGTERM that lands first means the worker never starts listening.
    #[cfg(unix)]
    let bound = tokio::select! {
        biased;
        _ = sigterm.recv() => {
            drop(worker_rt);
            return ExitCode::SUCCESS;
        }
        res = bind_http => res,
    };
    #[cfg(not(unix))]
    let bound = bind_http.await;
    let bound = match bound {
        Ok(bound) => bound,
        Err(error) => {
            drop(worker_rt);
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    // A SIGTERM that landed while the socket was being bound: close the listener and stop
    // without announcing a readiness the worker will never serve.
    #[cfg(unix)]
    {
        tokio::task::yield_now().await;
        let pending = tokio::select! {
            biased;
            _ = sigterm.recv() => true,
            () = std::future::ready(()) => false,
        };
        if pending {
            drop(bound);
            drop(worker_rt);
            return ExitCode::SUCCESS;
        }
    }
    eprintln!("{ready}");
    // Serve the worker HTTP API while the runtime (and its store lock) stays alive. One latched
    // shutdown request drives the drain: the SIGTERM stream installed before startup keeps a
    // signal that arrived while nothing polled it, so a SIGTERM during the handoff from startup
    // to HTTP is never lost. Ctrl-C stops it too.
    let worker_state = bound.state();
    // Startup `check::worker` already printed any CASHPILOT_MINERS findings above.
    worker_state
        .miner_errors_logged
        .store(true, std::sync::atomic::Ordering::Release);
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    let http = bound.serve(async move {
        let _ = stop_rx.wait_for(|stop| *stop).await;
    });
    tokio::pin!(http);
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let requested = async {
        tokio::select! {
            _ = sigterm.recv() => {}
            () = ctrl_c => {}
        }
    };
    #[cfg(not(unix))]
    let requested = ctrl_c;
    let served = tokio::select! {
        res = &mut http => res,
        () = requested => {
            worker_state.log_active_paused_containers();
            worker_state.request_shutdown();
            let _ = stop_tx.send_replace(true);
            match tokio::time::timeout(std::time::Duration::from_secs(15), &mut http).await {
                Ok(res) => res,
                Err(_) => Ok(()),
            }
        }
    };
    worker_state.request_shutdown();
    let _ = worker_state
        .drain_cleanup_tasks(worker_state.cleanup_drain_timeout)
        .await;
    drop(worker_rt);
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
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
            let mut json = false;
            let mut upgrade = false;
            for arg in &args {
                match arg.as_str() {
                    "--json" => json = true,
                    "--upgrade" => upgrade = true,
                    _ => {
                        println!("usage: cashpilot check [--upgrade] [--json]");
                        return Some(ExitCode::from(64));
                    }
                }
            }
            let (mut report, settings) = check::worker(env, hostname);
            report.upgrade = upgrade;
            if let Some(settings) = settings {
                let raw_host = settings.containers.docker_host.trim();
                let docker_host = if raw_host.is_empty() {
                    DEFAULT_DOCKER_HOST
                } else {
                    raw_host
                };
                let endpoint = cashpilot_worker_runtime::DockerEndpoint::parse(docker_host).ok();
                let owner_proxy = endpoint.as_ref().is_some_and(owner_scoped_proxy_endpoint);
                let visibility_uncertain = endpoint
                    .as_ref()
                    .is_some_and(|endpoint| !raw_docker_endpoint(endpoint));
                let pending = endpoint.and_then(|endpoint| {
                    let client = cashpilot_worker_runtime::DockerClient::new(endpoint)
                        .with_timeout(std::time::Duration::from_secs(2));
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .ok()?;
                    rt.block_on(cashpilot_worker_runtime::pending_owner_migration(&client))
                        .ok()
                });
                // Appended after the settings findings: the report groups by level,
                // and the order within a level stays as found.
                match pending {
                    Some(pending) => {
                        let empty = pending.is_empty();
                        report.findings.extend(owner_migration_findings(&pending));
                        if owner_proxy || (visibility_uncertain && empty) {
                            report.findings.push(if owner_proxy {
                                owner_proxy_visibility_finding()
                            } else {
                                uncertain_visibility_finding()
                            });
                        }
                    }
                    // An inspection that did not finish says nothing about what is
                    // pending, so the report must not read as a clean host.
                    None => report.findings.push(docker_inspection_finding()),
                }
            }
            let output = if json {
                format!("{}\n", report.json())
            } else {
                report.text()
            };
            print!("{output}");
            report.exit_code()
        }
        Err(_) => {
            eprintln!("usage: cashpilot check [--upgrade] [--json]");
            64
        }
    };
    Some(ExitCode::from(code))
}

fn owner_scoped_proxy_endpoint(endpoint: &cashpilot_worker_runtime::DockerEndpoint) -> bool {
    match endpoint {
        cashpilot_worker_runtime::DockerEndpoint::Unix(path) => path.parent().is_some_and(|dir| {
            dir.starts_with(cashpilot_worker_runtime::PROXY_SOCKET_DIR)
                || dir.file_name().and_then(|name| name.to_str()) == Some("cashpilot-docker")
        }),
        cashpilot_worker_runtime::DockerEndpoint::Tcp { .. } => false,
    }
}

fn raw_docker_endpoint(endpoint: &cashpilot_worker_runtime::DockerEndpoint) -> bool {
    match endpoint {
        cashpilot_worker_runtime::DockerEndpoint::Unix(path) => {
            path == Path::new("/var/run/docker.sock") || path == Path::new("/run/docker.sock")
        }
        cashpilot_worker_runtime::DockerEndpoint::Tcp { .. } => false,
    }
}

fn docker_inspection_finding() -> cashpilot_config::Finding {
    cashpilot_config::Finding {
        key: "docker".into(),
        level: cashpilot_config::Level::Warn,
        message: cashpilot_config::shown!(
            "Docker could not be inspected for volumes and containers from before 3.0, so this report cannot say whether they need migrating; run check again where the worker reaches Docker."
        ),
    }
}

fn owner_proxy_visibility_finding() -> cashpilot_config::Finding {
    cashpilot_config::Finding {
        key: "docker".into(),
        level: cashpilot_config::Level::Warn,
        message: cashpilot_config::shown!(
            "The owner-scoped Docker socket hides containers from before 3.0, so this report cannot say whether they need migrating; after a backup, change only `cashpilot-migrate` to the 4.0 worker image and run `docker compose up cashpilot-migrate` with the host's raw socket, then run check again."
        ),
    }
}

fn uncertain_visibility_finding() -> cashpilot_config::Finding {
    cashpilot_config::Finding {
        key: "docker".into(),
        level: cashpilot_config::Level::Warn,
        message: cashpilot_config::shown!(
            "Docker answered through an endpoint whose full container visibility could not be established, so a clean result is inconclusive; after a backup, change only `cashpilot-migrate` to the 4.0 worker image and run `docker compose up cashpilot-migrate` with the host's raw socket, then run check again."
        ),
    }
}

/// The `check` warnings that send the operator to the documented owner migration
/// (docs/security-defaults.md, "Moving an existing install"), which runs `cashpilot
/// migrate-owners` after a backup.
fn owner_migration_findings(
    pending: &cashpilot_worker_runtime::PendingOwnerMigration,
) -> Vec<cashpilot_config::Finding> {
    let mut findings = Vec::new();
    let volumes = pending.volumes.len();
    if volumes > 0 {
        let message = if volumes == 1 {
            cashpilot_config::shown!(
                "1 pre-3.0 Docker volume needs relabelling with cashpilot.deployed-by=worker; follow \"Moving an existing install\" in docs/security-defaults.md (`cashpilot migrate-owners`, after a backup) to relabel it."
            )
        } else {
            cashpilot_config::shown!(
                "{} pre-3.0 Docker volumes need relabelling with cashpilot.deployed-by=worker; follow \"Moving an existing install\" in docs/security-defaults.md (`cashpilot migrate-owners`, after a backup) to relabel them.",
                volumes
            )
        };
        findings.push(cashpilot_config::Finding {
            key: "volumes".into(),
            level: cashpilot_config::Level::Warn,
            message,
        });
    }
    let direct = pending.direct_containers.len();
    if direct > 0 {
        let message = if direct == 1 {
            cashpilot_config::shown!(
                "1 container deployed before 3.0 carries cashpilot.deployed-by=direct and needs recreating with cashpilot.deployed-by=worker; follow \"Moving an existing install\" in docs/security-defaults.md (`cashpilot migrate-owners`, after a backup) to recreate it."
            )
        } else {
            cashpilot_config::shown!(
                "{} containers deployed before 3.0 carry cashpilot.deployed-by=direct and need recreating with cashpilot.deployed-by=worker; follow \"Moving an existing install\" in docs/security-defaults.md (`cashpilot migrate-owners`, after a backup) to recreate them.",
                direct
            )
        };
        findings.push(cashpilot_config::Finding {
            key: "containers".into(),
            level: cashpilot_config::Level::Warn,
            message,
        });
    }
    let legacy = pending.legacy_containers.len();
    if legacy > 0 {
        let message = if legacy == 1 {
            cashpilot_config::shown!(
                "1 pre-3.0 container has no owner label and needs recreating with cashpilot.deployed-by=worker; follow \"Moving an existing install\" in docs/security-defaults.md (after a backup) to recreate it."
            )
        } else {
            cashpilot_config::shown!(
                "{} pre-3.0 containers have no owner label and need recreating with cashpilot.deployed-by=worker; follow \"Moving an existing install\" in docs/security-defaults.md (after a backup) to recreate them.",
                legacy
            )
        };
        findings.push(cashpilot_config::Finding {
            key: "containers".into(),
            level: cashpilot_config::Level::Warn,
            message,
        });
    }
    findings
}

/// Fixed, unprivileged entrypoint in the worker image. This command runs
/// before reading credentials or evaluating worker startup settings.
fn activity_probe_cli() -> ExitCode {
    let proc_root = std::env::var_os("PROBE_PROC_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/proc"));
    let cgroup_root = std::env::var_os("PROBE_CGROUP_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(cashpilot_worker::procnet::CGROUP_ROOT));
    let out =
        cashpilot_worker::procnet::run_probe_mode(&proc_root, &cgroup_root, &platform_diag_dump);
    println!("{out}");
    ExitCode::SUCCESS
}

#[cfg(target_os = "linux")]
fn platform_diag_dump(
    proto: &str,
    family: u8,
    ipproto: u8,
    keep: &mut dyn FnMut(&cashpilot_worker::procnet::SocketRow) -> bool,
    cap: usize,
) -> io::Result<(Vec<cashpilot_worker::procnet::SocketRow>, bool)> {
    use cashpilot_worker::procnet::{NETLINK_SOCK_DIAG, build_diag_request, parse_diag};

    const AF_NETLINK: i32 = 16;
    const SOCK_DGRAM: i32 = 2;
    const SOL_SOCKET: i32 = 1;
    const SO_RCVTIMEO: i32 = 20;

    #[repr(C)]
    struct SockAddrNl {
        nl_family: u16,
        nl_pad: u16,
        nl_pid: u32,
        nl_groups: u32,
    }

    #[repr(C)]
    struct TimeVal {
        tv_sec: i64,
        tv_usec: i64,
    }

    unsafe extern "C" {
        fn socket(domain: i32, ty: i32, protocol: i32) -> i32;
        fn setsockopt(
            sockfd: i32,
            level: i32,
            optname: i32,
            optval: *const std::ffi::c_void,
            optlen: u32,
        ) -> i32;
        fn sendto(
            sockfd: i32,
            buf: *const std::ffi::c_void,
            len: usize,
            flags: i32,
            dest_addr: *const SockAddrNl,
            addrlen: u32,
        ) -> isize;
        fn recv(sockfd: i32, buf: *mut std::ffi::c_void, len: usize, flags: i32) -> isize;
        fn close(fd: i32) -> i32;
    }

    struct FdGuard(i32);
    impl Drop for FdGuard {
        fn drop(&mut self) {
            unsafe {
                close(self.0);
            }
        }
    }

    let fd = unsafe { socket(AF_NETLINK, SOCK_DGRAM, NETLINK_SOCK_DIAG) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let _guard = FdGuard(fd);
    let tv = TimeVal {
        tv_sec: 5,
        tv_usec: 0,
    };
    let _ = unsafe {
        setsockopt(
            fd,
            SOL_SOCKET,
            SO_RCVTIMEO,
            (&raw const tv).cast(),
            std::mem::size_of::<TimeVal>() as u32,
        )
    };
    let req = build_diag_request(family, ipproto);
    let addr = SockAddrNl {
        nl_family: AF_NETLINK as u16,
        nl_pad: 0,
        nl_pid: 0,
        nl_groups: 0,
    };
    let sent = unsafe {
        sendto(
            fd,
            req.as_ptr().cast(),
            req.len(),
            0,
            &raw const addr,
            std::mem::size_of::<SockAddrNl>() as u32,
        )
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }

    let mut buf = vec![0u8; 1 << 16];
    let mut found = Vec::new();
    let mut read_count = 0usize;
    loop {
        let n = unsafe { recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n <= 0 {
            return Err(io::Error::last_os_error());
        }
        let (mut sockets, done, err, interrupted) = parse_diag(&buf[..n as usize], proto);
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err));
        }
        let room = cap.saturating_sub(read_count);
        let clipped = sockets.len() > room;
        sockets.truncate(room);
        read_count += sockets.len();
        for s in sockets {
            if keep(&s) {
                found.push(s);
            }
        }
        if done {
            return Ok((found, interrupted || clipped));
        }
        if read_count >= cap {
            return Ok((found, true));
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn platform_diag_dump(
    _proto: &str,
    _family: u8,
    _ipproto: u8,
    _keep: &mut dyn FnMut(&cashpilot_worker::procnet::SocketRow) -> bool,
    _cap: usize,
) -> io::Result<(Vec<cashpilot_worker::procnet::SocketRow>, bool)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no netlink on this system",
    ))
}

/// Fixed, unprivileged entrypoint in the worker image. This command runs
/// before reading credentials or evaluating worker startup settings.
fn gvisor_probe() -> ExitCode {
    use std::{collections::BTreeSet, net::ToSocketAddrs, sync::mpsc, time::Duration};
    let Ok(release) = fs::read_to_string("/proc/sys/kernel/osrelease") else {
        return ExitCode::FAILURE;
    };
    let Ok(version) = fs::read_to_string("/proc/version") else {
        return ExitCode::FAILURE;
    };
    let mut out = serde_json::json!({"release":release.trim(),"version":version.trim()});
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let addresses = ("cloudflare.com", 443).to_socket_addrs().map(|answers| {
            answers
                .map(|a| a.ip().to_string())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .take(4)
                .collect::<Vec<_>>()
        });
        let _ = tx.send(addresses);
    });
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(addresses)) => out["dns"] = serde_json::json!(addresses),
        Ok(Err(error)) => out["dns_error"] = serde_json::json!(format!("gaierror: {error}")),
        Err(_) => out["dns_error"] = serde_json::json!("timeout"),
    }
    println!("{out}");
    ExitCode::SUCCESS
}

/// Every unit test in this binary holds this. One of them sends SIGTERM to the whole process, and
/// that may not reach a test that runs beside it.
#[cfg(all(test, unix))]
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    // NOTE: This test sends SIGTERM to the entire test process (`std::process::id()`). All
    // scenarios run in it, one after the other.
    #[test]
    fn sigterm_is_never_lost_during_startup_or_the_http_handoff() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let env = Env::from_pairs([("CASHPILOT_DATA_DIR", data_dir.to_str().unwrap())]);
        let settings = WorkerSettings::read(&env, "test-box")
            .into_result()
            .unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("start the runtime");
        let code = runtime.block_on(run_serve(
            move || {
                // Deliver SIGTERM while `WorkerRuntime::start` is running.
                // If the signal handler was not installed before `start`, the default
                // SIGTERM disposition terminates the test process with signal 15.
                send_sigterm_to_self();
                WorkerRuntime::start(settings, "tcp://127.0.0.1:2375")
            },
            &data_dir,
            None,
            async { Err::<cashpilot_worker::BoundWorker, String>("never bound".into()) },
        ));
        assert_eq!(code, ExitCode::SUCCESS);

        // Second scenario: the SIGTERM lands right after the HTTP socket is bound, before the
        // server is serving. The one latched shutdown must still stop the server at once; an
        // HTTP-only handler installed later would miss it and wait for the 15 s fallback.
        let data_dir = dir.path().join("data-handoff");
        std::fs::create_dir_all(&data_dir).unwrap();
        let env = Env::from_pairs([("CASHPILOT_DATA_DIR", data_dir.to_str().unwrap())]);
        let read = || {
            WorkerSettings::read(&env, "test-box")
                .into_result()
                .unwrap()
        };
        let (settings, http_settings) = (read(), read());
        // A socket that does not exist, so Docker is down and the worker is monitor-only.
        let docker_host = format!("unix://{}", dir.path().join("no-docker.sock").display());
        let started = std::time::Instant::now();
        let code = runtime.block_on(run_serve(
            move || WorkerRuntime::start(settings, &docker_host),
            &data_dir,
            None,
            async {
                let bound = cashpilot_worker::bind(
                    &env,
                    http_settings,
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    0,
                )
                .await;
                send_sigterm_to_self();
                bound
            },
        ));
        let elapsed = started.elapsed();
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "a SIGTERM during the HTTP handoff was lost: the worker stopped only after {elapsed:?}"
        );

        // Third scenario: a name lookup still hangs on a blocking thread when the work is done.
        let (started, running) = std::sync::mpsc::channel();
        let ended = std::time::Instant::now();
        let code = run_to_end(runtime, async move {
            tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_secs(20));
            });
            running.recv().unwrap();
            ExitCode::SUCCESS
        });
        assert_eq!(code, ExitCode::SUCCESS);
        let waited = ended.elapsed();
        assert!(
            waited < std::time::Duration::from_secs(5),
            "the worker waited {waited:?} for a name lookup that gets no answer"
        );
    }

    fn send_sigterm_to_self() {
        let status = Command::new("kill")
            .args(["-TERM", &std::process::id().to_string()])
            .status()
            .expect("send SIGTERM to self");
        assert!(status.success());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod diag_dump_tests {
    use super::{ONE_AT_A_TIME, platform_diag_dump};
    use cashpilot_worker::procnet::{AF_INET_NUM, SocketRow};
    use std::net::TcpListener;

    /// The ports of this test that the kernel's own dump has, and whether it was cut.
    fn dump(
        ports: &[u16],
        cap: usize,
        mut keep: impl FnMut(&SocketRow) -> bool,
    ) -> (Vec<u16>, bool) {
        let (found, cut) =
            platform_diag_dump("tcp", AF_INET_NUM, 6, &mut |s| keep(s), cap).unwrap();
        assert!(found.len() <= cap);
        let mut mine: Vec<u16> = found.iter().map(|s| s.lport).collect();
        mine.retain(|p| ports.contains(p));
        mine.sort_unstable();
        (mine, cut)
    }

    /// A dump that reached its limit says that it is cut, and one that did not is whole. The
    /// limit counts what was read, not what was kept.
    #[test]
    fn a_dump_that_reached_its_limit_is_cut() {
        let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let open: Vec<TcpListener> = (0..3)
            .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
            .collect();
        let mut ports: Vec<u16> = open
            .iter()
            .map(|l| l.local_addr().unwrap().port())
            .collect();
        ports.sort_unstable();

        let (_, cut) = dump(&ports, 2, |_| true);
        assert!(cut);
        let (_, cut) = dump(&ports, 2, |_| false);
        assert!(cut);

        // The kernel marks a dump when its table changed meanwhile, so one try may not be enough.
        let whole = (0..50).any(|_| dump(&ports, 200_000, |_| true) == (ports.clone(), false));
        assert!(whole);
        let one = |s: &SocketRow| s.lport == ports[0];
        assert_eq!(dump(&ports, 200_000, one).0, [ports[0]]);
    }
}
