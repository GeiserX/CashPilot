//! `build.rs` stops a release build that contains the test hooks.

use std::process::Command;

#[test]
fn a_release_build_with_the_test_hooks_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let script = tmp
        .path()
        .join(format!("build-script{}", std::env::consts::EXE_SUFFIX));
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let compiled = Command::new(rustc)
        .args(["--edition", "2024", "-o"])
        .arg(&script)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/build.rs"))
        .status()
        .unwrap();
    assert!(compiled.success());
    let builds = |profile: &str, hooks: bool| {
        let mut run = Command::new(&script);
        run.env_remove("CARGO_FEATURE_FAULT_INJECTION")
            // Cargo sets it for a build script, and since 1.101 no longer for a test that runs.
            .env("OUT_DIR", tmp.path())
            .env("PROFILE", profile);
        if hooks {
            run.env("CARGO_FEATURE_FAULT_INJECTION", "1");
        }
        run.output().unwrap().status.success()
    };
    assert!(!builds("release", true), "the hooks got into a release");
    assert!(builds("release", false));
    assert!(builds("debug", true));
}
