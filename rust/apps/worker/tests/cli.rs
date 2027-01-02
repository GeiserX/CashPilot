//! A command line that is not UTF-8 gets the usage error, never a panic.
use std::{
    ffi::OsString,
    fs,
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
};

const BIN: &str = env!("CARGO_BIN_EXE_cashpilot-worker");

fn run(args: &[OsString]) -> (Option<i32>, String) {
    // Folders that do not exist: check warns and goes on.
    let dir = std::env::temp_dir().join(format!("cashpilot-cli-{}", std::process::id()));
    let out = Command::new(BIN)
        .args(args)
        .env_clear()
        .env("CASHPILOT_DATA_DIR", dir.join("data"))
        .env("CASHPILOT_FLEET_DIR", dir.join("fleet"))
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code(), text)
}

/// "x" and one unit that is not text: a 0xFF byte on Unix, and an unpaired
/// surrogate on Windows, whose command line is UTF-16.
fn bad() -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(b"x\xff".to_vec())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&[u16::from(b'x'), 0xD800])
    }
}

#[test]
fn check_with_an_argument_that_is_not_utf8_is_a_usage_error() {
    let (code, text) = run(&["check".into(), bad()]);
    assert_eq!(code, Some(64), "{text}");
    assert!(text.contains("usage: cashpilot check"), "{text}");
}

#[test]
fn serve_with_non_unicode_argument_returns_usage_error() {
    let (code, text) = run(&["serve".into(), bad()]);
    assert_eq!(code, Some(64), "{text}");
    assert!(text.contains("usage: cashpilot "), "{text}");
}

#[test]
fn serve_with_disposable_flag_returns_usage_error() {
    let (code, text) = run(&["serve".into(), "--disposable".into()]);
    assert_eq!(code, Some(64), "{text}");
    assert!(text.contains("unknown argument \"--disposable\""), "{text}");
}

// The disposable parser rejects the unknown option before it reaches the
// argument that is not UTF-8, as it did before check existed.
#[test]
fn a_bad_option_before_an_argument_that_is_not_utf8_is_a_usage_error() {
    let (code, text) = run(&["--disposable".into(), "--unknown".into(), "x".into(), bad()]);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("usage: --disposable"), "{text}");
    assert!(!text.contains("panicked"), "{text}");
}

fn worker_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_cashpilot-worker"))
}

#[test]
fn policy_render_ha_profile_writes_narrowed_policy_and_release_digest() {
    let dir = tempfile::tempdir().unwrap();
    let digest_out = Command::new(worker_bin())
        .args(["policy", "digest"])
        .output()
        .unwrap();
    assert!(digest_out.status.success());
    let expected_digest = String::from_utf8(digest_out.stdout).unwrap();
    let expected_digest = expected_digest.trim();
    assert_eq!(expected_digest.len(), 16);

    let render_out = Command::new(worker_bin())
        .args([
            "policy",
            "render",
            "--profile",
            "ha",
            "--out",
            dir.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        render_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&render_out.stderr)
    );

    let yaml = fs::read_to_string(dir.path().join("sockguard.yaml")).unwrap();
    assert!(yaml.contains("  socket_gid: 1001\n"));
    assert!(yaml.contains("    allowed_devices: [/dev/net/tun]\n"));
    assert!(yaml.contains("    allowed_device_requests: []\n"));
    assert!(!yaml.contains("/dev/ttyUSB0"));

    let written_digest = fs::read_to_string(dir.path().join("policy.digest")).unwrap();
    assert_eq!(written_digest.trim(), expected_digest);
}

