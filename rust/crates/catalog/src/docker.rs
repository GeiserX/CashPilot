//! Structural checks only. No Docker client or environment interpolation.
use crate::validate::{Check, flags, https, list, only, positive, text};
use regex::Regex;
use serde_json::Value;
use std::{collections::HashSet, net::Ipv4Addr, path::Path, sync::LazyLock};

pub(crate) fn validate(data: &mut Value) -> Check {
    let docker = &data["docker"];
    if !docker.is_object() {
        return Err("invalid docker mapping");
    }
    if !flags(
        docker,
        &[
            "official",
            "serial_devices",
            "volume_per_copy",
            "init",
            "fence_gated",
        ],
    ) || ["env", "ports", "volumes"]
        .iter()
        .any(|k| docker.get(k).is_some_and(|v| !v.is_array()))
        || (!docker["image"].is_null() && !docker["image"].is_string())
        || (!docker["runtime"].is_null() && !text(&docker["runtime"]))
        || (!docker["runtime_reason"].is_null()
            && (!text(&docker["runtime_reason"]) || docker["runtime"].is_null()))
    {
        return Err("invalid docker field type");
    }
    let arch = &docker["image_by_arch"];
    if !arch.is_null()
        && !arch.as_object().is_some_and(|m| {
            m.iter()
                .all(|(key, v)| matches!(key.as_str(), "amd64" | "arm64" | "arm") && v.is_string())
        })
    {
        return Err("invalid docker.image_by_arch");
    }
    earlier_images(docker)?;
    images(data)?;
    environment(data)?;
    volumes(data)?;
    ports(docker)?;
    health(&mut data["docker"])
}

