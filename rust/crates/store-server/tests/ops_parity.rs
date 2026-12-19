use cashpilot_config::Env;
use cashpilot_store_server::{
    DriftWarning, NewEarning, OpenOptions, RegisterOwnerOutcome, ServerStore,
};

#[test]
fn background_locale_is_read_at_start_and_validated() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    // Default when unset is "en".
    assert_eq!(
        store
            .resolve_background_locale(&["en", "es", "ar"])
            .unwrap(),
        "en"
    );

    // Stored supported locale takes effect (case-insensitive match returns canonical tag).
    store.set_background_locale("es").unwrap();
    assert_eq!(
        store
            .resolve_background_locale(&["en", "es", "ar"])
            .unwrap(),
        "es"
    );

    // Unsupported stored locale falls back to "en".
    store.set_background_locale("xx-ZZ").unwrap();
    assert_eq!(
        store
            .resolve_background_locale(&["en", "es", "ar"])
            .unwrap(),
        "en"
    );
}

#[test]
fn removed_deployment_tombstones_block_resync_until_explicit_redeploy() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    store
        .save_deployment("honeygain", "cid-1", "running")
        .unwrap();
    assert!(
        store
            .remove_deployment("honeygain", "2026-12-18T12:00:00Z")
            .unwrap()
    );
    assert!(store.is_deployment_removed("honeygain").unwrap());

    // Heartbeat reporting honeygain + earnapp adds earnapp but honours honeygain's tombstone.
    let added = store
        .sync_discovered_deployments(&["honeygain", "earnapp"])
        .unwrap();
    assert_eq!(added, vec!["earnapp".to_owned()]);
    let slugs: Vec<String> = store
        .list_deployments()
        .unwrap()
        .into_iter()
        .map(|d| d.slug)
        .collect();
    assert_eq!(slugs, vec!["earnapp".to_owned()]);

    // Explicit redeploy clears the tombstone and restores the deployment row.
    store
        .save_deployment("honeygain", "cid-2", "running")
        .unwrap();
    assert!(!store.is_deployment_removed("honeygain").unwrap());
    assert_eq!(store.list_deployments().unwrap().len(), 2);
}

#[test]
fn setup_token_gates_first_owner_and_umbrel_seed_uses_file_without_trim() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    // Without a token, registration fails closed.
    assert_eq!(
        store
            .register_first_owner_with_setup_token("admin", "hash", "anything")
            .unwrap(),
        RegisterOwnerOutcome::InvalidOrMissingToken
    );

    // Direct seed preserves leading/trailing whitespace (matching 3.x where it does not trim).
    let raw_tok = "  umbrel-token-with-spaces  ";
    assert!(store.seed_setup_token_if_no_users(raw_tok).unwrap());
    // Trimmed candidate does NOT match the untrimmed seeded token.
    assert_eq!(
        store
            .register_first_owner_with_setup_token("admin", "hash", raw_tok.trim())
            .unwrap(),
        RegisterOwnerOutcome::InvalidOrMissingToken
    );

    // _FILE resolution through ServerSettings overrides env and seeds when no users exist.
    let token_file = dir.path().join("umbrel_setup_token");
    std::fs::write(&token_file, "file-seeded-setup-token\n").unwrap();
    let env = Env::from_pairs([(
        "CASHPILOT_UMBREL_SETUP_TOKEN_FILE",
        token_file.to_str().unwrap(),
    )]);
    assert!(store.seed_setup_token_from_env(&env).unwrap());

    // Wrong token refused; right token consumes token and creates owner atomically.
    assert_eq!(
        store
            .register_first_owner_with_setup_token("admin", "hash", "wrong")
            .unwrap(),
        RegisterOwnerOutcome::InvalidOrMissingToken
    );
    let outcome = store
        .register_first_owner_with_setup_token("admin", "hash", "file-seeded-setup-token")
        .unwrap();
    assert!(matches!(outcome, RegisterOwnerOutcome::Created { user_id } if user_id > 0));
    assert!(!store.has_setup_token().unwrap());
    assert_eq!(store.user_count().unwrap(), 1);

    // Once an owner exists, seeding and first-owner registration are both refused.
    assert!(!store.seed_setup_token_from_env(&env).unwrap());
    assert_eq!(
        store
            .register_first_owner_with_setup_token("second", "hash", "file-seeded-setup-token")
            .unwrap(),
        RegisterOwnerOutcome::AlreadyInitialized
    );
}

