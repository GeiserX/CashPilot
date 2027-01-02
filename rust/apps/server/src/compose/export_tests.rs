//! What the exported Compose file says, service by service: nothing in it may be read by
//! Compose as a variable by accident, and a path the owner must fill in stops `up`.

use serde_json::json;

use super::*;

/// A service built on `docker`, exported, as JSON.
fn export(docker: Value) -> Value {
    export_service(&json!({"slug": "test-svc", "name": "Test Service", "docker": docker}))
}

fn export_service(svc: &Value) -> Value {
    let (_, mapping, _) = service_to_compose(svc, None, None).unwrap().unwrap();
    serde_json::to_value(mapping).unwrap()
}

/// One catalogue service, exported, with the named volumes it declares.
fn catalog_export(slug: &str) -> (Value, Vec<String>) {
    let svc = load_catalog().get(slug).unwrap();
    let (name, mapping, volumes) = service_to_compose(svc.data(), None, None).unwrap().unwrap();
    assert_eq!(name, format!("cashpilot-{slug}"));
    (serde_json::to_value(mapping).unwrap(), volumes)
}

/// The whole file, parsed back.
fn parse(file: &str) -> Value {
    serde_norway::from_str(file).unwrap()
}

fn multi(slugs: &[&str]) -> Result<Value, ApiError> {
    let slugs: Vec<String> = slugs.iter().map(|s| (*s).to_owned()).collect();
    generate_multi(&slugs, None, None, false, "en").map(|file| parse(&file))
}

#[test]
fn a_service_is_exported_with_its_settings_and_our_labels() {
    let got = export(json!({
        "image": "test/image:1.0",
        "ports": ["8080:8080"],
        "volumes": ["data:/data"],
        "network_mode": "host",
        "cap_add": ["NET_ADMIN"],
        "command": "start --verbose",
        "env": [
            {"key": "REGION", "default": "eu"},
            {"key": "EMAIL", "label": "Account email", "required": true},
            {"key": "NOTE", "label": "Optional note"}
        ]
    }));
    assert_eq!(got["image"], "test/image:1.0");
    assert_eq!(got["container_name"], "cashpilot-test-svc");
    assert_eq!(got["hostname"], "cashpilot-test-svc");
    assert_eq!(got["restart"], "unless-stopped");
    assert_eq!(got["ports"], json!(["8080:8080"]));
    assert_eq!(got["volumes"], json!(["data:/data"]));
    assert_eq!(got["network_mode"], "host");
    assert_eq!(got["cap_add"], json!(["NET_ADMIN"]));
    assert_eq!(got["command"], "start --verbose");
    // A required value without a default shows what to fill in; an optional one is left out.
    assert_eq!(
        got["environment"],
        json!({"REGION": "eu", "EMAIL": "<Account email>"})
    );
    assert_eq!(got["labels"]["cashpilot.managed"], "true");
    assert_eq!(got["labels"]["cashpilot.service"], "test-svc");
    assert_eq!(got["labels"]["cashpilot.deployed-by"], "compose");

    // Nothing to run means nothing to export.
    for svc in [
        json!({"slug": "x"}),
        json!({"slug": "x", "docker": {}}),
        json!({"slug": "x", "docker": {"image": "  "}}),
    ] {
        assert!(service_to_compose(&svc, None, None).unwrap().is_none());
    }
}

/// Compose expands `$NAME` and `${NAME}` in every value, so a literal dollar is written twice.
#[test]
fn a_dollar_in_a_value_reaches_the_container_as_it_is() {
    for (given, wanted) in [
        ("${UUID}", "$${UUID}"),
        ("no variables here", "no variables here"),
        ("$${ALREADY}", "$${ALREADY}"),
        ("${A} and ${B}", "$${A} and $${B}"),
        ("$${A} ${B}", "$${A} $${B}"),
        ("€ ${B}", "€ $${B}"),
        ("", ""),
    ] {
        assert_eq!(escape_interpolation(given), wanted, "{given:?}");
    }

    let got = export(json!({
        "image": "i:1",
        "env": [
            {"key": "ID", "default": "tok$word"},
            {"key": "ODD", "default": "we${ird}"},
            {"key": "DIR", "default": "/mnt/$data"}
        ],
        "volumes": ["${DIR}:/app/data", "${OTHER}:/app/other"],
        "command": "${ID} fixed ${ODD} ${NOT_A_SETTING}"
    }));
    assert_eq!(got["environment"]["ID"], "tok$$word");
    assert_eq!(got["environment"]["ODD"], "we$${ird}");
    assert_eq!(
        got["command"],
        json!(["tok$$word", "fixed", "we$${ird}", "$${NOT_A_SETTING}"])
    );
    assert_eq!(
        got["volumes"],
        json!(["/mnt/$$data:/app/data", "$${OTHER}:/app/other"])
    );
}

