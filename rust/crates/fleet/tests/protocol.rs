use cashpilot_fleet::{
    Rejection,
    desktop::{Commands, Container, FleetExits, parse_earnings, parse_exits},
    history::{Catalog, Handover, History, IMPORT_CHUNK, Import},
    worker::{Account, Activity, ActivitySetting, CopyState, Heartbeat, Registry, Removal},
};
use serde_json::{Value, json};

#[test]
fn identity_survives_rename_and_inventory_deduplicates_platforms() {
    let mut registry = Registry::new(41);
    let account: Account = serde_json::from_value(json!({
        "shared": ["a"], "measured_usd": {"a": 0}
    }))
    .unwrap();
    let mut report: Heartbeat = serde_json::from_value(json!({
        "name":"host", "apps":[{"slug":" a "}],
        "containers":[{"slug":"a"},{"slug":"b"}],
        "system_info":{"routes_read":false}
    }))
    .unwrap();
    let first = registry.receive(&report, "1.0", &account).unwrap();
    assert!(!first.complete);
    let earnings = first.body.earnings.unwrap();
    assert_eq!(earnings.platforms.len(), 2);
    assert_eq!(earnings.total_usd, Some(0.0));
    assert_eq!(earnings.platforms[1].usd, None);
    report.client_id = report.name.clone();
    report.name = "new name".to_owned();
    let renamed = registry.receive(&report, "1.0", &account).unwrap();
    assert_eq!(renamed.body.worker_id, first.body.worker_id);
    report.client_id.clear();
    let other = registry.receive(&report, "1.0", &account).unwrap();
    assert_ne!(other.body.worker_id, first.body.worker_id);
    assert!(
        serde_json::from_value::<Heartbeat>(json!({"name":"host","system_info": null})).is_err()
    );
}

#[test]
fn retry_is_scoped_and_cannot_complete_twice() {
    let mut removal = Removal::new(32);
    removal.begin().unwrap();
    removal.finish(504).unwrap();
    removal.heartbeat(31);
    assert_eq!(removal.state(), CopyState::Pending);
    removal.heartbeat(32);
    removal.heartbeat(32);
    assert_eq!(removal.calls(), 2);
    removal.finish(409).unwrap();
    removal.heartbeat(32);
    assert!(removal.finish(200).is_err());
    assert_eq!(removal.state(), CopyState::Listed);
}

#[test]
fn delayed_acknowledgment_and_missing_replies_preserve_a_new_window() {
    let mut activity = Activity::default();
    let on = || {
        Some(ActivitySetting {
            enabled: true,
            stored: None,
        })
    };
    activity.queue(12);
    activity.acknowledge(Some(11), on());
    activity.acknowledge(Some(12), None);
    activity.acknowledge(Some(12), None);
    assert_eq!(activity.pending, Some(12));
    activity.acknowledge(Some(12), on());
    activity.acknowledge(None, None);
    assert!(activity.enabled);
    assert_eq!(activity.pending, None);
}

#[test]
fn unavailable_telemetry_and_explicit_zero_have_different_wire_meanings() {
    let live: Container = serde_json::from_value(json!({
        "slug":"x","cpu_percent":0,"net_tx_bytes":0,"container_id":"native"
    }))
    .unwrap();
    let report = live.for_heartbeat().unwrap();
    assert_eq!(report.cpu_percent, Some(0.0));
    assert_eq!(report.net_tx_bytes, None);
    assert_eq!(report.container_id, "native");
    assert_eq!(parse_exits(None), FleetExits::Missing);
    assert_eq!(parse_exits(Some(&Value::Null)), FleetExits::Unavailable);
    assert_eq!(parse_exits(Some(&json!([]))), FleetExits::Listed(vec![]));
    assert!(parse_earnings(Some(&json!({"platforms":false}))).is_err());

    let mut cmd = Commands::default();
    assert!(cmd.apply(200, Some(&json!(["desktop_commands"])), "target"));
    assert_eq!(cmd.url("target"), "target");
    assert!(!cmd.apply(502, None, "target"));
    assert_eq!(cmd.url("target"), "");
}

