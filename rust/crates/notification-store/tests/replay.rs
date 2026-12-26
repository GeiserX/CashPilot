//! Synthetic replays of the server at c3c833f4. No executor or live channels.
use cashpilot_notification_store::{Alert, Error, Store};
use cashpilot_notifications::{Alert as Push, Channels, DeviceMasks, LocalTime, Plan, Preferences};
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

fn database() -> (TempDir, Connection, DeviceMasks) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("synthetic.db");
    migrate(&path, SkipForCompatibility).unwrap();
    (
        dir,
        Connection::open(path).unwrap(),
        DeviceMasks::from_catalog([], None),
    )
}

fn start() -> DateTime<Utc> {
    "2026-01-02T12:00:00Z".parse().unwrap()
}

fn plan<'a>(
    alert: &Alert<'a>,
    masks: &DeviceMasks,
    settings: &Preferences,
    hour: u8,
    enabled: bool,
) -> Plan<'a> {
    settings.plan(
        Push {
            kind: alert.kind,
            subject: alert.subject,
            message: alert.message,
            title: "Synthetic",
        },
        LocalTime::new(0, hour, 0),
        None,
        Channels {
            ntfy: enabled,
            webhook: enabled,
            telegram: false,
        },
        masks,
    )
}

#[test]
fn cooldown_refreshes_without_sliding_and_recovery_is_scoped() {
    let (_dir, mut db, masks) = database();
    let mut store = Store::new(&mut db, &masks).unwrap();
    let at = start();
    let mut alert = Alert::new("collector", "app", "first");
    alert.category = Some("transient");
    let first = store.record_alert(&alert, at).unwrap().unwrap();
    assert!(!store.alert_push_pending(first).unwrap());
    alert.message = "second";
    alert.category = Some("auth");
    assert_eq!(
        store
            .record_alert(&alert, at + TimeDelta::hours(23))
            .unwrap(),
        None
    );
    let history = store.list_alerts(1).unwrap();
    assert_eq!(history[0].category.as_deref(), Some("auth"));
    assert_eq!(history[0].message, "second");
    assert_eq!(history[0].created_at, "2026-01-02 12:00:00");
    alert.category = Some("unknown");
    alert.refused_at = Some(at);
    let ignored = json!({"copies":[]});
    alert.account_evidence = Some(&ignored);
    let later = at + TimeDelta::days(1);
    let second = store.record_alert(&alert, later).unwrap().unwrap();
    assert!(second > first);
    let history = store.list_alerts(50).unwrap();
    assert_eq!(history.len(), 2);
    assert!(
        history[0].category.is_none()
            && history[0].account_evidence.is_none()
            && history[0].refused_at.is_none()
    );
    assert_eq!(
        store.alert_first_times("collector").unwrap()["app"],
        history[1].created_at
    );
    for (kind, subject) in [("collector", "other"), ("payout", "app")] {
        assert!(
            store
                .record_alert(&Alert::new(kind, subject, "new"), later)
                .unwrap()
                .is_some()
        );
    }
    assert_eq!(store.alert_subjects("collector").unwrap().len(), 2);
    assert_eq!(
        store.clear_alerts(Some("collector"), Some("app")).unwrap(),
        2
    );
    assert!(store.record_alert(&alert, later).unwrap().is_some());
    assert_eq!(store.clear_alerts(None, Some("app")).unwrap(), 2);
    assert_eq!(store.clear_alerts(None, None).unwrap(), 1);
}

