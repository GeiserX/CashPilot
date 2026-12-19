#[cfg(unix)]
use std::io::Write;
use std::io::{BufRead, BufReader};
#[cfg(unix)]
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cashpilot_store_server::{OpenOptions, SETUP_TOKEN_LOG_MARKER, ServerStore};

const BIN: &str = env!("CARGO_BIN_EXE_cashpilot-server");

/// Wait for a child to exit, killing it and failing the test after `timeout`.
#[cfg(unix)]
fn wait_with_deadline(
    child: &mut std::process::Child,
    timeout: Duration,
    context: &str,
) -> std::process::ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{context}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn spawn_serve(data_dir: &Path, fleet_dir: &Path, extra_args: &[&str]) -> std::process::Child {
    let mut cmd = Command::new(BIN);
    cmd.args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .args(extra_args)
        .env_clear()
        .env("CASHPILOT_DATA_DIR", data_dir)
        .env("CASHPILOT_FLEET_DIR", fleet_dir)
        .env("CASHPILOT_FLEET_PORT", "off")
        .env("CASHPILOT_UPDATE_CHECK", "false")
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    cmd.spawn().unwrap()
}

/// Proves that `cashpilot-server serve` opens `ServerStore` and keeps its process-lifetime
/// `MigrateLock` alive for the entire serve loop (no dropped `_store`).
#[test]
fn serve_keeps_server_store_and_process_lifetime_lock() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let mut child = spawn_serve(&data_dir, &fleet_dir, &[]);

    // Wait for `serve` to register its signal handler and emit the setup-token announcement line.
    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let mut reader = BufReader::new(stderr_pipe);
    let mut saw_marker = false;
    let mut line = String::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) > 0 && line.contains(SETUP_TOKEN_LOG_MARKER) {
            saw_marker = true;
            break;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("cashpilot-server serve exited early: {status}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        saw_marker,
        "serve did not emit SETUP_TOKEN_LOG_MARKER before timeout"
    );
    let db_path = data_dir.join("cashpilot.db");
    assert!(db_path.exists(), "serve did not initialize cashpilot.db");

    // While `serve` is alive, a second `ServerStore::open` must fail to acquire the lock.
    let second = ServerStore::open(&data_dir, OpenOptions::default());
    assert!(
        second.is_err(),
        "second ServerStore::open succeeded while `serve` was running — lock was dropped!"
    );

    // Stop the child process cleanly via SIGTERM (on Unix) and verify clean exit + lock release.
    #[cfg(unix)]
    {
        let status = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success(), "failed to send SIGTERM");
        let exit = wait_with_deadline(
            &mut child,
            Duration::from_secs(30),
            "serve did not exit within 30s of SIGTERM",
        );
        assert!(
            exit.success(),
            "serve did not exit cleanly on SIGTERM: {exit:?}"
        );
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
        let _ = child.wait();
    }
    let reopened = ServerStore::open(&data_dir, OpenOptions::default());
    assert!(
        reopened.is_ok(),
        "reopen failed after serve exited: {reopened:?}"
    );
}

/// Finding 5 (earlier): if a startup step fails, `cashpilot-server serve` must exit non-zero
/// promptly instead of idling forever waiting for a shutdown signal.
#[test]
fn serve_exits_non_zero_when_startup_step_fails() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    // Pre-initialize a valid store and install a trigger that causes SetupIfNoUsers to fail
    // while ServerStore::open itself still succeeds.
    {
        let (store, _) = ServerStore::open(&data_dir, OpenOptions::default()).unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "CREATE TRIGGER fail_setup_token BEFORE INSERT ON config
                 WHEN NEW.key = '_setup_token'
                 BEGIN
                     SELECT RAISE(ABORT, 'simulated startup step failure');
                 END;",
                [],
            )
            .unwrap();
        });
    }

    let mut child = spawn_serve(&data_dir, &fleet_dir, &[]);

    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                let _ = std::io::Read::read_to_string(&mut pipe, &mut stderr);
            }
            panic!(
                "cashpilot-server serve idled instead of exiting when a startup step failed\nstderr:\n{stderr}"
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        !status.success(),
        "serve must exit non-zero when a startup step fails, got: {status}"
    );
}

