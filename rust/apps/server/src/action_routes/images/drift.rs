//! An automatic deploy must rebuild what the worker last described. In
//! particular, missing state mounts and an old command are reasons to skip.
use super::*;
use std::collections::BTreeSet;
fn short(s: &str) -> &str {
    [
        "docker.io/library/",
        "index.docker.io/library/",
        "registry-1.docker.io/library/",
        "docker.io/",
        "index.docker.io/",
        "registry-1.docker.io/",
        "library/",
    ]
    .into_iter()
    .find_map(|prefix| s.strip_prefix(prefix))
    .unwrap_or(s)
}
fn set(v: &Value) -> BTreeSet<String> {
    rows(v)
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}
fn missing(want: &BTreeSet<String>, have: &BTreeSet<String>) -> String {
    want.difference(have)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ")
}
fn mounts(d: &Value, r: &Value) -> BTreeSet<String> {
    rows(&d["volumes"])
        .iter()
        .filter_map(|v| text(v).split(':').nth(1))
        .chain(
            r["volumes"]
                .as_object()
                .into_iter()
                .flat_map(|o| o.values())
                .filter_map(|v| v["bind"].as_str()),
        )
        .map(|s| s.trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}
fn env_default<'a>(d: &'a Value, key: &str) -> &'a str {
    rows(&d["env"])
        .iter()
        .find(|v| v["key"] == key)
        .map_or("", |v| text(&v["default"]))
}