#[test]
fn disabled_retry_survives_restart_and_ack_preserves_evidence() {
    let (dir, mut db, masks) = database();
    let mut store = Store::new(&mut db, &masks).unwrap();
    let mut alert = Alert::new("account_disabled", "app", "refused");
    alert.category = Some("log");
    alert.refused_at = Some(start());
    let id = store.record_alert(&alert, start()).unwrap().unwrap();
    let push = plan(&alert, &masks, &Preferences::default(), 12, true);
    assert!(store.settle(id, &push, 0).unwrap().retry);
    drop(db);
    let mut reopened = Connection::open(dir.path().join("synthetic.db")).unwrap();
    let mut store = Store::new(&mut reopened, &masks).unwrap();
    let evidence = json!({"copies":[[7,"app",null,true]]});
    alert.category = Some("collector");
    alert.account_evidence = Some(&evidence);
    let switched = start() + TimeDelta::milliseconds(123);
    assert_eq!(store.record_alert(&alert, switched).unwrap(), Some(id));
    assert!(store.alert_push_pending(id).unwrap());
    let bell = store.bell(false, switched, 0, 60).unwrap();
    assert_eq!(bell.alerts[0].kind, "account_disabled");
    assert!(!serde_json::to_string(&bell).unwrap().contains("copies"));
    assert!(store.alert_push_pending(id).unwrap());
    assert!(!store.settle(id, &push, 1).unwrap().retry);
    assert!(!store.alert_push_pending(id).unwrap());
    let history = store.list_alerts(50).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].created_at, "2026-01-02 12:00:00.123");
    assert_eq!(
        history[0].refused_at.as_deref(),
        Some("2026-01-02T12:00:00+00:00")
    );
    assert_eq!(
        serde_json::from_str::<Value>(history[0].account_evidence.as_deref().unwrap()).unwrap(),
        evidence
    );
    alert.account_evidence = None;
    alert.refused_at = None;
    assert_eq!(
        store
            .record_alert(&alert, start() + TimeDelta::hours(1))
            .unwrap(),
        None
    );
    let refreshed = store.list_alerts(1).unwrap();
    assert_eq!(refreshed[0].created_at, history[0].created_at);
    assert!(refreshed[0].refused_at.is_none() && refreshed[0].account_evidence.is_none());
}

#[test]
fn only_the_owned_row_is_released_when_delivery_fails() {
    let (_dir, mut db, masks) = database();
    let mut store = Store::new(&mut db, &masks).unwrap();
    let alert = Alert::new("worker", "box", "offline");
    let push = plan(&alert, &masks, &Preferences::default(), 12, true);
    let old = store.record_alert(&alert, start()).unwrap().unwrap();
    store.clear_alerts(Some("worker"), Some("box")).unwrap();
    let fresh = store.record_alert(&alert, start()).unwrap().unwrap();
    let stale = store.settle(old, &push, 0).unwrap();
    assert!(stale.release_worker_floor && !stale.retry && !stale.row_released);
    assert_eq!(store.record_alert(&alert, start()).unwrap(), None);
    let failed = store.settle(fresh, &push, 0).unwrap();
    assert!(failed.retry && failed.row_released && failed.release_worker_floor);
    let retry = store.record_alert(&alert, start()).unwrap().unwrap();
    let muted = Preferences::normalize(&json!({"kinds":{"fleet":{"push":false}}})).unwrap();
    let result = store
        .settle(retry, &plan(&alert, &masks, &muted, 12, true), 0)
        .unwrap();
    assert!(result.release_worker_floor && !result.retry);
    assert_eq!(store.record_alert(&alert, start()).unwrap(), None);
}

#[test]
fn claim_defer_and_failed_deletion_can_retry_but_no_target_settles() {
    let (_dir, mut db, masks) = database();
    db.execute_batch(
        "CREATE TRIGGER refuse_delete BEFORE DELETE ON alerts
                      BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
    )
    .unwrap();
    let mut store = Store::new(&mut db, &masks).unwrap();
    let settings = Preferences::default();
    let mut claim = Alert::new("claim", "app:claimed", "claimed");
    claim.cooldown_hours = 1;
    let id = store.record_alert(&claim, start()).unwrap().unwrap();
    for hour in [23, 12] {
        let push = plan(&claim, &masks, &settings, hour, true);
        let failed = store.settle(id, &push, 0).unwrap();
        assert!(failed.retry && !failed.row_released && failed.release_error.is_some());
        assert_eq!(store.record_alert(&claim, start()).unwrap(), Some(id));
    }
    let result = store
        .settle(id, &plan(&claim, &masks, &settings, 12, false), 0)
        .unwrap();
    assert!(!result.retry && !store.alert_push_pending(id).unwrap());
    assert_eq!(store.record_alert(&claim, start()).unwrap(), None);
    assert!(
        store
            .record_alert(&claim, start() + TimeDelta::hours(1))
            .unwrap()
            .is_some()
    );
    let ordinary = Alert::new("collector", "app", "offline");
    let id = store.record_alert(&ordinary, start()).unwrap().unwrap();
    let failed = store
        .settle(id, &plan(&ordinary, &masks, &settings, 12, true), 0)
        .unwrap();
    assert!(failed.release_error.is_some() && !failed.retry);
}

