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