// The worker selects render nodes on this host. Device requests are used
// only for NVIDIA. ROCm also needs its compute interface.
fn gpu_drift(
    d: &Value,
    shape: &Value,
    current: &BTreeSet<String>,
    allowed: &mut BTreeSet<String>,
) -> Vec<String> {
    let grant = &d["gpu"];
    let valid_count = grant.get("count").is_none_or(|v| v == 1 || v == "all");
    let nvidia = valid_count && grant["vendor"] == "nvidia";
    let mut found = vec![];
    if let Some(requests) = shape.get("gpu") {
        let mut extra = set(requests);
        let missing = nvidia && !extra.remove("nvidia");
        if !extra.is_empty() {
            let names = extra.into_iter().collect::<Vec<_>>().join(", ");
            found.push(format!(
                "still has GPU access ({names} device request), which the catalog no longer grants"
            ));
        }
        if missing {
            found.push("missing GPU, which the catalog now passes in".into());
        }
    }
    if valid_count && matches!(grant["vendor"].as_str(), Some("amd" | "intel")) {
        let nodes: BTreeSet<_> = (128..=135)
            .map(|n| format!("/dev/dri/renderD{n}"))
            .collect();
        let rocm = grant["rocm"] == true;
        if nodes.is_disjoint(current) {
            found.push("missing GPU, which the catalog now passes in".into());
        } else if rocm && !current.contains("/dev/kfd") {
            found.push("missing device /dev/kfd, which the catalog now passes in".into());
        }
        allowed.extend(nodes);
        if rocm {
            allowed.insert("/dev/kfd".into());
        }
    }
    found
}
fn differences(d: &Value, r: &Value, shape: &Value, wanted: &str) -> Vec<String> {
    let mut out = vec![];
    let caps: BTreeSet<_> = caps_of(d).into_iter().collect();
    let have: BTreeSet<_> = caps_of(shape).into_iter().collect();
    let absent = missing(&caps, &have);
    if !absent.is_empty() {
        out.push(format!(
            "missing {absent}, which the catalog now grants; the container was made without {}",
            if absent.contains(',') { "them" } else { "it" }
        ))
    }
    let extra = missing(&have, &caps);
    if !extra.is_empty() {
        out.push(format!(
            "still has {extra}, which the catalog no longer grants"
        ))
    }
    let mut devices: BTreeSet<_> = rows(&d["devices"])
        .iter()
        .map(|v| {
            let v = text(v);
            v.split(':')
                .nth(1)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| v.split(':').next().unwrap_or_default())
                .trim_end_matches('/')
                .to_owned()
        })
        .collect();
    devices.remove("");
    if d["serial_devices"] == true {
        let dev = r["env"]
            .get("SERIAL_DEVICE")
            .map_or_else(|| env_default(d, "SERIAL_DEVICE"), text)
            .trim();
        if Regex::new(r"^/dev/tty(?:USB|ACM)[0-9]$")
            .unwrap()
            .is_match(dev)
        {
            devices.insert(dev.into());
        }
    }
    let current = set(&shape["devices"]);
    let absent = missing(&devices, &current);
    if !absent.is_empty() {
        out.push(format!(
            "missing device {absent}, which the catalog now passes in"
        ))
    }
    let gpu = gpu_drift(d, shape, &current, &mut devices);
    let extra = missing(&current, &devices);
    if !extra.is_empty() {
        out.push(format!(
            "still has device {extra}, which the catalog no longer passes in"
        ))
    }
    out.extend(gpu);
    if shape["privileged"] == true && d["privileged"] != true {
        out.push("runs privileged, which CashPilotClub no longer allows".into())
    }
    if !rows(&d["entrypoint"]).is_empty() && shape["entrypoint"] != d["entrypoint"] {
        out.push("starts with a different entrypoint than the catalog declares".into())
    }
    let gated = d["fence_gated"] == true;
    let host = if gated {
        &d["network_mode"]
    } else {
        r.get("network_mode").unwrap_or(&d["network_mode"])
    } == "host";
    if host != (shape["network_mode"] == "host") {
        let mut why = if host {
            "uses its own network, but should share the host's"
        } else {
            "shares the host's network"
        }
        .to_owned();
        if !host && gated {
            why.push_str(if have.contains("NET_ADMIN") {
                ", where its NET_ADMIN reaches the host's firewall"
            } else {
                ", where the LAN fence does not cover it"
            })
        }
        out.push(why);
    } else if !host {
        let mut ports: BTreeSet<_> =
            if !gated && let Some(ports) = r["ports"].as_object().filter(|v| !v.is_empty()) {
                ports.keys().cloned().collect()
            } else {
                rows(&d["ports"])
                    .iter()
                    .filter_map(|v| parse_port_mapping(text(v)).ok().map(|p| p.0))
                    .collect()
            };
        if gated && let Some(port) = d["ui_port"]["port"].as_u64() {
            ports.insert(format!("{port}/tcp"));
        }
        if gated
            && let Some(key) = d["udp_port_range"]["env"].as_str()
            && let Some((start, end)) = r["env"][key]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| env_default(d, key))
                .trim()
                .split_once(':')
            && let (Ok(start), Ok(end)) = (start.parse::<u16>(), end.parse::<u16>())
            && start > 0
            && start <= end
            && u64::from(end - start)
                < d["udp_port_range"]["max_ports"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .unwrap_or(300)
        {
            ports.extend((start..=end).map(|p| format!("{p}/udp")));
        }
        let absent = missing(&ports, &set(&shape["ports"]));
        if !absent.is_empty() {
            out.push(format!("does not publish port {absent}"))
        }
    }
    if gated && !shape["restart_policy"].is_null() && shape["restart_policy"] != "no" {
        out.push(format!("Docker starts it on its own (restart policy {}), before the worker has confirmed the LAN fence",text(&shape["restart_policy"])));
    }
    let absent = missing(&mounts(d, r), &set(&shape["mounts"]));
    if !absent.is_empty() {
        out.push(format!(
            "has no mount at {absent}, which the catalog now declares"
        ))
    }
    let template = text(&d["command"]);
    let mut keys = BTreeSet::new();
    let mut env = json!({});
    for var in rows(&d["env"]) {
        let key = text(&var["key"]);
        env[key] = var["default"].clone();
        if !key.is_empty()
            && !template.contains(&format!("${{{key}}}"))
            && var["seed_file"].is_null()
            && (var["required"] == true || !text(&var["default"]).is_empty())
        {
            keys.insert(key.into());
        }
    }
    let absent = missing(&keys, &set(&shape["env_keys"]));
    if !absent.is_empty() {
        out.push(format!(
            "has no {absent} setting, which the catalog now sets"
        ))
    }
    if let Some(cmd) = r.get("command") {
        if let Some(values) = r["env"].as_object() {
            env.as_object_mut().unwrap().extend(values.clone());
        }
        if let Some(expected) = copies::spec::command(template, &env)
            && !merge::same_docker_command(Some(text(cmd)), Some(&expected))
        {
            out.push("runs an older command; the catalog has changed it since".into())
        }
    }
    let image = text(&shape["image"]);
    if gated && !image.is_empty() && image != wanted {
        out.push(format!("runs {image}; the catalog pins {wanted}"))
    } else if wanted.starts_with("drumsergio/cashpilot-")
        && let Some((repo, tag)) = wanted.split('@').next().and_then(|s| s.rsplit_once(':'))
        && let Some((old, old_tag)) = image.split('@').next().and_then(|s| s.rsplit_once(':'))
        && repo == old
        && tag != old_tag
    {
        out.push(format!("runs {old}:{old_tag}; the catalog now pins {tag}"))
    }
    out
}

