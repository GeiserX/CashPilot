//! The table of what this build does not fill, against the state answer itself.

use std::sync::Arc;

use cashpilot_desktop_app::not_ready::{
    ACCEPTED, COMMANDS, Code, Engine, NEVER_ACCEPTED, NOT_READY, NotReady, Place, STAND_INS,
    blocks_release, not_ready,
};
use cashpilot_desktop_app::*;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

/// Filled with the database below, so never in the table.
const FILLED: [&str; 7] = [
    "config",
    "deployments",
    "earnings",
    "currencies",
    "serviceDetails",
    "hostname",
    "notReady",
];
/// Filled by the window, on top of this answer (`apps/desktop/tests/not_ready.rs`).
const FILLED_BY_WINDOW: [&str; 7] = [
    "guides",
    "releaseNotice",
    "services",
    "inUse",
    "inUseUnknown",
    "inUseAllUnknown",
    "notOffered",
];

/// Filled by the earnings app, which the window asks (`desktop-earnings/tests/app_state.rs`).
const FILLED_BY_EARNINGS: [&str; 5] = [
    "summary",
    "reminders",
    "collectorFields",
    "credentialChecks",
    "balanceReaders",
];

/// Filled by the fleet, which the window asks (`desktop-start/tests/fleet.rs`).
const FILLED_BY_FLEET: [&str; 5] = [
    "fleet",
    "pairing",
    "workerTargets",
    "addedDevices",
    "stallsServer",
];

/// Filled with what Docker says, which the window asks (`desktop-start/tests/dashboard.rs`).
const FILLED_BY_DASHBOARD: [&str; 5] = ["scaling", "copies", "drift", "health", "producerStates"];

/// Filled with the readings, which the window asks (`desktop-start/tests/usage.rs`).
const FILLED_BY_USAGE: [&str; 1] = ["stalls"];

/// Every field with its value. A field that `AppState` gets and this list lacks does
/// not compile.
macro_rules! fields {
    ($state:expr; $($field:ident),* $(,)?) => {{
        let AppState { $($field),* } = $state;
        vec![$((camel(stringify!($field)), json!($field))),*]
    }};
}

fn camel(name: &str) -> String {
    let mut words = name.split('_');
    let mut out = words.next().unwrap_or_default().to_owned();
    for word in words {
        out.push_str(&word[..1].to_uppercase());
        out.push_str(&word[1..]);
    }
    out
}

fn all_fields(state: AppState) -> Vec<(String, Value)> {
    fields!(state; config, runtime, services, deployments, outdated_services, earnings,
        guides, notifications, currencies, summary, health, producer_states, service_details,
        fleet, pairing, server_commands, hostname, collector_fields, credential_checks, balance_readers,
        scaling, copies, added_devices, retrying_devices, state_backups, drift, isolation,
        route, reminders, stalls, stalls_server, worker_targets, release_notice, in_use, in_use_unknown,
        in_use_all_unknown, not_offered, not_ready)
}

/// Nothing in it: no number but zero, no text, no true, no item.
fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.values().all(is_empty),
    }
}

fn entry(name: &str) -> Option<&'static NotReady> {
    STAND_INS.iter().chain(NOT_READY).find(|e| e.name == name)
}

