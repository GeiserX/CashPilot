#[cfg(unix)]
use std::io::Write;
use std::io::{BufRead, BufReader};
#[cfg(unix)]
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use cashpilot_store_server::{OpenOptions, SETUP_TOKEN_LOG_MARKER, ServerStore};

const BIN: &str = env!("CARGO_BIN_EXE_cashpilot-server");

/// A spawned server whose stderr a background thread reads, so every wait in this file is
/// bounded by its deadline even while the child stays silent. Dropping it (a failed
/// assertion included) kills and reaps the child.
struct Server {
    child: Child,
    lines: Receiver<String>,
    seen: String,
}

impl Server {
    fn start(mut cmd: Command) -> Self {
        let mut child = cmd.stderr(Stdio::piped()).spawn().unwrap();
        let pipe = child.stderr.take().expect("stderr piped");
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(n) if n > 0 => {
                        if tx.send(line.clone()).is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        });
        Self {
            child,
            lines,
            seen: String::new(),
        }
    }

    #[cfg(unix)]
    fn pid(&self) -> String {
        self.child.id().to_string()
    }

    fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().unwrap()
    }

    /// Wait until a stderr line matches `pred`, the child exits, or `timeout` passes.
    fn wait_for_line(&mut self, timeout: Duration, pred: impl Fn(&str) -> bool) -> Option<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            match self
                .lines
                .recv_timeout((deadline - now).min(Duration::from_millis(50)))
            {
                Ok(line) => {
                    self.seen.push_str(&line);
                    if pred(&line) {
                        return Some(line);
                    }
                }
                // The pipe closed: the child is gone and every line is read.
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Collect what is left on stderr after the child exited, bounded by `timeout`.
    fn drain(&mut self, timeout: Duration) -> &str {
        let _ = self.wait_for_line(timeout, |_| false);
        &self.seen
    }

    /// Wait for the child to exit; on timeout kill and reap it and fail with its stderr.
    fn wait_exit(&mut self, timeout: Duration, context: &str) -> ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.exited() {
                return status;
            }
            let now = Instant::now();
            if now >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                let seen = self.drain(Duration::from_secs(2)).to_owned();
                panic!("{context}\nstderr:\n{seen}");
            }
            // Keep reading so a full pipe can never stall the child, but never past the deadline.
            let step = (deadline - now).min(Duration::from_millis(25));
            let _ = self.wait_for_line(step, |_| false);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// A local stand-in for CoinGecko and Frankfurter. Every `serve` here points the
/// startup and 15-minute `exchange_rates` job at one (the binary is built with the
/// `test-endpoints` feature through this package's self dev-dependency), so no debug test
/// reaches the internet. A release build has no redirect: under `cargo test --release` the
/// quote jobs reach the real hosts, as a release artifact does. It reads each full request head, then answers `200 {}`
/// (no quotes) and counts the hits per source.
struct QuotesMock {
    base: String,
    crypto_hits: Arc<AtomicUsize>,
    fiat_hits: Arc<AtomicUsize>,
}

fn quotes_mock() -> QuotesMock {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let crypto_hits = Arc::new(AtomicUsize::new(0));
    let fiat_hits = Arc::new(AtomicUsize::new(0));
    let (crypto, fiat) = (Arc::clone(&crypto_hits), Arc::clone(&fiat_hits));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (crypto, fiat) = (Arc::clone(&crypto), Arc::clone(&fiat));
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match std::io::Read::read(&mut stream, &mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&head);
                let path = head.split_whitespace().nth(1).unwrap_or_default();
                if path.starts_with("/api/v3/simple/price?") {
                    crypto.fetch_add(1, Ordering::SeqCst);
                } else if path.starts_with("/v1/latest?") {
                    fiat.fetch_add(1, Ordering::SeqCst);
                }
                let _ = std::io::Write::write_all(
                    &mut stream,
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            });
        }
    });
    QuotesMock {
        base,
        crypto_hits,
        fiat_hits,
    }
}