/// Review #1467: `serve` must open the store with the configured encryption key. A key kept in
/// `CASHPILOT_ENCRYPTION_KEY_FILE` outside the data directory has to reach `ServerStore::open`,
/// or existing ciphertexts fail startup with `MissingKeyForExistingCiphertexts`.
#[test]
fn serve_opens_store_with_the_external_encryption_key_file() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let key_file = dir.path().join("fernet.key");
    std::fs::write(&key_file, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n").unwrap();
    let key_file_str = key_file.to_str().unwrap();
    {
        let opts = OpenOptions {
            key_file_env: Some(key_file_str),
            ..OpenOptions::default()
        };
        let (store, _) = ServerStore::open(&data_dir, opts).unwrap();
        store.set_config("honeygain_password", "hunter2").unwrap();
    }
    assert!(
        !data_dir.join(".fernet_key").exists(),
        "the key must stay outside the data directory for this test"
    );

    let mut child = Command::new(BIN)
        .args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_FLEET_DIR", &fleet_dir)
        .env("CASHPILOT_FLEET_PORT", "off")
        .env("CASHPILOT_ENCRYPTION_KEY_FILE", &key_file)
        .env("CASHPILOT_UPDATE_CHECK", "false")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stderr.take().expect("stderr piped"));
    let mut seen = String::new();
    let mut saw_marker = false;
    let mut line = String::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) > 0 {
            seen.push_str(&line);
            if line.contains(SETUP_TOKEN_LOG_MARKER) {
                saw_marker = true;
                break;
            }
        } else if child.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        saw_marker,
        "serve did not start with the external key file; stderr:\n{seen}"
    );
}

/// Finding 2: SIGTERM arriving during `ServerStore::open` must be caught and exit 0 with lock released.
#[cfg(all(unix, debug_assertions))]
#[test]
fn serve_sigterm_during_store_open_exits_zero_and_releases_lock() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let mut child = Command::new(BIN)
        .args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_FLEET_DIR", &fleet_dir)
        .env("CASHPILOT_FLEET_PORT", "off")
        .env("CASHPILOT_UPDATE_CHECK", "false")
        .env("_TEST_STORE_OPEN_DELAY_MS", "1500")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let mut reader = BufReader::new(stderr_pipe);
    let mut line = String::new();
    let mut saw_opening = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) > 0 && line.contains("test: opening store") {
            saw_opening = true;
            break;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("serve exited before store-open delay marker: {status}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(saw_opening, "did not observe store-open delay marker");

    // Deliver SIGTERM while ServerStore::open is in progress.
    let kill_status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill_status.success(), "failed to send SIGTERM");

    let exit = wait_with_deadline(
        &mut child,
        Duration::from_secs(30),
        "serve did not exit within 30s of SIGTERM",
    );
    assert!(
        exit.success(),
        "SIGTERM during ServerStore::open must exit 0, got: {exit:?}"
    );
    let reopened = ServerStore::open(&data_dir, OpenOptions::default());
    assert!(
        reopened.is_ok(),
        "MigrateLock was not released after SIGTERM during open: {reopened:?}"
    );
}

/// Finding 3: a client holding a half-sent HTTP request header must not hang shutdown on SIGTERM.
#[cfg(unix)]
#[test]
fn serve_stalled_partial_header_client_closes_promptly_on_sigterm() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let mut child = spawn_serve(&data_dir, &fleet_dir, &[]);
    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let mut reader = BufReader::new(stderr_pipe);

    let ready_addr = wait_for_ready(&mut child, &mut reader, Duration::from_secs(30));

    // Open a TCP socket and send half an HTTP/1.1 request header (no \r\n\r\n terminator),
    // keeping the socket open across SIGTERM.
    let mut stalled = TcpStream::connect(ready_addr).expect("connect to ready server");
    stalled
        .write_all(b"GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .expect("write partial header");
    stalled.flush().unwrap();

    let sigterm_at = Instant::now();
    let kill_status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill_status.success(), "failed to send SIGTERM");

    let wait_deadline = Instant::now() + Duration::from_secs(4);
    let exit = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= wait_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "serve hung > 4s on SIGTERM with a stalled partial-header client (must close well under 10s)"
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let elapsed = sigterm_at.elapsed();
    drop(stalled);
    assert!(
        exit.success(),
        "serve must exit 0 on SIGTERM with partial-header client, got: {exit:?} (elapsed {elapsed:?})"
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "shutdown took too long with partial-header client: {elapsed:?}"
    );
}

/// Finding 4: `main.rs` must be the only `ServerStore::open` call site in `rust/apps/server/src/`.
#[test]
fn only_main_opens_server_store() {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut sites = Vec::new();
    for entry in std::fs::read_dir(&src_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let body = std::fs::read_to_string(&path).unwrap();
        let count = body.matches("ServerStore::open(").count();
        if count > 0 {
            sites.push((
                path.file_name().unwrap().to_string_lossy().into_owned(),
                count,
            ));
        }
    }
    assert_eq!(
        sites,
        vec![("main.rs".to_owned(), 1)],
        "main.rs must have the sole ServerStore::open call in rust/apps/server/src/"
    );
}

