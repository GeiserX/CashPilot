use cashpilot_backup::{WORKER_RESTORE_RECORD_FILENAME, restore_worker_backup};
use cashpilot_config::{Env, Redacted, WorkerSettings, check};
use cashpilot_health::{Worker, run_disposable};
use cashpilot_socket_policy::{Profile, digest, patch_compose, policy, write_digest_file};
use cashpilot_worker_runtime::{
    DEFAULT_DOCKER_HOST, DockerClient, Migrator, OWNER, OWNER_LABEL, State as MigrateState,
    WorkerRuntime, parse_compose_volume_pairs, validate_docker_host,
};
use std::{
    fs,
    io::{self, Read, Write},
    path::PathBuf,
    process::ExitCode,
};

fn main() -> ExitCode {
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
    if let Some(code) = migrate_owners_command(&env) {
        return code;
    }
    if let Some(code) = serve_command(&env, &hostname) {
        return code;
    }
    // Bare start without a subcommand stays gated so data_dir stays untouched until B18 default switch.
    if !std::env::args_os().skip(1).any(|a| a == "--disposable") {
        eprintln!(
            "usage: cashpilot-worker <check|restore-backup|migrate-owners|serve|--disposable>"
        );
        return ExitCode::from(64);
    }
    // The start runs the same evaluation as check, so both refuse alike.
    let (report, settings) = check::worker(&env, &hostname);
    for finding in report.startup_lines() {
        eprintln!("{finding}");
    }
    if settings.is_none() {
        return ExitCode::FAILURE;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("start the runtime");
    match runtime.block_on(run_disposable::<Worker>(std::convert::identity)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// `restore-backup <name>` (e.g. `restore-backup pre-4.0.0`).
/// Resolves `data_dir` through the same `WorkerSettings` schema parser as normal startup.
fn restore_backup_command(env: &Env, hostname: &str) -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "restore-backup" {
        return None;
    }
    let Some(name) = args.next().and_then(|s| s.into_string().ok()) else {
        eprintln!("usage: cashpilot-worker restore-backup <backup-name>");
        return Some(ExitCode::from(64));
    };
    if args.next().is_some() {
        eprintln!("usage: cashpilot-worker restore-backup <backup-name>");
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
                "usage: cashpilot-worker policy <render [--profile default|ha] [--out DIR] [--unraid-stderr] | digest | compose-patch [--passes 1|2]>"
            );
            return Some(ExitCode::from(64));
        }
    };
    let Some(sub) = rest.first().map(String::as_str) else {
        eprintln!(
            "usage: cashpilot-worker policy <render [--profile default|ha] [--out DIR] [--unraid-stderr] | digest | compose-patch [--passes 1|2]>"
        );
        return Some(ExitCode::from(64));
    };

    let code = match sub {
        "digest" => {
            if rest.len() != 1 {
                eprintln!("usage: cashpilot-worker policy digest");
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

/// `migrate-owners [--check|--dry-run] [--state-dir DIR]`: port of 3.x `app/owner_migrate.py`.
/// Relabels pre-3.0 CashPilot volumes and networks with `cashpilot.deployed-by=worker`.
fn migrate_owners_command(env: &Env) -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "migrate-owners" {
        return None;
    }
    let mut check_only = false;
    let mut state_dir = PathBuf::from("/state");
    let rest: Vec<String> = match args.map(|a| a.into_string()).collect() {
        Ok(v) => v,
        Err(_) => {
            eprintln!(
                "usage: cashpilot-worker migrate-owners [--check|--dry-run] [--state-dir DIR]"
            );
            return Some(ExitCode::from(64));
        }
    };
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--check" | "--dry-run" => {
                check_only = true;
                i += 1;
            }
            "--state-dir" => {
                let Some(val) = rest.get(i + 1) else {
                    eprintln!("--state-dir requires a directory path");
                    return Some(ExitCode::from(64));
                };
                state_dir = PathBuf::from(val);
                i += 2;
            }
            other => {
                eprintln!("unknown option {other:?}");
                return Some(ExitCode::from(64));
            }
        }
    }

    let docker_host = match validate_docker_host(env.raw("DOCKER_HOST")) {
        Ok(host) => host,
        Err(err) => {
            eprintln!("{err}");
            return Some(ExitCode::FAILURE);
        }
    };
    let client = match DockerClient::from_host(&docker_host) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("{err}");
            return Some(ExitCode::FAILURE);
        }
    };
    let pairs = parse_compose_volume_pairs(
        env.raw("CASHPILOT_MIGRATE_COMPOSE_VOLUMES")
            .unwrap_or_default(),
    );
    let self_id = check::hostname();
    let migrator = Migrator::new(client, MigrateState::new(&state_dir), self_id);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("start the runtime");
    let code = runtime.block_on(async move {
        if check_only {
            match migrator.inspect_needed().await {
                Ok(report) => {
                    if report.needs_migration() {
                        eprintln!(
                            "Migration needed (run `cashpilot-worker migrate-owners`): {} unlabelled volume(s), {} unlabelled network(s)",
                            report.unlabelled_volumes.len(),
                            report.unlabelled_networks.len()
                        );
                        ExitCode::FAILURE
                    } else {
                        println!(
                            "Migration complete: everything the worker uses carries {OWNER_LABEL}={OWNER}."
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(err) => {
                    eprintln!("Cannot reach Docker: {err}");
                    ExitCode::FAILURE
                }
            }
        } else {
            match migrator.run(&pairs).await {
                Ok(report) => {
                    for w in &report.warnings {
                        eprintln!("WARNING: {w}");
                    }
                    for f in &report.failures {
                        eprintln!("ERROR: {f}");
                    }
                    if !report.failures.is_empty() {
                        ExitCode::FAILURE
                    } else {
                        println!(
                            "Migration complete: everything the worker uses carries {OWNER_LABEL}={OWNER}."
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(err) => {
                    eprintln!("Cannot reach Docker: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    });
    Some(code)
}

/// `serve`: open the real `WorkerStore` (keeping the store and its process-lifetime lock alive
/// for the entire serve loop — never dropped) and wire Docker + socket-policy verification.
fn serve_command(env: &Env, hostname: &str) -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "serve" {
        return None;
    }
    if args.next().is_some() {
        eprintln!("usage: cashpilot-worker serve");
        return Some(ExitCode::from(64));
    }
    let (report, settings) = check::worker(env, hostname);
    for finding in report.startup_lines() {
        eprintln!("{finding}");
    }
    let Some(settings) = settings else {
        return Some(ExitCode::FAILURE);
    };
    let data_dir = settings.common.data_dir.clone();
    let docker_host = env
        .raw("DOCKER_HOST")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_DOCKER_HOST);
    let worker_rt = match WorkerRuntime::start(settings, docker_host) {
        Ok(rt) => rt,
        Err(err) => {
            let msg = err.to_string();
            eprintln!(
                "worker startup failed: {}",
                cashpilot_config::redact_message_naming_dir(&msg, &data_dir)
            );
            return Some(ExitCode::FAILURE);
        }
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("start the runtime");
    let code = runtime.block_on(async move {
        // Keep `worker_rt` (and its `WorkerStore` + process-lifetime lock) alive until shutdown.
        let _runtime_guard = worker_rt;
        let _ = tokio::signal::ctrl_c().await;
        ExitCode::SUCCESS
    });
    Some(code)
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
            let (output, code) = check::run(check::Role::Worker, &args, env, hostname);
            print!("{output}");
            code
        }
        Err(_) => {
            eprintln!("usage: cashpilot-worker check [--upgrade] [--json]");
            64
        }
    };
    Some(ExitCode::from(code))
}