#[test]
fn drift_ignored_mutes_take_effect_in_3x_shape() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    store.ignore_drift("honeygain", 7, "fp-v1").unwrap();
    assert!(store.is_drift_ignored("honeygain", 7, "fp-v1").unwrap());
    assert!(!store.is_drift_ignored("honeygain", 7, "fp-v2").unwrap());
    assert!(!store.is_drift_ignored("honeygain", 8, "fp-v1").unwrap());

    let active = store
        .filter_active_drift_warnings(vec![
            DriftWarning {
                slug: "honeygain".into(),
                worker_id: 7,
                catalog_fingerprint: "fp-v1".into(),
            },
            DriftWarning {
                slug: "honeygain".into(),
                worker_id: 7,
                catalog_fingerprint: "fp-v2".into(),
            },
            DriftWarning {
                slug: "earnapp".into(),
                worker_id: 7,
                catalog_fingerprint: "fp-a".into(),
            },
        ])
        .unwrap();
    assert_eq!(active.len(), 2);
    assert_eq!(active[0].catalog_fingerprint, "fp-v2");
    assert_eq!(active[1].slug, "earnapp");

    assert!(store.unignore_drift("honeygain", 7).unwrap());
    assert!(!store.is_drift_ignored("honeygain", 7, "fp-v1").unwrap());
}

#[test]
fn payout_account_key_preserves_updated_at_while_plain_set_config_refreshes() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    // Seed repocket_email with an old updated_at timestamp.
    store
        .set_config_for_service(
            "repocket_email",
            "alice@example.com",
            Some("repocket_email"),
        )
        .unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "UPDATE config SET updated_at = '2025-01-01 00:00:00.000' WHERE key = 'repocket_email'",
            [],
        )
        .unwrap();
    });

    // Rewriting the same value through catalog payout-account scope keeps updated_at unchanged.
    store
        .set_config_for_service(
            "repocket_email",
            "alice@example.com",
            Some("repocket_email"),
        )
        .unwrap();
    let preserved: String = store.with_connection(|conn| {
        conn.query_row(
            "SELECT updated_at FROM config WHERE key = 'repocket_email'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(preserved, "2025-01-01 00:00:00.000");

    // Plain set_config (not payout-account scoped) refreshes updated_at even on the same value.
    store
        .set_config_for_service("repocket_email", "alice@example.com", None)
        .unwrap();
    let refreshed: String = store.with_connection(|conn| {
        conn.query_row(
            "SELECT updated_at FROM config WHERE key = 'repocket_email'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_ne!(refreshed, "2025-01-01 00:00:00.000");
}

#[test]
fn operational_earnings_workers_alerts_stamps_and_vacuum_work() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    // Earnings + daily_low + payout_address change clearing + fx backfill.
    let id = store
        .save_earning(&NewEarning {
            platform: "ocean",
            balance: 0.005,
            currency: "BTC",
            date: "2026-12-18",
            fx_rate_usd: None,
            source: "server",
            earned: None,
            payout_address: Some("bc1qfirst"),
        })
        .unwrap();
    let id2 = store
        .save_earning(&NewEarning {
            platform: "ocean",
            balance: 0.002,
            currency: "BTC",
            date: "2026-12-18",
            fx_rate_usd: None,
            source: "server",
            earned: None,
            payout_address: Some("bc1qsecond"),
        })
        .unwrap();
    assert_eq!(id, id2);
    let unpriced = store.list_unpriced_earnings(10).unwrap();
    assert_eq!(unpriced.len(), 1);
    assert_eq!(unpriced[0].daily_low, Some(0.002));
    assert_eq!(unpriced[0].payout_address.as_deref(), Some(""));
    assert!(store.backfill_earning_fx_rate(id, 95000.0).unwrap());
    assert!(store.list_unpriced_earnings(10).unwrap().is_empty());

    // Workers + stale sweep.
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (client_id, name, status, last_heartbeat)
             VALUES ('w1', 'Box1', 'online', '2026-12-18 10:00:00')",
            [],
        )
        .unwrap();
    });
    let stale = store
        .mark_stale_workers_offline("2026-12-18 11:00:00")
        .unwrap();
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].1, "w1");
    assert_eq!(store.list_workers().unwrap()[0].status, "offline");

    // Alerts cooldown dedupe + category refresh + clear_alerts on recovery.
    let first_id = store
        .record_alert(
            "collector",
            "grass",
            "Cloudflare 429",
            Some("transient"),
            None,
        )
        .unwrap();
    assert!(first_id.is_some());
    // Within 24h cooldown: suppressed (returns None), refreshes message/category on existing row.
    let deduped = store
        .record_alert("collector", "grass", "Token expired", Some("auth"), None)
        .unwrap();
    assert_eq!(deduped, None);
    let alerts = store.list_alerts_by_kind("collector", 5).unwrap();
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].message, "Token expired");
    assert_eq!(alerts[0].category.as_deref(), Some("auth"));

    // Recovery clears alert so next failure notifies immediately.
    assert_eq!(
        store
            .clear_alerts(Some("collector"), Some("grass"))
            .unwrap(),
        1
    );
    assert!(
        store
            .list_alerts_by_kind("collector", 5)
            .unwrap()
            .is_empty()
    );
    let after_recovery = store
        .record_alert("collector", "grass", "New failure", Some("transient"), None)
        .unwrap();
    assert!(after_recovery.is_some());

    // Collection status stamp + vacuum.
    assert_eq!(store.get_collection_succeeded().unwrap(), None);
    store.set_collection_succeeded(true).unwrap();
    assert_eq!(store.get_collection_succeeded().unwrap(), Some(true));
    store.vacuum().unwrap();
}