#[test]
fn maintenance_uses_strict_cutoff_independent_of_read_limits() {
    let (_dir, mut db, masks) = database();
    let mut store = Store::new(&mut db, &masks).unwrap();
    for days in [401, 400, 399] {
        let mut alert = Alert::new("notice", "app", "history");
        alert.cooldown_hours = 0;
        store
            .record_alert(&alert, start() - TimeDelta::days(days))
            .unwrap()
            .unwrap();
    }
    assert!(store.list_alerts(0).unwrap().is_empty());
    assert_eq!(store.trim_alerts(start()).unwrap(), 1);
    assert_eq!(store.list_alerts(50).unwrap().len(), 2);
    assert_eq!(store.trim_alerts(start()).unwrap(), 0);
}

#[test]
fn owner_save_is_validated_and_audited_and_badge_exclusions_survive_restart() {
    let (dir, mut db, masks) = database();
    db.execute(
        "INSERT INTO config (key, value) VALUES ('notifications','invalid')",
        [],
    )
    .unwrap();
    let mut store = Store::new(&mut db, &masks).unwrap();
    assert_eq!(store.preferences().unwrap(), Preferences::default());
    let settings = store
        .save_preferences(
            &json!({"kinds":{"payouts":{"push":false,"badge":false}}}),
            "owner",
            8,
            start(),
        )
        .unwrap();
    assert!(matches!(
        store.save_preferences(&json!({"quiet":{"from":"bad"}}), "owner", 8, start()),
        Err(Error::InvalidSettings(_))
    ));
    let mut repeated = Alert::new("collector", "app", "older");
    repeated.cooldown_hours = 0;
    store.record_alert(&repeated, start()).unwrap().unwrap();
    let long = "ñ".repeat(201);
    repeated.message = &long;
    store.record_alert(&repeated, start()).unwrap().unwrap();
    store
        .record_alert(&Alert::new("payout", "app", "question"), start())
        .unwrap()
        .unwrap();
    drop(db);
    let mut reopened = Connection::open(dir.path().join("synthetic.db")).unwrap();
    let audits: i64 = reopened.query_row(
        "SELECT count(*) FROM audit_events WHERE action='notifications_saved' AND target='notifications'
            AND outcome='ok' AND actor='owner' AND actor_uid=8 AND created_at='2026-01-02 12:00:00'",
        [], |r| r.get(0),
    ).unwrap();
    assert_eq!(audits, 1);
    let store = Store::new(&mut reopened, &masks).unwrap();
    assert_eq!(store.preferences().unwrap(), settings);
    let bell = store.bell(false, start(), 0, 60).unwrap();
    assert_eq!(bell.alerts.len(), 2);
    assert_eq!(bell.alerts[0].group().unwrap().id, "payouts");
    assert_eq!(bell.alerts[1].error, format!("{}...", "ñ".repeat(200)));
    assert_eq!(bell.badge_off, ["payout"]);
    assert_eq!(bell.badge_count(), 1);
    assert!(bell.collected);
    assert_eq!(store.list_alerts(50).unwrap().len(), 3);
}

#[test]
fn collection_attempt_is_independent_of_config_history_and_staleness() {
    let (dir, mut db, masks) = database();
    db.execute(
        "INSERT INTO config (key,value) VALUES ('_last_collection_attempt','yes')",
        [],
    )
    .unwrap();
    let store = Store::new(&mut db, &masks).unwrap();
    assert_eq!(store.last_collection_attempt().unwrap(), None);
    let fresh = store.bell(false, start(), 9000, 60).unwrap();
    assert!(!fresh.collected && !fresh.collection_stale);
    store.record_collection_attempt(false).unwrap();
    drop(db);
    let mut reopened = Connection::open(dir.path().join("synthetic.db")).unwrap();
    let mut store = Store::new(&mut reopened, &masks).unwrap();
    assert_eq!(store.last_collection_attempt().unwrap(), Some(false));
    let failed = store.bell(false, start(), 9001, 60).unwrap();
    assert!(failed.collected && failed.collection_stale);
    assert_eq!(failed.alerts[0].platform, "collection");
    store.record_collection_attempt(true).unwrap();
    let success = store.bell(false, start(), 0, 60).unwrap();
    assert!(success.collected && success.alerts.is_empty());
    store
        .record_alert(&Alert::new("payout", "app", "question"), start())
        .unwrap()
        .unwrap();
    store.record_collection_attempt(false).unwrap();
    assert_eq!(store.bell(false, start(), 0, 60).unwrap().alerts.len(), 2);
}

