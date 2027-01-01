use crate::{BrowserSpec, SpecError, create_body};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// One setting that is not the one the worker created the container with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drift {
    /// Docker's name for it.
    pub field: &'static str,
    /// It can open a way around the fence or out of the container.
    pub breaks_fence: bool,
}

/// `HostConfig` fields that must be empty: `null`, `""`, `[]`, `{}`, `0` or `false`.
const MUST_BE_EMPTY: [&str; 17] = [
    "Binds",
    "CapAdd",
    "CgroupParent",
    "DeviceCgroupRules",
    "DeviceRequests",
    "Devices",
    "ExtraHosts",
    "GroupAdd",
    "Links",
    "PidMode",
    "PortBindings",
    "Privileged",
    "PublishAllPorts",
    "Sysctls",
    "UTSMode",
    "UsernsMode",
    "VolumesFrom",
];

/// Compares an inspect answer with what `spec` would create. Anything in the list means:
/// create the container again and keep its volume. Docker drops a memory or process limit that the
/// host's kernel cannot apply, so such an entry can come back: do not try again and again.
pub fn drift(inspect: &Value, spec: &BrowserSpec) -> Result<Vec<Drift>, SpecError> {
    let want = create_body(spec)?;
    let want_host = &want["HostConfig"];
    let host = &inspect["HostConfig"];
    let config = &inspect["Config"];
    let mut found = Vec::new();
    let mut check = |field, breaks_fence, same: bool| {
        if !same {
            found.push(Drift {
                field,
                breaks_fence,
            });
        }
    };

    check("Image", false, config["Image"] == want["Image"]);
    check("User", true, config["User"] == want["User"]);
    check(
        "Entrypoint",
        true,
        config["Entrypoint"] == want["Entrypoint"],
    );
    check("Cmd", true, is_empty(&config["Cmd"]));
    check("Env", false, start_url_of(config) == start_url_of(&want));
    check(
        "Labels",
        false,
        want["Labels"]
            .as_object()
            .into_iter()
            .flatten()
            .all(|(key, value)| config["Labels"].get(key) == Some(value)),
    );

    check(
        "NetworkMode",
        true,
        host["NetworkMode"] == want_host["NetworkMode"],
    );
    check("Networks", true, networks_match(inspect, want_host));
    check("CapDrop", true, host["CapDrop"] == want_host["CapDrop"]);
    check(
        "SecurityOpt",
        true,
        strings(&host["SecurityOpt"]) == strings(&want_host["SecurityOpt"]),
    );
    check(
        "Mounts",
        true,
        mounts(&host["Mounts"]) == mounts(&want_host["Mounts"]) && live_mounts(inspect, want_host),
    );
    for field in MUST_BE_EMPTY {
        check(field, true, is_empty(&host[field]));
    }
    check(
        "Ports",
        true,
        inspect["NetworkSettings"]["Ports"]
            .as_object()
            .is_none_or(|ports| ports.values().all(is_empty)),
    );
    check("IpcMode", true, host["IpcMode"] == want_host["IpcMode"]);
    check(
        "CgroupnsMode",
        true,
        is_empty(&host["CgroupnsMode"]) || host["CgroupnsMode"] == "private",
    );
    // `systempaths=unconfined` shows only as empty lists here.
    check(
        "MaskedPaths",
        true,
        !is_empty(&host["MaskedPaths"]) && !is_empty(&host["ReadonlyPaths"]),
    );
    // With a root it can write to, a page that broke out of Chrome could leave a program there.
    for field in ["ReadonlyRootfs", "Tmpfs"] {
        check(field, true, host[field] == want_host[field]);
    }
    for field in ["PidsLimit", "ShmSize", "Memory", "MemorySwap"] {
        check(field, false, host[field] == want_host[field]);
    }
    check(
        "Dns",
        true,
        strings(&host["Dns"]) == strings(&want_host["Dns"]),
    );
    check(
        "RestartPolicy",
        false,
        matches!(host["RestartPolicy"]["Name"].as_str(), Some("" | "no")),
    );
    Ok(found)
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::Bool(true) => false,
        Value::Number(n) => n.as_i64() == Some(0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

/// The items in a fixed order. A repeated or odd item still counts.
fn strings(value: &Value) -> Vec<String> {
    let mut items: Vec<String> = value
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            item.as_str()
                .map_or_else(|| item.to_string(), str::to_owned)
        })
        .collect();
    items.sort();
    items
}

fn start_url_of(config: &Value) -> Vec<String> {
    let mut env = strings(&config["Env"]);
    env.retain(|item| item.starts_with("START_URL="));
    env
}

fn mounts(value: &Value) -> BTreeSet<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|mount| {
            // Sorted here: the worker's build of serde_json keeps the order Docker wrote.
            let mount: BTreeMap<_, _> = mount
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, value)| !is_empty(value))
                .collect();
            json!(mount).to_string()
        })
        .collect()
}

/// What is really mounted: the two volumes and nothing else. This also catches a volume the
/// image declares.
fn live_mounts(inspect: &Value, want_host: &Value) -> bool {
    let live = |mount: &Value| {
        let kind = mount["Type"].as_str().unwrap_or_default().to_owned();
        let target = mount["Destination"].as_str().unwrap_or_default().to_owned();
        (kind, target)
    };
    let wanted: BTreeSet<_> = want_host["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|mount| live(&json!({"Type": mount["Type"], "Destination": mount["Target"]})))
        .collect();
    let mounted = inspect["Mounts"].as_array().cloned().unwrap_or_default();
    let profile = want_host["Mounts"][0].clone();
    mounted.iter().map(live).collect::<BTreeSet<_>>() == wanted
        && mounted.iter().any(|mount| {
            mount["Destination"] == profile["Target"] && mount["Name"] == profile["Source"]
        })
}

/// A container can be connected to a second network after it was created.
fn networks_match(inspect: &Value, want_host: &Value) -> bool {
    let names: Vec<&str> = inspect["NetworkSettings"]["Networks"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, _)| name.as_str())
        .collect();
    match want_host["NetworkMode"].as_str() {
        Some(mode) if mode.starts_with("container:") => names.is_empty(),
        Some(mode) => names == [mode],
        None => false,
    }
}
