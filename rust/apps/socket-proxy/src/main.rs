use cashpilot_socket_proxy::{
    CliMode, DEFAULT_SOCKGUARD_BIN, LaunchConfig, SOCKGUARD_BIND_MOUNTS_ENV, parse_cli_mode,
    prepare_with_args,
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
    // Lossy, so a non-UTF-8 argument reaches the refusal path instead of panicking.
    let args: Vec<String> = env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    if parse_cli_mode(&args) == Ok(CliMode::Verify) {
        let mut cmd = Command::new(DEFAULT_SOCKGUARD_BIN);
        cmd.arg("verify");
        return exec_command(&mut cmd);
    }

    let config = LaunchConfig::from_env();
    let launch = match prepare_with_args(&config, &args) {
        Ok(launch) => launch,
        Err(err) => {
            eprintln!("cashpilot-socket-proxy: {err}");
            return ExitCode::FAILURE;
        }
    };

    for line in &launch.log_lines {
        eprintln!("{line}");
    }

    let mut cmd = Command::new(&launch.bin);
    cmd.args(&launch.args);
    cmd.env(SOCKGUARD_BIND_MOUNTS_ENV, &launch.allowed_bind_mounts);
    exec_command(&mut cmd)
}