/// A value is one argument whatever it holds: a space or a quote in it must not split it.
#[test]
fn a_filled_in_value_stays_one_argument() {
    for value in ["two words", "quote\"inside", "it's", "--flag $HOME;ls"] {
        let got = export(json!({
            "image": "i:1",
            "env": [{"key": "PASSWORD", "default": value}],
            "command": "provider auth --password=${PASSWORD} --yes"
        }));
        let password = format!("--password={}", value.replace('$', "$$"));
        assert_eq!(
            got["command"],
            json!(["provider", "auth", password, "--yes"]),
            "{value:?}"
        );
    }
}

#[test]
fn only_a_bare_name_is_a_named_volume() {
    for (volume, name) in [
        ("data:/data", Some("data")),
        ("data", Some("data")),
        ("/host:/data", None),
        ("./rel:/data", None),
        ("~/home:/data", None),
        ("${DIR:?set it}:/data", None),
        ("$${DIR}:/data", None),
        ("", None),
    ] {
        assert_eq!(is_named_volume(volume), name, "{volume:?}");
    }

    // Compose refuses a file that mounts a named volume it does not declare.
    let (_, volumes) = catalog_export("bitping");
    assert!(!volumes.is_empty());
    let file = multi(&["bitping"]).unwrap();
    for name in &volumes {
        assert!(file["volumes"].get(name).is_some(), "{name}: {file}");
    }
    let binds = export_service(&json!({
        "slug": "x", "docker": {"image": "i:1", "volumes": ["/host:/data"]}
    }));
    assert_eq!(binds["volumes"], json!(["/host:/data"]));
}

/// An unfilled host folder must stop `docker compose up`. Written as `<Identity directory>`,
/// Compose would take it for a named volume and start the node on an empty one.
#[test]
fn a_folder_the_owner_must_choose_stops_compose_until_it_is_set() {
    let (got, volumes) = catalog_export("storj");
    let mounts: Vec<&str> = got["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(mounts.len(), 2);
    for (mount, key, target) in [
        (mounts[0], "IDENTITY_DIR", ":/app/identity"),
        (mounts[1], "STORAGE_DIR", ":/app/config"),
    ] {
        assert!(
            mount.starts_with(&format!("${{{key}:?set {key} ")),
            "{mount}"
        );
        assert!(mount.ends_with(&format!("}}{target}")), "{mount}");
    }
    assert!(volumes.is_empty(), "{volumes:?}");
    assert!(multi(&["storj"]).unwrap().get("volumes").is_none());

    // The label is part of the message, so it must not end the variable or start another.
    let got = export(json!({
        "image": "i:1",
        "env": [{"key": "DIR", "label": "Data} ${HOME} dir", "required": true}],
        "volumes": ["${DIR}:/data"]
    }));
    let mount = got["volumes"][0].as_str().unwrap();
    assert_eq!(mount.matches('}').count(), 1, "{mount}");
    assert_eq!(mount.matches('$').count(), 1, "{mount}");
    assert!(mount.ends_with("}:/data"), "{mount}");
}

#[test]
fn resource_limits_survive_the_export() {
    let (storj, _) = catalog_export("storj");
    assert_eq!(storj["mem_limit"], "2g");
    assert_eq!(storj["oom_score_adj"], -100);
    assert_eq!(storj["cpu_shares"], 4096);
    assert!(storj.get("mem_reservation").is_none());

    let all = json!({
        "mem_limit": "1g", "mem_reservation": "256m", "cpu_shares": 512, "oom_score_adj": 300
    });
    let got = export(json!({"image": "i:1", "resources": all}));
    for (key, value) in all.as_object().unwrap() {
        assert_eq!(&got[key], value, "{key}");
    }
    // A malformed block is no limit, and no reason to refuse the export.
    for odd in [json!("2g"), json!(["mem_limit"]), json!(7), Value::Null] {
        let got = export(json!({"image": "i:1", "resources": odd}));
        for key in all.as_object().unwrap().keys() {
            assert!(got.get(key).is_none(), "{odd}: {key}");
        }
    }
}

/// A dead service earns nothing: several at once leave it out, and alone it is refused.
#[test]
fn a_file_for_several_services_leaves_out_what_cannot_run() {
    let status = |slug: &str| load_catalog().get(slug).unwrap().status().to_owned();
    assert_eq!(status("presearch"), "dead");

    let file = multi(&[
        "honeygain",
        "presearch",
        "no-such-service",
        "bitping",
        "honeygain",
    ])
    .unwrap();
    let names: BTreeSet<&str> = file["services"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        names,
        BTreeSet::from(["cashpilot-bitping", "cashpilot-honeygain"])
    );

    for nothing in [&[][..], &["presearch"][..], &["no-such-service"][..]] {
        let refused = multi(nothing).unwrap_err();
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{nothing:?}");
    }
}
