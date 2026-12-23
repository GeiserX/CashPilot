//! Merge a recorded deployment spec into a fresh catalog spec on redeploy
//! (`app/main.py:5855-5884`, `7948-8100`).
use super::*;
use serde_json::Map;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn volume_env_keys_by_target(docker_conf: &Value) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for mapping in rows(&docker_conf["volumes"]) {
        let raw = text(mapping);
        let mut parts = raw.split(":");
        let (Some(host_part), Some(target)) = (parts.next(), parts.next()) else {
            continue;
        };
        let entry = out.entry(target.to_owned()).or_default();
        for cap in var_placeholder_re().captures_iter(host_part) {
            if let Some(m) = cap.get(1) {
                entry.insert(m.as_str().to_owned());
            }
        }
    }
    out
}

pub(crate) fn per_copy_volumes(docker_conf: &Value, copy: i64) -> Value {
    let mut mounts = Map::new();
    for mapping in rows(&docker_conf["volumes"]) {
        let mut parts = text(mapping).split(":");
        if let (Some(src), Some(dest)) = (parts.next(), parts.next()) {
            let host = if copy <= 1 {
                src.to_owned()
            } else {
                format!("{src}-{copy}")
            };
            mounts.insert(
                host,
                json!({"bind": dest, "mode": parts.next().unwrap_or("rw")}),
            );
        }
    }
    Value::Object(mounts)
}

