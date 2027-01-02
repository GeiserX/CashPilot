#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn fake_github_returns_missing_and_inconclusive_refs_together() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("curl");
    fs::write(
        &bin,
        r#"#!/bin/sh
for arg; do :; done
case "$arg" in
  */good) printf '{"sha":"ok"}200' ;;
  */gone) printf '404' ;;
  */limited) printf '429' ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        dir.path().join("wf.yml"),
        "uses: a/b@good\nuses: a/b@gone\nuses: a/b@limited\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_cashpilot-tools-release"))
            .current_dir(dir.path())
            .env("PATH", dir.path())
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN")
            .args(["check-action-pins", "--workflow-dir", "."])
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&[]);
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("wf.yml:2  a/b@gone does not exist"));
    assert!(stdout.contains("wf.yml:3  a/b@limited"));
    assert!(stdout.contains("2/3 reference(s) verified, 1 problem(s), 1 inconclusive"));
    let out = run(&["--offline"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("3 action reference(s) parsed"));
}