#[test]
fn policy_render_unraid_stderr_prints_yaml_and_fingerprint() {
    let out = Command::new(worker_bin())
        .args(["policy", "render", "--unraid-stderr"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stdout.contains("listen:\n  socket: /run/cashpilot-docker/docker.sock\n"));
    assert!(stderr.starts_with("Proxy policy fingerprint: "));
}

#[test]
fn policy_compose_patch_updates_legacy_3x_compose() {
    let legacy = "services:\n  cashpilot-socket-proxy:\n    environment:\n      - SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS=/dev/null/a\n      - CASHPILOT_PROXY_POLICY=0000000000000000\n  cashpilot-worker:\n    environment:\n      - CASHPILOT_PROXY_POLICY=0000000000000000\nconfigs:\n  cashpilot_socket_policy:\n    content: |\n      # BEGIN socket proxy policy: written by scripts/socket_proxy_policy.py, do not edit by hand\n      # END socket proxy policy\n";
    let mut child = Command::new(worker_bin())
        .args(["policy", "compose-patch", "--passes", "1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(legacy.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let patched = String::from_utf8(out.stdout).unwrap();
    assert!(patched.contains(&format!(
        "CASHPILOT_PROXY_POLICY={}",
        cashpilot_socket_policy::digest().unwrap()
    )));
    assert!(!patched.contains("0000000000000000"));
}

/// `migrate-owners` is the real migrator now (3.x `python -m app.owner_migrate`). A `DOCKER_HOST`
/// that is not a Unix socket is refused before any Docker call, without repeating the value, which
/// can carry a login (`app/owner_migrate.py:886-901`). Arguments are ignored, as in 3.x.
#[test]
fn migrate_owners_refuses_a_docker_host_that_is_not_a_unix_socket_without_repeating_it() {
    let secret = format!("pw{}", std::process::id());
    let user = "admin";
    let login = [user, secret.as_str()].join(":");
    let host = format!("tcp://{login}@{}:2376", "docker.example");
    for args in [&["migrate-owners"][..], &["migrate-owners", "--check"][..]] {
        let out = Command::new(worker_bin())
            .args(args)
            .env("DOCKER_HOST", &host)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "args={args:?}");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            text.contains("DOCKER_HOST must name a Unix socket"),
            "{text}"
        );
        assert!(!text.contains(&secret) && !text.contains(&host), "{text}");
        assert!(!text.contains("not implemented"), "{text}");
    }
}

/// A Unix socket that is not there: the migrator names `DOCKER_HOST` as the likely cause and exits
/// non-zero, having changed nothing (`app/owner_migrate.py:904-924`).
#[cfg(unix)]
#[test]
fn migrate_owners_names_docker_host_when_the_socket_is_not_there() {
    let dir = tempfile::tempdir().unwrap();
    let host = format!("unix://{}/docker.sock", dir.path().display());
    let out = Command::new(worker_bin())
        .arg("migrate-owners")
        .env("DOCKER_HOST", &host)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!(
            "ERROR Cannot reach Docker through DOCKER_HOST={host}"
        )) && stdout.contains("host's own Docker socket, not the socket proxy's"),
        "stdout: {stdout}"
    );
}

