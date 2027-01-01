//! Before a deploy: the same service already runs on another machine behind one public address.
use cashpilot_catalog::Catalog;
use cashpilot_deployment_api::assess;
use cashpilot_i18n::Catalog as Messages;
use serde_json::{Value, json};

const HOME: &str = "exit-home";

/// Assess a deploy on machine 2 of a service with this limit per address.
fn ask(limit: Value, workers: &[Value]) -> Value {
    let english: Value =
        serde_json::from_slice(cashpilot_bundled_assets::locale_json("en").unwrap()).unwrap();
    let service = json!({
        "slug": "sample", "name": "Sample", "requirements": {"devices_per_ip": limit},
    });
    assess(
        &service,
        &Catalog::load_entries([], None).unwrap(),
        &Messages::web("en", &english, &Value::Null),
        &json!({"workers": workers}),
        Some(2),
        "",
        None,
    )
}

fn machine(id: i64, name: &str, exit: &str, status: &str) -> Value {
    json!({
        "id": id, "name": name, "status": "online", "system_info": {"egress_ip": exit},
        "containers": [{"slug": "sample", "status": status}],
    })
}

/// The machine of the deploy, where the service does not run yet.
fn here() -> Value {
    machine(2, "here", HOME, "exited")
}

fn only_message(answer: &Value) -> &str {
    let findings = answer["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1, "{answer}");
    assert_eq!(findings[0]["verdict"], answer["verdict"]);
    findings[0]["message"].as_str().unwrap()
}

/// No documented limit is not "no limit": the user is told that nobody knows.
#[test]
fn an_undocumented_limit_says_that_it_is_not_documented() {
    for limit in [Value::Null, json!(-3)] {
        let answer = ask(limit, &[machine(1, "attic", HOME, "running"), here()]);
        assert_eq!(answer["verdict"], "check_these");
        let message = only_message(&answer);
        assert!(message.contains("Nobody has documented"), "{message}");
        assert!(message.contains("attic") && message.contains(HOME));
    }
}

/// A documented "no limit" still shares one line between the machines.
#[test]
fn a_service_without_a_limit_only_earns_less() {
    let answer = ask(json!(0), &[machine(1, "attic", HOME, "running"), here()]);
    assert_eq!(answer["verdict"], "reduced_earnings");
    let message = only_message(&answer);
    assert!(
        message.contains("documents no per-IP device limit"),
        "{message}"
    );
}

/// The message names the limit and the count, and only a count above the limit earns nothing.
#[test]
fn a_limit_of_several_devices_counts_the_instances() {
    let mut workers = vec![here()];
    for (id, name, count, verdict) in [
        (11, "attic", 2, "reduced_earnings"),
        (12, "cellar", 3, "reduced_earnings"),
        (13, "garage", 4, "will_earn_nothing"),
    ] {
        workers.push(machine(id, name, HOME, "running"));
        let answer = ask(json!(3), &workers);
        assert_eq!(answer["verdict"], verdict, "{count}");
        let message = only_message(&answer);
        let counted = format!("It allows 3 devices per IP and this would be number {count}.");
        assert!(message.contains(&counted), "{message}");
        assert!(message.contains(name), "{message}");
    }
}

/// An app on a phone is one device, and machines without a name are told apart by their number.
#[test]
fn phones_and_unnamed_machines_count() {
    let phone = json!({
        "id": 20, "status": "online", "system_info": {"egress_ip": HOME},
        "apps": [{"slug": "sample", "running": true}],
    });
    let unnamed = machine(21, "", HOME, "running");
    let answer = ask(json!(2), &[phone, unnamed, here()]);
    assert_eq!(answer["verdict"], "will_earn_nothing");
    let message = only_message(&answer);
    assert!(message.contains("machine 20, machine 21"), "{message}");
}

/// Another address, an unknown one or a stopped container is no conflict.
#[test]
fn only_a_running_copy_behind_the_same_address_is_a_conflict() {
    for other in [
        machine(1, "attic", "exit-office", "running"),
        machine(1, "attic", "", "running"),
        machine(1, "attic", HOME, "exited"),
    ] {
        let answer = ask(json!(1), &[other, here()]);
        assert_eq!(answer["verdict"], "looks_fine", "{answer}");
        assert_eq!(answer["findings"], json!([]));
    }
    let unknown = machine(2, "here", "", "exited");
    let answer = ask(json!(1), &[machine(1, "attic", "", "running"), unknown]);
    assert_eq!(answer["findings"], json!([]));
}