pub(crate) fn merge_recorded_spec(
    catalog_spec: &Value,
    recorded: &Value,
    user_env: &BTreeMap<String, String>,
    volume_env_keys_by_target: &BTreeMap<String, BTreeSet<String>>,
) -> (Value, Vec<String>) {
    let mut merged = catalog_spec.clone();
    let Some(merged_obj) = merged.as_object_mut() else {
        return (merged, Vec::new());
    };
    let Some(rec_obj) = recorded.as_object() else {
        return (merged, Vec::new());
    };
    let mut divergence = Vec::new();

    // Ports define the container identity on the network. Reproduce them.
    if let Some(stored_ports) = rec_obj.get("ports")
        && is_truthy_json(stored_ports)
    {
        if Some(stored_ports) != catalog_spec.get("ports") {
            divergence.push(
                "ports: keeping the ports this service was deployed with; the catalog now declares different ports"
                    .to_owned(),
            );
        }
        merged_obj.insert("ports".into(), stored_ports.clone());
    }

    // Mounts are decided per mount.
    if let Some(stored_volumes) = rec_obj.get("volumes").and_then(Value::as_object)
        && !stored_volumes.is_empty()
    {
        let catalog_volumes = catalog_spec.get("volumes").and_then(Value::as_object);
        let mut catalog_by_target: BTreeMap<String, (String, Value)> = BTreeMap::new();
        if let Some(cv) = catalog_volumes {
            for (host, spec) in cv {
                if let Some(bind) = spec.get("bind").and_then(Value::as_str) {
                    catalog_by_target.insert(bind.to_owned(), (host.clone(), spec.clone()));
                }
            }
        }
        let mut recorded_targets: BTreeSet<String> = BTreeSet::new();
        for spec in stored_volumes.values() {
            if let Some(bind) = spec.get("bind").and_then(Value::as_str) {
                recorded_targets.insert(bind.to_owned());
            }
        }

        let mut merged_volumes = Map::new();
        let mut moved: Vec<String> = Vec::new();
        let mut kept = false;

        for (host, spec) in stored_volumes {
            let target = spec.get("bind").and_then(Value::as_str).unwrap_or("");
            let relocated = volume_env_keys_by_target
                .get(target)
                .is_some_and(|keys| keys.iter().any(|k| user_env.contains_key(k)));
            if relocated {
                if let Some((new_host, new_spec)) = catalog_by_target.get(target) {
                    merged_volumes.insert(new_host.clone(), new_spec.clone());
                } else {
                    merged_volumes.insert(host.clone(), spec.clone());
                }
                moved.push(target.to_owned());
            } else {
                merged_volumes.insert(host.clone(), spec.clone());
                if let Some((cat_host, cat_spec)) = catalog_by_target.get(target)
                    && (cat_host != host || cat_spec != spec)
                {
                    kept = true;
                }
            }
        }

        // Mounts the catalog has added since this service was deployed.
        if let Some(cv) = catalog_volumes {
            for (host, spec) in cv {
                let target = spec.get("bind").and_then(Value::as_str).unwrap_or("");
                if !recorded_targets.contains(target) {
                    merged_volumes.insert(host.clone(), spec.clone());
                }
            }
        }

        if !moved.is_empty() {
            moved.sort();
            divergence.push(format!(
                "mounts: using the paths you supplied this deploy for {}",
                moved.join(", ")
            ));
        }
        if kept {
            divergence.push(
                "mounts: keeping the mounts this service was deployed with; the catalog now declares different mounts"
                    .to_owned(),
            );
        }
        merged_obj.insert("volumes".into(), Value::Object(merged_volumes));
    }

    // network_mode: preserve any explicit recorded value (including ""), matching 3.x.
    let rec_net = rec_obj.get("network_mode");
    let cat_net = catalog_spec.get("network_mode").unwrap_or(&Value::Null);
    if let Some(rn) = rec_net
        && rn != cat_net
    {
        divergence.push("network_mode: keeping the deployed value".to_owned());
        merged_obj.insert("network_mode".into(), rn.clone());
    }

    // cap_add: catalog wins, record divergence if different.
    if rec_obj.contains_key("cap_add") {
        let rec_caps = upper_caps(rec_obj.get("cap_add"));
        let cat_caps = upper_caps(catalog_spec.get("cap_add"));
        if rec_caps != cat_caps {
            divergence.push(
                "cap_add: using the capabilities the catalog declares now, not the ones it was deployed with"
                    .to_owned(),
            );
        }
    }

    // resources: catalog wins for overlapping keys; record-only keys kept.
    if let Some(stored_res) = rec_obj.get("resources").and_then(Value::as_object) {
        let catalog_res = catalog_spec.get("resources").and_then(Value::as_object);
        let mut merged_res = stored_res.clone();
        if let Some(cr) = catalog_res {
            for (k, v) in cr {
                merged_res.insert(k.clone(), v.clone());
            }
        }
        let changed = stored_res.iter().any(|(k, v)| {
            catalog_res
                .and_then(|cr| cr.get(k))
                .is_some_and(|cv| cv != v)
        });
        let kept_only = stored_res
            .keys()
            .any(|k| catalog_res.is_none_or(|cr| !cr.contains_key(k)));
        if changed {
            divergence.push(
                "resources: using the limits the catalog declares now, not the ones it was deployed with"
                    .to_owned(),
            );
        }
        if kept_only {
            divergence.push("resources: keeping a limit the catalog no longer declares".to_owned());
        }
        if !merged_res.is_empty() {
            merged_obj.insert("resources".into(), Value::Object(merged_res));
        }
    }

    // hostname: keep recorded hostname when operator left it blank.
    if let Some(stored_host) = rec_obj.get("hostname").filter(|v| is_truthy_json(v))
        && !catalog_spec.get("hostname").is_some_and(is_truthy_json)
        && Some(stored_host) != catalog_spec.get("hostname")
    {
        divergence.push("hostname: keeping the hostname this service was deployed with".to_owned());
        merged_obj.insert("hostname".into(), stored_host.clone());
    }

    // env: catalog defaults + recorded env + user overrides.
    if let Some(stored_env) = rec_obj.get("env").and_then(Value::as_object) {
        let mut env_out = catalog_spec
            .get("env")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (k, v) in stored_env {
            if !user_env.contains_key(k) {
                env_out.insert(k.clone(), v.clone());
            }
        }
        merged_obj.insert("env".into(), Value::Object(env_out));
    }

    (merged, divergence)
}

fn is_truthy_json(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn upper_caps(v: Option<&Value>) -> BTreeSet<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|item| match item {
                    Value::String(s) => s.to_uppercase(),
                    other => other.to_string().to_uppercase(),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn shlex_quote(raw: &str) -> String {
    if raw.is_empty() {
        "''".to_owned()
    } else if raw.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
            )
    }) {
        raw.to_owned()
    } else {
        format!("'{}'", raw.replace('\'', "'\"'\"'"))
    }
}

fn shlex_split_basic(template: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\'
                    && let Some(&next) = chars.peek()
                    && matches!(next, '"' | '\\' | '$' | '`')
                {
                    cur.push(chars.next().unwrap_or(c));
                } else {
                    cur.push(c);
                }
            }
            None => {
                if c.is_whitespace() {
                    if in_token {
                        tokens.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                } else if c == '\'' || c == '"' {
                    quote = Some(c);
                    in_token = true;
                } else if c == '\\' {
                    in_token = true;
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                } else {
                    in_token = true;
                    cur.push(c);
                }
            }
            _ => {}
        }
    }
    if in_token {
        tokens.push(cur);
    }
    tokens
}