/// A started app with the shipped engines, a fake keychain and one row in every table
/// that the state answer reads.
async fn product_state(joined: bool) -> AppState {
    let dir = TempDir::new().unwrap();
    let engines = Engines {
        keychain: Arc::new(FakeKeychain::default()),
        ..Engines::product()
    };
    let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
    let mut opts = StartupOptions::new(dir.path());
    opts.hostname = "this-computer".to_owned();
    opts.env
        .insert("CASHPILOT_PROXIED_ONLY".to_owned(), "true".to_owned());
    app.startup(opts).unwrap();
    if joined {
        // The answer reads the saved config again.
        let path = dir.path().join("config.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        config["mode"] = json!("follower");
        config["upstreamUrl"] = json!("https://server.example");
        std::fs::write(&path, config.to_string()).unwrap();
    }
    app.with_store_mut(|store| {
        store
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
                     VALUES ('pawns', 'cid', 'cashpilot-pawns', 'iproyal/pawns-cli:1', 'running', 'docker', '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z');
                     INSERT INTO earnings(platform, balance, currency, error, created_at)
                     VALUES ('pawns', 12.5, 'USD', 'login failed', '2026-12-14T00:00:00Z');
                     INSERT INTO service_details(slug, detail, updated_at)
                     VALUES ('pawns', '{\"nodes\":1}', '2026-12-14T00:00:00Z');
                     INSERT INTO pending_device_links(slug, device_id, attempts, first_at, next_at, gave_up)
                     VALUES ('pawns', 'device', 1, 1, 2, 0);
                     INSERT INTO activity_alerts(kind, subject, message, created_at)
                     VALUES ('activity_mail', 'cashpilot-pawns', 'it sends mail', unixepoch());",
                )?;
                Ok(())
            })
            .unwrap();
    })
    .unwrap();
    app.get_app_state().await.unwrap()
}

/// What is wrong between an answer and the names it sends.
async fn faults(state: AppState) -> Vec<String> {
    let named = state.not_ready.clone();
    let docker = json!(
        UnavailableContainerRuntime
            .status(CancellationToken::new())
            .await
    );
    let fence = json!(UnavailableLanFence.status(CancellationToken::new()).await);
    let mut out = Vec::new();
    for (name, mut value) in all_fields(state) {
        let later = FILLED_BY_WINDOW.iter().chain(&FILLED_BY_EARNINGS);
        let later = later.chain(&FILLED_BY_FLEET).chain(&FILLED_BY_DASHBOARD);
        let mut later = later.chain(&FILLED_BY_USAGE);
        if later.any(|n| *n == name) {
            continue;
        }
        if !named.contains(&name) {
            if is_empty(&value) {
                out.push(format!("{name} is empty and not named"));
            }
            continue;
        }
        if FILLED.contains(&name.as_str()) {
            out.push(format!("{name} is always filled and named"));
        }
        let filled = entry(&name).map_or(&[][..], |e| e.filled);
        if filled == ["*"] {
            continue;
        }
        if let Value::Object(map) = &mut value {
            map.retain(|key, _| !filled.contains(&key.as_str()));
        }
        let stand_in = match name.as_str() {
            "runtime" => value == docker,
            "isolation" => value == fence,
            _ => false,
        };
        if !stand_in && !is_empty(&value) {
            out.push(format!("{name} is named and has a value: {value}"));
        }
    }
    out
}

#[tokio::test]
async fn every_field_is_filled_or_named_and_never_both() {
    for joined in [false, true] {
        assert_eq!(faults(product_state(joined).await).await, [""; 0]);
    }
    // The comparison can fail, in both directions.
    let mut hidden = product_state(false).await;
    hidden.not_ready.retain(|n| n != "stateBackups");
    assert_eq!(
        faults(hidden).await,
        ["stateBackups is empty and not named"]
    );
    let mut late = product_state(false).await;
    late.state_backups = vec![json!("a service")];
    let found = faults(late).await;
    assert!(found[0].starts_with("stateBackups is named and has a value"));
}

#[tokio::test]
async fn the_filled_parts_of_a_named_field_are_filled() {
    let lead = json!(product_state(false).await);
    let joined = json!(product_state(true).await);
    let empty =
        |field: &str, part: &str| is_empty(&lead[field][part]) && is_empty(&joined[field][part]);
    for e in NOT_READY.iter().filter(|e| e.filled != ["*"]) {
        for part in e.filled {
            assert!(!empty(e.name, part), "{}.{part} is not filled", e.name);
        }
    }
    // The real alerts are there, and the stand-in for Docker made none.
    let alerts = lead["notifications"].as_array().unwrap();
    let alerts: Vec<_> = alerts.iter().map(|a| &a["message"]).collect();
    assert_eq!(alerts, ["login failed", "it sends mail"]);
}

