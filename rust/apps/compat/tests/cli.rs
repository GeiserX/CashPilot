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

#[test]
#[should_panic(expected = "release pair output changed")]
fn rejects_changed_release_warning() {
    let mut result = Command::new(env!("CARGO_BIN_EXE_cashpilot-compat"))
        .args(["skew", "1.11.15", "1.4.4"])
        .output()
        .unwrap();
    result.stdout = b"same-series\n".to_vec();
    assert_warning(&result, 1, "skewed\n");
}

fn assert_warning(result: &std::process::Output, status: i32, text: &str) {
    assert_eq!(result.status.code(), Some(status));
    assert_eq!(
        result.stdout,
        text.as_bytes(),
        "release pair output changed"
    );
    assert!(result.stderr.is_empty());
}

// app.version at 93dda27bb, with the same versions on both axes.
#[test]
fn release_warning_matrix() {
    let pairs = [
        ("", "??????????????????"),
        ("dev", "??????????????????"),
        ("latest", "??????????????????"),
        ("1", "??????????????????"),
        ("v1.11.15", "????==!!???????!!!"),
        ("1.11.2", "????==!!???????!!!"),
        ("1.4.4", "????!!=!???????!!!"),
        ("1.04.4", "????!!!=???????!!!"),
        ("vv1.11.0", "??????????????????"),
        ("1.2.3-rc1", "??????????????????"),
        ("3.5.²", "??????????????????"),
        ("3.٤.1", "??????????????????"),
        ("1..2", "??????????????????"),
        ("1.2.", "??????????????????"),
        ("1.2.1234567890", "??????????????????"),
        ("1.2.999999999", "????!!!!???????==="),
        ("\x1cv1.2\x1f", "????!!!!???????==="),
        ("  v1.2.3.4\n", "????!!!!???????==="),
    ];
    assert_eq!(pairs.len(), 18);
    for (reference, row) in pairs {
        assert_eq!(row.len(), pairs.len());
        for ((reported, _), verdict) in pairs.into_iter().zip(row.bytes()) {
            let (status, text) = match verdict {
                b'!' => (1, "skewed\n"),
                b'=' => (0, "same-series\n"),
                b'?' => (0, "unknown\n"),
                _ => panic!("unknown matrix entry"),
            };
            let result = Command::new(env!("CARGO_BIN_EXE_cashpilot-compat"))
                .args(["skew", reference, reported])
                .output()
                .unwrap();
            assert_warning(&result, status, text);
        }
    }
}