/// Port of `app/orchestrator.py:filled_catalog_command` (`orchestrator.py:4000-4012`).
pub(crate) fn same_docker_command(a: Option<&str>, b: Option<&str>) -> bool {
    let a = a.unwrap_or("");
    let b = b.unwrap_or("");
    match (
        cashpilot_deployment_api::drift::shlex_split(a),
        cashpilot_deployment_api::drift::shlex_split(b),
    ) {
        (Ok(la), Ok(lb)) => la == lb,
        _ => a == b,
    }
}

pub(crate) fn filled_catalog_command(template: &str, env: &BTreeMap<String, String>) -> String {
    if !template.contains("${") {
        return template.to_owned();
    }
    shlex_split_basic(template)
        .into_iter()
        .map(|tok| {
            let filled = var_placeholder_re()
                .replace_all(&tok, |caps: &regex::Captures<'_>| {
                    env.get(&caps[1])
                        .cloned()
                        .unwrap_or_else(|| caps[0].to_owned())
                })
                .into_owned();
            shlex_quote(&filled)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn apply_recorded(
    spec: &Value,
    recorded: &Value,
    data: &Value,
    docker_conf: &Value,
    body_env: &HashMap<String, String>,
    catalog_env: &BTreeMap<String, String>,
) -> (Value, Vec<String>) {
    let is_mining = data.get("mining").is_some_and(Value::is_object);
    let mut catalog_defaults: BTreeMap<String, String> = BTreeMap::new();
    let mut miner_defaults: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for var in rows(&docker_conf["env"]) {
        if let Some(k) = var.get("key").and_then(Value::as_str) {
            let def = var
                .get("default")
                .map(|v| match v {
                    Value::String(s) => s.trim().to_owned(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            if is_mining
                && var.get("default").is_some_and(is_truthy_json)
                && !def.contains("{hostname}")
                && !(var.get("secret").is_some_and(is_truthy_json)
                    || var.get("identifier").is_some_and(is_truthy_json)
                    || var.get("per_device").is_some_and(is_truthy_json))
            {
                miner_defaults.insert(k.to_owned());
            }
            catalog_defaults.insert(k.to_owned(), def);
        }
    }
    let typed_env: BTreeMap<String, String> = body_env
        .iter()
        .filter_map(|(k, v)| {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return None;
            }
            let default_val = catalog_defaults.get(k).map(String::as_str).unwrap_or("");
            (miner_defaults.contains(k) || trimmed != default_val)
                .then(|| (k.clone(), trimmed.to_owned()))
        })
        .collect();
    let keys_by_target = volume_env_keys_by_target(docker_conf);
    let mut merge_from = recorded.clone();
    if volume_per_copy(data)
        && let Some(obj) = merge_from.as_object_mut()
    {
        obj.insert("volumes".into(), per_copy_volumes(docker_conf, 1));
    }
    let (mut merged, divergence) =
        merge_recorded_spec(spec, &merge_from, &typed_env, &keys_by_target);

    for var in rows(&docker_conf["env"]) {
        if let Some(key) = var.get("key").and_then(Value::as_str)
            && var.get("port_range").is_some_and(is_truthy_json)
            && var.get("default").is_some_and(is_truthy_json)
        {
            let cur = merged["env"][key].as_str().unwrap_or("").trim();
            if cur.is_empty()
                && let Some(def_val) = catalog_env.get(key)
                && let Some(env_obj) = merged.get_mut("env").and_then(Value::as_object_mut)
            {
                env_obj.insert(key.to_owned(), Value::String(def_val.clone()));
            }
        }
    }

    let mut devices = rows(&docker_conf["devices"]).to_vec();
    if docker_conf["serial_devices"] == true
        && let Some(dev) = merged["env"]["SERIAL_DEVICE"]
            .as_str()
            .filter(|s| !s.is_empty())
    {
        devices.push(json!(format!("{dev}:{dev}:rw")));
    }
    merged["devices"] = if devices.is_empty() {
        Value::Null
    } else {
        Value::Array(devices)
    };

    if let Some(cmd_tpl) = docker_conf
        .get("command")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let rebuilt = var_placeholder_re()
            .replace_all(cmd_tpl, |caps: &regex::Captures<'_>| {
                merged["env"][&caps[1]]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| caps[0].to_owned())
            })
            .into_owned();
        merged["command"] = Value::String(rebuilt);
    }

    (merged, divergence)
}

fn derive_copy_device_id(original: &str, seed: &str) -> Option<String> {
    use shake::{ExtendableOutput, Shake256, Update, XofReader};
    let lower = original.bytes().any(|b| b.is_ascii_lowercase());
    let upper = original.bytes().any(|b| b.is_ascii_uppercase());
    if original.is_empty() || (lower && upper) || !original.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut hasher = Shake256::default();
    hasher.update(format!("{original}-{seed}").as_bytes());
    let mut bytes = vec![0u8; original.len().div_ceil(2)];
    hasher.finalize_xof().read(&mut bytes);
    let mut name = if upper {
        hex::encode_upper(bytes)
    } else {
        hex::encode(bytes)
    };
    name.truncate(original.len());
    Some(name)
}

/// Port of `app/main.py:_instance_spec` (`main.py:5543-5573`).
pub(crate) fn instance_spec(spec: &Value, instance: i64, docker_conf: &Value) -> Value {
    let mut copy = spec.clone();
    let named: BTreeSet<String> = rows(&docker_conf["env"])
        .iter()
        .filter(|var| text(&var["default"]).contains("{hostname}"))
        .filter_map(|var| var["key"].as_str().map(str::to_owned))
        .collect();
    let per_device: BTreeSet<String> = rows(&docker_conf["env"])
        .iter()
        .filter(|var| var["per_device"] == true)
        .filter_map(|var| var["key"].as_str().map(str::to_owned))
        .collect();
    let seed = instance.to_string();
    let mut env_out = Map::new();
    let mut renames: Vec<(String, String)> = Vec::new();
    if let Some(env_obj) = spec.get("env").and_then(Value::as_object) {
        for (k, v) in env_obj {
            let val = v.as_str().unwrap_or("");
            let next = if named.contains(k) && !val.is_empty() {
                format!("{val}-{instance}")
            } else {
                val.to_owned()
            };
            if per_device.contains(k)
                && !next.is_empty()
                && let Some(derived) = derive_copy_device_id(&next, &seed)
            {
                renames.push((next.clone(), derived.clone()));
                env_out.insert(k.clone(), Value::String(derived));
            } else {
                env_out.insert(k.clone(), Value::String(next));
            }
        }
    }
    if !renames.is_empty() {
        for val in env_out.values_mut() {
            if let Some(s) = val.as_str() {
                let mut replaced = s.to_owned();
                for (old, new) in &renames {
                    replaced = replaced.replace(old, new);
                }
                *val = Value::String(replaced);
            }
        }
    }
    copy["env"] = Value::Object(env_out);
    copy["instance"] = json!(instance);
    copy["moved_mounts"] = json!([]);
    if docker_conf["volume_per_copy"] == true {
        copy["volumes"] = per_copy_volumes(docker_conf, instance);
    }
    copy["hostname"] = match spec
        .get("hostname")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(h) => Value::String(format!("{h}-{instance}")),
        None => Value::Null,
    };
    if spec
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        if let Some(tpl) = docker_conf
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let env_bt: BTreeMap<String, String> = copy["env"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                        .collect()
                })
                .unwrap_or_default();
            let rebuilt = filled_catalog_command(tpl, &env_bt);
            copy["command"] = Value::String(rebuilt);
        } else if let Some(cmd) = spec.get("command").and_then(Value::as_str) {
            let mut replaced = cmd.to_owned();
            for (old, new) in &renames {
                replaced = replaced.replace(old, new);
            }
            copy["command"] = Value::String(replaced);
        }
    }
    copy
}

