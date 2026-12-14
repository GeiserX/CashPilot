use std::process::Command;

fn check(args: &[&str], status: i32, stdout: &str) {
    let output = Command::new(env!("CARGO_BIN_EXE_cashpilot-compat"))
        .args(args)
        .output()
        .expect("run cashpilot-compat");
    assert_eq!(output.status.code(), Some(status), "{args:?}");
    assert_eq!(output.stdout, stdout.as_bytes(), "{args:?}");
    if status == 2 {
        assert!(output.stderr.starts_with(b"Usage:"));
    } else {
        assert!(output.stderr.is_empty(), "{args:?}");
    }
}

#[test]
fn only_known_skew_fails_the_check() {
    check(&["skew", "1.11.15", "1.11.2"], 0, "same-series\n");
    check(&["skew", "1.11.15", "1.4.4"], 1, "skewed\n");
    check(&["skew", "", "4.5.6"], 0, "unknown\n");
}

#[test]
fn desktop_version_preserves_an_unstamped_build() {
    check(&["desktop-version", " v4.5.6 "], 0, "4.5.6\n");
    check(&["desktop-version", ""], 0, "\n");
}

#[test]
fn missing_argument_is_a_usage_error() {
    check(&["skew", "1.11.15"], 2, "");
}