#[test]
fn recent_activity_is_owner_only_and_does_not_imply_collection() {
    let (_dir, mut db, masks) = database();
    let mut store = Store::new(&mut db, &masks).unwrap();
    for (kind, subject, hours) in [
        ("activity_lan", "a:old", 25),
        ("activity_mail", "b:edge", 24),
        ("activity_lan", "c:app", 2),
        ("activity_spike", "c:app", 0),
        ("reminder", "future", 0),
        ("image_update", "other", 0),
    ] {
        store
            .record_alert(
                &Alert::new(kind, subject, "event"),
                start() - TimeDelta::hours(hours),
            )
            .unwrap()
            .unwrap();
    }
    let viewer = store.bell(false, start(), 0, 60).unwrap();
    assert!(!viewer.collected && viewer.alerts.is_empty());
    let owner = store.bell(true, start(), 0, 60).unwrap();
    assert!(!owner.collected);
    assert_eq!(owner.alerts.len(), 2);
    assert_eq!(owner.alerts[0].kind, "activity_spike");
    assert_eq!(owner.alerts[1].platform, "edge");
}

#[test]
fn disabled_evidence_replaces_symptoms_until_a_later_balance() {
    let (_dir, mut db, masks) = database();
    db.execute(
        "INSERT INTO config (key, value) VALUES ('_balance_read_at:app','2026-01-02T12:00:00Z')",
        [],
    )
    .unwrap();
    let mut store = Store::new(&mut db, &masks).unwrap();
    for kind in ["collector", "container", "notice"] {
        store
            .record_alert(&Alert::new(kind, "app", "symptom"), start())
            .unwrap()
            .unwrap();
    }
    let mut disabled = Alert::new("account_disabled", "app", "disabled");
    disabled.category = Some("log");
    disabled.refused_at = Some(start());
    let id = store.record_alert(&disabled, start()).unwrap().unwrap();
    let old = store.bell(false, start(), 0, 60).unwrap();
    assert_eq!(old.alerts.len(), 3);
    assert!(old.alerts.iter().all(|e| e.kind != "account_disabled"));
    let evidence = json!({"copies":[[1,"app","2026-01-01T12:00:00Z",true]]});
    disabled.account_evidence = Some(&evidence);
    assert_eq!(store.record_alert(&disabled, start()).unwrap(), Some(id));
    let current = store.bell(false, start(), 0, 60).unwrap();
    assert_eq!(current.alerts.len(), 2);
    assert_eq!(current.alerts[0].kind, "notice");
    assert_eq!(current.alerts[1].kind, "account_disabled");
    disabled.account_evidence = None;
    disabled.category = Some("collector");
    assert_eq!(store.record_alert(&disabled, start()).unwrap(), Some(id));
    assert_eq!(store.bell(false, start(), 0, 60).unwrap().alerts.len(), 2);
}

