//! What the policy lets a worker do, against the services the catalogue ships. The digest test
//! in `policy.rs` only says that the text changed, not that the change is safe.

use cashpilot_socket_policy::{
    ALLOWED_RUNTIMES, BROWSER_SECCOMP_PROFILE, Profile, catalog_commands, policy,
};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn shipped() -> Value {
    serde_norway::from_str(&policy(Profile::Default).unwrap()).unwrap()
}

fn catalogue() -> Vec<Value> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let mut out = vec![];
    for folder in fs::read_dir(root).unwrap().map(|e| e.unwrap().path()) {
        if !folder.is_dir() {
            continue;
        }
        for file in fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
            let name = file.file_name().unwrap().to_str().unwrap();
            if name.ends_with(".yml") && !name.starts_with('_') {
                out.push(serde_norway::from_str(&fs::read_to_string(&file).unwrap()).unwrap());
            }
        }
    }
    assert!(out.len() > 50, "only {} services read", out.len());
    out
}

fn texts(list: &Value) -> Vec<&str> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// `*` stops at a slash, `**` does not.
fn matches(pattern: &str, path: &str) -> bool {
    let pattern = regex::escape(pattern)
        .replace(r"\*\*", ".*")
        .replace(r"\*", "[^/]*");
    regex::Regex::new(&format!("^{pattern}$"))
        .unwrap()
        .is_match(path)
}

/// The first rule that matches decides, as in the proxy.
fn allowed(policy: &Value, method: &str, path: &str) -> bool {
    policy["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|rule| {
            let rule = &rule["match"];
            (rule["method"] == "*" || rule["method"] == method)
                && matches(rule["path"].as_str().unwrap(), path)
        })
        .is_some_and(|rule| rule["action"] == "allow")
}

