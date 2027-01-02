#![cfg(feature = "ssr")]

use cashpilot_fleet_ui::screen;
use cashpilot_i18n::{Catalog, source_hash};
use leptos::prelude::*;
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("../fixtures/screens.json")).unwrap()
}

fn render(data: &Value, activity: bool) -> String {
    let empty = Value::Null;
    let messages = Catalog::web("en", &empty, &empty);
    Owner::new().with(|| screen(data, &messages, activity).to_html())
}

fn metric<'a>(html: &'a str, label: &str) -> &'a str {
    html.split("<dt")
        .skip(1)
        .find(|part| {
            part.split_once("</dt>")
                .is_some_and(|(term, _)| term.contains(label))
        })
        .unwrap()
}

#[test]
fn headline_counts_come_from_the_summary_and_exclude_stale_inventory() {
    let data = fixture();
    let html = render(&data, false);
    assert_eq!(html, render(&data["fleet"], false));
    assert!(html.contains("aria-labelledby=\"cpf-boxes\""));
    assert!(metric(&html, "Running (online)").contains(">1<"));
    assert!(metric(&html, "Containers · not reporting").contains(">2<"));
    assert!(metric(&html, "Containers · locked out").contains(">0<"));
    let stale = html
        .split("</article>")
        .find(|row| row.contains("#8"))
        .unwrap();
    assert!(stale.contains("Last known state"));
    assert!(stale.contains("2025-12-30 03:00:00 UTC"));

    let partial = render(&json!({"total_workers": 23, "online_workers": null}), false);
    assert!(metric(&partial, "Boxes").contains(">23<"));
    assert!(metric(&partial, "Reporting").contains("Unknown"));
    assert!(!partial.contains("No boxes yet"));
    assert!(render(&json!([]), false).contains("No boxes yet"));
}

#[test]
fn fleet_identity_prints_ui_key_and_fleet_address_and_worker_fields() {
    let eid = "a".repeat(64);
    let data = json!({
        "total_workers": 1,
        "online_workers": 1,
        "fleet_identity": {
            "state": "running",
            "port": 8443,
            "endpoint_id": eid,
            "ui_url": "https://cp.example.internal"
        },
        "workers": []
    });
    let html = render(&data, false);
    assert!(html.contains(&format!("CASHPILOT_UI_KEY={eid}")));
    assert!(html.contains("CASHPILOT_WORKER_URL="));
    assert!(html.contains("CASHPILOT_WORKER_BIND_ADDR="));
    assert!(html.contains("CASHPILOT_UI_FLEET_URL=https://cp.example.internal:8443\n"));

    let failed = render(
        &json!({
            "fleet_identity": {"state": "listener_failed", "endpoint_id": eid},
            "workers": []
        }),
        false,
    );
    // 3.x fleet.html:251-258,293: label shows whenever endpoint_id is known,
    // but the CASHPILOT_UI_KEY= env block appears ONLY when state == "running".
    assert!(failed.contains(&eid));
    assert!(!failed.contains("CASHPILOT_UI_KEY="));

    let off = render(
        &json!({"fleet_identity": {"state": "off"}, "workers": []}),
        false,
    );
    assert!(off.contains("CASHPILOT_FLEET_PORT=off"));
    assert!(!off.contains("CASHPILOT_UI_KEY="));
}

#[test]
fn a_worker_says_how_it_is_linked() {
    for (state, text) in [
        ("legacy", "Legacy (unpinned HTTP)"),
        ("pinned", "Pinned"),
        ("closed", "Not pinned: port 8443 closed"),
        ("no_key_pair", "Not pinned: no key pair"),
        ("unknown", "Pinned on the worker only"),
        ("plain_again", "Pinned: plain HTTP refused"),
        ("a later state", "Legacy (unpinned HTTP)"),
    ] {
        let row = json!([{"id": 1, "status": "online", "link": {"state": state}}]);
        assert!(
            render(&row, false).contains(&format!(">{text}<")),
            "{state}"
        );
    }
    let other_port = json!({
        "fleet_identity": {"state": "running", "port": 9443},
        "workers": [{"id": 1, "status": "online", "link": {"state": "closed"}}]
    });
    assert!(render(&other_port, false).contains(">Not pinned: port 9443 closed<"));
    let phone = render(&json!([{"id": 1, "status": "online"}]), false);
    assert!(!phone.contains("Legacy"));
}

