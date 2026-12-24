//! Which service may run through a proxy, and what the user has to confirm first.
use crate::bindings::Values;
use cashpilot_desktop_native::i18n::ts;
use cashpilot_desktop_services::ServiceRecord;
use regex::Regex;
use serde::Serialize;
use std::{collections::BTreeSet, sync::LazyLock};

#[derive(Debug, Serialize)]
pub struct ProxyCandidate {
    pub slug: String,
    pub name: String,
    pub refusal: String,
    pub needs: Vec<String>,
    pub udp: bool,
}

pub(crate) fn name(s: &ServiceRecord) -> &str {
    if s.name.is_empty() { &s.slug } else { &s.name }
}
fn caps(s: &ServiceRecord) -> BTreeSet<String> {
    s.docker
        .cap_add
        .iter()
        .map(|c| {
            let upper = c.trim().to_ascii_uppercase();
            upper.strip_prefix("CAP_").unwrap_or(&upper).to_owned()
        })
        .collect()
}
fn tun(d: &str) -> bool {
    d.trim()
        .split(':')
        .next()
        .unwrap_or_default()
        .trim_end_matches('/')
        == "/dev/net/tun"
}

pub(crate) fn needs(s: &ServiceRecord) -> Vec<String> {
    let c = caps(s);
    [
        ("net_admin", c.contains("NET_ADMIN")),
        ("net_raw", c.contains("NET_RAW")),
        ("tun_device", s.docker.devices.iter().any(|d| tun(d))),
        ("no_inbound", s.docker.udp_port_range.is_some()),
        (
            "account_risk",
            !s.raw["requirements"]["proxy_risk"].is_null(),
        ),
    ]
    .into_iter()
    .filter(|(_, v)| *v)
    .map(|(k, _)| k.into())
    .collect()
}

pub(crate) fn check_ticks(s: &ServiceRecord, given: &[String]) -> Result<(), String> {
    let missing: Vec<_> = needs(s)
        .into_iter()
        .filter(|n| !given.contains(n))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let key = if missing == ["account_risk"] {
        "go.proxies.ack.accountRisk"
    } else {
        "go.proxies.ack.tickEach"
    };
    Err(ts(key, &[("name", name(s))]))
}

pub(crate) fn docker_only(s: &ServiceRecord, runtime: &str) -> Result<(), String> {
    if runtime.is_empty() || runtime == "existing-docker" {
        Ok(())
    } else {
        Err(ts(
            "go.services.proxy.dockerOnly",
            &[("name", &s.name), ("runtime", runtime)],
        ))
    }
}

/// The fence stops a gated container that is not alone on its own network, and a copy
/// behind a tunnel never is.
pub(crate) fn not_gated(s: &ServiceRecord) -> Result<(), String> {
    if s.docker.fence_gated {
        return Err(ts("go.proxies.refusal.fenceGated", &[("name", name(s))]));
    }
    Ok(())
}

pub(crate) fn eligible(s: &ServiceRecord) -> Result<(), String> {
    let name = name(s);
    let d = &s.docker;
    let c = caps(s);
    let risky = c
        .iter()
        .filter(|v| matches!(v.as_str(), "SYS_ADMIN" | "ALL"))
        .cloned()
        .collect::<Vec<_>>();
    let req = &s.raw["requirements"];
    let reason = if d.network_mode == "host" {
        "hostNetwork"
    } else if d.network_mode.starts_with("container:") {
        "containerNetwork"
    } else if d.fence_gated {
        "fenceGated"
    } else if !d.ports.is_empty() {
        "ports"
    } else if d
        .volumes
        .iter()
        .any(|v| v.starts_with(['/', '.', '~', '$']))
    {
        "volumes"
    } else if d.serial_devices || d.devices.iter().any(|x| !tun(x)) {
        "devices"
    } else if d.gpu.is_some() {
        "gpu"
    } else if d.privileged {
        "privileged"
    } else if !risky.is_empty() {
        return Err(ts(
            "go.proxies.refusal.caps",
            &[("name", name), ("caps", &risky.join(", "))],
        ));
    } else if req["container_prohibited"] == true {
        "terms"
    } else if !req["proxy_prohibited"].is_null() {
        if let Some(source) = req["proxy_prohibited"]["source"]
            .as_str()
            .filter(|v| !v.is_empty())
        {
            return Err(ts(
                "go.proxies.refusal.termsSource",
                &[("name", name), ("source", source)],
            ));
        }
        "terms"
    } else {
        return Ok(());
    };
    Err(ts(
        &format!("go.proxies.refusal.{reason}"),
        &[("name", name)],
    ))
}

fn port_range(v: &str) -> bool {
    let Some((lo, hi)) = v.split_once(':') else {
        return false;
    };
    let port = |s: &str| {
        s.parse::<u16>()
            .ok()
            .filter(|n| *n > 0 && s.bytes().all(|c| c.is_ascii_digit()))
    };
    matches!((port(lo),port(hi)),(Some(a),Some(b)) if a<=b)
}

pub(crate) fn validate(s: &ServiceRecord, env: &Values) -> Result<(), String> {
    for section in ["docker", "native"] {
        for field in s.raw[section]["env"].as_array().into_iter().flatten() {
            if !field["seed_file"].is_null() {
                continue;
            }
            let key = field["key"].as_str().unwrap_or_default();
            let label = field["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(key);
            let value = env.get(key).map_or("", String::as_str);
            if field["required"] == true
                && value.trim().is_empty()
                && field["default"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
            {
                return Err(ts("go.services.missingField", &[("field", label)]));
            }
            let pattern = field["pattern"].as_str().unwrap_or_default();
            if !value.is_empty()
                && ((!pattern.is_empty()
                    && !Regex::new(&format!("^(?:{pattern})$")).is_ok_and(|re| re.is_match(value)))
                    || (field["port_range"] == true && !port_range(value)))
            {
                return Err(ts("go.services.invalidField", &[("field", label)]));
            }
        }
    }
    Ok(())
}

/// The tunnel image to use: `value` if it is a valid image name, or the pinned default.
pub fn tunnel_image(value: &str) -> Result<String, String> {
    static IMAGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?(?::[0-9]{1,5})?/)?",
            r"[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*",
            r"(?::[A-Za-z0-9_][A-Za-z0-9_.-]{0,127})?(?:@sha256:[a-f0-9]{64})?$"
        ))
        .unwrap()
    });
    let v = value.trim();
    if v.is_empty() {
        return Ok("drumsergio/cashpilot-tunnel:3.2.1@sha256:9384ba17961c96bba172ad5dc170be92dad0a5b7e9fa19f0f39b8c41189a7e04".into());
    }
    let tag = v
        .rsplit('/')
        .next()
        .and_then(|x| x.rsplit_once(':'))
        .map_or("", |(_, t)| t);
    let error = if v.len() > 255 || !IMAGE.is_match(v) {
        "go.runtime.proxy.image.empty"
    } else if !v.contains("@sha256:")
        && matches!(
            tag.to_ascii_lowercase().as_str(),
            "" | "latest" | "stable" | "edge" | "main" | "master"
        )
    {
        "go.runtime.proxy.image.floating"
    } else {
        return Ok(v.into());
    };
    // Without the value: a pasted address can hold a login.
    Err(format!("CASHPILOT_TUNNEL_IMAGE: {}", ts(error, &[])))
}
