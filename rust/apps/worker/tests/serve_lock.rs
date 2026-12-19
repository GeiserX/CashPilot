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

        let mut child = Command::new(BIN)
            .arg("serve")
            .env_clear()
            .env("CASHPILOT_DATA_DIR", &data_dir)
            .env("CASHPILOT_FLEET_DIR", &fleet_dir)
            .env("CASHPILOT_WORKER_NAME", "test-box")
            .env("DOCKER_HOST", format!("tcp://{addr}"))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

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

    #[test]
    fn check_and_serve_refuse_https_and_ssh_docker_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();

        for host in ["https://127.0.0.1:2376", "ssh://root@box"] {
            let check_out = Command::new(BIN)
                .arg("check")
                .env_clear()
                .env("CASHPILOT_DATA_DIR", &data_dir)
                .env("CASHPILOT_FLEET_DIR", &fleet_dir)
                .env("CASHPILOT_WORKER_NAME", "test-box")
                .env("DOCKER_HOST", host)
                .output()
                .unwrap();
            assert_eq!(
                check_out.status.code(),
                Some(1),
                "check should refuse {host}: stdout={} stderr={}",
                String::from_utf8_lossy(&check_out.stdout),
                String::from_utf8_lossy(&check_out.stderr)
            );
            let check_stdout = String::from_utf8_lossy(&check_out.stdout);
            assert!(
                check_stdout.contains("not supported in 4.0 yet"),
                "unexpected check stdout for {host}: {check_stdout}"
            );

            let serve_out = Command::new(BIN)
                .arg("serve")
                .env_clear()
                .env("CASHPILOT_DATA_DIR", &data_dir)
                .env("CASHPILOT_FLEET_DIR", &fleet_dir)
                .env("CASHPILOT_WORKER_NAME", "test-box")
                .env("DOCKER_HOST", host)
                .output()
                .unwrap();
            assert!(!serve_out.status.success(), "serve should refuse {host}");
            let serve_stderr = String::from_utf8_lossy(&serve_out.stderr);
            assert!(
                serve_stderr.contains("not supported in 4.0 yet"),
                "unexpected serve stderr for {host}: {serve_stderr}"
            );
        }
    }
}
