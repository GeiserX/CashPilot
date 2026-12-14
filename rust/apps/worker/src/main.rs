use cashpilot_config::{Env, check, migration_volumes};
use cashpilot_health::{Worker, run_disposable};
use cashpilot_store_server::restore_backup;
use cashpilot_store_worker::WorkerStore;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn main() -> ExitCode {
    let env = Env::from_process();
    let hostname = check::hostname();
    if let Some(code) = check_command(&env, &hostname) {
        return code;
    }
    if let Some(code) = restore_backup_command(&env) {
        return code;
    }
    if let Some(code) = migrate_owners_command(&env) {
        return code;
    }
    // The start runs the same evaluation as check, so both refuse alike.
    let (report, settings) = check::worker(&env, &hostname);
    for finding in report.startup_lines() {
        eprintln!("{finding}");
    }
    let Some(settings) = settings else {
        return ExitCode::FAILURE;
    };
    let disposable = std::env::args_os().skip(1).any(|a| a == "--disposable");
    if !disposable {
        let in_container = Path::new("/.dockerenv").exists();
        match WorkerStore::open(&settings.common.data_dir, &settings.name, in_container) {
            Ok((_store, open_report)) => {
                if open_report.ephemeral_name_warning {
                    eprintln!(
                        "warning: worker holds a key without .worker_id and name is an ephemeral container ID; generated client_id {}",
                        open_report.client_id
                    );
                }
            }
            Err(error) => {
                eprintln!("worker data initialization failed: {error}");
                return ExitCode::FAILURE;
            }
        }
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
fn restore_backup_command(env: &Env) -> Option<ExitCode> {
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
    let data_dir = env
        .raw("CASHPILOT_DATA_DIR")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| PathBuf::from("/data"), PathBuf::from);
    match restore_backup(&data_dir, &name) {
        Ok(manifest) => {
            println!(
                "Restored worker backup '{}' ({} files) into {}",
                manifest.name,
                manifest.files.len(),
                data_dir.display()
            );
            Some(ExitCode::SUCCESS)
        }
        Err(error) => {
            eprintln!("restore-backup failed: {error}");
            Some(ExitCode::FAILURE)
        }
    }
}

/// `migrate-owners`: one-shot volume owner relabelling helper (§3.9, matrix row 21).
fn migrate_owners_command(env: &Env) -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "migrate-owners" {
        return None;
    }
    if args.next().is_some() {
        eprintln!("usage: cashpilot-worker migrate-owners");
        return Some(ExitCode::from(64));
    }
    let volumes = migration_volumes(|k| env.raw(k));
    if volumes.is_empty() {
        println!("No compose volumes configured for owner migration.");
    } else {
        let names: Vec<String> = volumes.iter().map(|(a, b)| format!("{a}={b}")).collect();
        println!(
            "Checked {} volume(s) for owner migration: {}",
            names.len(),
            names.join(", ")
        );
    }
    Some(ExitCode::SUCCESS)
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