/// `migrate-copy` takes only `digest`; any other argument is refused before it reads or wipes
/// anything.
#[test]
fn migrate_copy_refuses_an_argument_it_does_not_know() {
    let out = Command::new(worker_bin())
        .args(["migrate-copy", "--wipe-all"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("unknown argument"), "{stderr}");
    assert!(out.stdout.is_empty());
}

/// `migrate-copy digest` takes nothing after it: a trailing argument is refused before the
/// helper reads anything.
#[test]
fn migrate_copy_digest_refuses_a_trailing_argument() {
    let out = Command::new(worker_bin())
        .args(["migrate-copy", "digest", "/to"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("unknown argument \"/to\""), "{stderr}");
    assert!(out.stdout.is_empty());
}

/// N5: A bare worker start prints usage and leaves `CASHPILOT_DATA_DIR` completely untouched.
#[test]
fn bare_start_prints_usage_and_leaves_data_dir_byte_equal() {
    let dir = std::env::temp_dir().join(format!(
        "cashpilot-worker-bare-start-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let data_dir = dir.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let sentinel = data_dir.join(".worker_key");
    fs::write(&sentinel, b"orig-worker-key").unwrap();

    let out = Command::new(BIN)
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_FLEET_DIR", dir.join("fleet"))
        .output()
        .unwrap();

    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("usage: cashpilot "), "{stderr}");
    // Directory entries and contents are byte-equal (no backups/, no .migrate.lock, no .worker_id)
    let mut names: Vec<String> = fs::read_dir(&data_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec![".worker_key"]);
    assert_eq!(fs::read(&sentinel).unwrap(), b"orig-worker-key");
    let _ = fs::remove_dir_all(&dir);
}

/// F6 (audit-23 P2): `cashpilot-worker restore-backup` must redact credential-shaped
/// `CASHPILOT_DATA_DIR` components on both stdout and stderr.
#[cfg(unix)]
#[test]
fn f6_restore_backup_cli_redacts_credential_shaped_data_dir() {
    let marker = ["synth", "cred", "9922"].join("-");
    let cred_dir_name = format!("u:{marker}@host-data");
    let root = std::env::temp_dir().join(format!("cashpilot-worker-redact-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let data_dir = root.join(&cred_dir_name);
    fs::create_dir_all(&data_dir).unwrap();

    let backup_dir = data_dir.join("backups").join("pre-4.0.0");
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(backup_dir.join("note.txt"), b"").unwrap();
    let empty_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let manifest = format!(
        r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{empty_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"worker"}}"#
    );
    fs::write(backup_dir.join("manifest.json"), manifest).unwrap();

    // 1. Error path (stderr): `.restore-in-progress` embeds the data_dir path in Display.
    fs::write(data_dir.join(".restore-in-progress"), b"stale").unwrap();
    let err_out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    assert!(!err_out.status.success());
    let stderr = String::from_utf8_lossy(&err_out.stderr);
    assert!(
        stderr.contains("a previous restore-backup did not finish"),
        "restore must reach the marker error, with only its path redacted: {stderr}"
    );
    assert!(
        !stderr.contains(&marker),
        "stderr leaked credential-shaped data_dir: {stderr}"
    );

    // 2. Success path (stdout).
    fs::remove_file(data_dir.join(".restore-in-progress")).unwrap();
    let ok_out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "expected worker restore-backup success, stderr: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok_out.stdout);
    assert!(
        !stdout.contains(&marker),
        "stdout leaked credential-shaped data_dir: {stdout}"
    );
    assert!(stdout.contains("<address hidden>"), "{stdout}");
    let _ = fs::remove_dir_all(&root);
}

/// The worker's restore output tells the true state of `.restore_unfinished`: kept when a live
/// record exists, not restored when there is none.
#[test]
fn restore_backup_reports_the_true_restore_record_state() {
    let root = std::env::temp_dir().join(format!("cashpilot-worker-record-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    let backup_dir = data_dir.join("backups").join("pre-4.0.0");
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(backup_dir.join(".restore_unfinished"), b"hello-v3").unwrap();
    let record_sha = "0005f12a6ca8277ba63364ad9a8a21e43bedea6f209373e27b662fcb7a93b11a";
    let manifest = format!(
        r#"{{"version":1,"name":"pre-4.0.0","files":{{".restore_unfinished":"{record_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"worker"}}"#
    );
    fs::write(backup_dir.join("manifest.json"), manifest).unwrap();
    let restore = || {
        let out = Command::new(BIN)
            .args(["restore-backup", "pre-4.0.0"])
            .env_clear()
            .env("CASHPILOT_DATA_DIR", &data_dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let stdout = restore();
    assert!(
        stdout.contains("Did not restore .restore_unfinished"),
        "{stdout}"
    );
    assert!(!stdout.contains("Kept the live"), "{stdout}");
    assert!(!data_dir.join(".restore_unfinished").exists());

    fs::write(data_dir.join(".restore_unfinished"), b"slug vol:n\n").unwrap();
    let stdout = restore();
    assert!(
        stdout.contains("Kept the live .restore_unfinished"),
        "{stdout}"
    );
    assert_eq!(
        fs::read(data_dir.join(".restore_unfinished")).unwrap(),
        b"slug vol:n\n"
    );
    let _ = fs::remove_dir_all(&root);
}

/// CodeRabbit (#1451, round 2): the worker restore keeps the live LAN-fence stop record and
/// says why, and marks the snapshot as restored so the next start takes a fresh one.
#[test]
fn restore_backup_keeps_docker_records_and_marks_the_snapshot_restored() {
    let root = std::env::temp_dir().join(format!("cashpilot-worker-fence-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    let backup_dir = data_dir.join("backups").join("pre-4.0.0");
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(backup_dir.join(".fence_gated_stopped"), b"hello-v3").unwrap();
    let record_sha = "0005f12a6ca8277ba63364ad9a8a21e43bedea6f209373e27b662fcb7a93b11a";
    let manifest = format!(
        r#"{{"version":1,"name":"pre-4.0.0","files":{{".fence_gated_stopped":"{record_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"worker"}}"#
    );
    fs::write(backup_dir.join("manifest.json"), manifest).unwrap();
    fs::write(data_dir.join(".fence_gated_stopped"), b"node-b\n").unwrap();

    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(
            "Kept the live .fence_gated_stopped: it records the current Docker containers"
        ),
        "{stdout}"
    );
    assert_eq!(
        fs::read(data_dir.join(".fence_gated_stopped")).unwrap(),
        b"node-b\n"
    );
    assert!(data_dir.join("backups").join(".restored").is_file());
    let _ = fs::remove_dir_all(&root);
}

/// Round 3 review (finding 6): restoring a numbered archive names the folder the operator
/// chose, not the base label its unchanged manifest still carries.
#[test]
fn restore_backup_names_the_restored_archive_folder() {
    let root =
        std::env::temp_dir().join(format!("cashpilot-worker-archive-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let data_dir = root.join("data");
    let backup_dir = data_dir.join("backups").join("pre-4.0.0-1");
    fs::create_dir_all(&backup_dir).unwrap();
    fs::write(backup_dir.join("note.txt"), b"hello-v3").unwrap();
    let note_sha = "0005f12a6ca8277ba63364ad9a8a21e43bedea6f209373e27b662fcb7a93b11a";
    let manifest = format!(
        r#"{{"version":1,"name":"pre-4.0.0","files":{{"note.txt":"{note_sha}"}},"sqlite_files":[],"source_db_present":false,"role":"worker"}}"#
    );
    fs::write(backup_dir.join("manifest.json"), manifest).unwrap();
    let out = Command::new(BIN)
        .args(["restore-backup", "pre-4.0.0-1"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("Restored worker backup 'pre-4.0.0-1'"),
        "{stdout}"
    );
    let _ = fs::remove_dir_all(&root);
}

/// What the mock Docker answers for `check`'s owner-migration probe.
#[derive(Clone, Copy)]
enum Fleet {
    /// One worker container mounting a volume without the owner label.
    UnlabelledVolume,
    /// The same, its volume already labelled.
    LabelledVolume,
    /// One `direct` container from before workers, mounting no volume.
    DirectContainer,
    /// One pre-3.0 managed container with no owner label.
    LegacyContainer,
    /// The worker container lists, but inspecting its volume answers HTTP 500.
    VolumeInspectFails,
}

/// A mock Docker Engine on a loopback port. It answers every connection until `stop` is set,
/// polling a non-blocking listener, so a worker that never connects fails its assertions
/// instead of hanging the join.
struct MockDocker {
    host: String,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    socket_path: Option<std::path::PathBuf>,
}

impl MockDocker {
    fn start(fleet: Fleet) -> Self {
        use std::net::TcpListener;
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock docker");
        listener
            .set_nonblocking(true)
            .expect("non-blocking listener");
        let addr = listener.local_addr().unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let handle = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                handle_mock_request(stream.try_clone().unwrap(), stream, fleet);
            }
        });
        Self {
            host: format!("tcp://{addr}"),
            stop,
            handle: Some(handle),
            socket_path: None,
        }
    }

    #[cfg(unix)]
    fn start_unix(fleet: Fleet, socket_path: &std::path::Path) -> Self {
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        let listener = UnixListener::bind(socket_path).expect("bind mock Docker Unix socket");
        listener
            .set_nonblocking(true)
            .expect("non-blocking listener");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let handle = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                handle_mock_request(stream.try_clone().unwrap(), stream, fleet);
            }
        });
        Self {
            host: format!("unix://{}", socket_path.display()),
            stop,
            handle: Some(handle),
            socket_path: Some(socket_path.to_owned()),
        }
    }
}

impl Drop for MockDocker {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Some(path) = &self.socket_path {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn handle_mock_request<R: Read, W: std::io::Write>(reader: R, mut stream: W, fleet: Fleet) {
    use std::io::{BufRead, BufReader};

    let mut reader = BufReader::new(reader);
    let mut req_line = String::new();
    let _ = reader.read_line(&mut req_line);
    let mut content_len: usize = 0;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap_or(0);
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse().unwrap_or(0);
        }
    }
    if content_len > 0 {
        let mut discard = vec![0u8; content_len];
        let _ = reader.read_exact(&mut discard);
    }
    let path = req_line.split_whitespace().nth(1).unwrap_or("/");
    let status = match (fleet, path) {
        (Fleet::VolumeInspectFails, p) if p.starts_with("/volumes/") => "500 Internal Server Error",
        _ => "200 OK",
    };
    let body = match (fleet, path) {
        (Fleet::LegacyContainer, p) if p.starts_with("/containers/json") => {
            r#"[{"Id":"c3","Names":["/cashpilot-legacy"],"Labels":{"cashpilot.managed":"true"},"Mounts":[]}]"#
        }
        (Fleet::DirectContainer, p) if p.starts_with("/containers/json") => {
            r#"[{"Id":"c2","Names":["/cashpilot-honeygain"],"Labels":{"cashpilot.deployed-by":"direct"},"Mounts":[]}]"#
        }
        (_, p) if p.starts_with("/containers/json") => {
            r#"[{"Id":"c1","Names":["/cashpilot-mysterium"],"Labels":{"cashpilot.deployed-by":"worker"},"Mounts":[{"Type":"volume","Name":"cashpilot-mysterium-data"}]}]"#
        }
        (Fleet::LabelledVolume, p) if p.starts_with("/volumes/cashpilot-mysterium-data") => {
            r#"{"Name":"cashpilot-mysterium-data","Labels":{"cashpilot.deployed-by":"worker"}}"#
        }
        (_, p) if p.starts_with("/volumes/cashpilot-mysterium-data") => {
            r#"{"Name":"cashpilot-mysterium-data","Labels":{}}"#
        }
        _ => r#"{}"#,
    };
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

/// Run `cashpilot-worker check` against `docker_host` with a clean environment, killed after
/// 60 s so a hang fails the test. Windows keeps `SystemRoot` (and its siblings), without
/// which Winsock cannot start and no socket opens.
fn run_check(
    args: &[&str],
    data_dir: &std::path::Path,
    fleet_dir: &std::path::Path,
    key: &str,
    docker_host: &str,
) -> std::process::Output {
    use std::time::{Duration, Instant};

    let mut cmd = Command::new(BIN);
    cmd.args(args).env_clear();
    for name in [
        "SystemRoot",
        "SYSTEMROOT",
        "windir",
        "SystemDrive",
        "TEMP",
        "TMP",
    ] {
        if cfg!(windows)
            && let Some(value) = std::env::var_os(name)
        {
            cmd.env(name, value);
        }
    }
    let mut child = cmd
        .env("CASHPILOT_DATA_DIR", data_dir)
        .env("CASHPILOT_FLEET_DIR", fleet_dir)
        .env("CASHPILOT_API_KEY", key)
        .env("DOCKER_HOST", docker_host)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("cashpilot-worker {args:?} did not finish within 60 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

/// `check --json` and plain `check` against one mock fleet: (exit code, JSON, text).
fn check_against(fleet: Fleet, tag: &str) -> (Option<i32>, serde_json::Value, String) {
    let docker = MockDocker::start(fleet);
    let host = docker.host.clone();
    let out = check_at(&host, tag);
    drop(docker);
    out
}

/// `check --json` and plain `check` with `DOCKER_HOST` set to `docker_host`.
fn check_at(docker_host: &str, tag: &str) -> (Option<i32>, serde_json::Value, String) {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&fleet_dir).unwrap();
    let runtime_key = format!("cp-worker-check-{tag}-{}", std::process::id());

    let json_out = run_check(
        &["check", "--json"],
        &data_dir,
        &fleet_dir,
        &runtime_key,
        docker_host,
    );
    let text_out = run_check(&["check"], &data_dir, &fleet_dir, &runtime_key, docker_host);

    let json_stdout = String::from_utf8_lossy(&json_out.stdout).into_owned();
    let report: serde_json::Value = serde_json::from_str(&json_stdout)
        .unwrap_or_else(|e| panic!("check --json printed no JSON ({e}):\n{json_stdout}"));
    assert_eq!(
        json_out.status.code(),
        text_out.status.code(),
        "check and check --json disagree"
    );
    let text = String::from_utf8_lossy(&text_out.stdout).into_owned();
    (json_out.status.code(), report, text)
}

fn warnings_with_key<'a>(report: &'a serde_json::Value, key: &str) -> Vec<&'a str> {
    report["warnings"]
        .as_array()
        .expect("warnings array")
        .iter()
        .filter(|w| w["key"] == key)
        .map(|w| w["message"].as_str().unwrap())
        .collect()
}

const VOLUME_WARNING: &str = "1 pre-3.0 Docker volume needs relabelling with cashpilot.deployed-by=worker; follow \"Moving an existing install\" in docs/security-defaults.md (`cashpilot migrate-owners`, after a backup) to relabel it.";
const DIRECT_WARNING: &str = "1 container deployed before 3.0 carries cashpilot.deployed-by=direct and needs recreating with cashpilot.deployed-by=worker; follow \"Moving an existing install\" in docs/security-defaults.md (`cashpilot migrate-owners`, after a backup) to recreate it.";

#[test]
fn check_warns_and_names_migrate_owners_when_pre_3_0_volume_lacks_owner_label() {
    let (code, report, text) = check_against(Fleet::UnlabelledVolume, "volume");
    assert_eq!(code, Some(2), "{report:#}");
    assert_eq!(report["exit"], 2);
    assert_eq!(
        warnings_with_key(&report, "volumes"),
        [VOLUME_WARNING],
        "{report:#}"
    );
    assert!(
        warnings_with_key(&report, "containers").is_empty(),
        "{report:#}"
    );
    for level in [
        "refusals",
        "meaning_changes",
        "legacy",
        "ignored",
        "environment_owned",
    ] {
        let listed = serde_json::to_string(&report[level]).unwrap();
        assert!(!listed.contains("migrate-owners"), "{level}: {listed}");
    }
    let warnings = text
        .split("\nWarnings:\n")
        .nth(1)
        .unwrap_or_else(|| panic!("no Warnings section:\n{text}"));
    assert!(
        warnings.contains(&format!("  - {VOLUME_WARNING}\n")),
        "{text}"
    );
}

#[test]
fn check_warns_on_a_direct_container_with_no_unlabelled_volume() {
    let (code, report, text) = check_against(Fleet::DirectContainer, "direct");
    assert_eq!(code, Some(2), "{report:#}");
    assert_eq!(
        warnings_with_key(&report, "containers"),
        [DIRECT_WARNING],
        "{report:#}"
    );
    assert!(
        warnings_with_key(&report, "volumes").is_empty(),
        "{report:#}"
    );
    assert!(text.contains(&format!("  - {DIRECT_WARNING}\n")), "{text}");
}

#[test]
fn check_names_an_unlabelled_pre_3_0_container_without_calling_it_direct() {
    let (code, report, text) = check_against(Fleet::LegacyContainer, "legacy");
    assert_eq!(code, Some(2), "{report:#}");
    assert_eq!(
        warnings_with_key(&report, "containers"),
        [
            "1 pre-3.0 container has no owner label and needs recreating with cashpilot.deployed-by=worker; follow \"Moving an existing install\" in docs/security-defaults.md (after a backup) to recreate it."
        ],
        "{report:#}"
    );
    assert!(text.contains("has no owner label"), "{text}");
    assert!(!text.contains("cashpilot.deployed-by=direct"), "{text}");
}

#[test]
fn check_warns_when_owned_volume_is_labelled_but_tcp_visibility_is_unknown() {
    let (code, report, text) = check_against(Fleet::LabelledVolume, "clean");
    assert_eq!(code, Some(2), "{report:#}");
    assert!(!text.contains("migrate-owners"), "{text}");
    assert!(!report.to_string().contains("migrate-owners"), "{report:#}");
    assert_eq!(
        warnings_with_key(&report, "docker"),
        [
            "Docker answered through an endpoint whose full container visibility could not be established, so a clean result is inconclusive; after a backup, change only `cashpilot-migrate` to the 4.0 worker image and run `docker compose up cashpilot-migrate` with the host's raw socket, then run check again."
        ],
        "{report:#}"
    );
}

const UNINSPECTED_WARNING: &str = "Docker could not be inspected for volumes and containers from before 3.0, so this report cannot say whether they need migrating; run check again where the worker reaches Docker.";
/// Only the unix-only owner-proxy test reads it.
#[cfg(unix)]
const OWNER_PROXY_WARNING: &str = "The owner-scoped Docker socket hides containers from before 3.0, so this report cannot say whether they need migrating; after a backup, change only `cashpilot-migrate` to the 4.0 worker image and run `docker compose up cashpilot-migrate` with the host's raw socket, then run check again.";

/// An inspection that stops at a volume Docker fails to answer is not a clean host.
#[test]
fn check_warns_when_a_volume_inspection_fails_midway() {
    let (code, report, text) = check_against(Fleet::VolumeInspectFails, "inspect-500");
    assert_eq!(code, Some(2), "{report:#}");
    assert_eq!(
        warnings_with_key(&report, "docker"),
        [UNINSPECTED_WARNING],
        "{report:#}"
    );
    assert!(
        warnings_with_key(&report, "volumes").is_empty(),
        "{report:#}"
    );
    assert!(
        text.contains(&format!("  - {UNINSPECTED_WARNING}\n")),
        "{text}"
    );
}

/// A Docker that does not answer leaves the ownership unknown, not clean.
#[test]
fn check_warns_when_docker_is_unreachable() {
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let host = format!("tcp://{}", closed.local_addr().unwrap());
    drop(closed);
    let (code, report, _) = check_at(&host, "unreachable");
    assert_eq!(code, Some(2), "{report:#}");
    assert_eq!(
        warnings_with_key(&report, "docker"),
        [UNINSPECTED_WARNING],
        "{report:#}"
    );
}

/// An owner-scoped proxy can hide a pre-3.0 container before the worker can
/// inspect it, so check must stay non-clean and give the raw-socket command.
/// Unix only: the owner proxy is a unix socket, and on other platforms the worker refuses every
/// `unix://` Docker host before it could look for one.
#[cfg(unix)]
#[test]
fn check_warns_when_owner_proxy_is_unreachable() {
    // A socket path this test owns and nothing listens on, so a real owner proxy on the host
    // is never asked.
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("cashpilot-docker").join("docker.sock");
    let (code, report, text) = check_at(
        &format!("unix://{}", socket.display()),
        "owner-proxy-unreachable",
    );
    assert_eq!(code, Some(2), "{report:#}");
    assert_eq!(warnings_with_key(&report, "docker"), [UNINSPECTED_WARNING]);
    assert!(
        text.contains(&format!("  - {UNINSPECTED_WARNING}\n")),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn check_warns_when_live_owner_proxy_hides_pre_3_0_containers() {
    let dir = tempfile::tempdir().unwrap();
    let socket_dir = dir.path().join("cashpilot-docker");
    fs::create_dir(&socket_dir).unwrap();
    let socket = socket_dir.join("docker.sock");
    let docker = MockDocker::start_unix(Fleet::LegacyContainer, &socket);
    let (code, report, text) = check_at(&docker.host, "owner-proxy-live");
    assert_eq!(code, Some(2), "{report:#}");
    assert_eq!(warnings_with_key(&report, "docker"), [OWNER_PROXY_WARNING]);
    assert_eq!(
        warnings_with_key(&report, "containers"),
        [
            "1 pre-3.0 container has no owner label and needs recreating with cashpilot.deployed-by=worker; follow \"Moving an existing install\" in docs/security-defaults.md (after a backup) to recreate it."
        ],
        "{report:#}"
    );
    assert!(
        text.contains(&format!("  - {OWNER_PROXY_WARNING}\n")),
        "{text}"
    );
}
