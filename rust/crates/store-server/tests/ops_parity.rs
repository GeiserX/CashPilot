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

    // Earnings + daily_low drop -> NULL (CashPilot-ftrt) + payout_address change clearing + fx backfill.
    let ok1 = store
        .save_earning(&NewEarning {
            platform: "ocean",
            balance: 0.005,
            currency: "BTC",
            date: "2026-12-18",
            fx_rate_usd: None,
            source: "server",
            earned: None,
            payout_address: Some("bc1qfirst"),
            account_id: None,
            collector: false,
            account: None,
        })
        .unwrap();
    let ok2 = store
        .save_earning(&NewEarning {
            platform: "ocean",
            balance: 0.002,
            currency: "BTC",
            date: "2026-12-18",
            fx_rate_usd: None,
            source: "server",
            earned: None,
            payout_address: Some("bc1qsecond"),
            account_id: None,
            collector: false,
            account: None,
        })
        .unwrap();
    assert!(ok1 && ok2);
    let unpriced = store.list_unpriced_earnings(10).unwrap();
    assert_eq!(unpriced.len(), 1);
    assert_eq!(unpriced[0].daily_low, None);
    assert_eq!(unpriced[0].payout_address.as_deref(), Some(""));
    assert!(
        store
            .backfill_earning_fx_rate(unpriced[0].id, 95000.0)
            .unwrap()
    );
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

    // Collection status stamp + vacuum (Finding 10: must restore cache_size on shared connection).
    assert_eq!(store.get_collection_succeeded().unwrap(), None);
    store.set_collection_succeeded(true).unwrap();
    assert_eq!(store.get_collection_succeeded().unwrap(), Some(true));
    store.with_connection(|conn| {
        conn.execute_batch("PRAGMA cache_size = -8192;").unwrap();
    });
    store.vacuum().unwrap();
    let cache_after: i64 = store.with_connection(|conn| {
        conn.query_row("PRAGMA cache_size", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(
        cache_after, -8192,
        "vacuum() must restore previous cache_size on the shared connection"
    );
}

#[test]
fn store_functions_match_real_python_3x_fixtures_row_for_row() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/store_parity_fixtures.json"))
            .expect("valid Python 3.x parity fixture JSON");
    assert_eq!(fixture["schema_version"], 22);

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    // ── 1. upsert_earnings + collector_account + payout_account ────────
    store
        .set_config("honeygain_email", "alice@example.com")
        .unwrap();
    let acc1 = store
        .collector_account("honeygain", "honeygain_email", "alice@example.com")
        .unwrap()
        .expect("collector_account must resolve");
    assert!(
        store
            .collector_account("honeygain", "honeygain_email", "wrong@example.com")
            .unwrap()
            .is_none()
    );

    let r1 = store
        .save_earning(&NewEarning {
            platform: "honeygain",
            balance: 10.0,
            currency: "USD",
            date: "2026-06-01",
            fx_rate_usd: Some(1.0),
            source: "server",
            earned: None,
            payout_address: Some("addr-A"),
            account_id: Some(&acc1),
            collector: true,
            account: None,
        })
        .unwrap();
    let r2 = store
        .save_earning(&NewEarning {
            platform: "honeygain",
            balance: 12.5,
            currency: "USD",
            date: "2026-06-01",
            fx_rate_usd: None,
            source: "server",
            earned: None,
            payout_address: Some("addr-A"),
            account_id: Some(&acc1),
            collector: true,
            account: None,
        })
        .unwrap();
    let r3 = store
        .save_earning(&NewEarning {
            platform: "honeygain",
            balance: 8.0,
            currency: "USD",
            date: "2026-06-01",
            fx_rate_usd: Some(1.0),
            source: "server",
            earned: None,
            payout_address: Some("addr-B"),
            account_id: Some(&acc1),
            collector: true,
            account: None,
        })
        .unwrap();
    let r4 = store
        .save_earning(&NewEarning {
            platform: "honeygain",
            balance: 9.5,
            currency: "USD",
            date: "2026-06-01",
            fx_rate_usd: Some(1.0),
            source: "server",
            earned: None,
            payout_address: Some("addr-B"),
            account_id: Some(&acc1),
            collector: true,
            account: None,
        })
        .unwrap();

    let r5 = store
        .save_earning(&NewEarning {
            platform: "unmineable",
            balance: 100.0,
            currency: "KAS",
            date: "2026-06-02",
            fx_rate_usd: Some(0.15),
            source: "server",
            earned: None,
            payout_address: Some("kaspa:qq1"),
            account_id: None,
            collector: false,
            account: None,
        })
        .unwrap();
    let r6 = store
        .save_earning(&NewEarning {
            platform: "unmineable",
            balance: 50.0,
            currency: "BTC",
            date: "2026-06-02",
            fx_rate_usd: None,
            source: "server",
            earned: None,
            payout_address: Some("kaspa:qq1"),
            account_id: None,
            collector: false,
            account: None,
        })
        .unwrap();

    let r7 = store
        .save_earning(&NewEarning {
            platform: "twominers",
            balance: 2.0,
            currency: "ETC",
            date: "2026-06-02",
            fx_rate_usd: Some(25.0),
            source: "server",
            earned: None,
            payout_address: Some("0xabc"),
            account_id: None,
            collector: false,
            account: None,
        })
        .unwrap();
    let r8 = store
        .save_earning(&NewEarning {
            platform: "twominers",
            balance: 2.0,
            currency: "RVN",
            date: "2026-06-02",
            fx_rate_usd: Some(0.02),
            source: "server",
            earned: None,
            payout_address: Some("0xabc"),
            account_id: None,
            collector: false,
            account: None,
        })
        .unwrap();

    // Account change invalidates collector_accounts stream via DB trigger.
    store
        .set_config("honeygain_email", "bob@example.com")
        .unwrap();
    let r_stale_collector = store
        .save_earning(&NewEarning {
            platform: "honeygain",
            balance: 99.0,
            currency: "USD",
            date: "2026-06-03",
            fx_rate_usd: Some(1.0),
            source: "server",
            earned: None,
            payout_address: None,
            account_id: Some(&acc1),
            collector: true,
            account: None,
        })
        .unwrap();
    let acc2 = store
        .collector_account("honeygain", "honeygain_email", "bob@example.com")
        .unwrap()
        .expect("new collector_account");
    assert_ne!(acc1, acc2);
    let r_new_collector = store
        .save_earning(&NewEarning {
            platform: "honeygain",
            balance: 3.0,
            currency: "USD",
            date: "2026-06-01",
            fx_rate_usd: Some(1.0),
            source: "server",
            earned: None,
            payout_address: None,
            account_id: Some(&acc2),
            collector: true,
            account: None,
        })
        .unwrap();

    // PayoutAccount guard
    store
        .set_config("repocket_email", "rp1@example.com")
        .unwrap();
    let pa = store
        .payout_account("repocket_email")
        .unwrap()
        .expect("payout_account");
    let r_pa_ok = store
        .save_earning(&NewEarning {
            platform: "repocket",
            balance: 5.0,
            currency: "USD",
            date: "2026-06-04",
            fx_rate_usd: Some(1.0),
            source: "server",
            earned: None,
            payout_address: None,
            account_id: None,
            collector: false,
            account: Some(&pa),
        })
        .unwrap();
    store
        .set_config("repocket_email", "rp2@example.com")
        .unwrap();
    let r_pa_stale = store
        .save_earning(&NewEarning {
            platform: "repocket",
            balance: 6.0,
            currency: "USD",
            date: "2026-06-04",
            fx_rate_usd: Some(1.0),
            source: "server",
            earned: None,
            payout_address: None,
            account_id: None,
            collector: false,
            account: Some(&pa),
        })
        .unwrap();

    let rust_returns = serde_json::json!({
        "r1": r1,
        "r2": r2,
        "r3": r3,
        "r4": r4,
        "r5": r5,
        "r6": r6,
        "r7": r7,
        "r8": r8,
        "r_stale_collector": r_stale_collector,
        "r_new_collector": r_new_collector,
        "r_pa_ok": r_pa_ok,
        "r_pa_stale": r_pa_stale,
    });
    assert_eq!(rust_returns, fixture["upsert_earnings"]["returns"]);

    let rust_latest = serde_json::json!({
        "honeygain_acc1_usd": store.get_latest_balance("honeygain", Some("USD"), None, Some(&acc1)).unwrap(),
        "honeygain_acc2_usd": store.get_latest_balance("honeygain", Some("USD"), None, Some(&acc2)).unwrap(),
        "honeygain_acc1_eur": store.get_latest_balance("honeygain", Some("EUR"), None, Some(&acc1)).unwrap(),
    });
    assert_eq!(rust_latest, fixture["upsert_earnings"]["latest_balances"]);

    let rust_earnings_rows: Vec<serde_json::Value> = store.with_connection(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT platform, balance, currency, date, fx_rate_usd, source,
                        CASE WHEN account_id = '' THEN '' WHEN account_id = ?1 THEN '<acc1>' ELSE '<acc2>' END AS account_slot,
                        earned, payout_address, daily_low
                 FROM earnings ORDER BY platform, date, account_slot",
            )
            .unwrap();
        stmt.query_map([&acc1], |r| {
            Ok(serde_json::json!({
                "platform": r.get::<_, String>(0)?,
                "balance": r.get::<_, f64>(1)?,
                "currency": r.get::<_, String>(2)?,
                "date": r.get::<_, String>(3)?,
                "fx_rate_usd": r.get::<_, Option<f64>>(4)?,
                "source": r.get::<_, String>(5)?,
                "account_slot": r.get::<_, String>(6)?,
                "earned": r.get::<_, Option<f64>>(7)?,
                "payout_address": r.get::<_, Option<String>>(8)?,
                "daily_low": r.get::<_, Option<f64>>(9)?,
            }))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    });
    assert_eq!(
        serde_json::Value::Array(rust_earnings_rows),
        fixture["upsert_earnings"]["earnings_rows"]
    );

    // ── 2. record_node_figures + node_sources ──────────────────────────
    let t1 = store
        .record_node_figures(
            "mysterium",
            &[
                serde_json::json!({
                    "node": "0xnode1",
                    "balance": 1.1234567,
                    "lifetime": 10.1234567,
                    "settled_net": 8.0,
                    "settled_fees": 1.0,
                    "worker_id": 7,
                    "account_id": "myst-acc-1",
                }),
                serde_json::json!({
                    "node": "0xnode2",
                    "balance": 0.5,
                    "lifetime": 2.5,
                }),
            ],
            "MYST",
        )
        .unwrap();
    let t2 = store
        .record_node_figures(
            "mysterium",
            &[
                serde_json::json!({
                    "node": "0xnode1",
                    "balance": 2.3734567,
                    "lifetime": 11.3734567,
                    "worker_id": 7,
                    "account_id": "myst-acc-1",
                }),
                serde_json::json!({
                    "node": "0xnode2",
                    "balance": 0.2,
                    "lifetime": 1.0,
                }),
            ],
            "MYST",
        )
        .unwrap();
    let t3_other_cur = store
        .record_node_figures(
            "mysterium",
            &[serde_json::json!({"node": "0xnode_eur", "balance": 50.0, "lifetime": 100.0})],
            "EUR",
        )
        .unwrap();
    let t4_myst_again = store.record_node_figures("mysterium", &[], "MYST").unwrap();

    let to_json = |t: cashpilot_store_server::NodeTotals| {
        serde_json::json!({
            "balance": t.balance,
            "lifetime": t.lifetime,
            "earned": t.earned,
        })
    };
    assert_eq!(
        serde_json::json!({
            "t1": to_json(t1),
            "t2": to_json(t2),
            "t3_other_cur": to_json(t3_other_cur),
            "t4_myst_again": to_json(t4_myst_again),
        }),
        fixture["record_node_figures"]["totals"]
    );

    let rust_node_rows: Vec<serde_json::Value> = store.with_connection(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT platform, node, balance, lifetime, baseline, currency, settled_net, settled_fees
                 FROM node_earnings ORDER BY platform, node",
            )
            .unwrap();
        stmt.query_map([], |r| {
            Ok(serde_json::json!({
                "platform": r.get::<_, String>(0)?,
                "node": r.get::<_, String>(1)?,
                "balance": r.get::<_, f64>(2)?,
                "lifetime": r.get::<_, f64>(3)?,
                "baseline": r.get::<_, f64>(4)?,
                "currency": r.get::<_, String>(5)?,
                "settled_net": r.get::<_, Option<f64>>(6)?,
                "settled_fees": r.get::<_, Option<f64>>(7)?,
            }))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    });
    assert_eq!(
        serde_json::Value::Array(rust_node_rows),
        fixture["record_node_figures"]["node_earnings_rows"]
    );

    let rust_node_sources: Vec<serde_json::Value> = store.with_connection(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT platform, worker_id, account_id, node
                 FROM node_sources ORDER BY platform, worker_id, node",
            )
            .unwrap();
        stmt.query_map([], |r| {
            Ok(serde_json::json!({
                "platform": r.get::<_, String>(0)?,
                "worker_id": r.get::<_, i64>(1)?,
                "account_id": r.get::<_, String>(2)?,
                "node": r.get::<_, String>(3)?,
            }))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    });
    assert_eq!(
        serde_json::Value::Array(rust_node_sources),
        fixture["record_node_figures"]["node_sources_rows"]
    );

    // ── 3. purge_activity_raw ──────────────────────────────────────────
    let now_ts = fixture["purge_activity_raw"]["now_ts"].as_i64().unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, client_id, name, url, status)
             VALUES (1, 'c1', 'box1', 'http://box1', 'online')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class)
             VALUES (1, 'c', ?1, 'out', 'tcp', '1.1.1.1', 443, 'web'),
                    (1, 'c', ?2, 'out', 'tcp', '8.8.8.8', 443, 'web'),
                    (99, 'c', ?2, 'out', 'tcp', '9.9.9.9', 443, 'web')",
            rusqlite::params![now_ts - 86_401, now_ts - 50],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO activity_samples (worker_id, container, window_end, status)
             VALUES (1, 'c', ?1, 'ok'), (99, 'c', ?1, 'ok')",
            [now_ts - 50],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO activity_hourly (worker_id, container, hour, dim, value, sightings)
             VALUES (1, 'c', ?1, 'port', '443', 1), (99, 'c', ?1, 'port', '443', 1)",
            [now_ts - 3600],
        )
        .unwrap();
    });
    let purged = store.purge_activity_raw(now_ts).unwrap();
    assert_eq!(
        purged as u64,
        fixture["purge_activity_raw"]["purged_count"]
            .as_u64()
            .unwrap()
    );
    let rem_raw: Vec<serde_json::Value> = store.with_connection(|conn| {
        let mut stmt = conn
            .prepare("SELECT worker_id, ip FROM activity_dest_raw ORDER BY worker_id, ip")
            .unwrap();
        stmt.query_map([], |r| {
            Ok(serde_json::json!({
                "worker_id": r.get::<_, i64>(0)?,
                "ip": r.get::<_, String>(1)?,
            }))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    });
    assert_eq!(
        serde_json::Value::Array(rem_raw),
        fixture["purge_activity_raw"]["remaining_dest_raw"]
    );
}

#[test]
fn purge_ip_checks_cache_keeps_active_egresses_and_deletes_expired_rows() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    // Register one non-phone worker with active egress 81.61.1.9.
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (client_id, name, status, system_info)
             VALUES ('w1', 'box1', 'online', '{\"egress_ip\":\"81.61.1.9\"}')",
            [],
        )
        .unwrap();
    });

    let now = 1_766_000_000.0_f64;
    let old = now - 31.0 * 86_400.0;
    let cache_path = dir.path().join("ipq-cache.sqlite");
    {
        let conn = rusqlite::Connection::open(&cache_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE answers (ip TEXT NOT NULL, source TEXT NOT NULL, data TEXT, at REAL NOT NULL,
                 ok INTEGER NOT NULL, fails INTEGER NOT NULL DEFAULT 0, next_at REAL NOT NULL,
                 PRIMARY KEY (ip, source));
             CREATE TABLE seen (ip TEXT PRIMARY KEY, at REAL NOT NULL);
             CREATE TABLE budget (source TEXT PRIMARY KEY, day TEXT NOT NULL, used INTEGER NOT NULL,
                 paused_until REAL NOT NULL DEFAULT 0);",
        )
        .unwrap();
        // Active egress (old seen timestamp, must be refreshed and KEPT)
        conn.execute("INSERT INTO seen(ip, at) VALUES ('81.61.1.9', ?1)", [old])
            .unwrap();
        conn.execute(
            "INSERT INTO answers(ip, source, data, at, ok, fails, next_at)
             VALUES ('81.61.1.9', 'src1', '{}', ?1, 1, 0, ?1)",
            [old],
        )
        .unwrap();
        // Inactive egress older than 30 days (must be DELETED)
        conn.execute(
            "INSERT INTO seen(ip, at) VALUES ('93.184.216.34', ?1)",
            [old],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers(ip, source, data, at, ok, fails, next_at)
             VALUES ('93.184.216.34', 'src1', '{}', ?1, 1, 0, ?1)",
            [old],
        )
        .unwrap();
    }

    let deleted = store.purge_ip_checks_cache(now).unwrap();
    assert_eq!(deleted, 1);

    let conn = rusqlite::Connection::open(&cache_path).unwrap();
    let remaining_ips: Vec<String> = conn
        .prepare("SELECT ip FROM answers ORDER BY ip")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(remaining_ips, vec!["81.61.1.9"]);
}