#[test]
fn unknown_inventory_and_an_empty_inventory_are_distinct() {
    let rows = json!([
        {"id": 1, "status": "online", "system_info": {"containers_listed": false},
         "container_count": 0, "running_count": 0},
        {"id": 2, "enrollment": "incomplete", "status": "online",
         "system_info": {"device_type": "android"}, "running_count": 0, "container_count": 0}
    ]);
    let html = render(&rows, false);
    let mut articles = html.split("<article").skip(1);
    let first = articles.next().unwrap();
    assert!(first.contains("no reading"));
    assert!(!first.contains(">0<"));
    let second = articles.next().unwrap();
    assert!(second.contains("locked out"));
    assert!(metric(second, "Apps").contains(">0<"));
    assert!(!second.contains("no reading"));
}

#[test]
fn activity_retains_zero_missing_and_lower_bound_and_labels_the_alert_period() {
    let data = fixture();
    let html = render(&data, true);
    assert_eq!(html, render(&data["activity"], true));
    assert!(html.contains("Last 7 days"));
    assert!(html.contains("2026-01-01 00:05:00 UTC"));
    assert!(metric(&html, "Opens").contains(">0<"));
    assert!(metric(&html, "Failed").contains("no reading"));
    assert!(metric(&html, "Destinations").contains("3+"));
    assert!(metric(&html, "Alerts · Last day").contains(">0<"));
    assert!(html.contains("never"));
    assert!(html.contains("No windows yet"));
    assert!(render(&json!({"workers":[]}), true).contains("No boxes yet"));
    assert!(!render(&Value::Null, true).contains("No boxes yet"));
}

#[test]
fn only_public_numeric_readings_and_known_states_reach_the_markup() {
    let data = json!({"workers": [{
        "id": 3, "worker_id": 3, "name": "PRIVATE", "client_id": "PRIVATE",
        "status": "PRIVATE", "url": "PRIVATE", "last_heartbeat": "PRIVATE",
        "system_info": {"egress_ip":"PRIVATE", "miners":{"devices":[{"pool_user":"PRIVATE"}]}},
        "enabled": true, "supported": false, "round":{"leftover_probes":["PRIVATE"]},
        "containers": [
            {"container":"PRIVATE", "status":"probe_failed", "reason":"PRIVATE",
             "top_ports":["PRIVATE"], "members":["PRIVATE"], "opens_last": "PRIVATE",
             "remotes_total": null, "truncated": true, "alerts": -1},
            {"status":"PRIVATE","last_window":"PRIVATE"}
        ]
    }]});
    for activity in [false, true] {
        let html = render(&data, activity);
        for forbidden in [
            "PRIVATE", "<script", "<a ", "<form", "<button", "<input", "<select",
        ] {
            assert!(!html.contains(forbidden), "{forbidden}");
        }
        if activity {
            assert!(html.contains("could not sample"));
            assert!(html.contains("1 helper Docker would not remove"));
            assert!(html.contains("does not support it"));
            assert!(metric(&html, "Opens").contains("Unknown"));
            assert!(!html.contains("no reading+"));
        }
    }
}

#[test]
fn rtl_and_escaped_catalog_text_survive_after_the_borrowed_input_is_dropped() {
    Owner::new().with(|| {
        let view = {
            let en = json!({"fleet.heading":"Fleet"});
            let ar =
                json!({"fleet.heading":{"source":source_hash("Fleet"), "text":"الأسطول <script>"}});
            screen(&fixture(), &Catalog::web("ar", &en, &ar), false)
        };
        let html = view.to_html();
        assert!(html.contains("lang=\"ar\""));
        assert!(html.contains("dir=\"rtl\""));
        assert!(html.contains("الأسطول"));
        assert!(html.contains("&lt;script"));
        assert!(!html.contains("<script"));
    });
}
