//! The upgrade commands never print a credential that sits in the data directory's path.
//! Unix only: the test's data directory name holds `:`, which Windows does not allow.
#![cfg(unix)]

use std::fs;
use std::process::Command;

/// CodeRabbit (#1451, store-server main.rs:28): a data directory whose last restore did not
/// finish is refused by both upgrade paths, and the refusal names the marker path. A
/// credential in that path must not reach stderr; the refusal and the failure exit stay.
#[test]
fn upgrade_refusals_redact_a_credential_in_the_data_dir() {
    let base = tempfile::tempdir().unwrap();
    let data = base.path().join("u:secret1451@host-data");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join(".restore-in-progress"), b"{}").unwrap();
    let bin = env!("CARGO_BIN_EXE_cashpilot-store-server");

    let runs = [
        vec![
            "upgrade".to_owned(),
            "--database".to_owned(),
            data.join("cashpilot.db").display().to_string(),
        ],
        vec![
            "compat".to_owned(),
            "upgrade".to_owned(),
            "--data-dir".to_owned(),
            data.display().to_string(),
        ],
    ];
    for args in runs {
        let out = Command::new(bin)
            .args(&args)
            .env_remove("CASHPILOT_ENCRYPTION_KEY")
            .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?}: {stderr}");
        assert!(
            stderr.contains("upgrade failed") && stderr.contains("did not finish"),
            "{args:?}: the refusal must stay: {stderr}"
        );
        assert!(
            !stderr.contains("secret1451"),
            "{args:?}: the credential in the data directory leaked: {stderr}"
        );
    }
}

fn fixture_key() -> String {
    use base64::Engine as _;
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(b"cashpilot-fernet-fixture-v1");
    base64::engine::general_purpose::URL_SAFE.encode(digest)
}

/// Round 3 review (blocker 4): when the data directory cannot be opened for its sync (mode
/// 0300), both upgrade commands still succeed with the existing key and warn. That warning
/// names the directory, so a credential in its path must not reach stderr.
#[test]
fn upgrade_sync_warnings_redact_a_credential_in_the_data_dir() {
    use std::os::unix::fs::PermissionsExt;
    let base = tempfile::tempdir().unwrap();
    let data = base.path().join("u:secret1451w@host-data");
    fs::create_dir_all(&data).unwrap();
    let db = data.join("cashpilot.db");
    fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/server_v22_main.db"),
        &db,
    )
    .unwrap();
    fs::write(data.join(".fernet_key"), fixture_key()).unwrap();
    let bin = env!("CARGO_BIN_EXE_cashpilot-store-server");
    let run = |args: &[String]| {
        Command::new(bin)
            .args(args)
            .env_remove("CASHPILOT_ENCRYPTION_KEY")
            .env_remove("CASHPILOT_ENCRYPTION_KEY_FILE")
            .output()
            .unwrap()
    };
    let upgrade = vec![
        "upgrade".to_owned(),
        "--database".to_owned(),
        db.display().to_string(),
    ];
    let compat = vec![
        "compat".to_owned(),
        "upgrade".to_owned(),
        "--data-dir".to_owned(),
        data.display().to_string(),
    ];
    // First upgrade with normal permissions migrates the database.
    let first = run(&upgrade);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );

    fs::set_permissions(&data, fs::Permissions::from_mode(0o300)).unwrap();
    // A runner that lists a mode-0300 directory anyway (root) cannot fail the directory sync.
    if fs::File::open(&data).is_ok() {
        fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }
    let outs: Vec<_> = [&upgrade, &compat]
        .into_iter()
        .map(|a| (a.clone(), run(a)))
        .collect();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
    for (args, out) in outs {
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {stderr}");
        assert!(
            stderr.contains("warning") && stderr.contains("for sync"),
            "{args:?}: the sync warning must still show: {stderr}"
        );
        assert!(
            !stderr.contains("secret1451w"),
            "{args:?}: the credential in the data directory leaked: {stderr}"
        );
    }
}