#[test]
fn unscoped_get_latest_balance_matches_3x_latest_balances() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    // Two active accounts on the same platform in USD -> unscoped get_latest_balance sums them.
    assert!(
        store
            .save_earning(&NewEarning {
                platform: "honeygain",
                balance: 10.0,
                currency: "USD",
                date: "2026-06-01",
                fx_rate_usd: Some(1.0),
                source: "server",
                earned: None,
                payout_address: None,
                account_id: Some("11111111-1111-4111-8111-111111111111"),
                collector: false,
                account: None,
            })
            .unwrap()
    );
    assert!(
        store
            .save_earning(&NewEarning {
                platform: "honeygain",
                balance: 5.5,
                currency: "USD",
                date: "2026-06-02",
                fx_rate_usd: Some(1.0),
                source: "server",
                earned: None,
                payout_address: None,
                account_id: Some("22222222-2222-4222-8222-222222222222"),
                collector: false,
                account: None,
            })
            .unwrap()
    );
    assert_eq!(
        store
            .get_latest_balance("honeygain", None, None, None)
            .unwrap(),
        Some(15.5)
    );
    assert_eq!(
        store
            .get_latest_balance("honeygain", Some("USD"), None, None)
            .unwrap(),
        Some(15.5)
    );

    // Add a second currency on the same platform -> unscoped with currency=None has 2 matches -> None,
    // while specifying either currency returns the single matching sum.
    assert!(
        store
            .save_earning(&NewEarning {
                platform: "honeygain",
                balance: 2.25,
                currency: "EUR",
                date: "2026-06-02",
                fx_rate_usd: Some(1.1),
                source: "server",
                earned: None,
                payout_address: None,
                account_id: Some("33333333-3333-4333-8333-333333333333"),
                collector: false,
                account: None,
            })
            .unwrap()
    );
    assert_eq!(
        store
            .get_latest_balance("honeygain", None, None, None)
            .unwrap(),
        None,
        "multiple currencies must return None when currency filter is omitted"
    );
    assert_eq!(
        store
            .get_latest_balance("honeygain", Some("USD"), None, None)
            .unwrap(),
        Some(15.5)
    );
    assert_eq!(
        store
            .get_latest_balance("honeygain", Some("EUR"), None, None)
            .unwrap(),
        Some(2.25)
    );
}

