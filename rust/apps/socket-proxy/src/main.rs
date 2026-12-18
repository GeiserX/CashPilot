use cashpilot_socket_proxy::{
    CliMode, DEFAULT_SOCKGUARD_BIN, LaunchConfig, SOCKGUARD_BIND_MOUNTS_ENV, parse_cli_mode,
    prepare_with_args, remove_digest_marker, validate_and_publish,
};
use std::{
    env,
    path::Path,
    process::{Command, ExitCode},
};

fn clear_marker(path: &Path) {
    if let Err(err) = remove_digest_marker(path) {
        eprintln!(
            "cashpilot-socket-proxy: failed to remove {}: {err}",
            path.display()
        );
    }
}

#[cfg(unix)]
fn exec_command(cmd: &mut Command, digest_to_clean: Option<&Path>) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let err = cmd.exec();
    if let Some(path) = digest_to_clean {
        clear_marker(path);
    }
    eprintln!("failed to exec {:?}: {err}", cmd.get_program());
    ExitCode::FAILURE
}

#[cfg(not(unix))]
fn exec_command(cmd: &mut Command, digest_to_clean: Option<&Path>) -> ExitCode {
    match cmd.status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            if let Some(path) = digest_to_clean {
                clear_marker(path);
            }
            ExitCode::from(status.code().unwrap_or(1) as u8)
        }
        Err(err) => {
            if let Some(path) = digest_to_clean {
                clear_marker(path);
            }
            eprintln!("failed to run {:?}: {err}", cmd.get_program());
            ExitCode::FAILURE
        }
    }
}

// Sockguard 3 skips a missing listener during verify. A stale socket inode
// also survives an unclean stop, so check that we can actually connect.
#[cfg(unix)]
fn check_listener(digest: &Path) -> std::io::Result<()> {
    use std::os::unix::net::UnixStream;

    let marker = digest.symlink_metadata()?;
    if !marker.is_file() || marker.len() == 0 {
        return Err(std::io::Error::other("missing or empty policy.digest"));
    }
    UnixStream::connect(digest.with_file_name("docker.sock"))?;
    Ok(())
}

fn main() -> ExitCode {
    // Lossy, so a non-UTF-8 argument reaches the refusal path instead of panicking.
    let args: Vec<String> = env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    if parse_cli_mode(&args) == Ok(CliMode::Verify) {
        #[cfg(unix)]
        if let Err(err) = check_listener(Path::new(cashpilot_socket_policy::DEFAULT_DIGEST_PATH)) {
            eprintln!("cashpilot-socket-proxy: listener check failed: {err}");
            return ExitCode::FAILURE;
        }
        let mut cmd = Command::new(DEFAULT_SOCKGUARD_BIN);
        cmd.arg("verify");
        return exec_command(&mut cmd, None);
    }

    let config = LaunchConfig::from_env();
    let launch = match prepare_with_args(&config, &args) {
        Ok(launch) => launch,
        Err(err) => {
            eprintln!("cashpilot-socket-proxy: {err}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(err) = validate_and_publish(&launch, &config.env_vars) {
        eprintln!("cashpilot-socket-proxy: {err}");
        return ExitCode::FAILURE;
    }

    for line in &launch.log_lines {
        eprintln!("{line}");
    }

    let mut cmd = Command::new(&launch.bin);
    cmd.args(&launch.args);
    cmd.env(SOCKGUARD_BIND_MOUNTS_ENV, &launch.allowed_bind_mounts);
    exec_command(&mut cmd, Some(&launch.runtime_digest_path))
}

#[cfg(all(test, unix))]
mod tests {
    use super::check_listener;
    use std::{fs, os::unix::net::UnixListener};

    #[test]
    fn verify_requires_a_published_digest_and_a_live_listener() {
        let dir = tempfile::tempdir().unwrap();
        let digest = dir.path().join("policy.digest");
        let socket = dir.path().join("docker.sock");
        fs::write(&digest, "0123456789abcdef").unwrap();
        assert!(check_listener(&digest).is_err());

        let listener = UnixListener::bind(&socket).unwrap();
        fs::remove_file(&digest).unwrap();
        assert!(check_listener(&digest).is_err());
        fs::write(&digest, "").unwrap();
        assert!(check_listener(&digest).is_err());
        fs::write(&digest, "0123456789abcdef").unwrap();
        check_listener(&digest).unwrap();

        drop(listener);
        assert!(socket.exists());
        assert!(check_listener(&digest).is_err());
    }
}