#[test]
fn imports_validate_before_mutating_and_preserve_unknown_rows_by_source() {
    let catalog = Catalog {
        today: "2024-03-01".into(),
        catalog: ["x".to_owned()].into(),
    };
    let mut history = History::default();
    let known = json!({"slug":"x","date":"2024-02-29","balance":2,"fx_rate_usd":0});
    let unknown = json!({"slug":"  ? ","date":"2024-02-29","balance":0,"extra":[null]});
    let mut batch = Import {
        client_id: "source".into(),
        readings: vec![
            known.clone(),
            unknown.clone(),
            unknown.clone(),
            json!({"slug":"x","date":"2023-02-29","balance":0}),
        ],
    };
    assert_eq!(
        history.import(&catalog, &batch).unwrap_err(),
        Rejection::InvalidBody
    );
    assert!(history.days().is_empty());
    assert!(history.unmapped().is_empty());
    batch.readings.pop();
    let receipt = history.import(&catalog, &batch).unwrap();
    assert_eq!(receipt.imported, 1);
    assert_eq!(receipt.skipped.len(), 1);
    assert_eq!(history.unmapped().len(), 2);
    for row in history.unmapped() {
        assert_eq!(row.source, "source");
        assert_eq!(row.original, unknown);
    }

    batch.readings = vec![known];
    batch.readings[0]["fx_rate_usd"] = json!(3);
    history.import(&catalog, &batch).unwrap();
    assert_eq!(
        history.days().values().next().unwrap().fx_rate_usd,
        Some(0.0)
    );
    batch.readings[0]["currency"] = json!("jpy");
    batch.readings[0]["fx_rate_usd"] = Value::Null;
    history.import(&catalog, &batch).unwrap();
    assert_eq!(history.days().values().next().unwrap().fx_rate_usd, None);
}

#[test]
fn handover_restarts_at_zero_and_only_marks_a_complete_transfer() {
    let mut handover = Handover::default();
    let rows = IMPORT_CHUNK * 2;
    handover
        .attempt(rows, |range| {
            Ok::<_, ()>(if range.start == 0 { 200 } else { 404 })
        })
        .unwrap();
    assert!(!handover.marked());
    handover
        .attempt::<()>(rows, |_| panic!("unsupported until restart"))
        .unwrap();
    handover.restart();
    let mut sent = Vec::new();
    handover
        .attempt(rows, |range| {
            sent.push(range);
            Ok::<_, ()>(200)
        })
        .unwrap();
    assert_eq!(sent, vec![0..IMPORT_CHUNK, IMPORT_CHUNK..rows]);
    handover.restart();
    assert!(handover.marked());
    handover
        .attempt::<()>(rows, |_| panic!("already complete"))
        .unwrap();
}

#[test]
fn receive_v4_uses_only_top_level_protocol_and_never_refuses_skew() {
    let mut registry = Registry::new(1);
    let account = Account {
        measured_usd: Default::default(),
        shared: Default::default(),
    };

    // 3.7 worker sends no top-level protocol (even if system_info.protocol is spoofed) -> Unknown, no skew.
    let legacy: Heartbeat = serde_json::from_value(json!({
        "name": "worker-37",
        "system_info": {"version": "3.7.0", "protocol": 99}
    }))
    .unwrap();
    let reg = registry.receive_v4(&legacy, &account).unwrap();
    assert!(!reg.version_skew);
    assert_eq!(
        reg.body.protocol,
        Some(cashpilot_contracts::PROTOCOL_VERSION)
    );

    // Matching top-level protocol -> no skew.
    let current: Heartbeat = serde_json::from_value(json!({
        "name": "worker-40",
        "protocol": 1
    }))
    .unwrap();
    let reg = registry.receive_v4(&current, &account).unwrap();
    assert!(!reg.version_skew);
    assert_eq!(reg.body.protocol, Some(1));

    // Mismatched top-level protocol -> warns (version_skew = true), never refuses.
    let skewed: Heartbeat = serde_json::from_value(json!({
        "name": "worker-future",
        "protocol": 2
    }))
    .unwrap();
    let reg = registry.receive_v4(&skewed, &account).unwrap();
    assert!(reg.version_skew);
    assert_eq!(reg.body.status, "ok");
    assert_eq!(reg.body.protocol, Some(1));

    // Explicit null -> Unknown (no skew warning).
    let null_proto: Heartbeat = serde_json::from_value(json!({
        "name": "worker-null",
        "protocol": null
    }))
    .unwrap();
    let reg = registry.receive_v4(&null_proto, &account).unwrap();
    assert!(!reg.version_skew);

    // Present but malformed protocol values -> Skewed (warn), never a deserialize error.
    for bad in [
        json!("1"),
        json!(-1),
        json!(1.0),
        json!(4294967296_u64),
        json!({}),
    ] {
        let hb: Heartbeat = serde_json::from_value(json!({
            "name": "worker-malformed",
            "protocol": bad
        }))
        .expect("malformed protocol must deserialize leniently");
        let reg = registry.receive_v4(&hb, &account).unwrap();
        assert!(reg.version_skew, "expected skew for protocol={bad}");
        assert_eq!(reg.body.status, "ok");
    }
}