/// Review #1467: the bulk config read keeps BLOB cells readable (like `get_config`), decrypts
/// only secret keys, and leaves one unreadable secret empty instead of failing every read
/// (3.x `get_config()` with `_decrypt_checked`).
#[test]
fn get_all_config_reads_blobs_and_survives_an_unreadable_secret() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    store.set_config("good_password", "hunter2").unwrap();
    store.with_connection(|conn| {
        conn.execute_batch(
            "INSERT INTO config (key, value) VALUES ('blob_key', X'68656c6c6f');
             INSERT INTO config (key, value) VALUES ('bad_password', 'enc:not-a-valid-token');
             INSERT INTO config (key, value) VALUES ('plain_note', 'enc:kept-as-is');",
        )
        .unwrap();
    });
    assert!(matches!(
        store.with_connection(|db| store.get_config_checked_in(db, "bad_password")),
        Err(cashpilot_store_server::StoreError::Fernet(_))
    ));
    let all = store
        .get_all_config()
        .expect("one unreadable secret must not fail the bulk read");
    let snapshot = store.config_snapshot().unwrap();
    assert_eq!(snapshot.values, all);
    assert_eq!(
        snapshot.unreadable_keys,
        std::collections::BTreeSet::from(["bad_password".to_owned()])
    );
    assert_eq!(all.get("blob_key").map(String::as_str), Some("hello"));
    assert_eq!(
        all.get("good_password").map(String::as_str),
        Some("hunter2")
    );
    assert_eq!(all.get("bad_password").map(String::as_str), Some(""));
    assert_eq!(
        all.get("plain_note").map(String::as_str),
        Some("enc:kept-as-is"),
        "3.x decrypts secret keys only"
    );
}

