//! Offline comparison with the pinned account mapping candidate.
use cashpilot_catalog::Catalog;
use serde_json::{Value, json};
use std::{fs, process::Command};
use tempfile::tempdir;

#[test]
#[ignore = "requires CASHPILOT_MAPPING_REFERENCE at 254ec122f and Python 3.12+"]
fn storj_account_setting() {
    let reference = std::env::var_os("CASHPILOT_MAPPING_REFERENCE").expect("mapping checkout");
    let output = Command::new(std::env::var_os("PYTHON").unwrap_or_else(|| "python3".into()))
        .args(["-IBS", "tests/account_setting.py"])
        .arg(reference)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cases: [(Value, [bool; 2]); 3] = serde_json::from_slice(&output.stdout).unwrap();
    let dir = tempdir().unwrap();
    for (collector, expected) in cases {
        let service = json!({
            "name": "Storj", "slug": "storj", "category": "storage", "status": "active",
            "description": "Synthetic node", "docker": {}, "collector": collector
        });
        fs::write(dir.path().join("storj.yml"), service.to_string()).unwrap();
        let catalog = Catalog::load(dir.path()).unwrap();
        let storj = catalog.get("storj").unwrap();
        assert_eq!(
            [false, true].map(|present| storj.account_stream_eligible(present)),
            expected,
            "collector: {collector}"
        );
    }
}
