use cashpilot_backup::{WORKER_RESTORE_RECORD_FILENAME, restore_worker_backup};
use cashpilot_config::{Env, Redacted, WorkerSettings, check};
use cashpilot_health::{Worker, run_disposable};
use std::process::ExitCode;

fn main() -> ExitCode {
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
    // N5: A bare start (without --disposable) must NOT open the store or create backups until
    // B17b part3 adds the serve loop. Gate before check::worker so data_dir stays untouched.
    if !std::env::args_os().skip(1).any(|a| a == "--disposable") {
        eprintln!("usage: cashpilot-worker <check|restore-backup|migrate-owners|--disposable>");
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
                manifest.name,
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

/// `migrate-owners`: honest non-zero refusal until volume relabelling lands in B17b part3.
fn migrate_owners_command() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "migrate-owners" {
        return None;
    }
    eprintln!("migrate-owners is not implemented in this build yet; your volumes were not changed");
    Some(ExitCode::FAILURE)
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