const MAX_UDP_PORTS: usize = 300;

fn ui_bindings(value: &str, port: u16, locale: &str) -> Result<Vec<Value>, String> {
    let mut found = Vec::new();
    for raw in value.split(',') {
        let mut address = raw.trim();
        if address.is_empty() {
            continue;
        }
        if address == "localhost" {
            address = "127.0.0.1";
        }
        if address.parse::<std::net::Ipv4Addr>().is_err() {
            return Err(tr(
                locale,
                "err.catalog.not_ipv4_address",
                json!({"address": format!("'{address}'")}),
            ));
        }
        let binding = json!([address, port]);
        if !found.contains(&binding) {
            found.push(binding);
        }
    }
    if found.is_empty() {
        found.push(json!(["127.0.0.1", port]));
    }
    Ok(found)
}

fn expand_udp_range(value: &str, cap: usize, locale: &str) -> Result<Map<String, Value>, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(Map::new());
    }
    let invalid = || {
        tr(
            locale,
            "err.catalog.not_port_range_start_end",
            json!({"value": format!("'{value}'")}),
        )
    };
    let Some((start_s, end_s)) = value.split_once(':') else {
        return Err(invalid());
    };
    if start_s.is_empty()
        || end_s.is_empty()
        || !start_s.bytes().all(|b| b.is_ascii_digit())
        || !end_s.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    let (Ok(first), Ok(last)) = (start_s.parse::<u32>(), end_s.parse::<u32>()) else {
        return Err(invalid());
    };
    if first < 1 || last < first || last > 65535 {
        return Err(invalid());
    }
    let span = (last - first + 1) as usize;
    if span > cap {
        return Err(tr(
            locale,
            "err.catalog.spans_ports_most_can_published",
            json!({
                "value": format!("'{value}'"),
                "value2": span,
                "cap": cap,
                "first": first,
                "value3": (first + cap as u32 - 1).min(65535),
            }),
        ));
    }
    let mut out = Map::new();
    for port in first..=last {
        out.insert(format!("{port}/udp"), json!(port));
    }
    Ok(out)
}