/// Finding 5 & 7: `serve` prints the first-run setup token exactly once, prints "ready" only
/// after bind (connecting immediately succeeds; a busy port fails without printing "ready"),
/// and exits 0 with lock released on SIGTERM after ready.
#[cfg(unix)]
#[test]
fn serve_ready_after_bind_single_setup_token_and_clean_sigterm() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    // 1. Pre-bind a port and confirm `serve` fails without emitting "ready".
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = occupied.local_addr().unwrap().port();
    let busy_out = Command::new(BIN)
        .args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            &busy_port.to_string(),
        ])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_FLEET_DIR", &fleet_dir)
        .env("CASHPILOT_FLEET_PORT", "off")
        .env("CASHPILOT_UPDATE_CHECK", "false")
        .output()
        .unwrap();
    drop(occupied);
    assert!(
        !busy_out.status.success(),
        "serve must fail when UI port is already bound"
    );
    let busy_stderr = String::from_utf8_lossy(&busy_out.stderr);
    assert!(
        !busy_stderr.contains("cashpilot-server ready on "),
        "serve must not print ready when bind fails; stderr:\n{busy_stderr}"
    );

    // 2. Fresh dir: start serve on ephemeral port, verify ready prints after bind,
    //    setup token prints once, and SIGTERM after ready exits 0 with lock released.
    let dir2 = tempfile::tempdir().unwrap();
    let data_dir2 = dir2.path().join("data");
    let fleet_dir2 = dir2.path().join("fleet");
    std::fs::create_dir_all(&data_dir2).unwrap();
    std::fs::create_dir_all(&fleet_dir2).unwrap();

    let mut child = spawn_serve(&data_dir2, &fleet_dir2, &[]);
    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let mut reader = BufReader::new(stderr_pipe);

    let mut collected = String::new();
    let ready_addr = wait_for_ready_collecting(
        &mut child,
        &mut reader,
        Duration::from_secs(30),
        &mut collected,
    );

    // Connecting immediately after "ready" must succeed (socket was bound before printing ready).
    let stream = TcpStream::connect_timeout(&ready_addr, Duration::from_secs(2))
        .expect("socket must already be bound when ready is printed");
    drop(stream);

    // Send SIGTERM after ready and drain remaining stderr.
    let kill_status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(kill_status.success(), "failed to send SIGTERM");

    let exit = wait_with_deadline(
        &mut child,
        Duration::from_secs(30),
        "serve did not exit within 30s of SIGTERM",
    );
    let mut rest = String::new();
    let _ = std::io::Read::read_to_string(&mut reader, &mut rest);
    collected.push_str(&rest);

    assert!(
        exit.success(),
        "SIGTERM after ready must exit 0, got: {exit:?}\nstderr:\n{collected}"
    );

    let token_lines = collected
        .lines()
        .filter(|l| l.contains(SETUP_TOKEN_LOG_MARKER))
        .count();
    assert_eq!(
        token_lines, 1,
        "setup token must be printed exactly once on first run, got {token_lines}:\n{collected}"
    );

    let reopened = ServerStore::open(&data_dir2, OpenOptions::default());
    assert!(
        reopened.is_ok(),
        "MigrateLock was not released after SIGTERM: {reopened:?}"
    );
}