/// Everything wrong with a policy.
fn problems(policy: &Value, catalogue: &[Value]) -> Vec<String> {
    let mut found: Vec<String> = vec![];
    for (pointer, wanted) in [
        (
            "/request_body/container_create/allow_privileged",
            json!(false),
        ),
        (
            "/request_body/container_create/allow_host_pid",
            json!(false),
        ),
        (
            "/request_body/container_create/allow_host_ipc",
            json!(false),
        ),
        (
            "/request_body/container_create/allow_host_userns",
            json!(false),
        ),
        (
            "/request_body/container_create/allow_host_cgroupns",
            json!(false),
        ),
        (
            "/request_body/container_create/require_no_new_privileges",
            json!(true),
        ),
        // The proxy reads the list only with `false` here. Unconfined is not on the list.
        (
            "/request_body/container_create/deny_unconfined_seccomp",
            json!(false),
        ),
        (
            "/request_body/container_create/allowed_seccomp_profiles",
            json!(["default", "builtin", BROWSER_SECCOMP_PROFILE]),
        ),
        (
            "/request_body/container_create/deny_unconfined_apparmor",
            json!(true),
        ),
        (
            "/request_body/container_create/deny_unconfined_system_paths",
            json!(true),
        ),
        (
            "/request_body/container_create/allowed_runtimes",
            json!(ALLOWED_RUNTIMES),
        ),
        // Host folders open only through the proxy's environment.
        (
            "/request_body/container_create/allowed_bind_mounts",
            json!([]),
        ),
        (
            "/request_body/container_create/allowed_device_requests",
            json!([{"driver": "nvidia", "allowed_capabilities": [["gpu"]]}]),
        ),
        (
            "/request_body/container_archive/allowed_paths",
            json!(["/run/cashpilot-secret"]),
        ),
        ("/request_body/container_archive/allow_setid", json!(false)),
        (
            "/request_body/container_archive/allow_device_nodes",
            json!(false),
        ),
        (
            "/request_body/container_archive/allow_escaping_links",
            json!(false),
        ),
        ("/request_body/exec/allow_privileged", json!(false)),
        (
            "/request_body/exec/allowed_env_vars",
            json!(["CASHPILOT_EXEC_SENDS_NO_ENV"]),
        ),
        // The LAN fence makes its bridge with driver options and moves earners by force.
        (
            "/request_body/network",
            json!({"allow_driver_options": true, "allow_disconnect_force": true}),
        ),
        // A volume with driver options could point at a host folder.
        (
            "/request_body/volume",
            json!({"allow_custom_drivers": false, "allow_driver_opts": false}),
        ),
        (
            "/ownership",
            json!({"owner": "worker", "label_key": "cashpilot.deployed-by",
                "allow_unowned_images": true, "allow_cross_owner_namespace_sharing": false}),
        ),
        // The worker reads these fields back.
        ("/response/redact_container_env", json!(false)),
        ("/response/redact_mount_paths", json!(false)),
        ("/response/redact_network_topology", json!(false)),
    ] {
        let got = policy.pointer(pointer);
        if got != Some(&wanted) {
            found.push(format!("{pointer} is {got:?}"));
        }
    }

    let create = &policy["request_body"]["container_create"];
    for switch in [
        "allow_all_capabilities",
        "allow_all_devices",
        "allow_device_requests",
    ] {
        if create.get(switch).is_some() {
            found.push(format!("{switch} replaces a list"));
        }
    }
    let caps = texts(&create["allowed_capabilities"]);
    let devices = texts(&create["allowed_devices"]);
    for service in catalogue {
        let (slug, docker) = (&service["slug"], &service["docker"]);
        if docker["network_mode"] == "host" {
            found.push(format!("{slug} shares the host's network"));
        }
        for cap in texts(&docker["cap_add"]) {
            if !caps.contains(&cap.to_uppercase().trim_start_matches("CAP_")) {
                found.push(format!("{slug} needs {cap}"));
            }
        }
        for device in texts(&docker["devices"]) {
            if !devices.contains(&device.split(':').next().unwrap()) {
                found.push(format!("{slug} needs {device}"));
            }
        }
    }
    for needed in ["/dev/dri/renderD128", "/dev/dri/renderD135", "/dev/kfd"] {
        if !devices.contains(&needed) {
            found.push(format!("a GPU grant needs {needed}"));
        }
    }
    for device in &devices {
        // A folder would open every node in it, and a card node the display.
        if ["/dev", "/dev/dri"].contains(&device.trim_end_matches('/'))
            || device.starts_with("/dev/dri/card")
        {
            found.push(format!("{device} is open"));
        }
    }

    let commands = policy["request_body"]["exec"]["allowed_commands"]
        .as_array()
        .unwrap();
    for argv in catalog_commands().unwrap() {
        if !commands.contains(&json!(argv)) {
            found.push(format!("{argv:?} is refused"));
        }
    }
    for argv in commands {
        let argv = texts(argv);
        if argv[0] == "sh" && argv.len() < 3 {
            found.push("a bare shell is open".into());
        }
    }

    for (method, path) in [
        ("POST", "/swarm/init"),
        ("POST", "/plugins/pull"),
        ("POST", "/build"),
        ("POST", "/containers/abc/update"),
        ("POST", "/containers/abc/attach"),
        ("POST", "/containers/abc/kill"),
        ("POST", "/commit"),
        ("GET", "/containers/abc/export"),
        ("GET", "/events"),
        ("POST", "/images/load"),
        ("POST", "/session"),
        ("DELETE", "/images/abc"),
    ] {
        if allowed(policy, method, path) {
            found.push(format!("{method} {path} is open"));
        }
    }
    // What a deploy and the LAN fence need.
    for (method, path) in [
        ("POST", "/containers/create"),
        ("POST", "/containers/abc/start"),
        ("DELETE", "/containers/abc"),
        ("GET", "/images/drumsergio/cashpilot-worker/json"),
        ("POST", "/networks/create"),
        ("POST", "/networks/abc/connect"),
        ("POST", "/networks/abc/disconnect"),
        ("DELETE", "/networks/abc"),
        ("POST", "/volumes/create"),
    ] {
        if !allowed(policy, method, path) {
            found.push(format!("{method} {path} is refused"));
        }
    }
    let last = policy["rules"].as_array().unwrap().last().unwrap();
    if last["match"] != json!({"method": "*", "path": "/**"}) || last["action"] != "deny" {
        found.push("the last rule does not refuse the rest".into());
    }
    found
}

#[test]
fn the_policy_allows_what_the_catalogue_needs_and_nothing_wider() {
    assert_eq!(problems(&shipped(), &catalogue()), Vec::<String>::new());
}

