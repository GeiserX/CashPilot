use std::process::Command;

/// Lead requirement: `migrate-owners` must exit non-zero with the honest unimplemented message.
#[test]
fn migrate_owners_exits_nonzero_with_honest_message() {
    let output = Command::new(env!("CARGO_BIN_EXE_cashpilot-worker"))
        .arg("migrate-owners")
        .output()
        .expect("run cashpilot-worker migrate-owners");

    assert!(
        !output.status.success(),
        "migrate-owners must exit non-zero, got {:?}",
        output.status
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "migrate-owners is not implemented in this build yet; your volumes were not changed"
        ),
        "unexpected stderr: {stderr}"
    );
}
