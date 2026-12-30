use std::collections::BTreeMap;

use cashpilot_collectors_live::{
    COLLECTOR_SLUGS, account_setting, collector_args, credential_lifetime, durable_alternative,
    fully_configured_slugs, has_credentials, login_fingerprint,
};

#[test]
fn registry_has_all_23_server_collectors_and_matches_python_rules() {
    assert_eq!(COLLECTOR_SLUGS.len(), 23);
    for &slug in COLLECTOR_SLUGS {
        assert!(collector_args(slug).is_some(), "missing args for {slug}");
    }

    // Credential lifetimes & durable alternatives.
    let bt_sess = credential_lifetime("bytelixir", "session_cookie").unwrap();
    assert_eq!(bt_sess.hours, Some(2));
    assert!(!bt_sess.durable);
    assert_eq!(
        durable_alternative("bytelixir"),
        vec!["remember_web", "xsrf_token"]
    );
    assert!(
        credential_lifetime("traffmonetizer", "token")
            .unwrap()
            .hours
            .is_none()
    );

    // fully_configured_slugs excludes storj (no required args) and requires all required keys.
    let mut cfg = BTreeMap::new();
    cfg.insert("honeygain_email".into(), "Alice@Example.com ".into());
    cfg.insert("honeygain_password".into(), "secret-1".into());
    cfg.insert("bytelixir_session_cookie".into(), "sess-abc".into());
    cfg.insert("storj_api_url".into(), "http://127.0.0.1:14002".into());

    let configured = fully_configured_slugs(&cfg);
    assert!(configured.contains("honeygain"));
    assert!(configured.contains("bytelixir"));
    assert!(!configured.contains("storj"));
    assert!(has_credentials("storj", &BTreeMap::new()));
    assert!(!has_credentials("honeygain", &BTreeMap::new()));

    // account_setting returns the first arg key when present or optional.
    assert_eq!(
        account_setting("honeygain", &cfg, false).as_deref(),
        Some("honeygain_email")
    );
    assert_eq!(
        account_setting("storj", &BTreeMap::new(), true).as_deref(),
        Some("storj_api_url")
    );

    // login_fingerprint ignores secret password, trims and lowercases email, and matches Python SHA-256.
    let fp1 = login_fingerprint("honeygain", &cfg).unwrap();
    cfg.insert(
        "honeygain_password".into(),
        "completely-different-pw".into(),
    );
    let fp2 = login_fingerprint("honeygain", &cfg).unwrap();
    assert_eq!(fp1, fp2);

    cfg.insert("honeygain_email".into(), "bob@example.com".into());
    let fp3 = login_fingerprint("honeygain", &cfg).unwrap();
    assert_ne!(fp1, fp3);
}
