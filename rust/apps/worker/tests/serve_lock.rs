#[cfg(unix)]
mod unix_serve_tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    };
    use std::time::{Duration, Instant};

    use cashpilot_socket_policy::write_digest_file;
    use cashpilot_store_worker::{WORKER_ID_FILENAME, WorkerStore};

    const BIN: &str = env!("CARGO_BIN_EXE_cashpilot-worker");

    /// Ensures a spawned `serve` child is always killed and reaped on panic or early return.
    struct ChildGuard(Child);

    impl std::ops::Deref for ChildGuard {
        type Target = Child;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl std::ops::DerefMut for ChildGuard {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_none() {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    fn wait_for_ready_stderr(child: &mut Child) -> String {
        let stderr = child.stderr.take().expect("piped stderr");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let mut collected = String::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timed out waiting for serve ready; stderr={collected}");
            }
            match rx.recv_timeout(remaining) {
                Ok(line) => {
                    collected.push_str(&line);
                    if line.contains("cashpilot-worker ready") {
                        return collected;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("timed out waiting for serve ready; stderr={collected}");
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("serve exited before ready; stderr={collected}");
                }
            }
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
                            } else if first_line.starts_with("GET /containers/json")
                                && first_line.contains("cashpilot.managed")
                            {
                                (
                                    "200 OK",
                                    r#"[{"Id":"c1","Labels":{"cashpilot.managed":"true","cashpilot.deployed-by":"worker"}}]"#.to_owned(),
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

    fn wait_with_deadline(child: &mut Child, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait().expect("poll child status") {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("serve child did not exit within {timeout:?} after SIGTERM (killed)");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Proves that `cashpilot-worker serve` opens `WorkerStore` and keeps its process-lifetime
    /// `MigrateLock` alive, pings Docker, stays silent on `policy.digest` when not proxied
    /// (socket outside `/run/cashpilot-docker/`), runs initial container inventory, and exits 0
    /// cleanly on SIGTERM within the deadline.
    #[test]
    fn serve_keeps_lock_skips_digest_when_unproxied_and_stops_cleanly_on_sigterm() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();

        let sock_path = dir.path().join("docker.sock");
        let _fake = FakeDockerUnix::start(&sock_path);
        // Even with a mismatched policy.digest beside a non-proxied socket, Python stays silent.
        write_digest_file(&dir.path().join("policy.digest"), "0000000000000000").unwrap();

        let mut child = ChildGuard(
            Command::new(BIN)
                .args(["serve", "--host", "127.0.0.1", "--port", "0"])
                .env_clear()
                .env("CASHPILOT_DATA_DIR", &data_dir)
                .env("CASHPILOT_FLEET_DIR", &fleet_dir)
                .env("CASHPILOT_WORKER_NAME", "test-box")
                .env("DOCKER_HOST", format!("unix://{}", sock_path.display()))
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );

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
        let status = wait_with_deadline(&mut child, Duration::from_secs(15));
        assert!(
            status.success(),
            "serve did not exit 0 on SIGTERM: {status:?}; stderr={stderr}"
        );
        assert!(
            !stderr.contains("WARNING: socket proxy policy digest"),
            "non-proxied socket must stay silent on policy.digest: {stderr}"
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

    /// Proves that `cashpilot-worker serve` accepts plaintext `tcp://` DOCKER_HOST (matching 3.x),
    /// skips policy.digest checks for TCP, and stops cleanly on SIGTERM.
    #[test]
    fn serve_accepts_plaintext_tcp_docker_host_and_stops_on_sigterm() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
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
                            ("200 OK", "[]".to_owned())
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

        let mut child = ChildGuard(
            Command::new(BIN)
                .args(["serve", "--host", "127.0.0.1", "--port", "0"])
                .env_clear()
                .env("CASHPILOT_DATA_DIR", &data_dir)
                .env("CASHPILOT_FLEET_DIR", &fleet_dir)
                .env("CASHPILOT_WORKER_NAME", "test-box")
                .env("DOCKER_HOST", format!("tcp://{addr}"))
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );

        let stderr = wait_for_ready_stderr(&mut child);
        send_sigterm(child.id());
        let status = wait_with_deadline(&mut child, Duration::from_secs(15));
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();

        assert!(
            status.success(),
            "serve over tcp:// did not exit 0 on SIGTERM: {status:?}; stderr={stderr}"
        );
        assert!(
            stderr.contains("cashpilot-worker ready (managed containers: 0)"),
            "expected ready line in stderr: {stderr}"
        );
    }

    /// Proves that `serve` keeps serving in monitor-only mode when Docker is unreachable,
    /// matching 3.x (`app/worker_api.py` lifespan), and still stops cleanly on SIGTERM.
    #[test]
    fn serve_runs_monitor_only_when_docker_is_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();
        let missing_sock = dir.path().join("no-docker.sock");

        let mut child = ChildGuard(
            Command::new(BIN)
                .args(["serve", "--host", "127.0.0.1", "--port", "0"])
                .env_clear()
                .env("CASHPILOT_DATA_DIR", &data_dir)
                .env("CASHPILOT_FLEET_DIR", &fleet_dir)
                .env("CASHPILOT_WORKER_NAME", "test-box")
                .env("DOCKER_HOST", format!("unix://{}", missing_sock.display()))
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );

        let stderr = wait_for_ready_stderr(&mut child);
        send_sigterm(child.id());
        let status = wait_with_deadline(&mut child, Duration::from_secs(15));

        assert!(
            status.success(),
            "monitor-only serve did not exit 0 on SIGTERM: {status:?}; stderr={stderr}"
        );
        assert!(
            stderr.contains("Docker: monitor-only"),
            "expected monitor-only notice in stderr: {stderr}"
        );
        assert!(
            stderr.contains("cashpilot-worker ready (Docker: monitor-only)"),
            "expected monitor-only ready line in stderr: {stderr}"
        );
    }

    #[test]
    fn check_and_serve_refuse_unsupported_docker_hosts_and_tls_env_vars() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();

        let cases = [
            ("https://127.0.0.1:2376", None, "not supported in 4.0 yet"),
            ("ssh://root@box", None, "not supported in 4.0 yet"),
            (
                "npipe:////./pipe/docker_engine",
                None,
                "not supported in 4.0 yet",
            ),
            ("tcp://127.0.0.1", None, "port is required"),
            ("tcp://127.0.0.1:0", None, "port is required"),
            ("http://127.0.0.1:0", None, "port is required"),
            ("tcp://:0", None, "port is required"),
            (
                "tcp://127.0.0.1:1",
                Some(("DOCKER_TLS_VERIFY", "1")),
                "not supported in 4.0 yet",
            ),
            (
                "tcp://127.0.0.1:1",
                Some(("DOCKER_TLS_VERIFY", "   ")),
                "not supported in 4.0 yet",
            ),
            (
                "tcp://127.0.0.1:1",
                Some(("DOCKER_CERT_PATH", "/certs")),
                "not supported in 4.0 yet",
            ),
            (
                "tcp://127.0.0.1:1",
                Some(("DOCKER_CERT_PATH", "  \t ")),
                "not supported in 4.0 yet",
            ),
        ];

        for (host, extra_env, expected) in cases {
            let mut check_cmd = Command::new(BIN);
            check_cmd
                .arg("check")
                .env_clear()
                .env("CASHPILOT_DATA_DIR", &data_dir)
                .env("CASHPILOT_FLEET_DIR", &fleet_dir)
                .env("CASHPILOT_WORKER_NAME", "test-box")
                .env("DOCKER_HOST", host);
            if let Some((k, v)) = extra_env {
                check_cmd.env(k, v);
            }
            let check_out = check_cmd.output().unwrap();
            assert_eq!(
                check_out.status.code(),
                Some(1),
                "check should refuse {host} ({extra_env:?}): stdout={} stderr={}",
                String::from_utf8_lossy(&check_out.stdout),
                String::from_utf8_lossy(&check_out.stderr)
            );
            let check_stdout = String::from_utf8_lossy(&check_out.stdout);
            assert!(
                check_stdout.contains(expected),
                "unexpected check stdout for {host} ({extra_env:?}): {check_stdout}"
            );

            let mut serve_cmd = Command::new(BIN);
            serve_cmd
                .args(["serve", "--host", "127.0.0.1", "--port", "0"])
                .env_clear()
                .env("CASHPILOT_DATA_DIR", &data_dir)
                .env("CASHPILOT_FLEET_DIR", &fleet_dir)
                .env("CASHPILOT_WORKER_NAME", "test-box")
                .env("DOCKER_HOST", host);
            if let Some((k, v)) = extra_env {
                serve_cmd.env(k, v);
            }
            let serve_out = serve_cmd.output().unwrap();
            assert!(
                !serve_out.status.success(),
                "serve should refuse {host} ({extra_env:?})"
            );
            let serve_stderr = String::from_utf8_lossy(&serve_out.stderr);
            assert!(
                serve_stderr.contains(expected),
                "unexpected serve stderr for {host} ({extra_env:?}): {serve_stderr}"
            );
        }
    }

    /// Readiness is announced only after the HTTP socket binds: with the port already taken,
    /// `serve` exits non-zero and never prints `cashpilot-worker ready`, in Docker or
    /// monitor-only mode.
    #[test]
    fn serve_never_announces_ready_when_the_http_port_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();
        let missing_sock = dir.path().join("no-docker.sock");
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port().to_string();

        let mut child = ChildGuard(
            Command::new(BIN)
                .args(["serve", "--host", "127.0.0.1", "--port", &port])
                .env_clear()
                .env("CASHPILOT_DATA_DIR", &data_dir)
                .env("CASHPILOT_FLEET_DIR", &fleet_dir)
                .env("CASHPILOT_WORKER_NAME", "test-box")
                .env("DOCKER_HOST", format!("unix://{}", missing_sock.display()))
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let status = wait_with_deadline(&mut child, Duration::from_secs(15));
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .expect("piped stderr")
            .read_to_string(&mut stderr)
            .unwrap();
        drop(taken);

        assert!(
            !status.success(),
            "serve on a taken port must fail; stderr={stderr}"
        );
        assert!(
            stderr.contains("Docker: monitor-only"),
            "expected the monitor-only notice: {stderr}"
        );
        assert!(
            stderr.contains("bind 127.0.0.1:"),
            "expected the bind failure: {stderr}"
        );
        assert!(
            !stderr.contains("cashpilot-worker ready"),
            "readiness was announced before the bind failed: {stderr}"
        );
    }
}
