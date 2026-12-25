//! Integration tests for `cashpilot-worker retire` and `compat-python.sh -m app.worker_retire`
//! (3.x `app/worker_retire.py`, called by `scripts/cashpilot-vm:6192`).

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode, header},
    routing::post,
};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

fn worker_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cashpilot-worker")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retire_signs_with_worker_key_and_handles_ok_refused_and_missing_key() {
    let seen = Arc::new(Mutex::new(None::<(String, Value)>));
    let seen_clone = Arc::clone(&seen);
    let app = Router::new().route(
        "/api/workers/retire",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let seen = Arc::clone(&seen_clone);
            async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                *seen.lock().unwrap() = Some((auth.clone(), body.clone()));
                if auth == "Bearer fixture-worker-own-key" {
                    (StatusCode::OK, Json(json!({"status": "retired"})))
                } else if auth == "Bearer fixture-nonstring-detail" {
                    (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        Json(json!({"detail": [{"msg": "bad client_id"}]})),
                    )
                } else {
                    (
                        StatusCode::FORBIDDEN,
                        Json(json!({"detail": "not a secure vm worker"})),
                    )
                }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let ui_url = format!("http://{addr}");

    // 1. Missing CASHPILOT_UI_URL -> exit 1, clear message.
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new(worker_bin())
        .arg("retire")
        .env("CASHPILOT_DATA_DIR", tmp.path())
        .env_remove("CASHPILOT_UI_URL")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("CASHPILOT_UI_URL is not set"),
        "stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 2. Public cleartext http:// URL refused.
    let out_pub = Command::new(worker_bin())
        .arg("retire")
        .env("CASHPILOT_DATA_DIR", tmp.path())
        .env("CASHPILOT_UI_URL", "http://example.com:8080")
        .output()
        .unwrap();
    assert_eq!(out_pub.status.code(), Some(1));
    let pub_out = String::from_utf8_lossy(&out_pub.stdout);
    assert!(pub_out.contains("plain http://"), "stdout: {pub_out}");
    assert!(
        pub_out.contains("example.com"),
        "host must be named: {pub_out}"
    );

    // 3. Missing .worker_key -> exit 1, asks nothing.
    let out_nokey = Command::new(worker_bin())
        .arg("retire")
        .env("CASHPILOT_DATA_DIR", tmp.path())
        .env("CASHPILOT_UI_URL", &ui_url)
        .output()
        .unwrap();
    assert_eq!(out_nokey.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out_nokey.stdout).contains("no key of its own"));
    assert!(seen.lock().unwrap().is_none());

    // 4. Valid .worker_key and .worker_id -> 200 OK via compat-python.sh (`scripts/cashpilot-vm:6192`).
    fs::write(tmp.path().join(".worker_key"), "fixture-worker-own-key").unwrap();
    fs::write(tmp.path().join(".worker_id"), "vm-client-1").unwrap();
    let script_src =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/docker/compat-python.sh");
    let shim_copy = tmp.path().join("compat-python.sh");
    let shim_text = fs::read_to_string(&script_src)
        .unwrap()
        .replace("/app/cashpilot-worker", worker_bin());
    fs::write(&shim_copy, shim_text).unwrap();
    let out_ok = Command::new("sh")
        .arg(&shim_copy)
        .args(["-m", "app.worker_retire"])
        .env("CASHPILOT_DATA_DIR", tmp.path())
        .env("CASHPILOT_UI_URL", &ui_url)
        .output()
        .unwrap();
    assert_eq!(
        out_ok.status.code(),
        Some(0),
        "stdout: {} stderr: {}",
        String::from_utf8_lossy(&out_ok.stdout),
        String::from_utf8_lossy(&out_ok.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out_ok.stdout).trim(),
        "the UI forgot this worker"
    );
    assert_eq!(
        *seen.lock().unwrap(),
        Some((
            "Bearer fixture-worker-own-key".to_owned(),
            json!({"client_id": "vm-client-1"})
        ))
    );

    // 5. Refused (403 with JSON detail) -> exit 1 with detail message.
    fs::write(tmp.path().join(".worker_key"), "fixture-other-key").unwrap();
    let out_refused = Command::new(worker_bin())
        .arg("retire")
        .env("CASHPILOT_DATA_DIR", tmp.path())
        .env("CASHPILOT_UI_URL", &ui_url)
        .output()
        .unwrap();
    assert_eq!(out_refused.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out_refused.stdout).trim(),
        "the UI refused (403): not a secure vm worker"
    );

    // 6. Non-string JSON `detail` is formatted instead of falling back to HTTP reason.
    fs::write(tmp.path().join(".worker_key"), "fixture-nonstring-detail").unwrap();
    let out_422 = Command::new(worker_bin())
        .arg("retire")
        .env("CASHPILOT_DATA_DIR", tmp.path())
        .env("CASHPILOT_UI_URL", &ui_url)
        .output()
        .unwrap();
    assert_eq!(out_422.status.code(), Some(1));
    let out_422_str = String::from_utf8_lossy(&out_422.stdout);
    assert!(
        out_422_str.contains("the UI refused (422):") && out_422_str.contains("bad client_id"),
        "expected non-string JSON detail in stdout, got: {out_422_str}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retire_timeout_and_unreachable_ui_messages() {
    use cashpilot_config::Env;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join(".worker_key"), "fixture-worker-own-key").unwrap();
    fs::write(tmp.path().join(".worker_id"), "vm-timeout-1").unwrap();

    // 1. Stalled server -> TimeoutException within the injected 200 ms timeout.
    let stalled = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stalled_addr = stalled.local_addr().unwrap();
    let _accept_guard = tokio::spawn(async move {
        if let Ok((_sock, _)) = stalled.accept().await {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
    let env_timeout = Env::from_pairs([
        ("CASHPILOT_DATA_DIR", tmp.path().to_str().unwrap()),
        ("CASHPILOT_UI_URL", &format!("http://{stalled_addr}")),
    ]);
    let start = Instant::now();
    let (ok_t, msg_t) = cashpilot_worker::retire::retire_with_timeout(
        &env_timeout,
        "box-t",
        Duration::from_millis(200),
    )
    .await;
    assert!(!ok_t);
    assert_eq!(msg_t, "the UI did not answer: TimeoutException");
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "injected timeout must not wait 15 s"
    );

    // 2. Closed port -> ConnectError.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed.local_addr().unwrap();
    drop(closed);
    let env_closed = Env::from_pairs([
        ("CASHPILOT_DATA_DIR", tmp.path().to_str().unwrap()),
        ("CASHPILOT_UI_URL", &format!("http://{closed_addr}")),
    ]);
    // Windows retries a closed port for about 2 s before it reports the refusal.
    let (ok_c, msg_c) = cashpilot_worker::retire::retire_with_timeout(
        &env_closed,
        "box-c",
        Duration::from_secs(20),
    )
    .await;
    assert!(!ok_c);
    assert_eq!(msg_c, "the UI did not answer: ConnectError");
}

#[cfg(unix)]
struct ChildGuard(std::process::Child);

#[cfg(unix)]
impl std::ops::Deref for ChildGuard {
    type Target = std::process::Child;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(unix)]
impl std::ops::DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[cfg(unix)]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[cfg(unix)]
fn wait_for_ready_line<R: std::io::Read + Send + 'static>(
    child: &mut std::process::Child,
    pipe: R,
    needle: &str,
    timeout: std::time::Duration,
    label: &str,
) -> String {
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::time::Instant;

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    // Read on after the ready line: a closed pipe would break the
                    // child's next log line.
                    let _ = tx.send(line);
                }
            }
        }
    });

    let mut collected = String::new();
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            panic!("timed out waiting for {label}; output:\n{collected}");
        }
        match rx.recv_timeout(remaining) {
            Ok(line) => {
                collected.push_str(&line);
                if line.contains(needle) {
                    return collected;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timed out waiting for {label}; output:\n{collected}");
            }
            Err(RecvTimeoutError::Disconnected) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{label} exited before ready; output:\n{collected}");
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn worker_ignores_sighup_and_exits_cleanly_on_sigterm() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let mut child = ChildGuard(
        Command::new(worker_bin())
            .args(["--disposable", "--port", "0"])
            .env("CASHPILOT_DATA_DIR", tmp.path())
            .env("CASHPILOT_WORKER_NAME", "sighup-worker")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn cashpilot-worker --disposable"),
    );

    let stdout = child.stdout.take().unwrap();
    let _ = wait_for_ready_line(
        &mut child,
        stdout,
        "http://",
        Duration::from_secs(20),
        "worker --disposable ready",
    );
    assert!(
        child.try_wait().unwrap().is_none(),
        "worker exited before SIGHUP"
    );

    let pid = child.id().to_string();
    for _ in 0..2 {
        let st = Command::new("kill")
            .args(["-HUP", &pid])
            .status()
            .expect("send SIGHUP");
        assert!(st.success());
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            child.try_wait().unwrap().is_none(),
            "worker exited after SIGHUP"
        );
    }

    let _ = Command::new("kill").args(["-TERM", &pid]).status();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(Instant::now() < deadline, "worker did not exit on SIGTERM");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "expected exit 0 on SIGTERM, got {status}");
}