fn serve_command(data_dir: &Path, fleet_dir: &Path, extra_args: &[&str]) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .args(extra_args)
        .env_clear()
        .env("CASHPILOT_TEST_QUOTES_BASE", quotes_mock().base)
        .env("CASHPILOT_DATA_DIR", data_dir)
        .env("CASHPILOT_FLEET_DIR", fleet_dir)
        .env("CASHPILOT_FLEET_PORT", "off")
        .env("CASHPILOT_UPDATE_CHECK", "false")
        .stdout(Stdio::null());
    // Windows keeps SystemRoot (and its siblings): without them Winsock cannot start, so
    // serve fails to bind (os error 10106) and never reaches the quote refresh.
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
    cmd
}

fn spawn_serve(data_dir: &Path, fleet_dir: &Path, extra_args: &[&str]) -> Server {
    Server::start(serve_command(data_dir, fleet_dir, extra_args))
}

#[cfg(unix)]
fn sigterm(server: &Server) {
    let status = Command::new("kill")
        .args(["-TERM", &server.pid()])
        .status()
        .unwrap();
    assert!(status.success(), "failed to send SIGTERM");
}

#[cfg(unix)]
fn wait_for_ready(server: &mut Server, timeout: Duration) -> SocketAddr {
    let Some(line) = server.wait_for_line(timeout, |l| l.contains("cashpilot-server ready on "))
    else {
        let status = server.exited();
        panic!(
            "cashpilot-server serve did not print ready within {timeout:?} (exit: {status:?})\nstderr:\n{}",
            server.seen
        );
    };
    let addr_str = line
        .trim()
        .strip_prefix("cashpilot-server ready on ")
        .unwrap_or_default();
    addr_str
        .parse::<SocketAddr>()
        .unwrap_or_else(|e| panic!("invalid ready addr {addr_str:?}: {e}"))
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

    let mut server = spawn_serve(&data_dir, &fleet_dir, &[]);

    // Wait for `serve` to register its signal handler and emit the setup-token announcement line.
    let saw_marker = server
        .wait_for_line(Duration::from_secs(20), |l| {
            l.contains(SETUP_TOKEN_LOG_MARKER)
        })
        .is_some();
    assert!(
        saw_marker,
        "serve did not emit SETUP_TOKEN_LOG_MARKER before timeout (exit: {:?})\nstderr:\n{}",
        server.exited(),
        server.seen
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
        sigterm(&server);
        let exit = server.wait_exit(
            Duration::from_secs(30),
            "serve did not exit within 30s of SIGTERM",
        );
        assert!(
            exit.success(),
            "serve did not exit cleanly on SIGTERM: {exit:?}"
        );
    }
    #[cfg(not(unix))]
    drop(server);
    let reopened = ServerStore::open(&data_dir, OpenOptions::default());
    assert!(
        reopened.is_ok(),
        "reopen failed after serve exited: {reopened:?}"
    );
}

