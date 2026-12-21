//! Parity tests for `cashpilot_deployment_api::drift` pinned against Python 3.x `app/drift.py`.

use std::path::PathBuf;

use cashpilot_catalog::Catalog;
use cashpilot_deployment_api::drift::{
    catalog_fingerprint, container_drift, move_advice, same_docker_command,
};
use cashpilot_i18n::Catalog as Messages;
use serde_json::{Value, json};

fn bundled_catalog() -> Catalog {
    Catalog::load_entries(
        cashpilot_bundled_assets::service_entries().map(|(p, b)| (PathBuf::from(p), b)),
        cashpilot_bundled_assets::ratings_yml(),
    )
    .expect("load bundled catalog")
}

fn en_messages() -> Value {
    serde_json::from_slice(cashpilot_bundled_assets::locale_json("en").expect("bundled en.json"))
        .expect("parse en.json")
}

#[test]
fn catalog_fingerprints_match_3x_oracle() {
    let cat = bundled_catalog();
    assert_eq!(
        catalog_fingerprint(cat.get("bitping").unwrap().data()),
        "93564572112540ea"
    );
    assert_eq!(
        catalog_fingerprint(cat.get("mysterium").unwrap().data()),
        "36845813b980e11f"
    );
    assert_eq!(
        catalog_fingerprint(cat.get("honeygain").unwrap().data()),
        "44ddf37d0153d87c"
    );
}

#[test]
fn container_drift_matches_3x_bitping_and_mysterium_vectors() {
    let cat = bundled_catalog();

    let bp = cat.get("bitping").unwrap().data();
    let bp_shape = json!({
        "cap_add": [],
        "devices": [],
        "mounts": ["/root/.bitpingd"],
        "env_keys": ["BITPING_EMAIL", "BITPING_PASSWORD"],
        "ports": [],
        "image": bp["docker"]["image"],
    });
    assert_eq!(
        container_drift(bp, &bp_shape, None, None, None),
        vec!["missing NET_RAW, which the catalog now grants; the container was made without it"]
    );

    let mys = cat.get("mysterium").unwrap().data();
    let mys_shape = json!({
        "cap_add": ["NET_ADMIN"],
        "devices": ["/dev/net/tun"],
        "mounts": ["/var/lib/mysterium-node"],
        "env_keys": [],
        "network_mode": "host",
        "restart_policy": "unless-stopped",
        "image": mys["docker"]["image"],
    });
    assert_eq!(
        container_drift(mys, &mys_shape, None, None, None),
        vec![
            "missing SETGID, SETUID, which the catalog now grants; the container was made without them",
            "shares the host's network, where its NET_ADMIN reaches the host's firewall",
            "Docker starts it on its own (restart policy unless-stopped), before the worker has confirmed the LAN fence",
            "has no UI_ADDRESS setting, which the catalog now sets",
        ]
    );
}

#[test]
fn move_advice_matches_3x_oracle_and_ephemeral_warning() {
    let cat = bundled_catalog();
    let en = en_messages();
    let messages = Messages::web("en", &en, &en);
    let mys = cat.get("mysterium").unwrap().data();

    let on = move_advice(
        mys,
        &json!({"network_mode": "host"}),
        None,
        Some("on"),
        &messages,
    )
    .expect("3.x does not raise")
    .expect("fence-gated host container gets move advice");
    assert_eq!(
        on,
        json!({
            "action": "Redeploy MystNodes once to move it onto the fenced bridge.",
            "redeploy": true,
            "warning": null,
        })
    );

    let legacy = move_advice(
        mys,
        &json!({"network_mode": "host"}),
        None,
        Some("legacy"),
        &messages,
    )
    .unwrap()
    .unwrap();
    assert_eq!(legacy["redeploy"], json!(false));
    assert!(
        legacy["action"]
            .as_str()
            .unwrap()
            .contains("Switch isolation on in Fleet first")
    );

    // Ephemeral range overlap warning (32768-60999)
    let recorded_ephemeral = json!({ "env": { "UDP_PORTS": "40000:40050" } });
    let with_warn = move_advice(
        mys,
        &json!({"network_mode": "host"}),
        Some(&recorded_ephemeral),
        Some("on"),
        &messages,
    )
    .unwrap()
    .unwrap();
    assert!(
        with_warn["warning"]
            .as_str()
            .unwrap_or_default()
            .contains("overlaps Linux's ephemeral range (32768-60999)")
    );
}

#[test]
fn container_drift_covers_own_image_tag_and_command_template() {
    let svc = json!({
        "name": "CustomOwn",
        "docker": {
            "image": "drumsergio/cashpilot-probe:2.1",
            "privileged": false,
            "command": "--token ${TOKEN} --mode fast",
            "env": [
                {"key": "TOKEN", "required": true},
                {"key": "EXTRA", "default": "1"}
            ]
        }
    });
    let shape = json!({
        "privileged": true,
        "env_keys": ["EXTRA"],
        "image": "drumsergio/cashpilot-probe:2.0",
    });
    let recorded = json!({
        "command": "--token abc --mode slow",
        "env": {"TOKEN": "abc"}
    });
    let found = container_drift(&svc, &shape, Some(&recorded), None, None);
    assert_eq!(
        found,
        vec![
            "runs privileged, which CashPilotClub no longer allows",
            "runs an older command; the catalog has changed it since",
            "runs drumsergio/cashpilot-probe:2.0; the catalog now pins 2.1",
        ]
    );
    assert!(same_docker_command(
        Some("--token 'a b' --mode fast"),
        Some("--token \"a b\" --mode fast")
    ));
}