#[cfg(unix)]
#[test]
fn worker_serve_ignores_sighup_and_exits_cleanly_on_sigterm() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::process::Stdio;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let sock_path = tmp.path().join("docker.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let docker_thread = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let (status, body) = if first.starts_with("GET /_ping ") {
                        ("200 OK", "OK")
                    } else if first.starts_with("GET /containers/json")
                        || first.starts_with("GET /networks")
                    {
                        ("200 OK", "[]")
                    } else {
                        ("404 Not Found", r#"{"message":"not found"}"#)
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
        Command::new(worker_bin())
            .args(["serve", "--host", "127.0.0.1", "--port", "0"])
            .env("CASHPILOT_DATA_DIR", tmp.path())
            .env("CASHPILOT_WORKER_NAME", "sighup-serve-worker")
            .env("DOCKER_HOST", format!("unix://{}", sock_path.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn cashpilot-worker serve"),
    );

    let stderr = child.stderr.take().unwrap();
    let _ = wait_for_ready_line(
        &mut child,
        stderr,
        "cashpilot-worker ready",
        Duration::from_secs(20),
        "worker serve ready",
    );

    let pid = child.id().to_string();
    for _ in 0..2 {
        let st = Command::new("kill")
            .args(["-HUP", &pid])
            .status()
            .expect("send SIGHUP");
        assert!(st.success());
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            child.try_wait().unwrap().is_none(),
            "worker serve exited after SIGHUP"
        );
    }

    let _ = Command::new("kill").args(["-TERM", &pid]).status();
    let exit_deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(
            Instant::now() < exit_deadline,
            "worker serve did not exit on SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    stop.store(true, Ordering::Relaxed);
    let _ = docker_thread.join();
    assert!(status.success(), "expected exit 0 on SIGTERM, got {status}");
}
