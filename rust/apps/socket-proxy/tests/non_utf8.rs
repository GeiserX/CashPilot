//! A non-UTF-8 argument or environment entry must reach the refusal path
//! (exit 1) instead of panicking in std (exit 101) before any marker is written.
#![cfg(unix)]

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::process::Command;

fn proxy() -> Command {
    Command::new(env!("CARGO_BIN_EXE_cashpilot-socket-proxy"))
}

#[test]
fn non_utf8_argument_is_refused_without_panic() {
    let out = proxy()
        .arg(OsStr::from_bytes(b"--bad-\xff"))
        .output()
        .expect("run cashpilot-socket-proxy");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
    assert!(
        stderr.contains("cashpilot-socket-proxy:"),
        "stderr: {stderr}"
    );
}

#[test]
fn non_utf8_environment_entry_is_refused_without_panic() {
    let out = proxy()
        .env(OsStr::from_bytes(b"CASHPILOT_BAD_\xff"), "x")
        .output()
        .expect("run cashpilot-socket-proxy");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {stderr}");
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
}