/// Review #1467: `collector_account` accepts a secret stored as BLOB and binds it back unchanged
/// for the SQL guard (3.x binds the raw `row["value"]`), and an unreadable secret just fails the
/// match (3.x `decrypt_value` returns `""`).
#[test]
fn collector_account_keeps_the_blob_storage_class_of_a_credential() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let cipher = store.fernet().encrypt_value("pw").unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO config (key, value) VALUES ('honeygain_password', CAST(?1 AS BLOB))",
            [&cipher],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES ('earnapp_password', 'enc:not-a-valid-token')",
            [],
        )
        .unwrap();
    });
    assert_eq!(
        store
            .collector_account("honeygain", "honeygain_password", "other")
            .unwrap(),
        None
    );
    let id = store
        .collector_account("honeygain", "honeygain_password", "pw")
        .unwrap()
        .expect("an unchanged BLOB credential resolves its stream");
    assert!(!id.is_empty());
    let kind: String = store.with_connection(|conn| {
        conn.query_row(
            "SELECT typeof(value) FROM config WHERE key = 'honeygain_password'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(kind, "blob");
    assert_eq!(
        store
            .collector_account("earnapp", "earnapp_password", "pw")
            .unwrap(),
        None,
        "an unreadable credential fails the match instead of erroring"
    );
}

/// Review #1467 (minor): `list_unpriced_earnings` excludes USD before the limit, and the
/// discovery sync reports a duplicated slug once.
#[test]
fn unpriced_earnings_skip_usd_and_discovery_reports_inserted_slugs_once() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    store.with_connection(|conn| {
        conn.execute_batch(
            "INSERT INTO earnings (platform, balance, currency, date, source)
             VALUES ('a', 1.0, 'BTC', '2026-01-01', 'server');
             INSERT INTO earnings (platform, balance, currency, date, source)
             VALUES ('b', 1.0, 'usd', '2026-02-01', 'server');",
        )
        .unwrap();
    });
    let rows = store.list_unpriced_earnings(1).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].currency, "BTC");

    let added = store
        .sync_discovered_deployments(&["earnapp", "earnapp"])
        .unwrap();
    assert_eq!(added, vec!["earnapp".to_owned()]);
}