fn pinned(image: &str) -> bool {
    image.rsplit_once("@sha256:").is_some_and(|(_, digest)| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

/// `earlier_images`: pins of earlier releases that a running container may keep. Only for a
/// fence-gated service, always with a digest, and never the image a deploy uses today.
fn earlier_images(docker: &Value) -> Check {
    let Some(earlier) = docker.get("earlier_images") else {
        return Ok(());
    };
    let current = |image: &str| {
        docker["image"] == image
            || docker["image_by_arch"]
                .as_object()
                .is_some_and(|m| m.values().any(|v| v == image))
    };
    let tagged = |image: &str| {
        let name = image.split('@').next().unwrap_or("");
        let (_, tag) = name.rsplit_once(':').unwrap_or_default();
        !tag.is_empty() && !tag.contains('/')
    };
    let valid = docker["fence_gated"] == true
        && earlier.as_array().is_some_and(|images| {
            images.iter().all(|v| {
                v.as_str()
                    .is_some_and(|image| pinned(image) && tagged(image) && !current(image))
            })
        });
    if valid {
        Ok(())
    } else {
        Err("invalid docker.earlier_images")
    }
}

fn images(data: &Value) -> Check {
    let d = &data["docker"];
    let images = std::iter::once(&d["image"])
        .chain(
            d["image_by_arch"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values()),
        )
        .map(|v| v.as_str().unwrap_or_default());
    let host = d["network_mode"]
        .as_str()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("host"));
    let unpinned = images.clone().any(|s| !s.is_empty() && !pinned(s));
    if list(&d["cap_add"])
        .iter()
        .filter_map(Value::as_str)
        .any(|s| {
            let cap = s.to_ascii_uppercase();
            matches!(
                cap.strip_prefix("CAP_").unwrap_or(&cap),
                "NET_ADMIN" | "SYS_ADMIN"
            )
        })
        && (host || unpinned || d["fence_gated"] != true)
    {
        return Err("invalid network namespace configuration");
    }
    let miner = data["category"] == "mining" && images.clone().any(|i| !i.is_empty());
    if miner || data.get("mining").is_some() {
        let m = &data["mining"];
        if !only(m, &["dev_fee_percent", "dev_fee_source", "pool_fee_note"])
            || !m["dev_fee_percent"]
                .as_f64()
                .is_some_and(|v| (0.0..=10.0).contains(&v))
            || https(&m["dev_fee_source"]).is_none()
            || m.get("pool_fee_note").is_some_and(|v| !v.is_string())
            || unpinned
            || (miner && !text(&data["requirements"]["hosting_note"]))
        {
            return Err("invalid mining declaration");
        }
    }
    for device in list(&d["devices"]).iter().filter_map(Value::as_str) {
        let path = device.split(':').next().unwrap().trim_end_matches('/');
        if matches!(path, "/dev/kfd" | "/dev/dri") || path.starts_with("/dev/dri/") {
            return Err("invalid raw GPU device");
        }
    }
    if let Some(gpu) = d.get("gpu")
        && (!only(gpu, &["vendor", "count", "rocm"])
            || !matches!(gpu["vendor"].as_str(), Some("nvidia" | "intel" | "amd"))
            || gpu.get("count").is_some_and(|v| v != 1 && v != "all")
            || !flags(gpu, &["rocm"])
            || gpu["rocm"] == true && gpu["vendor"] != "amd"
            || data["requirements"]["gpu"] != true
            || !images.clone().all(pinned)
            || d["runtime"].as_str().map(str::trim) != Some("runc")
            || host)
    {
        return Err("invalid docker.gpu");
    }
    Ok(())
}

fn pattern(v: &Value) -> Option<Regex> {
    Regex::new(v.as_str()?).ok()
}

fn environment(data: &Value) -> Check {
    let docker = &data["docker"];
    let env = list(&docker["env"]);
    let mut seeded = false;
    let mut public = HashSet::new();
    let mut per_device = HashSet::new();
    let mut identifiers = HashSet::new();
    let mut private = HashSet::new();
    for var in env {
        let key = var["key"].as_str().ok_or("invalid docker.env key")?;
        if key.trim().is_empty()
            || key.to_ascii_uppercase().starts_with("NVIDIA_")
            || !flags(var, &["per_device", "identifier", "secret"])
            || (!var["pattern"].is_null() && pattern(&var["pattern"]).is_none())
        {
            return Err("invalid docker.env entry");
        }
        if var["secret"] == true {
            private.insert(key);
        } else {
            public.insert(key);
        }
        if var["per_device"] == true {
            per_device.insert(key);
        }
        if var["identifier"] == true {
            identifiers.insert(key);
        }
        if let Some(spec) = var.get("seed_file") {
            let path = spec["path"].as_str().unwrap_or_default();
            let parent = Path::new(path).parent().and_then(Path::to_str);
            if seeded
                || var["secret"] != true
                || !path.starts_with('/')
                || path.ends_with('/')
                || !list(&docker["volumes"])
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(|m| m.split(':').nth(1))
                    .any(|s| Some(s.trim_end_matches('/')) == parent)
                || !text(&spec["key"])
                || spec["words"] != 12
                || !spec["generate"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty() && a.iter().all(Value::is_string))
                || ["phrase_pattern", "address_pattern"]
                    .iter()
                    .any(|k| pattern(&spec[k]).is_none_or(|p| p.captures_len() != 2))
            {
                return Err("invalid docker.env seed_file");
            }
            seeded = true;
        }
    }
    if !private.is_disjoint(&per_device) || !private.is_disjoint(&identifiers) {
        return Err("secret identifier");
    }
    let link = &data["device_link"];
    if !link.is_null() {
        static VARIABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{(\w+)\}").unwrap());
        let url = link["url"].as_str().unwrap_or_default();
        if !link["id_env"]
            .as_str()
            .is_some_and(|s| per_device.contains(s))
            || !text(&link["steps"])
            || (!url.is_empty() && !url.starts_with("https://"))
            || VARIABLE
                .captures_iter(url)
                .any(|c| !public.contains(&c[1]) || private.contains(&c[1]))
            || link["id_shape"]
                .as_str()
                .and_then(cashpilot_device_shape::DeviceShape::compile)
                .is_none()
            || !flags(link, &["id_shape_unique"])
        {
            return Err("invalid device_link");
        }
    }
    Ok(())
}

fn volumes(data: &Value) -> Check {
    let d = &data["docker"];
    let critical = list(&d["critical_volumes"]);
    if d["volume_per_copy"] == true {
        static VOLUME: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^([A-Za-z0-9][A-Za-z0-9_.-]*):/[^:\\]*(?::ro|:rw)?$").unwrap()
        });
        let mut names = HashSet::new();
        for v in list(&d["volumes"]) {
            let name = VOLUME
                .captures(v.as_str().unwrap_or_default())
                .ok_or("invalid per-copy volume")?
                .get(1)
                .unwrap()
                .as_str();
            if !names.insert(name) {
                return Err("duplicate per-copy volume");
            }
        }
        if names.is_empty()
            || !critical.is_empty()
            || names.iter().any(|n| {
                n.rsplit_once('-').is_some_and(|(base, i)| {
                    names.contains(base) && !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit())
                })
            })
        {
            return Err("invalid per-copy volumes");
        }
    }
    let payout = &data["payout"];
    if let Some(spec) = payout.get("address_file") {
        let path = spec["path"].as_str().unwrap_or_default();
        let chain = payout["chain"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !only(spec, &["path", "format", "field"])
            || spec["format"] != "json"
            || !text(&spec["field"])
            || spec["field"]
                .as_str()
                .unwrap()
                .split('.')
                .any(str::is_empty)
            || !matches!(
                chain.as_str(),
                "ethereum" | "ethereum-classic" | "polygon" | "solana" | "bitcoin" | "kaspa"
            )
            || !path.starts_with('/')
            || path.contains('\0')
            || path.split('/').any(|p| p == "..")
            || !critical
                .iter()
                .filter_map(|v| v["target"].as_str())
                .any(|s| {
                    s.starts_with('/')
                        && Path::new(path).starts_with(s)
                        && Path::new(path) != Path::new(s)
                })
        {
            return Err("invalid payout.address_file");
        }
    }
    Ok(())
}