#[test]
fn worker_recovery_cannot_split_the_bell_snapshot() {
    let (dir, mut db, masks) = database();
    db.execute(
        "INSERT INTO workers(client_id,name,status,registered_at)
         VALUES ('box','Box','offline','2026-01-01 00:00:00')",
        [],
    )
    .unwrap();
    let writer = Connection::open(dir.path().join("synthetic.db")).unwrap();
    let mut store = Store::new(&mut db, &masks).unwrap();
    store
        .record_alert(&Alert::new("worker", "box", "offline"), start())
        .unwrap()
        .unwrap();

    let (bell, status) = store
        .bell_with(false, start(), 0, 60, |reader| {
            // A heartbeat commits between the two reads.
            writer
                .execute_batch(
                    "BEGIN;
                     UPDATE workers SET status='online' WHERE client_id='box';
                     DELETE FROM alerts WHERE subject='box';
                     COMMIT;",
                )
                .unwrap();
            reader
                .query_row(
                    "SELECT status FROM workers WHERE client_id='box'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .unwrap()
        })
        .unwrap();
    assert_eq!(bell.alerts[0].focus_target.as_deref(), Some("box"));
    assert_eq!(status, "offline");
    assert!(store.bell(false, start(), 0, 60).unwrap().alerts.is_empty());
}

#[test]
fn worker_rename_preserves_distinct_kinds_and_resolves_the_new_name() {
    let (_dir, mut db, masks) = database();
    db.execute("INSERT INTO workers(client_id,name,registered_at) VALUES ('new','Box','2026-01-01 00:00:00')", []).unwrap();
    let mut store = Store::new(&mut db, &masks).unwrap();
    for kind in ["worker", "docker", "collector"] {
        store
            .record_alert(&Alert::new(kind, "old", "offline"), start())
            .unwrap()
            .unwrap();
    }
    assert_eq!(store.move_worker_alerts("old", "new").unwrap(), 2);
    let bell = store.bell(false, start(), 0, 60).unwrap();
    assert_eq!(bell.alerts[0].platform, "old");
    assert_eq!(bell.alerts[1].platform, "Box");
    assert_eq!(bell.alerts[2].platform, "Box");
    assert_eq!(bell.alerts[2].group().unwrap().id, "fleet");
}

#[test]
fn restoration_limits_precede_filtering_and_earnings_are_legacy_evidence() {
    let (_dir, mut db, masks) = database();
    db.execute_batch("INSERT INTO earnings(platform,balance,date,created_at)
        VALUES ('app',0,'2026-01-01','2026-01-01 00:00:00');
        INSERT INTO alerts(kind,subject,created_at) VALUES ('collector','old','2026-01-01 00:00:00');
        WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i<100)
        INSERT INTO alerts(kind,subject,created_at) SELECT 'claim',i,'2026-01-01 00:00:00' FROM seq;").unwrap();
    let store = Store::new(&mut db, &masks).unwrap();
    let bell = store.bell(true, start(), 0, 60).unwrap();
    assert!(bell.collected && bell.alerts.is_empty());
    assert_eq!(store.list_alerts(200).unwrap().len(), 101);
}

#[test]
fn unsupported_schema_and_failed_audit_cannot_write_settings() {
    let (_dir, mut db, masks) = database();
    db.execute_batch(
        "CREATE TRIGGER refuse_audit BEFORE INSERT ON audit_events
                      BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
    )
    .unwrap();
    let mut store = Store::new(&mut db, &masks).unwrap();
    assert!(
        store
            .save_preferences(&json!({"quiet":{"on":false}}), "owner", 1, start())
            .is_err()
    );
    assert_eq!(store.preferences().unwrap(), Preferences::default());
    db.execute_batch("PRAGMA user_version=0").unwrap();
    assert!(matches!(
        Store::new(&mut db, &masks),
        Err(Error::UnsupportedSchema)
    ));
}

#[test]
fn deferred_reminder_releases_and_partial_success_keeps_the_new_row() {
    let (_dir, mut db, masks) = database();
    let mut store = Store::new(&mut db, &masks).unwrap();
    let settings = Preferences::default();
    let alert = Alert::new("reminder", "due", "waiting");
    let id = store.record_alert(&alert, start()).unwrap().unwrap();
    let deferred = store
        .settle(id, &plan(&alert, &masks, &settings, 23, true), 0)
        .unwrap();
    assert!(deferred.row_released && deferred.retry);
    let next = store.record_alert(&alert, start()).unwrap().unwrap();
    let push = plan(&alert, &masks, &settings, 12, true);
    assert_eq!(push.payloads().len(), 2);
    let sent = store.settle(next, &push, 1).unwrap();
    assert!(!sent.row_released && !sent.retry);
    assert_eq!(store.record_alert(&alert, start()).unwrap(), None);
    assert!(store.bell(false, start(), 0, 60).unwrap().alerts.is_empty());
}

#[test]
fn synthetic_catalog_masks_new_alerts_and_legacy_notices() {
    let (_dir, mut db, _) = database();
    let service =
        json!({"slug":"app","device_link":{"id_shape":"SAMPLE[0-9]{10}","id_shape_unique":true}});
    let masks = DeviceMasks::from_catalog([&service], None);
    db.execute(
        "INSERT INTO alerts(kind,subject,message,category,created_at)
        VALUES ('collector','other','old SAMPLE1234567890','','2026-01-01 00:00:00'),
               ('notice','app','old SAMPLE1234567890',NULL,'2026-01-01 00:00:00')",
        [],
    )
    .unwrap();
    let mut store = Store::new(&mut db, &masks).unwrap();
    store
        .record_alert(
            &Alert::new("collector", "app", "new SAMPLE1234567890"),
            start(),
        )
        .unwrap()
        .unwrap();
    assert_eq!(store.list_alerts(1).unwrap()[0].message, "new ...7890");
    let bell = store.bell(false, start(), 0, 60).unwrap();
    assert_eq!(bell.alerts[1].error, "old ...7890");
    assert_eq!(bell.alerts[2].error, "old ...7890");
    assert_eq!(bell.alerts[2].category, None);
}

#[test]
fn acknowledged_disabled_alerts_reopen_at_the_exact_cooldown_boundary() {
    let (_dir, mut db, masks) = database();
    let mut store = Store::new(&mut db, &masks).unwrap();
    let settings = Preferences::default();
    for (subject, millis) in [("whole", 0), ("fractional", 500)] {
        let alert = Alert::new("account_disabled", subject, "refused");
        let at = start() + TimeDelta::milliseconds(millis);
        let first = store.record_alert(&alert, at).unwrap().unwrap();
        let push = plan(&alert, &masks, &settings, 12, true);
        let settled = store.settle(first, &push, 1).unwrap();
        assert!(!settled.retry);
        assert!(!settled.row_released);
        assert!(settled.release_error.is_none());
        assert!(!store.alert_push_pending(first).unwrap());
        let boundary = at + TimeDelta::days(1);
        assert_eq!(
            store
                .record_alert(&alert, boundary - TimeDelta::nanoseconds(1))
                .unwrap(),
            None
        );
        let next = store.record_alert(&alert, boundary).unwrap().unwrap();
        assert!(next > first);
        assert!(store.alert_push_pending(next).unwrap());
    }
}

#[test]
fn retention_keeps_exact_cutoff_and_expires_whole_seconds_before_it() {
    let (_dir, mut db, masks) = database();
    let mut store = Store::new(&mut db, &masks).unwrap();
    let boundary = start() + TimeDelta::milliseconds(500);
    let now = boundary + TimeDelta::days(400);
    for (kind, subject, time) in [
        ("notice", "whole", start()),
        ("account_disabled", "zero-fraction", start()),
        ("account_disabled", "exact", boundary),
        (
            "account_disabled",
            "later",
            boundary + TimeDelta::milliseconds(1),
        ),
    ] {
        store
            .record_alert(&Alert::new(kind, subject, "example"), time)
            .unwrap();
    }
    assert_eq!(store.trim_alerts(now).unwrap(), 2);
    assert_eq!(store.trim_alerts(now).unwrap(), 0);
    assert_eq!(
        store.trim_alerts(now + TimeDelta::nanoseconds(1)).unwrap(),
        1
    );
    assert_eq!(store.list_alerts(10).unwrap()[0].subject, "later");
}

#[test]
fn accepts_schema_22_and_v4_schema_23() {
    let (_dir, mut db, masks) = database();
    for version in [22, 23] {
        db.pragma_update(None, "user_version", version).unwrap();
        let store = Store::new(&mut db, &masks).unwrap();
        assert_eq!(store.preferences().unwrap(), Preferences::default());
    }
    // m6: also open a real upgraded v23 database (from upgrade_to_v4, not just a stamped v21).
    let dir = tempfile::tempdir().unwrap();
    let v4_path = dir.path().join("upgraded_v23.db");
    cashpilot_store_server::upgrade_to_v4(&v4_path).unwrap();
    let mut v4_db = Connection::open(&v4_path).unwrap();
    let mut store = Store::new(&mut v4_db, &masks).unwrap();
    assert_eq!(store.preferences().unwrap(), Preferences::default());
    let alert = Alert::new("notice", "v4-boot", "upgraded");
    assert!(store.record_alert(&alert, start()).unwrap().is_some());
}

#[test]
fn flatline_obligation_and_reminder_messages_are_redacted_but_not_truncated() {
    let (_dir, mut db, masks) = database();
    let mut store = Store::new(&mut db, &masks).unwrap();
    let tail = "x".repeat(420);
    let long_msg = format!("https://example.com/?token=made-up-value {tail}");
    let stored = format!("https://example.com/?token=<redacted> {tail}");
    for kind in ["flatline", "obligation", "reminder"] {
        store
            .record_alert(&Alert::new(kind, "subj", &long_msg), start())
            .unwrap()
            .unwrap();
    }
    store
        .record_alert(&Alert::new("collector", "app", &long_msg), start())
        .unwrap()
        .unwrap();

    let rows = store.list_alerts(10).unwrap();
    for kind in ["flatline", "obligation", "reminder"] {
        let row = rows
            .iter()
            .find(|r| r.kind == kind)
            .expect("alert row missing");
        assert_eq!(
            row.message, stored,
            "{kind} message must be redacted and keep its length"
        );
    }
    let collector = rows.iter().find(|r| r.kind == "collector").unwrap();
    assert!(
        collector.message.len() < 420,
        "ordinary collector alert should still be truncated"
    );
}
