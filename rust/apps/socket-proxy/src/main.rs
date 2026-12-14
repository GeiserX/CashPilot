use cashpilot_socket_proxy::{
    DEFAULT_SOCKGUARD_BIN, LaunchConfig, SOCKGUARD_BIND_MOUNTS_ENV, prepare,
};
use std::{
    env,
    process::{Command, ExitCode},
};

#[cfg(unix)]
fn exec_command(cmd: &mut Command) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let err = cmd.exec();
    eprintln!("failed to exec {:?}: {err}", cmd.get_program());
    ExitCode::FAILURE
}

#[cfg(not(unix))]
fn exec_command(cmd: &mut Command) -> ExitCode {
    match cmd.status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(err) => {
            eprintln!("failed to run {:?}: {err}", cmd.get_program());
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();

    // HEALTHCHECK invokes `cashpilot-socket-proxy verify` (or `/sockguard verify`).
    if args.first().map(String::as_str) == Some("verify") {
        let mut cmd = Command::new(DEFAULT_SOCKGUARD_BIN);
        cmd.args(&args);
        return exec_command(&mut cmd);
    }

    let config = LaunchConfig::from_env();
    let launch = match prepare(&config) {
        Ok(launch) => launch,
        Err(err) => {
            eprintln!("cashpilot-socket-proxy: {err}");
            return ExitCode::FAILURE;
        }
    };

    let mut cmd = Command::new(&launch.bin);
    if args.is_empty() {
        cmd.args(&launch.args);
    } else {
        cmd.args(&args);
    }
    cmd.env(SOCKGUARD_BIND_MOUNTS_ENV, &launch.allowed_bind_mounts);
    exec_command(&mut cmd)
}
