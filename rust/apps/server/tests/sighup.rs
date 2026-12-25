//! Integration tests verifying SIGHUP is ignored by `cashpilot-server` instead of ending it.

#[cfg(unix)]
#[test]
fn server_ignores_sighup_and_exits_cleanly_on_sigterm() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // Local quotes stub so `serve` never makes an outside request.
    let quotes = TcpListener::bind("127.0.0.1:0").unwrap();
    let quotes_base = format!("http://{}", quotes.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in quotes.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 1024];
                let mut head = Vec::new();
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let fleet_dir = tmp.path().join("fleet");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&fleet_dir).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_cashpilot-server"))
        .args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .env_clear()
        .env("CASHPILOT_TEST_QUOTES_BASE", &quotes_base)
        .env("CASHPILOT_DATA_DIR", &data_dir)
        .env("CASHPILOT_FLEET_DIR", &fleet_dir)
        .env("CASHPILOT_FLEET_PORT", "off")
        .env("CASHPILOT_UPDATE_CHECK", "false")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cashpilot-server");

    let stderr = child.stderr.take().unwrap();
    let mut reader = BufReader::new(stderr);
    let mut line = String::new();
    let mut all_stderr = String::new();
    let mut ready = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        all_stderr.push_str(&line);
        if line.contains("cashpilot-server ready on") {
            ready = true;
            break;
        }
    }
    assert!(
        ready,
        "server never announced readiness; stderr:\n{all_stderr}"
    );

    let pid = child.id().to_string();
    // Send SIGHUP twice and confirm the process stays alive.
    for _ in 0..2 {
        let status = Command::new("kill")
            .args(["-HUP", &pid])
            .status()
            .expect("send SIGHUP");
        assert!(status.success());
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            child.try_wait().unwrap().is_none(),
            "server exited after SIGHUP"
        );
    }

    // Send SIGTERM and confirm clean exit 0.
    let _ = Command::new("kill").args(["-TERM", &pid]).status();
    let exit_deadline = Instant::now() + Duration::from_secs(10);
    let exit_status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(
            Instant::now() < exit_deadline,
            "server did not exit on SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        exit_status.success(),
        "expected exit 0 on SIGTERM, got {exit_status}"
    );
}

#[cfg(unix)]
#[test]
fn server_disposable_ignores_sighup_and_exits_cleanly_on_sigterm() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut child = Command::new(env!("CARGO_BIN_EXE_cashpilot-server"))
        .args(["--disposable", "--port", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cashpilot-server --disposable");

    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap_or(0);
    assert!(
        n > 0 && line.contains("http://"),
        "server --disposable never announced readiness; stdout: {line:?}"
    );

    let pid = child.id().to_string();
    for _ in 0..2 {
        let status = Command::new("kill")
            .args(["-HUP", &pid])
            .status()
            .expect("send SIGHUP");
        assert!(status.success());
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            child.try_wait().unwrap().is_none(),
            "server --disposable exited after SIGHUP"
        );
    }

    let _ = Command::new("kill").args(["-TERM", &pid]).status();
    let exit_deadline = Instant::now() + Duration::from_secs(10);
    let exit_status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(
            Instant::now() < exit_deadline,
            "server --disposable did not exit on SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        exit_status.success(),
        "expected exit 0 on SIGTERM, got {exit_status}"
    );
}