/// Finding 6: a second SIGTERM during an active in-flight request drain forces immediate exit
/// (well before the 10 s drain deadline) while still releasing the MigrateLock.
#[cfg(unix)]
#[test]
fn serve_second_sigterm_during_in_flight_drain_forces_exit() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let mut child = spawn_serve(&data_dir, &fleet_dir, &[]);
    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let mut reader = BufReader::new(stderr_pipe);

    let ready_addr = wait_for_ready(&mut child, &mut reader, Duration::from_secs(30));

    // Send a complete HTTP/1.1 request header to an auth-exempt body-reading endpoint
    // (`POST /login`) with Content-Length: 100, withholding the body so the request stays
    // genuinely in-flight inside the handler during graceful drain.
    let mut in_flight = TcpStream::connect(ready_addr).expect("connect to ready server");
    in_flight
        .write_all(
            b"POST /login HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 100\r\n\r\nusername=",
        )
        .expect("write in-flight request");
    in_flight.flush().unwrap();
    std::thread::sleep(Duration::from_millis(150));

    // First SIGTERM initiates bounded graceful drain (10 s).
    let first = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(first.success(), "failed to send first SIGTERM");
    let drain_deadline = Instant::now() + Duration::from_secs(5);
    let mut line = String::new();
    let saw_draining = loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) > 0 && line.contains("shutdown: draining") {
            break true;
        }
        if Instant::now() >= drain_deadline || child.try_wait().unwrap().is_some() {
            break false;
        }
    };
    assert!(
        saw_draining,
        "server did not report the start of graceful drain"
    );
    assert!(
        child.try_wait().unwrap().is_none(),
        "server should still be draining the in-flight request before second SIGTERM"
    );

    // Second SIGTERM during drain must force immediate exit (well under 10 s).
    let second_at = Instant::now();
    let second = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(second.success(), "failed to send second SIGTERM");

    let wait_deadline = Instant::now() + Duration::from_secs(3);
    let exit = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= wait_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("second SIGTERM during drain did not force exit within 3 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let elapsed = second_at.elapsed();
    drop(in_flight);
    assert!(
        !exit.success(),
        "forced exit on second SIGTERM should return non-zero, got: {exit:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "second SIGTERM took too long to force exit: {elapsed:?}"
    );
    let reopened = ServerStore::open(&data_dir, OpenOptions::default());
    assert!(
        reopened.is_ok(),
        "MigrateLock was not released after forced second-SIGTERM exit: {reopened:?}"
    );
}

/// One signal drains a complete-but-bodyless POST for the bounded drain interval and exits
/// cleanly. The process lock must be available immediately afterwards.
#[cfg(unix)]
#[test]
fn serve_single_sigterm_drains_withheld_body_and_releases_lock() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let mut child = spawn_serve(&data_dir, &fleet_dir, &[]);
    let stderr_pipe = child.stderr.take().expect("stderr piped");
    let mut reader = BufReader::new(stderr_pipe);
    let ready_addr = wait_for_ready(&mut child, &mut reader, Duration::from_secs(30));
    let mut request = TcpStream::connect(ready_addr).expect("connect to ready server");
    request
        .write_all(
            b"POST /login HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 100\r\n\r\nusername=",
        )
        .unwrap();
    request.flush().unwrap();

    let started = Instant::now();
    Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    let deadline = started + Duration::from_secs(15);
    let exit = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "single-signal drain exceeded 15 seconds"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let elapsed = started.elapsed();
    assert!(exit.success(), "single-signal drain must exit 0: {exit:?}");
    assert!(
        elapsed >= Duration::from_secs(8),
        "drain ended before bounded wait: {elapsed:?}"
    );
    assert!(elapsed <= Duration::from_secs(15));
    assert!(ServerStore::open(&data_dir, OpenOptions::default()).is_ok());
}

/// A scheduler that returns cleanly while serving is an unexpected failure, even when the
/// listener has no client traffic. The debug-only hook drives the owner-task branch directly.
#[cfg(all(unix, debug_assertions))]
#[test]
fn serve_clean_scheduler_return_while_serving_exits_non_zero() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let mut child = Command::new(BIN)
        .args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .env_clear()
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_FLEET_DIR", &fleet_dir)
        .env("CASHPILOT_FLEET_PORT", "off")
        .env("CASHPILOT_UPDATE_CHECK", "false")
        .env("_TEST_SCHEDULER_END_WHILE_SERVING", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "scheduler-stop hook left serve running"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        !status.success(),
        "unexpected clean scheduler return must fail: {status}"
    );
}

#[cfg(unix)]
fn wait_for_ready(
    child: &mut std::process::Child,
    reader: &mut BufReader<std::process::ChildStderr>,
    timeout: Duration,
) -> SocketAddr {
    let mut buf = String::new();
    wait_for_ready_collecting(child, reader, timeout, &mut buf)
}

#[cfg(unix)]
fn wait_for_ready_collecting(
    child: &mut std::process::Child,
    reader: &mut BufReader<std::process::ChildStderr>,
    timeout: Duration,
    collected: &mut String,
) -> SocketAddr {
    let mut line = String::new();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) > 0 {
            collected.push_str(&line);
            if let Some(addr_str) = line.trim().strip_prefix("cashpilot-server ready on ") {
                return addr_str
                    .parse::<SocketAddr>()
                    .unwrap_or_else(|e| panic!("invalid ready addr {addr_str:?}: {e}"));
            }
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("cashpilot-server serve exited before ready: {status}\nstderr:\n{collected}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    panic!("cashpilot-server serve did not print ready within {timeout:?}\nstderr:\n{collected}");
}