/// A folder permission must not cost the owner the dashboard, as in 3.x.
#[cfg(unix)]
#[test]
fn serve_starts_without_a_usable_fleet_folder_and_says_why_once() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    // A file in place of the folder refuses every user, root included.
    let fleet_dir = dir.path().join("fleet");
    std::fs::write(&fleet_dir, b"").unwrap();

    let mut server = spawn_serve(&data_dir, &fleet_dir, &[]);
    let addr = wait_for_ready(&mut server, Duration::from_secs(30));
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .write_all(
            b"POST /api/workers/heartbeat HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer \r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");

    sigterm(&server);
    let exit = server.wait_exit(Duration::from_secs(30), "serve did not stop");
    assert!(exit.success(), "{exit:?}");
    let log = server.drain(Duration::from_secs(2));
    let lines: Vec<_> = log
        .lines()
        .filter(|l| l.contains("No shared fleet key"))
        .collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(
        lines[0].contains("set CASHPILOT_API_KEY") && lines[0].contains("restart"),
        "{}",
        lines[0]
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

    let mut server = spawn_serve(&data_dir, &fleet_dir, &[]);
    let status = server.wait_exit(
        Duration::from_secs(20),
        "cashpilot-server serve idled instead of exiting when a startup step failed",
    );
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

    let mut cmd = serve_command(&data_dir, &fleet_dir, &[]);
    cmd.env("CASHPILOT_ENCRYPTION_KEY_FILE", &key_file);
    let mut server = Server::start(cmd);
    let saw_marker = server
        .wait_for_line(Duration::from_secs(20), |l| {
            l.contains(SETUP_TOKEN_LOG_MARKER)
        })
        .is_some();
    assert!(
        saw_marker,
        "serve did not start with the external key file; stderr:\n{}",
        server.seen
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

    let mut cmd = serve_command(&data_dir, &fleet_dir, &[]);
    cmd.env("_TEST_STORE_OPEN_DELAY_MS", "1500");
    let mut server = Server::start(cmd);
    let saw_opening = server
        .wait_for_line(Duration::from_secs(20), |l| {
            l.contains("test: opening store")
        })
        .is_some();
    assert!(
        saw_opening,
        "did not observe store-open delay marker (exit: {:?})\nstderr:\n{}",
        server.exited(),
        server.seen
    );

    // Deliver SIGTERM while ServerStore::open is in progress.
    sigterm(&server);
    let exit = server.wait_exit(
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

    let mut server = spawn_serve(&data_dir, &fleet_dir, &[]);
    let ready_addr = wait_for_ready(&mut server, Duration::from_secs(30));

    // Open a TCP socket and send half an HTTP/1.1 request header (no \r\n\r\n terminator),
    // keeping the socket open across SIGTERM.
    let mut stalled = TcpStream::connect(ready_addr).expect("connect to ready server");
    stalled
        .write_all(b"GET /api/health HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .expect("write partial header");
    stalled.flush().unwrap();

    let sigterm_at = Instant::now();
    sigterm(&server);
    let exit = server.wait_exit(
        Duration::from_secs(4),
        "serve hung > 4s on SIGTERM with a stalled partial-header client (must close well under 10s)",
    );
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
        let body = std::fs::read_to_string(&path)
            .unwrap()
            .replace("\r\n", "\n");
        let prod = body.split("#[cfg(test)]\nmod").next().unwrap_or("");
        let count = prod.matches("ServerStore::open(").count();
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
    let mut cmd = Command::new(BIN);
    cmd.args([
        "serve",
        "--host",
        "127.0.0.1",
        "--port",
        &busy_port.to_string(),
    ])
    .env_clear()
    .env("CASHPILOT_TEST_QUOTES_BASE", quotes_mock().base)
    .env("CASHPILOT_DATA_DIR", &data_dir)
    .env("CASHPILOT_FLEET_DIR", &fleet_dir)
    .env("CASHPILOT_FLEET_PORT", "off")
    .env("CASHPILOT_UPDATE_CHECK", "false")
    .stdout(Stdio::null());
    let mut busy = Server::start(cmd);
    let busy_status = busy.wait_exit(
        Duration::from_secs(30),
        "serve did not exit within 30s on an occupied UI port",
    );
    drop(occupied);
    let busy_stderr = busy.drain(Duration::from_secs(5)).to_owned();
    assert!(
        !busy_status.success(),
        "serve must fail when UI port is already bound"
    );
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

    let mut server = spawn_serve(&data_dir2, &fleet_dir2, &[]);
    let ready_addr = wait_for_ready(&mut server, Duration::from_secs(30));

    // Connecting immediately after "ready" must succeed (socket was bound before printing ready).
    let stream = TcpStream::connect_timeout(&ready_addr, Duration::from_secs(2))
        .expect("socket must already be bound when ready is printed");
    drop(stream);

    // Send SIGTERM after ready and drain remaining stderr.
    sigterm(&server);
    let exit = server.wait_exit(
        Duration::from_secs(30),
        "serve did not exit within 30s of SIGTERM",
    );
    let collected = server.drain(Duration::from_secs(5)).to_owned();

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

/// The dashboard starts without its fleet port, and the log says why the port is closed.
#[cfg(unix)]
#[test]
fn serve_logs_why_the_fleet_port_did_not_open() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let mut cmd = serve_command(&data_dir, &fleet_dir, &[]);
    cmd.env("CASHPILOT_FLEET_PORT", "hunter2");
    let mut server = Server::start(cmd);
    wait_for_ready(&mut server, Duration::from_secs(30));
    let said = server
        .seen
        .lines()
        .find(|l| l.contains("The fleet port did not open"))
        .unwrap_or_else(|| panic!("no reason in the log:\n{}", server.seen));
    assert!(
        said.contains("CASHPILOT_FLEET_PORT") && !said.contains("hunter2"),
        "{said}"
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

    let mut cmd = serve_command(&data_dir, &fleet_dir, &[]);
    cmd.env("_TEST_LOG_REQUEST_START", "1");
    let mut server = Server::start(cmd);
    let ready_addr = wait_for_ready(&mut server, Duration::from_secs(30));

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
    // `connect` returns once the kernel queues the connection, not once the server
    // accepted it. Signal only after the server has parsed the request.
    assert!(
        server
            .wait_for_line(Duration::from_secs(10), |l| l
                .contains("test: request started"))
            .is_some(),
        "the in-flight request never reached the server; stderr:\n{}",
        server.seen
    );

    // First SIGTERM initiates bounded graceful drain (10 s).
    sigterm(&server);
    let saw_draining = server
        .wait_for_line(Duration::from_secs(5), |l| l.contains("shutdown: draining"))
        .is_some();
    assert!(
        saw_draining,
        "server did not report the start of graceful drain\nstderr:\n{}",
        server.seen
    );
    assert!(
        server.exited().is_none(),
        "server should still be draining the in-flight request before second SIGTERM"
    );

    // Second SIGTERM during drain must force immediate exit (well under 10 s).
    let second_at = Instant::now();
    sigterm(&server);
    let exit = server.wait_exit(
        Duration::from_secs(3),
        "second SIGTERM during drain did not force exit within 3 s",
    );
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

    let mut cmd = serve_command(&data_dir, &fleet_dir, &[]);
    cmd.env("_TEST_LOG_REQUEST_START", "1");
    let mut server = Server::start(cmd);
    let ready_addr = wait_for_ready(&mut server, Duration::from_secs(30));
    let mut request = TcpStream::connect(ready_addr).expect("connect to ready server");
    request
        .write_all(
            b"POST /login HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 100\r\n\r\nusername=",
        )
        .unwrap();
    request.flush().unwrap();
    // `connect` returns once the kernel queues the connection, not once the server
    // accepted it. Signal only after the server has parsed the request.
    assert!(
        server
            .wait_for_line(Duration::from_secs(10), |l| l
                .contains("test: request started"))
            .is_some(),
        "the withheld-body request never reached the server; stderr:\n{}",
        server.seen
    );

    let started = Instant::now();
    sigterm(&server);
    let exit = server.wait_exit(
        Duration::from_secs(15),
        "single-signal drain exceeded 15 seconds",
    );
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

    let mut cmd = serve_command(&data_dir, &fleet_dir, &[]);
    cmd.env("_TEST_SCHEDULER_END_WHILE_SERVING", "1");
    let mut server = Server::start(cmd);
    let status = server.wait_exit(
        Duration::from_secs(15),
        "scheduler-stop hook left serve running",
    );
    assert!(
        !status.success(),
        "unexpected clean scheduler return must fail: {status}"
    );
}

/// Positive control for the quotes mock: a spawned `serve` fetches both quote sources
/// from `CASHPILOT_TEST_QUOTES_BASE` (startup `exchange_rates`), so neither request
/// went to api.coingecko.com or api.frankfurter.dev. Without the `test-endpoints`
/// feature the binary ignores the variable and this test fails. Runs on every
/// platform: it needs no signal and no ready line, and dropping `Server` kills it.
/// Debug builds only: a release build never reads the variable (see the next test).
#[cfg(debug_assertions)]
#[test]
fn serve_fetches_quotes_from_the_test_mock_not_the_internet() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let mock = quotes_mock();
    let mut cmd = serve_command(&data_dir, &fleet_dir, &[]);
    cmd.env("CASHPILOT_TEST_QUOTES_BASE", &mock.base);
    let mut server = Server::start(cmd);
    let deadline = Instant::now() + Duration::from_secs(60);
    while (mock.crypto_hits.load(Ordering::SeqCst) == 0
        || mock.fiat_hits.load(Ordering::SeqCst) == 0)
        && Instant::now() < deadline
        && server.exited().is_none()
    {
        // Keep collecting stderr for the failure message.
        let _ = server.wait_for_line(Duration::from_millis(50), |_| false);
    }
    assert!(
        mock.crypto_hits.load(Ordering::SeqCst) >= 1,
        "startup exchange_rates never asked the mock for CoinGecko quotes\nstderr:\n{}",
        server.seen
    );
    assert!(
        mock.fiat_hits.load(Ordering::SeqCst) >= 1,
        "startup exchange_rates never asked the mock for Frankfurter rates\nstderr:\n{}",
        server.seen
    );
}

/// The release twin of the positive control: a release binary carries no quote redirect,
/// even with the `test-endpoints` feature this package's self dev-dependency turns on for
/// `cargo test --release`. The redirect is read before the ready line, so by then a binary
/// that had it would have named the mock on stderr; the mock also gets no request.
#[cfg(not(debug_assertions))]
#[test]
fn release_serve_never_reads_the_test_quotes_base() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let fleet_dir = dir.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();
    let mock = quotes_mock();
    let mut cmd = serve_command(&data_dir, &fleet_dir, &[]);
    cmd.env("CASHPILOT_TEST_QUOTES_BASE", &mock.base);
    let mut server = Server::start(cmd);
    let ready = server.wait_for_line(Duration::from_secs(60), |l| {
        l.contains("cashpilot-server ready on")
    });
    assert!(
        ready.is_some(),
        "serve never got ready\nstderr:\n{}",
        server.seen
    );
    // Leave the startup quote refresh time to reach a redirect, if there were one.
    let _ = server.wait_for_line(Duration::from_secs(3), |_| false);
    assert!(
        !server.seen.contains("test-endpoints build"),
        "a release build read CASHPILOT_TEST_QUOTES_BASE\nstderr:\n{}",
        server.seen
    );
    assert_eq!(mock.crypto_hits.load(Ordering::SeqCst), 0);
    assert_eq!(mock.fiat_hits.load(Ordering::SeqCst), 0);
}

/// Without this line nobody can tell a clean start from one that rewrote the database.
#[test]
fn serve_says_from_which_version_the_database_was_upgraded() {
    let schema_lines = |data_dir: &Path| {
        let fleet_dir = data_dir.join("fleet");
        let mut server = spawn_serve(data_dir, &fleet_dir, &[]);
        let ready = server.wait_for_line(Duration::from_secs(30), |l| {
            l.contains("cashpilot-server ready on ")
        });
        assert!(ready.is_some(), "{}", server.seen);
        server
            .seen
            .lines()
            .filter(|l| l.starts_with("Schema "))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let now = cashpilot_store_server::SCHEMA_VERSION;
    let unchanged = [format!(
        "Schema at version {now}; no migration needed this boot."
    )];

    let fresh = tempfile::tempdir().unwrap();
    assert_eq!(schema_lines(fresh.path()), unchanged);

    // A real 3.x database, without its logins and services, so that no job calls a provider.
    let old = tempfile::tempdir().unwrap();
    let db_path = old.path().join("cashpilot.db");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/store-server/tests/fixtures/server_v22_main.db"),
        &db_path,
    )
    .unwrap();
    let removed = cashpilot_store_server::INERT_CONFIG_KEYS;
    let values: Vec<String> = {
        let db = rusqlite::Connection::open(&db_path).unwrap();
        db.execute_batch("DELETE FROM config; DELETE FROM deployments; DELETE FROM workers;")
            .unwrap();
        removed
            .iter()
            .map(|key| {
                let value = format!("fixture-value-of-{}", key.len());
                db.execute(
                    "INSERT INTO config (key, value) VALUES (?1, ?2)",
                    [*key, value.as_str()],
                )
                .unwrap();
                value
            })
            .collect()
    };
    let lines = schema_lines(old.path());
    assert_eq!(lines.len(), 1, "{lines:?}");
    let start = format!("Schema now at version {now} (was 22). Migrations applied this boot: ");
    assert!(lines[0].starts_with(&start), "{}", lines[0]);
    for name in removed.iter().chain(&["v4.migrations_table"]) {
        assert!(lines[0].contains(name), "{name}: {}", lines[0]);
    }
    for value in &values {
        assert!(!lines[0].contains(value), "{}", lines[0]);
    }
    assert_eq!(schema_lines(old.path()), unchanged);
}
