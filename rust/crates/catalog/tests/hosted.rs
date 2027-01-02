//! Offline comparison with the pinned account mapping candidate.
use cashpilot_catalog::Catalog;
use serde_json::{Value, json};
use std::fs;
use tempfile::tempdir;

#[test]
fn storj_account_setting() {
    let cases: [(Value, [bool; 2]); 3] =
        serde_json::from_str(include_str!("account-setting.json")).unwrap();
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
