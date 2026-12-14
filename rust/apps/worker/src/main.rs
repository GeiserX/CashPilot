use cashpilot_config::{Env, check};
use cashpilot_health::{Worker, run_disposable};
use std::process::ExitCode;

fn main() -> ExitCode {
    let env = Env::from_process();
    let hostname = check::hostname();
    if let Some(code) = check_command(&env, &hostname) {
        return code;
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