#[test]
fn the_last_action_is_read_per_worker_and_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let did = |event: &str, worker: Option<i64>, copy: Option<i64>| {
        store
            .record_health_event("urnetwork", event, "", worker, copy)
            .unwrap();
    };
    let last = |worker: i64, copy: i64| {
        store
            .get_last_lifecycle_event("urnetwork", Some(worker), copy)
            .unwrap()
            .map(|(event, _)| event)
    };

    did("stop", Some(1), Some(1));
    did("start", Some(1), Some(2));
    did("start", Some(2), Some(1));
    did("check_ok", None, None);
    assert_eq!(last(1, 1).as_deref(), Some("stop"));
    assert_eq!(last(1, 2).as_deref(), Some("start"));
    assert_eq!(last(2, 1).as_deref(), Some("start"));
    assert_eq!(last(3, 1), None);

    // An action on the whole service counts for each of its copies on that worker.
    did("restart", Some(1), None);
    assert_eq!(last(1, 1).as_deref(), Some("restart"));
    assert_eq!(last(1, 2).as_deref(), Some("restart"));
    assert_eq!(last(2, 1).as_deref(), Some("start"));
}

#[test]
fn a_stop_recorded_before_the_worker_column_counts_for_every_worker() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    store
        .with_connection(|c| {
            c.execute_batch(
                "ALTER TABLE health_events DROP COLUMN worker_id;
                 ALTER TABLE health_events DROP COLUMN instance;
                 INSERT INTO health_events (slug, event) VALUES ('urnetwork', 'stop');
                 PRAGMA user_version = 22;",
            )
        })
        .unwrap();
    drop(store);
    // An upgrade writes its own backup, and the folder of a new install has an empty one.
    std::fs::remove_dir_all(dir.path().join("backups")).unwrap();

    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    for worker in [1, 7] {
        let (event, _) = store
            .get_last_lifecycle_event("urnetwork", Some(worker), 1)
            .unwrap()
            .expect("the old stop is kept");
        assert_eq!(event, "stop");
    }
}
