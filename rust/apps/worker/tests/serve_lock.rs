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
        let deadline = Instant::now() + Duration::from_secs(60);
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

    struct BackupSigtermDocker {
        addr: std::net::SocketAddr,
        stop: Arc<AtomicBool>,
        pause_started_rx: mpsc::Receiver<()>,
        archive_started_rx: mpsc::Receiver<()>,
        unpaused: Arc<AtomicBool>,
        events: Arc<std::sync::Mutex<Vec<String>>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl BackupSigtermDocker {
        fn start(pause_delay: Duration, archive_hold: Duration) -> Self {
            Self::start_full(pause_delay, archive_hold, Duration::ZERO, None)
        }

        fn start_full(
            pause_delay: Duration,
            archive_hold: Duration,
            unpause_delay: Duration,
            pause_reply: Option<&'static str>,
        ) -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);
            let unpaused = Arc::new(AtomicBool::new(false));
            let unpaused_bg = Arc::clone(&unpaused);
            let events = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let events_bg = Arc::clone(&events);
            let (pause_started_tx, pause_started_rx) = mpsc::channel();
            let (archive_started_tx, archive_started_rx) = mpsc::channel();

            let inspect = r#"{"Id":"id-myst-sigterm","Name":"/cashpilot-mysterium","Config":{"Image":"mysteriumnetwork/myst:latest","Labels":{"cashpilot.managed":"true","cashpilot.service":"mysterium","cashpilot.instance":"1"}},"State":{"Status":"running","Running":true},"Mounts":[{"Type":"volume","Name":"mysterium-data","Destination":"/var/lib/mysterium-node"}]}"#.to_owned();

            let handle = std::thread::spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut sock, _)) => {
                            let _ = sock.set_nonblocking(false);
                            let stop_req = Arc::clone(&stop_flag);
                            let unpaused_req = Arc::clone(&unpaused_bg);
                            let events_req = Arc::clone(&events_bg);
                            let pause_tx = pause_started_tx.clone();
                            let archive_tx = archive_started_tx.clone();
                            let inspect = inspect.clone();
                            std::thread::spawn(move || {
                                let mut buf = [0u8; 8192];
                                let n = sock.read(&mut buf).unwrap_or(0);
                                if n == 0 {
                                    return;
                                }
                                let req = String::from_utf8_lossy(&buf[..n]);
                                let first = req.lines().next().unwrap_or("");
                                let mut parts = first.split_whitespace();
                                let method = parts.next().unwrap_or("");
                                let path = parts.next().unwrap_or("");

                                if method == "GET" && path == "/_ping" {
                                    let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK");
                                    return;
                                }
                                if method == "GET" && path == "/containers/cashpilot-mysterium/json"
                                {
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{inspect}",
                                        inspect.len()
                                    );
                                    let _ = sock.write_all(resp.as_bytes());
                                    return;
                                }
                                if method == "GET" && path.starts_with("/containers/json") {
                                    let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]");
                                    return;
                                }
                                if method == "POST" && path == "/containers/id-myst-sigterm/pause" {
                                    events_req.lock().unwrap().push("pause".into());
                                    let _ = pause_tx.send(());
                                    if !pause_delay.is_zero() {
                                        let deadline = Instant::now() + pause_delay;
                                        while Instant::now() < deadline
                                            && !stop_req.load(Ordering::Relaxed)
                                        {
                                            std::thread::sleep(Duration::from_millis(50));
                                        }
                                        if stop_req.load(Ordering::Relaxed) {
                                            return;
                                        }
                                    }
                                    if let Some(mode) = pause_reply {
                                        match mode {
                                            "drop" => {
                                                // Close without answering (unknown outcome).
                                                return;
                                            }
                                            "409_paused" => {
                                                let body = r#"{"message":"Container id-myst-sigterm is already paused"}"#;
                                                let resp = format!(
                                                    "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                                    body.len()
                                                );
                                                let _ = sock.write_all(resp.as_bytes());
                                                return;
                                            }
                                            "409_stopped" => {
                                                let body = r#"{"message":"Container id-myst-sigterm is not running"}"#;
                                                let resp = format!(
                                                    "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                                    body.len()
                                                );
                                                let _ = sock.write_all(resp.as_bytes());
                                                return;
                                            }
                                            _ => {}
                                        }
                                    }
                                    let _ = sock.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                                    return;
                                }
                                if method == "POST" && path == "/containers/id-myst-sigterm/unpause"
                                {
                                    events_req.lock().unwrap().push("unpause".into());
                                    unpaused_req.store(true, Ordering::SeqCst);
                                    if !unpause_delay.is_zero() {
                                        let deadline = Instant::now() + unpause_delay;
                                        while Instant::now() < deadline
                                            && !stop_req.load(Ordering::Relaxed)
                                        {
                                            std::thread::sleep(Duration::from_millis(50));
                                        }
                                        return;
                                    }
                                    let _ = sock.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                                    return;
                                }
                                if method == "GET"
                                    && path.starts_with("/containers/id-myst-sigterm/archive")
                                {
                                    events_req.lock().unwrap().push("archive".into());
                                    let _ = archive_tx.send(());
                                    let deadline = Instant::now() + archive_hold;
                                    while Instant::now() < deadline
                                        && !stop_req.load(Ordering::Relaxed)
                                    {
                                        std::thread::sleep(Duration::from_millis(50));
                                    }
                                    return;
                                }
                                let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 23\r\nConnection: close\r\n\r\n{\"message\":\"not found\"}");
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                addr,
                stop,
                pause_started_rx,
                archive_started_rx,
                unpaused,
                events,
                handle: Some(handle),
            }
        }
    }

    impl Drop for BackupSigtermDocker {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn free_local_port() -> u16 {
        use std::sync::atomic::AtomicU16;
        // Allocate from 20000..31000 (below Linux 32768 and macOS 49152 ephemeral ranges)
        // with an atomic counter seeded by PID so parallel tests and `:0` ephemeral binds
        // cannot race on the same port between probe and child `serve` bind.
        const BASE: u16 = 20_000;
        const SPAN: u16 = 11_000;
        static NEXT_OFFSET: AtomicU16 = AtomicU16::new(0);
        let pid_seed = ((std::process::id() % u32::from(SPAN)) as u16).wrapping_mul(13) % SPAN;
        for _ in 0..SPAN {
            let offset = NEXT_OFFSET.fetch_add(1, Ordering::Relaxed);
            let port = BASE + ((pid_seed.wrapping_add(offset)) % SPAN);
            if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
                return port;
            }
        }
        panic!("no free local port found in {BASE}..{}", BASE + SPAN);
    }

    fn send_backup_request(port: u16, api_key: &str) -> std::net::TcpStream {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let body = format!("{{\"passphrase\":\"sigterm-backup-{}\"}}", "1234567890");
        let req = format!(
            "POST /api/containers/mysterium/backup HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {api_key}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes()).unwrap();
        stream.flush().unwrap();
        stream
    }

    #[test]
    fn serve_sigterm_unpauses_after_client_disconnects_during_pause() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();

        let fake = BackupSigtermDocker::start(Duration::from_millis(700), Duration::from_secs(5));
        let api_key = format!("worker-sigterm-{}", "pause-test");

        let (mut child, port, _stderr) = start_serve(
            free_local_port,
            &data_dir,
            &fleet_dir,
            &api_key,
            &fake.addr.to_string(),
        );

        let client = send_backup_request(port, &api_key);
        fake.pause_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker never called pause");

        // Client disconnects while Docker is still answering the pause request.
        drop(client);
        std::thread::sleep(Duration::from_millis(100));

        // SIGTERM arrives while the pause is still in flight.
        send_sigterm(child.id());
        let status = wait_with_deadline(&mut child, Duration::from_secs(10));
        assert!(
            status.success(),
            "serve did not exit 0 on SIGTERM: {status:?}"
        );
        assert!(
            fake.unpaused.load(Ordering::SeqCst),
            "container left PAUSED after client disconnect during pause + SIGTERM; events={:?}",
            fake.events.lock().unwrap()
        );
    }

    #[test]
    fn serve_sigterm_unpauses_connected_backup_still_running() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();

        let fake = BackupSigtermDocker::start(Duration::ZERO, Duration::from_secs(20));
        let api_key = format!("worker-sigterm-{}", "connected-test");

        let (mut child, port, _stderr) = start_serve(
            free_local_port,
            &data_dir,
            &fleet_dir,
            &api_key,
            &fake.addr.to_string(),
        );

        let _client = send_backup_request(port, &api_key);
        fake.archive_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker never started archive read");

        // Client stays connected; SIGTERM arrives while archive read is still running.
        send_sigterm(child.id());
        let status = wait_with_deadline(&mut child, Duration::from_secs(20));
        assert!(
            status.success(),
            "serve did not exit 0 on SIGTERM: {status:?}"
        );
        assert!(
            fake.unpaused.load(Ordering::SeqCst),
            "container left PAUSED when connected backup was running at SIGTERM; events={:?}",
            fake.events.lock().unwrap()
        );
    }

    fn collect_stderr(child: &mut Child) -> Arc<std::sync::Mutex<String>> {
        let stderr = child.stderr.take().expect("piped stderr");
        let buf = Arc::new(std::sync::Mutex::new(String::new()));
        let bg = Arc::clone(&buf);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => bg.lock().unwrap().push_str(&line),
                }
            }
        });
        buf
    }

    /// Start `serve` and wait until it is ready. Another process can take the port between the
    /// probe and the bind of `serve`, so a port in use is given up for the next one.
    fn start_serve(
        mut next_port: impl FnMut() -> u16,
        data_dir: &Path,
        fleet_dir: &Path,
        api_key: &str,
        docker_addr: &str,
    ) -> (ChildGuard, u16, Arc<std::sync::Mutex<String>>) {
        // A worker accepts the shared fleet key for enrollment only; write `.worker_key`
        // so the spawned worker is enrolled for these serve/shutdown tests.
        std::fs::write(data_dir.join(".worker_key"), api_key).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        for _ in 0..5 {
            let port = next_port();
            let mut child = ChildGuard(
                Command::new(BIN)
                    .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
                    .env_clear()
                    .env("CASHPILOT_DATA_DIR", data_dir)
                    .env("CASHPILOT_FLEET_DIR", fleet_dir)
                    .env("CASHPILOT_WORKER_NAME", "test-box")
                    .env("CASHPILOT_API_KEY", api_key)
                    .env("DOCKER_HOST", format!("tcp://{docker_addr}"))
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap(),
            );
            let buf = collect_stderr(&mut child);
            loop {
                let logged = buf.lock().unwrap().clone();
                if logged.contains("cashpilot-worker ready") {
                    return (child, port, buf);
                }
                let lower = logged.to_ascii_lowercase();
                if lower.contains("address already in use") || lower.contains("addrinuse") {
                    break;
                }
                if let Some(status) = child.try_wait().expect("poll serve status") {
                    // The reader thread drops its copy of the buffer once it has read every line.
                    let drained = Instant::now() + Duration::from_secs(5);
                    while Arc::strong_count(&buf) > 1 && Instant::now() < drained {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let final_log = buf.lock().unwrap().clone();
                    let final_lower = final_log.to_ascii_lowercase();
                    if final_lower.contains("address already in use")
                        || final_lower.contains("addrinuse")
                    {
                        break;
                    }
                    panic!(
                        "cashpilot-worker serve exited early ({status}) before ready; stderr:\n{final_log}"
                    );
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for serve ready; stderr={logged}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        panic!("five ports in a row were in use");
    }

    #[test]
    fn start_serve_gives_up_a_port_that_another_process_took() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();
        let fake = BackupSigtermDocker::start(Duration::ZERO, Duration::ZERO);
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let taken_port = taken.local_addr().unwrap().port();
        let mut first = Some(taken_port);
        let (mut child, port, _stderr) = start_serve(
            || first.take().unwrap_or_else(free_local_port),
            &data_dir,
            &fleet_dir,
            "worker-port-test",
            &fake.addr.to_string(),
        );
        assert_ne!(port, taken_port);
        send_sigterm(child.id());
        assert!(wait_with_deadline(&mut child, Duration::from_secs(10)).success());
    }

    #[test]
    fn serve_sigterm_logs_container_name_when_unpause_or_pause_hangs_killed_at_10s() {
        for (case, pause_delay, unpause_delay) in [
            ("hung_unpause", Duration::ZERO, Duration::from_secs(30)),
            ("hung_pause", Duration::from_secs(30), Duration::ZERO),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let data_dir = dir.path().join("data");
            let fleet_dir = dir.path().join("fleet");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::create_dir_all(&fleet_dir).unwrap();

            let fake = BackupSigtermDocker::start_full(
                pause_delay,
                Duration::from_secs(30),
                unpause_delay,
                None,
            );
            let api_key = format!("worker-sigterm-{case}-key");

            let (mut child, port, stderr_buf) = start_serve(
                free_local_port,
                &data_dir,
                &fleet_dir,
                &api_key,
                &fake.addr.to_string(),
            );

            let _client = send_backup_request(port, &api_key);
            if case == "hung_unpause" {
                fake.archive_started_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("worker never started archive read");
            } else {
                fake.pause_started_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("worker never started pause");
            }

            // Send SIGTERM, then simulate Docker's 10s stop_grace_period SIGKILL.
            send_sigterm(child.id());
            std::thread::sleep(Duration::from_secs(10));
            let _ = child.kill();
            let _ = child.wait();
            std::thread::sleep(Duration::from_millis(100));

            let logged = stderr_buf.lock().unwrap().clone();
            assert!(
                logged.contains("cashpilot-mysterium"),
                "{case}: container name missing from log after SIGTERM + 10s kill; stderr={logged}"
            );
        }
    }

    #[test]
    fn serve_backup_pause_failure_attempts_unpause_and_logs_container_name() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();

        let fake = BackupSigtermDocker::start_full(
            Duration::ZERO,
            Duration::from_secs(5),
            Duration::ZERO,
            Some("drop"),
        );
        let api_key = format!("worker-pause-fail-{}", "test");

        let (mut child, port, stderr_buf) = start_serve(
            free_local_port,
            &data_dir,
            &fleet_dir,
            &api_key,
            &fake.addr.to_string(),
        );

        let mut client = send_backup_request(port, &api_key);
        let mut resp = String::new();
        let _ = client.read_to_string(&mut resp);

        send_sigterm(child.id());
        let status = wait_with_deadline(&mut child, Duration::from_secs(10));
        assert!(status.success());

        assert!(
            fake.unpaused.load(Ordering::SeqCst),
            "worker did not attempt unpause after pause failure; events={:?}",
            fake.events.lock().unwrap()
        );
        let logged = stderr_buf.lock().unwrap().clone();
        assert!(
            logged.contains("cashpilot-mysterium"),
            "container name missing from log on pause failure; stderr={logged}"
        );
    }

    #[test]
    fn serve_backup_pause_409_sends_no_unpause_and_logs_no_critical() {
        for mode in ["409_paused", "409_stopped"] {
            let dir = tempfile::tempdir().unwrap();
            let data_dir = dir.path().join("data");
            let fleet_dir = dir.path().join("fleet");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::create_dir_all(&fleet_dir).unwrap();

            let fake = BackupSigtermDocker::start_full(
                Duration::ZERO,
                Duration::from_secs(5),
                Duration::ZERO,
                Some(mode),
            );
            let api_key = format!("worker-pause-{mode}-key");

            let (mut child, port, stderr_buf) = start_serve(
                free_local_port,
                &data_dir,
                &fleet_dir,
                &api_key,
                &fake.addr.to_string(),
            );

            let mut client = send_backup_request(port, &api_key);
            let mut resp = String::new();
            let _ = client.read_to_string(&mut resp);
            assert!(
                resp.starts_with("HTTP/1.1 500"),
                "{mode}: expected 500 on refused pause, got: {resp}"
            );

            send_sigterm(child.id());
            let status = wait_with_deadline(&mut child, Duration::from_secs(10));
            assert!(status.success(), "{mode}: serve did not exit 0: {status:?}");

            assert!(
                !fake.unpaused.load(Ordering::SeqCst),
                "{mode}: worker must not send unpause when Docker answered 409; events={:?}",
                fake.events.lock().unwrap()
            );
            let logged = stderr_buf.lock().unwrap().clone();
            assert!(
                !logged.contains("CRITICAL"),
                "{mode}: unexpected CRITICAL log on 409 refused pause; stderr={logged}"
            );
        }
    }

    #[test]
    fn serve_sigterm_logs_active_paused_container_warning_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let fleet_dir = dir.path().join("fleet");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&fleet_dir).unwrap();

        let fake = BackupSigtermDocker::start_full(
            Duration::ZERO,
            Duration::from_secs(30),
            Duration::from_secs(30),
            None,
        );
        let api_key = ["worker", "sigterm", "paused", "log", "key"].join("-");

        let (mut child, port, stderr_buf) = start_serve(
            free_local_port,
            &data_dir,
            &fleet_dir,
            &api_key,
            &fake.addr.to_string(),
        );

        let _client = send_backup_request(port, &api_key);
        fake.archive_started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker never started archive read");

        send_sigterm(child.id());
        let expected = "WARNING: shutdown requested while cashpilot-mysterium is paused or pausing for backup; attempting unpause (if killed before completion, run: docker unpause cashpilot-mysterium)";
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_warning = false;
        while Instant::now() < deadline {
            if stderr_buf.lock().unwrap().contains(expected) {
                saw_warning = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        let logged = stderr_buf.lock().unwrap().clone();
        assert!(
            saw_warning,
            "SIGTERM must log active paused containers immediately via log_active_paused_containers; expected {expected:?} in stderr={logged}"
        );
    }
}