fn port(s: &str) -> Option<u16> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|&p| p != 0)
}

fn ports(d: &Value) -> Check {
    let mut seen = HashSet::new();
    for mapping in list(&d["ports"]) {
        let raw = mapping.as_str().ok_or("invalid port mapping")?.trim();
        let (pair, protocol) = raw.split_once('/').unwrap_or((raw, "tcp"));
        let mut parts = pair.rsplit(':');
        let container = parts
            .next()
            .and_then(port)
            .ok_or("invalid container port")?;
        if parts.next().and_then(port).is_none()
            || !matches!(protocol, "tcp" | "udp")
            || parts.next().is_some_and(|s| s.parse::<Ipv4Addr>().is_err())
            || parts.next().is_some()
            || !seen.insert((container, protocol))
        {
            return Err("invalid or duplicate port mapping");
        }
    }
    let var = |spec: &Value| {
        list(&d["env"])
            .iter()
            .rev()
            .find(|v| v["key"] == spec["env"])
    };
    let ui = &d["ui_port"];
    if !ui.is_null() && (var(ui).is_none() || !matches!(ui["port"].as_u64(), Some(1..=65535))) {
        return Err("invalid docker.ui_port");
    }
    let range = &d["udp_port_range"];
    if !range.is_null() {
        let env = var(range).ok_or("missing udp_port_range variable")?;
        let cap = range
            .get("max_ports")
            .map_or(Some(300), Value::as_u64)
            .unwrap_or_default();
        if env["port_range"] != true || !(1..=300).contains(&cap) {
            return Err("invalid docker.udp_port_range");
        }
        let default = env["default"].as_str().unwrap_or_default().trim();
        if !default.is_empty() {
            let (a, b) = default
                .split_once(':')
                .and_then(|(a, b)| Some((port(a)?, port(b)?)))
                .ok_or("invalid UDP range")?;
            if a > b || u64::from(b - a) >= cap {
                return Err("invalid UDP range");
            }
        }
    }
    Ok(())
}

fn health(d: &mut Value) -> Check {
    if let Some(Value::Array(signals)) = d.get_mut("health_signals") {
        for item in signals {
            if !item["state"].is_null() {
                let state = item["state"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                if !matches!(state.as_str(), "idle" | "failing" | "account_disabled") {
                    return Err("invalid health signal state");
                }
                item["state"] = state.into();
            }
            let window = item
                .get("window_hours")
                .filter(|v| !v.is_null())
                .map_or(Some(0.0), Value::as_f64)
                .ok_or("invalid health signal window")?;
            if !(0.0..=24.0).contains(&window)
                || item.get("restart").is_some_and(|v| {
                    !v.is_boolean()
                        || window == 0.0
                        || item.get("state").is_some_and(|s| s != "failing")
                })
                || (item["state"] == "account_disabled"
                    && (window > 0.0
                        || !text(&item["pattern"])
                        || pattern(&item["pattern"]).is_none()))
            {
                return Err("invalid health signal");
            }
        }
    }
    if let Some(probe) = d.get("health_probe") {
        let command = list(&probe["command"]);
        let checks = list(&probe["checks"]);
        if command.len() < 3
            || !command.iter().all(Value::is_string)
            || command[0] != "timeout"
            || !matches!(command[1].as_str().and_then(port), Some(1..=14))
            || checks.is_empty()
        {
            return Err("invalid docker.health_probe");
        }
        for check in checks {
            if !text(&check["means"])
                || check.get("min_matches").is_some_and(|v| !positive(v))
                || ["pattern", "items", "answered"].iter().any(|k| {
                    let v = &check[k];
                    (*k == "pattern" || !v.is_null()) && (v == "" || pattern(v).is_none())
                })
            {
                return Err("invalid health probe check");
            }
        }
    }
    if let Some(stall) = d.get("traffic_stall")
        && (!only(stall, &["share", "peer_min_mb_per_hour", "hours"])
            || stall
                .get("share")
                .is_some_and(|v| !v.as_f64().is_some_and(|x| x > 0.0 && x < 1.0))
            || stall
                .get("peer_min_mb_per_hour")
                .is_some_and(|v| v.as_f64().is_none_or(|x| x <= 0.0))
            || stall
                .get("hours")
                .is_some_and(|v| !matches!(v.as_u64(), Some(1..=168))))
    {
        return Err("invalid docker.traffic_stall");
    }
    Ok(())
}