/// Port of `app/main.py:fence_gated_ports` (`main.py:7876-7898`).
pub(crate) fn fence_gated_ports(
    docker_conf: &Value,
    env: &Map<String, Value>,
    locale: &str,
) -> Result<Map<String, Value>, String> {
    let mut ports = Map::new();
    for p in rows(&docker_conf["ports"]) {
        if let Some(s) = p.as_str() {
            let (k, v) = parse_port_mapping(s)?;
            ports.insert(k, v);
        }
    }
    if let Some(ui) = docker_conf.get("ui_port").and_then(Value::as_object)
        && let Some(env_key) = ui.get("env").and_then(Value::as_str)
        && let Some(port) = ui
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
    {
        let raw_addr = env
            .get(env_key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("127.0.0.1");
        let bindings = ui_bindings(raw_addr, port, locale)?;
        let val = if bindings.len() == 1 {
            bindings.into_iter().next().unwrap_or(Value::Null)
        } else {
            Value::Array(bindings)
        };
        ports.insert(format!("{port}/tcp"), val);
    }
    if let Some(rng) = docker_conf.get("udp_port_range").and_then(Value::as_object)
        && let Some(env_key) = rng.get("env").and_then(Value::as_str)
    {
        let cap = rng
            .get("max_ports")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .filter(|&n| n > 0)
            .unwrap_or(MAX_UDP_PORTS);
        let raw_range = env.get(env_key).and_then(Value::as_str).unwrap_or("");
        for (k, v) in expand_udp_range(raw_range, cap, locale)? {
            ports.insert(k, v);
        }
    }
    Ok(ports)
}

/// Port of `app/main.py:_fence_gated_spec` (`main.py:7901-7946`).
pub(crate) fn apply_fence_gated(
    spec: &Value,
    docker_conf: &Value,
    worker_features: &[String],
    slug: &str,
    custom_image: &str,
    divergence: &mut Vec<String>,
    locale: &str,
) -> Result<Value, ApiError> {
    if !custom_image.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                locale,
                "api.runs_only_image_catalog_pins",
                json!({"slug": slug}),
            ),
        ));
    }
    if !worker_features.iter().any(|f| f == "fence_gated") {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            tr(
                locale,
                "api.worker_too_old_run_behind",
                json!({"slug": slug}),
            ),
        ));
    }
    let empty_env = Map::new();
    let env_map = spec
        .get("env")
        .and_then(Value::as_object)
        .unwrap_or(&empty_env);
    let ports = fence_gated_ports(docker_conf, env_map, locale).map_err(|e| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                locale,
                "api.invalid_value_nothing_deployed_running",
                json!({"slug": slug, "exc": e}),
            ),
        )
    })?;
    let mut merged = spec.clone();
    divergence
        .retain(|d| !d.starts_with("network_mode: keeping") && !d.starts_with("ports: keeping"));
    let cat_net = docker_conf
        .get("network_mode")
        .filter(|v| !v.is_null() && v.as_str() != Some(""))
        .cloned()
        .unwrap_or(Value::Null);
    let cur_net = merged
        .get("network_mode")
        .filter(|v| !v.is_null() && v.as_str() != Some(""))
        .cloned()
        .unwrap_or(Value::Null);
    if cur_net != cat_net {
        divergence
            .push("network_mode: moving to the fenced bridge the catalog declares now".to_owned());
    }
    if let Some(obj) = merged.as_object_mut() {
        obj.insert("network_mode".into(), cat_net);
        obj.insert("ports".into(), Value::Object(ports));
    }
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn matches_3x_merge_recorded_spec_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/deploy_parity/merge_spec.json");
        let raw = std::fs::read_to_string(&path).expect("merge_spec.json fixture");
        let cases: Vec<Value> = serde_json::from_str(&raw).expect("valid json");
        assert!(!cases.is_empty());
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let user_env: BTreeMap<String, String> = case["user_env"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect();
            let keys_by_target: BTreeMap<String, BTreeSet<String>> = case["keys_by_target"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| {
                    let set = v
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|s| s.as_str().unwrap().to_owned())
                        .collect();
                    (k.clone(), set)
                })
                .collect();
            let (got_spec, got_div) = merge_recorded_spec(
                &case["catalog_spec"],
                &case["recorded"],
                &user_env,
                &keys_by_target,
            );
            assert_eq!(got_spec, case["expected_spec"], "case {name} spec mismatch");
            let expected_div: Vec<String> = case["expected_divergence"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect();
            assert_eq!(got_div, expected_div, "case {name} divergence mismatch");
        }
    }

    #[test]
    fn matches_3x_instance_spec_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/deploy_parity/d3_instance_spec.json");
        let raw = std::fs::read_to_string(&path).expect("d3_instance_spec.json fixture");
        let cases: Vec<Value> = serde_json::from_str(&raw).expect("valid json");
        let cat = load_catalog();
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let slug = case["slug"].as_str().unwrap();
            let n = case["instance"].as_i64().unwrap();
            let docker_conf = &cat.get(slug).unwrap().data()["docker"];
            let got = instance_spec(&case["spec"], n, docker_conf);
            assert_eq!(got, case["expected"], "case {name} mismatch");
        }
    }

    #[test]
    fn matches_3x_fence_gated_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/deploy_parity/d9_fence_gated.json");
        let raw = std::fs::read_to_string(&path).expect("d9_fence_gated.json fixture");
        let cases: Vec<Value> = serde_json::from_str(&raw).expect("valid json");
        let cat = load_catalog();
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let slug = case["slug"].as_str().unwrap();
            let docker_conf = &cat.get(slug).unwrap().data()["docker"];
            let mut div = vec![
                "network_mode: keeping the deployed value".to_owned(),
                "ports: keeping the ports this service was deployed with; the catalog now declares different ports".to_owned(),
            ];
            let got = apply_fence_gated(
                &case["spec"],
                docker_conf,
                &["fence_gated".to_owned()],
                slug,
                "",
                &mut div,
                "en",
            )
            .expect("fence_gated must succeed");
            assert_eq!(
                got["network_mode"], case["expected_network_mode"],
                "case {name} net"
            );
            assert_eq!(got["ports"], case["expected_ports"], "case {name} ports");
            let exp_div: Vec<String> = case["expected_divergence"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect();
            assert_eq!(div, exp_div, "case {name} divergence");
        }
    }

    #[test]
    fn ui_bindings_uses_not_ipv4_address_key() {
        let err = ui_bindings("not-an-ip", 4449, "en").unwrap_err();
        assert_eq!(err, "'not-an-ip' is not an IPv4 address");
    }

    #[test]
    fn empty_network_mode_is_kept_with_note() {
        let cat = json!({"image": "i", "network_mode": null, "env": {}});
        let rec = json!({"image": "i", "network_mode": "", "env": {}});
        let (merged, div) = merge_recorded_spec(&cat, &rec, &BTreeMap::new(), &BTreeMap::new());
        assert_eq!(merged["network_mode"], json!(""));
        assert_eq!(div, vec!["network_mode: keeping the deployed value"]);
    }

    #[test]
    fn no_false_network_mode_note_when_recorded_omits_key() {
        let cat = json!({"image": "i", "network_mode": "host", "env": {}});
        let rec = json!({"image": "i", "env": {}});
        let (merged, div) = merge_recorded_spec(&cat, &rec, &BTreeMap::new(), &BTreeMap::new());
        assert_eq!(merged["network_mode"], json!("host"));
        assert!(
            div.is_empty(),
            "unexpected divergence when recorded spec omits network_mode: {div:?}"
        );
    }
}
