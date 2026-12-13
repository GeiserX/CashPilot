use std::process::Command;

#[test]
fn an_unrepresentable_day_is_an_argument_error_before_the_fixture_opens() {
    // The working folder has no fixture, so only the argument check can answer.
    let dir = std::env::temp_dir().join(format!("cp-decisions-args-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // The first day whose Unix seconds overflow i64.
    let day = (i64::MAX / 86_400 + 1).to_string();
    let out = Command::new(env!("CARGO_BIN_EXE_cashpilot-account-decisions-replay"))
        .args(["history", &day])
        .current_dir(&dir)
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("UTC day out of range"), "{stderr}");
    assert!(!dir.join("decision-fixture.sqlite").exists());
}
