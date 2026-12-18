#[cfg(unix)]
mod unix_serve_tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::{Duration, Instant};

    use cashpilot_socket_policy::write_digest_file;
    use cashpilot_store_worker::{WORKER_ID_FILENAME, WorkerStore};

    const BIN: &str = env!("CARGO_BIN_EXE_cashpilot-worker");

    fn wait_for_ready_stderr(child: &mut Child) -> String {
        let stderr = child.stderr.take().expect("piped stderr");
        let mut reader = BufReader::new(stderr);
        let mut collected = String::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).expect("read stderr line");
            if n == 0 {
                panic!("serve exited before ready; stderr={collected}");
            }
            collected.push_str(&line);
            if line.contains("cashpilot-worker ready") {
                return collected;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for serve ready; stderr={collected}"
            );
        }
    }

    struct FakeDockerUnix {
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl FakeDockerUnix {
        fn start(sock_path: &Path) -> Self {
            let listener = UnixListener::bind(sock_path).unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let mut buf = [0u8; 4096];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let first_line = req.lines().next().unwrap_or("");
                            let (status, body) = if first_line.starts_with("GET /_ping ") {
                                ("200 OK", "OK".to_owned())
                            } else if first_line.starts_with("GET /containers/json") {
                                (
                                    "200 OK",
                                    r#"[{"Id":"c1","Labels":{"cashpilot.deployed-by":"worker"}},{"Id":"c2","Labels":{"other":"x"}}]"#.to_owned(),
                                )
                            } else {
                                ("404 Not Found", r#"{"message":"not found"}"#.to_owned())
                            };
                            let resp = format!(
                                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for FakeDockerUnix {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn send_sigterm(pid: u32) {
        let status = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .expect("send SIGTERM");
        assert!(status.success(), "kill -TERM failed: {status}");
    }

    /// Proves that `cashpilot-worker serve` opens `WorkerStore` and keeps its process-lifetime
    /// `MigrateLock` alive, pings Docker, warns (never refuses) on a mismatched `policy.digest`,
    /// runs initial container inventory, and exits 0 cleanly on SIGTERM.
    #[test]
    fn serve_keeps_lock_warns_on_digest_mismatch_and_stops_cleanly_on_sigterm() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();

        let sock_path = dir.path().join("docker.sock");
        let _fake = FakeDockerUnix::start(&sock_path);
        write_digest_file(&dir.path().join("policy.digest"), "0000000000000000").unwrap();

        let mut child = Command::new(BIN)
            .arg("serve")
            .env_clear()
            .env("CASHPILOT_DATA_DIR", &data_dir)
            .env("CASHPILOT_FLEET_DIR", &fleet_dir)
            .env("CASHPILOT_WORKER_NAME", "test-box")
            .env("DOCKER_HOST", format!("unix://{}", sock_path.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let stderr = wait_for_ready_stderr(&mut child);
        let id_path = data_dir.join(WORKER_ID_FILENAME);
        assert!(id_path.exists(), "serve did not initialize .worker_id");

        // While `serve` is alive, a second `WorkerStore::open` must fail to acquire the lock.
        let second = WorkerStore::open(&data_dir, "test-box", false);
        assert!(
            second.is_err(),
            "second WorkerStore::open succeeded while `serve` was running — lock was dropped!"
        );

        // Send SIGTERM (what `docker stop` sends to PID 1) and verify clean exit code 0.
        send_sigterm(child.id());
        let status = child.wait().unwrap();
        assert!(
            status.success(),
            "serve did not exit 0 on SIGTERM: {status:?}; stderr={stderr}"
        );
        assert!(
            stderr.contains("WARNING: socket proxy policy digest mismatch"),
            "expected digest mismatch warning in stderr: {stderr}"
        );
        assert!(
            stderr.contains("cashpilot-worker ready (managed containers: 1)"),
            "expected inventory ready line in stderr: {stderr}"
        );

        // Lock is released after clean shutdown.
        let reopened = WorkerStore::open(&data_dir, "test-box", false);
        assert!(
            reopened.is_ok(),
            "reopen failed after serve exited: {reopened:?}"
        );
    }

    /// Proves that an unreadable `policy.digest` (e.g. directory at path) warns and does NOT
    /// refuse `cashpilot-worker serve`.
    #[test]
    fn serve_warns_without_refusing_on_unreadable_policy_digest() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();

        let sock_path = dir.path().join("docker.sock");
        let _fake = FakeDockerUnix::start(&sock_path);
        // A directory at policy.digest cannot be read as a file -> triggers Unreadable warning.
        std::fs::create_dir_all(dir.path().join("policy.digest")).unwrap();

        let mut child = Command::new(BIN)
            .arg("serve")
            .env_clear()
            .env("CASHPILOT_DATA_DIR", &data_dir)
            .env("CASHPILOT_FLEET_DIR", &fleet_dir)
            .env("CASHPILOT_WORKER_NAME", "test-box")
            .env("DOCKER_HOST", format!("unix://{}", sock_path.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let stderr = wait_for_ready_stderr(&mut child);
        assert!(data_dir.join(WORKER_ID_FILENAME).exists());

        send_sigterm(child.id());
        let status = child.wait().unwrap();
        assert!(
            status.success(),
            "serve did not exit 0 on SIGTERM: {status:?}; stderr={stderr}"
        );
        assert!(
            stderr.contains("WARNING: could not read socket proxy policy digest file"),
            "expected unreadable policy warning in stderr: {stderr}"
        );
        assert!(
            stderr.contains("cashpilot-worker ready (managed containers: 1)"),
            "expected inventory ready line in stderr: {stderr}"
        );
    }

    #[test]
    fn serve_refuses_plaintext_tcp_docker_host() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();

        let out = Command::new(BIN)
            .arg("serve")
            .env_clear()
            .env("CASHPILOT_DATA_DIR", &data_dir)
            .env("CASHPILOT_FLEET_DIR", &fleet_dir)
            .env("CASHPILOT_WORKER_NAME", "test-box")
            .env("DOCKER_HOST", "tcp://127.0.0.1:2375")
            .output()
            .unwrap();
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("refuses plaintext TCP"),
            "unexpected stderr: {stderr}"
        );
    }
}