/// Each of these must be seen, or the test above could not fail.
#[test]
fn every_wider_or_narrower_policy_is_noticed() {
    let catalogue = catalogue();
    let create = "/request_body/container_create";
    for (at, key, value) in [
        (create, "allow_privileged", json!(true)),
        (create, "require_no_new_privileges", json!(false)),
        (create, "allow_host_pid", json!(true)),
        (create, "allow_host_cgroupns", json!(true)),
        (create, "allowed_capabilities", json!(["NET_RAW"])),
        (create, "allowed_devices", json!(["/dev/net/tun"])),
        (create, "allowed_devices", json!([])),
        (create, "allow_all_devices", json!(true)),
        (create, "allow_device_requests", json!(true)),
        (create, "allowed_device_requests", json!([])),
        (create, "allowed_runtimes", json!(["runc", "crun"])),
        (create, "allowed_bind_mounts", json!(["/"])),
        (create, "allowed_seccomp_profiles", json!(null)),
        (create, "allowed_seccomp_profiles", json!([])),
        (
            "/request_body/container_archive",
            "allowed_paths",
            json!(["/"]),
        ),
        ("/request_body/exec", "allowed_commands", json!([])),
        ("/request_body/exec", "allowed_env_vars", json!(["PATH"])),
        (
            "/request_body/network",
            "allow_driver_options",
            json!(false),
        ),
        ("/request_body/network", "allow_custom_drivers", json!(true)),
        ("/request_body/volume", "allow_driver_opts", json!(true)),
        ("/response", "redact_container_env", json!(true)),
        ("/ownership", "owner", json!("ui")),
        ("/ownership", "label_key", json!("cashpilot.managed")),
        ("/ownership", "allow_unowned_images", json!(false)),
        (
            "/ownership",
            "allow_cross_owner_namespace_sharing",
            json!(true),
        ),
        ("", "ownership", json!({})),
        (
            "",
            "rules",
            json!([{"match": {"method": "*", "path": "/**"}, "action": "deny"}]),
        ),
        (
            "",
            "rules",
            json!([{"match": {"method": "*", "path": "/**"}, "action": "allow"}]),
        ),
    ] {
        let mut changed = shipped();
        changed.pointer_mut(at).unwrap()[key] = value.clone();
        assert!(
            !problems(&changed, &catalogue).is_empty(),
            "{at}/{key} = {value}"
        );
    }
    for (list, extra) in [
        (
            "/request_body/container_create/allowed_devices",
            json!("/dev/dri"),
        ),
        (
            "/request_body/container_create/allowed_devices",
            json!("/dev/dri/card0"),
        ),
        (
            "/request_body/container_create/allowed_device_requests",
            json!({"driver": "amd", "allowed_capabilities": [["gpu"]]}),
        ),
        (
            "/request_body/container_create/allowed_seccomp_profiles",
            json!("unconfined"),
        ),
        ("/request_body/exec/allowed_commands", json!(["sh"])),
        (
            "/rules",
            json!({"match": {"method": "GET", "path": "/_ping"}, "action": "allow"}),
        ),
    ] {
        let mut changed = shipped();
        let list_now = changed.pointer_mut(list).unwrap().as_array_mut().unwrap();
        list_now.push(extra.clone());
        assert!(
            !problems(&changed, &catalogue).is_empty(),
            "{list} + {extra}"
        );
    }
    for path in ["/swarm/**", "/containers/*/update"] {
        let mut changed = shipped();
        let rule = json!({"match": {"method": "POST", "path": path}, "action": "allow"});
        changed["rules"].as_array_mut().unwrap().insert(0, rule);
        assert!(!problems(&changed, &catalogue).is_empty(), "{path}");
    }
}

/// A new reader in the catalogue must reach the list of commands.
#[test]
fn a_service_that_asks_for_more_than_the_policy_gives_is_noticed() {
    for docker in [
        json!({"cap_add": ["SYS_ADMIN"]}),
        json!({"devices": ["/dev/sda:/dev/sda"]}),
        json!({"network_mode": "host"}),
    ] {
        let service = json!({"slug": "new", "docker": docker});
        assert_eq!(
            problems(&shipped(), std::slice::from_ref(&service)).len(),
            1,
            "{service}"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("new.yml"),
        "slug: new\ncollector: {node_read: {command: [cat, /x]}}\n",
    )
    .unwrap();
    let read = cashpilot_socket_policy::catalog_commands_from_dir(dir.path()).unwrap();
    assert!(read.contains(&vec!["cat".to_owned(), "/x".to_owned()]));
}