pub(super) fn blocker(
    state: &ActionState,
    wid: i64,
    slug: &str,
    answer: &Value,
) -> Result<Option<String>, ApiError> {
    let why = |s: &str| Ok(Some(s.to_owned()));
    let store = &state.store;
    let svc = if let Some(svc) = load_catalog().get(slug) {
        svc.data().clone()
    } else if let Some(svc) = deployment::try_custom(store, slug, true, true)? {
        svc
    } else {
        return why("it is no longer in the catalog");
    };
    if is_undeployable(svc["status"].as_str()) {
        return why("the catalog no longer deploys it");
    }
    let Some(r) = copies::record(state, wid, slug, &svc)?.filter(|v| v != &json!({})) else {
        return why("this box has no deployment record of it, so a redeploy cannot rebuild it");
    };
    if route_of_spec(&r).is_some() {
        return why(
            "it runs through a proxy, and a copy behind a proxy is not updated by itself yet",
        );
    }
    if let Some(n) = r["instances"].as_i64().filter(|n| *n > 1) {
        return why(&format!(
            "it is deployed as {n} copies here, and only a single copy is updated by itself"
        ));
    }
    let worker = try_workers(store)
        .map_err(internal)?
        .into_iter()
        .find(|w| w.id == wid);
    let d = &svc["docker"];
    let custom = svc["custom"] == true;
    if custom {
        let hn = deployment::device_hostname(worker.as_ref(), wid);
        let legacy_hn = deployment::raw_hostname_prefix();
        if rows(&d["env"]).len() != r["env"].as_object().map_or(0, Map::len)
            || rows(&d["env"]).iter().any(|v| {
                let recorded_val = &r["env"][text(&v["key"])];
                match v["default"].as_str() {
                    Some(s) if s.contains("{hostname}") => {
                        let own = json!(s.replace("{hostname}", &hn));
                        let old = json!(s.replace("{hostname}", &legacy_hn));
                        let keep_legacy = v["secret"] != true
                            && (recorded_val == &old || recorded_val == &v["default"]);
                        recorded_val != &own && !keep_legacy
                    }
                    _ => v["default"] != *recorded_val,
                }
            })
        {
            return why("a saved setting of it was not deployed yet; redeploy it to apply it");
        }
        if !text(&r["hostname"]).is_empty() {
            return why("it was deployed with its own hostname, and a redeploy would not keep it");
        }
        if text(&r["command"]).trim().is_empty() && !text(&d["command"]).trim().is_empty() {
            return why("a saved command of it was not deployed yet; redeploy it to apply it");
        }
    }
    let arch = worker
        .as_ref()
        .and_then(WorkerRecord::arch)
        .unwrap_or_default();
    let wanted = if !custom && !text(&r["custom_image"]).is_empty() {
        text(&r["custom_image"])
    } else {
        d["image_by_arch"][arch]
            .as_str()
            .unwrap_or_else(|| text(&d["image"]))
    };
    let running = text(&answer["ref"]);
    if short(running) != short(wanted) {
        return why(&format!(
            "it runs {running}, and a redeploy would run {wanted}"
        ));
    }
    let entries: Value = worker
        .and_then(|w| serde_json::from_str(&w.containers_raw).ok())
        .unwrap_or_default();
    for copy in rows(&answer["containers"]).iter().filter(|v| v.is_object()) {
        let full = text(&copy["container_id"]);
        let Some(entry) = rows(&entries).iter().find(|r| {
            r.as_object()
                .is_some_and(|e| crate::placement::container_slug(e) == slug)
                && !text(&r["container_id"]).is_empty()
                && full.starts_with(text(&r["container_id"]))
        }) else {
            return why(
                "this box's last report does not describe the container that runs now; the next run checks it again",
            );
        };
        let shape = &entry["shape"];
        if !shape.is_object() {
            return why("this box did not report how it was created");
        }
        let found = differences(d, &r, shape, wanted);
        if !found.is_empty() {
            return why(&format!(
                "it differs from what a redeploy builds ({})",
                found.join("; ")
            ));
        }
        if custom {
            let extra = missing(&set(&shape["mounts"]), &mounts(d, &r));
            if !extra.is_empty() {
                return why(&format!(
                    "it keeps data at {extra} outside its data path, and a new container would start that folder empty"
                ));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s6b2_host_selected_devices_and_defaults() {
        let d = json!({"gpu":{"vendor":"amd","rocm":true},"serial_devices":true,
            "env":[{"key":"SERIAL_DEVICE","default":"/dev/ttyACM4"},{"key":"RANGE","default":"7200:7201"}],
            "fence_gated":true,"udp_port_range":{"env":"RANGE"}});
        let mut shape = json!({"devices":["/dev/dri/renderD130","/dev/kfd","/dev/ttyACM4"],
            "env_keys":["SERIAL_DEVICE","RANGE"],"ports":["7200/udp","7201/udp"]});
        assert!(differences(&d, &json!({}), &shape, "").is_empty());
        shape["devices"] = json!(["/dev/dri/renderD130", "/dev/ttyACM4"]);
        assert_eq!(
            differences(&d, &json!({}), &shape, ""),
            ["missing device /dev/kfd, which the catalog now passes in"]
        );
        assert_eq!(
            differences(
                &json!({"gpu":{"vendor":"nvidia"}}),
                &json!({}),
                &json!({"gpu":[]}),
                ""
            ),
            ["missing GPU, which the catalog now passes in"]
        );
    }

    #[test]
    fn drift_unparsable_changed_command_and_hash_are_reported() {
        let d_bad = json!({"command": "run \"unclosed_new"});
        let r_bad = json!({"command": "run \"unclosed_old", "env": {}});
        assert_eq!(
            differences(&d_bad, &r_bad, &json!({}), ""),
            ["runs an older command; the catalog has changed it since"]
        );
        let d_hash = json!({"command": "run --tag #1 --token ${T}", "env": [{"key": "T", "default": "abc"}]});
        let r_hash = json!({"command": "run --tag '#1' --token xyz", "env": {"T": "abc"}});
        assert_eq!(
            differences(&d_hash, &r_hash, &json!({}), ""),
            ["runs an older command; the catalog has changed it since"]
        );
    }

    /// A card the catalogue does not grant is a difference, and a grant needs its devices.
    #[test]
    fn a_gpu_that_was_granted_dropped_or_moved_is_a_difference() {
        const MISSING: &str = "missing GPU, which the catalog now passes in";
        const REQUEST: &str =
            "still has GPU access (nvidia device request), which the catalog no longer grants";
        let (none, nvidia, amd, rocm, intel_all) = (
            json!({}),
            json!({"gpu": {"vendor": "nvidia", "count": 1}}),
            json!({"gpu": {"vendor": "amd"}}),
            json!({"gpu": {"vendor": "amd", "rocm": true}}),
            json!({"gpu": {"vendor": "intel", "count": "all"}}),
        );
        for (grant, requests, devices, wanted) in [
            (&none, json!([]), json!([]), vec![]),
            (&nvidia, json!(["nvidia"]), json!([]), vec![]),
            (
                &rocm,
                json!([]),
                json!(["/dev/dri/renderD129", "/dev/kfd"]),
                vec![],
            ),
            (
                &intel_all,
                json!([]),
                json!(["/dev/dri/renderD128", "/dev/dri/renderD129"]),
                vec![],
            ),
            // An older worker sends no list of requests, so nothing is claimed about it.
            (&nvidia, Value::Null, json!([]), vec![]),
            (&none, json!(["nvidia"]), json!([]), vec![REQUEST]),
            (&amd, json!(["nvidia"]), json!([]), vec![REQUEST, MISSING]),
            (
                &none,
                json!([]),
                json!(["/dev/dri/renderD128"]),
                vec!["still has device /dev/dri/renderD128, which the catalog no longer passes in"],
            ),
            (
                &nvidia,
                json!([]),
                json!(["/dev/dri/renderD129"]),
                vec![
                    "still has device /dev/dri/renderD129, which the catalog no longer passes in",
                    MISSING,
                ],
            ),
            (
                &rocm,
                json!([]),
                json!(["/dev/dri/renderD129"]),
                vec!["missing device /dev/kfd, which the catalog now passes in"],
            ),
            (&rocm, json!([]), json!(["/dev/kfd"]), vec![MISSING]),
            (
                &amd,
                json!([]),
                json!(["/dev/dri/renderD129", "/dev/kfd"]),
                vec!["still has device /dev/kfd, which the catalog no longer passes in"],
            ),
        ] {
            let mut shape = json!({"devices": devices});
            if !requests.is_null() {
                shape["gpu"] = requests.clone();
            }
            assert_eq!(
                differences(grant, &json!({}), &shape, ""),
                wanted,
                "{grant} with {shape}"
            );
        }
    }
}