#[tokio::test]
async fn each_name_is_where_the_table_says() {
    let state = json!(product_state(false).await);
    for e in STAND_INS.iter().chain(NOT_READY) {
        let mut at = &state;
        let mut found = true;
        for part in e.name.split('.') {
            found = found && at.get(part).is_some();
            at = at.get(part).unwrap_or(&Value::Null);
        }
        assert_eq!(found, e.place == Place::Field, "{}", e.name);
        assert!(!e.why.is_empty(), "{} has no reason", e.name);
        assert!(
            e.code == Code::Missing || !e.engines.is_empty(),
            "{}",
            e.name
        );
        let all = STAND_INS.iter().chain(NOT_READY);
        let again = all.filter(|o| o.name == e.name).count();
        assert_eq!(again, 1, "{} is there twice", e.name);
    }
}

#[test]
fn each_stand_in_of_the_product_has_its_entry_and_no_entry_outlives_its_engine() {
    let product = Engines::product();
    for engine in Engine::ALL {
        let all = STAND_INS.iter().chain(NOT_READY);
        let entries = all.filter(|e| e.engines.contains(&engine));
        assert!(
            !engine.is_stand_in(&product) || entries.count() > 0,
            "{engine:?} is a stand-in and no entry names it"
        );
    }
    for e in STAND_INS.iter().chain(NOT_READY) {
        assert!(e.holds(&product), "{} is ready: take it out", e.name);
    }
}

#[test]
fn a_real_engine_ends_only_the_entries_whose_code_exists() {
    let engines = Engines {
        runtime: Arc::new(FakeContainerRuntime::default()),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain: Arc::new(FakeKeychain::default()),
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    };
    let left = not_ready(&engines);
    let all = not_ready(&Engines::product());
    let ended: Vec<_> = all.iter().filter(|n| !left.contains(n)).collect();
    assert_eq!(
        ended,
        [
            "runtime",
            "isolation",
            "outdatedServices",
            "retryingDevices",
            "collection",
            "joining"
        ]
    );
}

#[test]
fn each_command_waits_for_one_entry() {
    let mut seen = std::collections::BTreeSet::new();
    for (name, commands) in COMMANDS {
        assert!(NOT_READY.iter().any(|e| e.name == *name), "{name}");
        assert!(!commands.is_empty(), "{name}");
        for command in *commands {
            assert!(seen.insert(command), "{command} is there twice");
        }
    }
}

#[test]
fn only_an_accepted_name_with_a_reason_lets_a_release_through() {
    // Decided: these five and no other. Each is in the table, so the screens go on to say it.
    let accepted: Vec<&str> = ACCEPTED.iter().map(|(name, _)| *name).collect();
    let decided = [
        "secureVm",
        "serverCommands",
        "route",
        "stateBackups",
        "stateRestore",
    ];
    assert_eq!(accepted, decided);
    assert!(
        ACCEPTED
            .iter()
            .all(|(_, why)| why.contains(" Accepted for 4.0.0 by "))
    );
    let left = blocks_release(NOT_READY, ACCEPTED).len();
    assert_eq!(left, NOT_READY.len() - decided.len());

    let route = [*entry("route").unwrap()];
    assert_eq!(blocks_release(&route, &[]), ["route"]);
    assert_eq!(blocks_release(&route, &[("route", " ")]), ["route"]);
    assert_eq!(blocks_release(&route, &[("route", "a reason")]), [""; 0]);
    for name in NEVER_ACCEPTED {
        let one = [NotReady { name, ..route[0] }];
        assert_eq!(blocks_release(&one, &[(name, "a reason")]), [*name]);
    }
}