fn empty_account() -> Account {
    Account {
        measured_usd: Default::default(),
        shared: Default::default(),
    }
}

fn beat(value: Value) -> Heartbeat {
    serde_json::from_value(value).unwrap()
}

const UUID: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn accepted_typed_heartbeat_refreshes_the_recorded_type() {
    let mut registry = Registry::new(1);
    let account = empty_account();
    let docker =
        beat(json!({"name": "box", "client_id": "box", "system_info": {"device_type": "docker"}}));
    registry.receive_v4(&docker, &account).unwrap();
    let desktop =
        beat(json!({"name": "box", "client_id": "box", "system_info": {"device_type": "desktop"}}));
    registry.receive_v4(&desktop, &account).unwrap();
    // A report without a type keeps the recorded desktop type.
    let untyped = beat(json!({"name": "box", "client_id": "box"}));
    registry.receive_v4(&untyped, &account).unwrap();
    let merge = beat(json!({
        "name": "box", "client_id": "box", "new_client_id": UUID,
        "system_info": {"device_type": "desktop"}
    }));
    let reg = registry.receive_v4(&merge, &account).unwrap();
    assert_eq!(reg.body.warning, None);
    assert_eq!(reg.client_id, UUID);
}

#[test]
fn legacy_receive_records_the_desktop_type_for_a_later_merge() {
    let mut registry = Registry::new(1);
    let account = empty_account();
    let legacy =
        beat(json!({"name": "box", "client_id": "box", "system_info": {"device_type": "desktop"}}));
    let first = registry.receive(&legacy, "4.0.0", &account).unwrap();
    let merge = beat(json!({
        "name": "box", "client_id": "box", "new_client_id": UUID,
        "system_info": {"device_type": "desktop"}
    }));
    let reg = registry.receive_v4(&merge, &account).unwrap();
    assert_eq!(reg.body.warning, None);
    assert_eq!(reg.client_id, UUID);
    assert_eq!(reg.body.worker_id, first.body.worker_id);
}

#[test]
fn merge_from_the_reserved_server_id_is_refused() {
    let mut registry = Registry::new(1);
    let account = empty_account();
    let server = beat(
        json!({"name": "server", "client_id": "server", "system_info": {"device_type": "desktop"}}),
    );
    registry.receive_v4(&server, &account).unwrap();
    let merge = beat(json!({
        "name": "server", "client_id": "server", "new_client_id": UUID,
        "system_info": {"device_type": "desktop"}
    }));
    let reg = registry.receive_v4(&merge, &account).unwrap();
    assert_eq!(reg.client_id, "server");
    assert!(reg.body.warning.is_some());
    assert!(registry.has_worker("server"));
    assert!(!registry.has_worker(UUID));
}

#[test]
fn known_android_worker_without_system_info_gets_no_desktop_commands() {
    let mut registry = Registry::new(1);
    let account = empty_account();
    let phone = beat(json!({"name": "phone", "system_info": {"os": "Android"}}));
    assert!(
        registry
            .receive_v4(&phone, &account)
            .unwrap()
            .body
            .features
            .is_empty()
    );
    let bare = beat(json!({"name": "phone"}));
    assert!(
        registry
            .receive_v4(&bare, &account)
            .unwrap()
            .body
            .features
            .is_empty()
    );
    // A typed non-Android worker keeps the command feature.
    let docker = beat(json!({"name": "box", "system_info": {"device_type": "docker"}}));
    assert!(
        !registry
            .receive_v4(&docker, &account)
            .unwrap()
            .body
            .features
            .is_empty()
    );
}
