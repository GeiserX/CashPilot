//! Line-by-line port of Python 3.x `app/drift.py` (container drift detection and move advice).
//!
//! Compares a running container's reported `shape` with what a redeploy from the
//! current catalog + recorded deployment spec would build, returning each
//! difference in exact 3.x wording.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use cashpilot_i18n::Catalog as Messages;
use regex::Regex;
use serde_json::{Value, json};

pub use crate::plan::catalog_fingerprint;

/// Repositories CashPilot builds itself (`images/<slug>/`). The catalog pins their tag.
/// Matches `app/drift.py:32`.
pub const OWN_IMAGE_PREFIX: &str = "drumsergio/cashpilot-";

/// Linux default ephemeral port range (`app/constants.py:78`).
pub const EPHEMERAL_PORTS: (u16, u16) = (32768, 60999);

/// Maximum UDP ports published by a `udp_port_range` (`app/catalog.py:95`).
pub const MAX_UDP_PORTS: usize = 300;

/// Per-network-namespace sysctl for reserving ports (`app/drift.py:136`).
pub const RESERVED_PORTS_SYSCTL: &str = "net.ipv4.ip_local_reserved_ports";

/// Sysctl drop-in path (`app/drift.py:138`).
pub const RESERVED_PORTS_FILE: &str = "/etc/sysctl.d/90-mysterium-ports.conf";

/// ROCm device path (`app/gpu.py:50`).
pub const KFD: &str = "/dev/kfd";

/// Allowed AMD/Intel render node paths (`app/gpu.py:48`).
pub const RENDER_NODE_CEILING: [&str; 8] = [
    "/dev/dri/renderD128",
    "/dev/dri/renderD129",
    "/dev/dri/renderD130",
    "/dev/dri/renderD131",
    "/dev/dri/renderD132",
    "/dev/dri/renderD133",
    "/dev/dri/renderD134",
    "/dev/dri/renderD135",
];

/// Port of `app/constants.py:100` (`drift_warnings_enabled`).
/// On unless `CASHPILOT_DRIFT_WARNINGS` is set to `0`, `off`, `false`, or `no`.
pub fn drift_warnings_enabled() -> bool {
    match std::env::var("CASHPILOT_DRIFT_WARNINGS") {
        Ok(val) => !matches!(
            val.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        ),
        Err(_) => true,
    }
}

/// Returns true iff `deployed_by` is in `constants.CASHPILOT_DEPLOYED` (`{"worker", "direct"}`).
pub fn is_cashpilot_deployed(deployed_by: Option<&str>) -> bool {
    matches!(deployed_by, Some("worker" | "direct"))
}

fn value_to_py_str(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_owned(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn caps(values: Option<&Value>) -> BTreeSet<String> {
    let Some(arr) = values.and_then(Value::as_array) else {
        return BTreeSet::new();
    };
    arr.iter()
        .map(|cap| {
            let upper = value_to_py_str(cap).to_ascii_uppercase();
            upper.strip_prefix("CAP_").unwrap_or(&upper).to_owned()
        })
        .collect()
}

fn device_target(spec: &Value) -> String {
    let raw = value_to_py_str(spec);
    let mut parts = raw.split(':');
    let first = parts.next().unwrap_or("");
    let second = parts.next();
    let target = match second {
        Some(s) if !s.is_empty() => s,
        _ => first,
    };
    target.trim_end_matches('/').to_owned()
}

fn volume_targets(volumes: Option<&Value>) -> BTreeSet<String> {
    let mut targets = BTreeSet::new();
    match volumes {
        Some(Value::Object(map)) => {
            for spec in map.values() {
                if let Some(bind) = spec
                    .as_object()
                    .and_then(|o| o.get("bind"))
                    .map(value_to_py_str)
                {
                    let trimmed = bind.trim_end_matches('/');
                    if !trimmed.is_empty() {
                        targets.insert(trimmed.to_owned());
                    }
                }
            }
        }
        Some(Value::Array(arr)) => {
            for mapping in arr {
                let raw = value_to_py_str(mapping);
                let mut parts = raw.split(':');
                let _ = parts.next();
                if let Some(target) = parts.next() {
                    let trimmed = target.trim_end_matches('/');
                    if !trimmed.is_empty() {
                        targets.insert(trimmed.to_owned());
                    }
                }
            }
        }
        _ => {}
    }
    targets
}

fn port_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:(?P<address>\d{1,3}(?:\.\d{1,3}){3}):)?(?P<host>\d{1,5}):(?P<container>\d{1,5})(?:/(?P<protocol>tcp|udp))?$",
        )
        .expect("valid port regex")
    })
}

fn parse_port_key(mapping: &Value) -> Option<String> {
    let raw = value_to_py_str(mapping);
    let raw = raw.trim();
    let caps = port_re().captures(raw)?;
    let host: u32 = caps.name("host")?.as_str().parse().ok()?;
    let container: u32 = caps.name("container")?.as_str().parse().ok()?;
    if !(1..=65535).contains(&host) || !(1..=65535).contains(&container) {
        return None;
    }
    if let Some(addr) = caps.name("address")
        && addr.as_str().parse::<std::net::Ipv4Addr>().is_err()
    {
        return None;
    }
    let proto = caps.name("protocol").map_or("tcp", |m| m.as_str());
    Some(format!("{container}/{proto}"))
}

fn catalog_port_keys(docker_conf: &Value) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    if let Some(ports) = docker_conf.get("ports").and_then(Value::as_array) {
        for mapping in ports {
            if let Some(key) = parse_port_key(mapping) {
                keys.insert(key);
            }
        }
    }
    keys
}

fn split_ref(r: &str) -> (&str, &str) {
    let (without_digest, has_digest) = match r.split_once('@') {
        Some((head, _)) => (head, true),
        None => (r, false),
    };
    let slash = without_digest.rfind('/');
    let colon = without_digest.rfind(':');
    if let Some(c) = colon
        && slash.is_none_or(|s| c > s)
    {
        return (&without_digest[..c], &without_digest[c + 1..]);
    }
    (without_digest, if has_digest { "" } else { "latest" })
}

fn names(values: &BTreeSet<String>) -> String {
    values.iter().cloned().collect::<Vec<_>>().join(", ")
}

fn serial_device_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/dev/tty(?:USB|ACM)[0-9]$").expect("valid serial regex"))
}

fn port_range_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(\d{1,5}):(\d{1,5})$").expect("valid range regex"))
}

fn var_placeholder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\$\{(\w+)\}").expect("valid placeholder regex"))
}

fn parse_port_range(raw: &str) -> Option<(u32, u32)> {
    let caps = port_range_re().captures(raw)?;
    let start: u32 = caps.get(1)?.as_str().parse().ok()?;
    let end: u32 = caps.get(2)?.as_str().parse().ok()?;
    Some((start, end))
}

fn expand_udp_range(value: &str, cap: usize) -> Option<BTreeSet<String>> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Some(BTreeSet::new());
    }
    let (first, last) = parse_port_range(trimmed)?;
    if !(1..=65535).contains(&first) || !(1..=65535).contains(&last) || first > last {
        return None;
    }
    let span = (last - first + 1) as usize;
    if span > cap {
        return None;
    }
    let mut out = BTreeSet::new();
    for p in first..=last {
        out.insert(format!("{p}/udp"));
    }
    Some(out)
}

fn fence_gated(svc: &Value) -> bool {
    svc.get("docker")
        .and_then(|d| d.get("fence_gated"))
        .and_then(Value::as_bool)
        == Some(true)
}

struct GpuGrant<'a> {
    vendor: &'a str,
    rocm: bool,
}

fn gpu_spec_of(svc: &Value) -> Option<GpuGrant<'_>> {
    let block = svc.get("docker")?.get("gpu")?.as_object()?;
    let vendor = block.get("vendor")?.as_str()?;
    if !matches!(vendor, "nvidia" | "amd" | "intel") {
        return None;
    }
    match block.get("count") {
        None => {}
        Some(Value::String(s)) if s == "all" => {}
        Some(Value::Number(n)) if n.as_i64() == Some(1) => {}
        _ => return None,
    }
    let rocm = block.get("rocm").and_then(Value::as_bool) == Some(true);
    Some(GpuGrant { vendor, rocm })
}

fn arch_family(machine: Option<&str>) -> Option<&'static str> {
    let raw = machine?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "x86_64" | "amd64" => Some("amd64"),
        "aarch64" | "arm64" | "arm64-v8a" | "armv8l" => Some("arm64"),
        "armv7l" | "armv6l" | "armhf" | "armeabi-v7a" | "arm" => Some("arm"),
        _ => None,
    }
}

fn image_for<'a>(docker_conf: &'a Value, worker_arch: Option<&str>) -> Option<&'a str> {
    let default_img = docker_conf.get("image").and_then(Value::as_str);
    let by_arch = docker_conf.get("image_by_arch").and_then(Value::as_object);
    let fam = arch_family(worker_arch);
    if let (Some(by_arch), Some(fam)) = (by_arch, fam)
        && let Some(override_img) = by_arch
            .get(fam)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return Some(override_img);
    }
    default_img
}

/// POSIX `shlex.split` matching Python's `shlex.split(s, posix=True)`.
fn shlex_split(input: &str) -> Result<Vec<String>, ()> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut chars = input.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                current.push(c);
            }
        } else if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                match chars.peek().copied() {
                    Some(next @ ('"' | '\\' | '$' | '`' | '\n')) => {
                        chars.next();
                        if next != '\n' {
                            current.push(next);
                        }
                    }
                    Some(_) => current.push('\\'),
                    None => return Err(()),
                }
            } else {
                current.push(c);
            }
        } else {
            match c {
                '\'' => {
                    in_single = true;
                    has_token = true;
                }
                '"' => {
                    in_double = true;
                    has_token = true;
                }
                '\\' => match chars.next() {
                    Some('\n') => {}
                    Some(escaped) => {
                        current.push(escaped);
                        has_token = true;
                    }
                    None => return Err(()),
                },
                w if w.is_ascii_whitespace() => {
                    if has_token {
                        tokens.push(std::mem::take(&mut current));
                        has_token = false;
                    }
                }
                other => {
                    current.push(other);
                    has_token = true;
                }
            }
        }
    }

    if in_single || in_double {
        return Err(());
    }
    if has_token {
        tokens.push(current);
    }
    Ok(tokens)
}

fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_owned();
    }
    let safe = s.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
    });
    if safe {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

fn filled_catalog_command(
    template: &str,
    env: &BTreeMap<String, String>,
) -> Result<Option<String>, ()> {
    if template.is_empty() {
        return Ok(None);
    }
    if !template.contains("${") {
        return Ok(Some(template.to_owned()));
    }
    let tokens = shlex_split(template)?;
    let filled: Vec<String> = tokens
        .into_iter()
        .map(|tok| {
            var_placeholder_re()
                .replace_all(&tok, |caps: &regex::Captures<'_>| {
                    let key = &caps[1];
                    env.get(key).cloned().unwrap_or_else(|| caps[0].to_owned())
                })
                .into_owned()
        })
        .collect();
    Ok(Some(
        filled
            .iter()
            .map(|t| shlex_quote(t))
            .collect::<Vec<_>>()
            .join(" "),
    ))
}

/// Port of `app/drift.py:122` (`same_docker_command`).
pub fn same_docker_command(a: Option<&str>, b: Option<&str>) -> bool {
    let a = a.unwrap_or("");
    let b = b.unwrap_or("");
    match (shlex_split(a), shlex_split(b)) {
        (Ok(ta), Ok(tb)) => ta == tb,
        _ => a == b,
    }
}

/// Port of `app/drift.py:141` (`move_advice`).
pub fn move_advice(
    svc: &Value,
    shape: &Value,
    recorded: Option<&Value>,
    isolation_mode: Option<&str>,
    messages: &Messages<'_>,
) -> Option<Value> {
    if !svc.is_object() || !shape.is_object() || !fence_gated(svc) {
        return None;
    }
    if shape.get("network_mode").and_then(Value::as_str) != Some("host") {
        return None;
    }
    let docker_conf = svc.get("docker").filter(|v| v.is_object());
    let name = svc
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("it");
    let reason_key = match isolation_mode {
        Some("on") => "reason.fence.move.on",
        Some("operator") => "reason.fence.move.operator",
        Some("legacy") => "reason.fence.move.legacy",
        Some("off") => "reason.fence.move.off",
        Some("unsupported") => "reason.fence.move.unsupported",
        _ => "reason.fence.move.no_mode",
    };
    let action = messages.t(reason_key, &json!({ "service": name, "it": "it" }));
    let redeploy = matches!(isolation_mode, Some("on" | "operator"));

    let rng = docker_conf
        .and_then(|d| d.get("udp_port_range"))
        .filter(|v| v.is_object());
    let key = rng
        .and_then(|r| r.get("env"))
        .map(value_to_py_str)
        .unwrap_or_default();
    let value = if key.is_empty() {
        String::new()
    } else {
        recorded
            .and_then(|r| r.get("env"))
            .and_then(|e| e.get(&key))
            .map(value_to_py_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let parsed = parse_port_range(&value);
    let cap = rng
        .and_then(|r| r.get("max_ports"))
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n > 0)
        .unwrap_or(MAX_UDP_PORTS);
    let low = u32::from(EPHEMERAL_PORTS.0);
    let high = u32::from(EPHEMERAL_PORTS.1);
    let default_val = docker_conf
        .and_then(|d| d.get("env"))
        .and_then(Value::as_array)
        .and_then(|vars| {
            vars.iter().find_map(|v| {
                (v.get("key").and_then(Value::as_str) == Some(key.as_str()))
                    .then(|| v.get("default").map(value_to_py_str).unwrap_or_default())
            })
        })
        .unwrap_or_default();
    let example = match parse_port_range(&default_val) {
        Some((d1, d2)) if d2 + 100 < low => format!(", such as {}:{}", d1 + 100, d2 + 100),
        _ => String::new(),
    };
    let warning = match parsed {
        Some((m1, m2)) if m2 >= m1 && ((m2 - m1 + 1) as usize) > cap => Some(format!(
            "Its recorded {key}, {value}, spans {} ports, more than the {cap} a deploy publishes, so the redeploy is refused until it is narrower. Before you redeploy, set {key} to a free range of at most {cap} ports below {low} other than the default{example} (a value equal to the default keeps the recorded one), and change the router forward to match.",
            m2 - m1 + 1
        )),
        Some((m1, m2)) if m1 <= high && m2 >= low => Some(format!(
            "Its recorded {key}, {value}, overlaps Linux's ephemeral range ({low}-{high}), which the redeploy keeps: on its own network every port in it is published, and one a host program holds fails the start. Before you redeploy, set {key} to a free range below {low} other than the default{example} (a value equal to the default keeps the recorded one), and change the router forward to match. Or keep this range and reserve it on the host, so the kernel stops handing its ports out. First read sysctl {RESERVED_PORTS_SYSCTL}: if it lists ranges, add {m1}-{m2} to them, comma-separated, and use the whole list below, or the write drops them. Then run sudo sysctl -w {RESERVED_PORTS_SYSCTL}={m1}-{m2}, and put the line {RESERVED_PORTS_SYSCTL} = {m1}-{m2} in {RESERVED_PORTS_FILE} so it survives a reboot. That stops automatic picks only: a program that binds one of these ports by number still fails the start. If you've reserved this range on the host, you can redeploy."
        )),
        _ => None,
    };

    Some(json!({
        "action": action,
        "redeploy": redeploy,
        "warning": warning,
    }))
}

/// Port of `app/drift.py:204` (`container_drift`).
pub fn container_drift(
    svc: &Value,
    shape: &Value,
    recorded: Option<&Value>,
    custom_image: Option<&str>,
    worker_arch: Option<&str>,
) -> Vec<String> {
    if !svc.is_object() || !shape.is_object() {
        return Vec::new();
    }
    let empty_obj = json!({});
    let docker_conf = svc
        .get("docker")
        .filter(|v| v.is_object())
        .unwrap_or(&empty_obj);
    let mut found = Vec::new();

    // Capabilities
    let want_caps = caps(docker_conf.get("cap_add"));
    let have_caps = caps(shape.get("cap_add"));
    let missing_caps: BTreeSet<String> = want_caps.difference(&have_caps).cloned().collect();
    if !missing_caps.is_empty() {
        let pronoun = if missing_caps.len() == 1 {
            "it"
        } else {
            "them"
        };
        found.push(format!(
            "missing {}, which the catalog now grants; the container was made without {pronoun}",
            names(&missing_caps)
        ));
    }
    let extra_caps: BTreeSet<String> = have_caps.difference(&want_caps).cloned().collect();
    if !extra_caps.is_empty() {
        found.push(format!(
            "still has {}, which the catalog no longer grants",
            names(&extra_caps)
        ));
    }

    // Devices
    let mut want_devices: BTreeSet<String> = docker_conf
        .get("devices")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(device_target)
                .filter(|d| !d.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let have_devices: BTreeSet<String> = shape
        .get("devices")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(value_to_py_str).collect())
        .unwrap_or_default();

    let mut serial_devices = BTreeSet::new();
    if docker_conf.get("serial_devices").and_then(Value::as_bool) == Some(true) {
        if let Some(rec) = recorded {
            let rec_env = rec.get("env").and_then(Value::as_object);
            let raw_serial = if let Some(val) = rec_env.and_then(|e| e.get("SERIAL_DEVICE")) {
                value_to_py_str(val)
            } else {
                docker_conf
                    .get("env")
                    .and_then(Value::as_array)
                    .and_then(|vars| {
                        vars.iter().find_map(|v| {
                            (v.get("key").and_then(Value::as_str) == Some("SERIAL_DEVICE"))
                                .then(|| v.get("default").map(value_to_py_str).unwrap_or_default())
                        })
                    })
                    .unwrap_or_default()
            };
            let chosen = raw_serial.trim();
            if serial_device_re().is_match(chosen) {
                want_devices.insert(chosen.to_owned());
            }
        } else {
            for d in &have_devices {
                if serial_device_re().is_match(d) {
                    serial_devices.insert(d.clone());
                }
            }
        }
    }
    let missing_devices: BTreeSet<String> =
        want_devices.difference(&have_devices).cloned().collect();
    if !missing_devices.is_empty() {
        found.push(format!(
            "missing device {}, which the catalog now passes in",
            names(&missing_devices)
        ));
    }

    let grant = gpu_spec_of(svc);
    let nvidia_grant = grant.as_ref().is_some_and(|g| g.vendor == "nvidia");
    let gpu_devices: BTreeSet<String> = if let Some(ref g) = grant
        && !nvidia_grant
    {
        have_devices
            .iter()
            .filter(|d| RENDER_NODE_CEILING.contains(&d.as_str()) || (g.rocm && d.as_str() == KFD))
            .cloned()
            .collect()
    } else {
        BTreeSet::new()
    };
    let extra_devices: BTreeSet<String> = have_devices
        .iter()
        .filter(|d| {
            !want_devices.contains(*d) && !gpu_devices.contains(*d) && !serial_devices.contains(*d)
        })
        .cloned()
        .collect();
    if !extra_devices.is_empty() {
        found.push(format!(
            "still has device {}, which the catalog no longer passes in",
            names(&extra_devices)
        ));
    }

    if shape.as_object().is_some_and(|o| o.contains_key("gpu")) {
        let have_requests: BTreeSet<String> = shape
            .get("gpu")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(value_to_py_str).collect())
            .unwrap_or_default();
        let want_requests: BTreeSet<String> = if nvidia_grant {
            BTreeSet::from(["nvidia".to_owned()])
        } else {
            BTreeSet::new()
        };
        let extra_req: BTreeSet<String> =
            have_requests.difference(&want_requests).cloned().collect();
        if !extra_req.is_empty() {
            found.push(format!(
                "still has GPU access ({} device request), which the catalog no longer grants",
                names(&extra_req)
            ));
        }
        if nvidia_grant && !have_requests.contains("nvidia") {
            found.push("missing GPU, which the catalog now passes in".to_owned());
        }
    }
    if let Some(ref g) = grant
        && !nvidia_grant
    {
        let has_render = gpu_devices
            .iter()
            .any(|d| RENDER_NODE_CEILING.contains(&d.as_str()));
        if !has_render {
            found.push("missing GPU, which the catalog now passes in".to_owned());
        } else if g.rocm && !gpu_devices.contains(KFD) {
            found.push(format!(
                "missing device {KFD}, which the catalog now passes in"
            ));
        }
    }

    // Privileged
    let shape_priv = shape
        .get("privileged")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let catalog_priv = docker_conf
        .get("privileged")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if shape_priv && !catalog_priv {
        found.push("runs privileged, which CashPilotClub no longer allows".to_owned());
    }

    // Entrypoint
    if let Some(ep) = docker_conf.get("entrypoint").and_then(Value::as_array)
        && !ep.is_empty()
    {
        let want_ep: Vec<String> = ep.iter().map(value_to_py_str).collect();
        let have_ep: Option<Vec<String>> = shape
            .get("entrypoint")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(value_to_py_str).collect());
        if have_ep.as_ref() != Some(&want_ep) {
            found.push("starts with a different entrypoint than the catalog declares".to_owned());
        }
    }

    // Network mode and ports
    let rec = recorded.filter(|v| v.is_object()).unwrap_or(&empty_obj);
    let gated = fence_gated(svc);
    let network_mode = if gated {
        docker_conf.get("network_mode")
    } else if rec
        .as_object()
        .is_some_and(|o| o.contains_key("network_mode"))
    {
        rec.get("network_mode")
    } else {
        docker_conf.get("network_mode")
    };
    let want_host = network_mode.and_then(Value::as_str) == Some("host");
    let have_host = shape.get("network_mode").and_then(Value::as_str) == Some("host");
    if want_host != have_host {
        if want_host {
            found.push("uses its own network, but should share the host's".to_owned());
        } else if gated {
            let reach = if have_caps.contains("NET_ADMIN") {
                "its NET_ADMIN reaches the host's firewall"
            } else {
                "the LAN fence does not cover it"
            };
            found.push(format!("shares the host's network, where {reach}"));
        } else {
            found.push("shares the host's network".to_owned());
        }
    } else if !want_host {
        let recorded_ports = if gated { None } else { rec.get("ports") };
        let mut want_ports: BTreeSet<String> = match recorded_ports {
            Some(Value::Object(map)) if !map.is_empty() => map.keys().cloned().collect(),
            Some(Value::Array(arr)) if !arr.is_empty() => arr.iter().map(value_to_py_str).collect(),
            _ => catalog_port_keys(docker_conf),
        };
        if gated && let Some(ui) = docker_conf.get("ui_port").and_then(Value::as_object) {
            let port_str = ui.get("port").map(value_to_py_str).unwrap_or_default();
            want_ports.insert(format!("{port_str}/tcp"));
        }
        if gated && let Some(rng) = docker_conf.get("udp_port_range").and_then(Value::as_object) {
            let env_key = rng.get("env").and_then(Value::as_str).unwrap_or("");
            let rec_val = rec
                .get("env")
                .and_then(|e| e.get(env_key))
                .map(value_to_py_str)
                .filter(|s| !s.is_empty());
            let val = rec_val.unwrap_or_else(|| {
                docker_conf
                    .get("env")
                    .and_then(Value::as_array)
                    .and_then(|vars| {
                        vars.iter().find_map(|v| {
                            (v.get("key").and_then(Value::as_str) == Some(env_key))
                                .then(|| v.get("default").map(value_to_py_str).unwrap_or_default())
                        })
                    })
                    .unwrap_or_default()
            });
            let cap = rng
                .get("max_ports")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n > 0)
                .unwrap_or(MAX_UDP_PORTS);
            if let Some(expanded) = expand_udp_range(&val, cap) {
                want_ports.extend(expanded);
            }
        }
        let have_ports: BTreeSet<String> = shape
            .get("ports")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(value_to_py_str).collect())
            .unwrap_or_default();
        let missing_ports: BTreeSet<String> = want_ports.difference(&have_ports).cloned().collect();
        if !missing_ports.is_empty() {
            found.push(format!("does not publish port {}", names(&missing_ports)));
        }
    }

    if gated
        && let Some(rp) = shape.get("restart_policy").and_then(Value::as_str)
        && rp != "no"
    {
        found.push(format!(
            "Docker starts it on its own (restart policy {rp}), before the worker has confirmed the LAN fence"
        ));
    }

    // Mounts
    let mut want_mounts = volume_targets(docker_conf.get("volumes"));
    want_mounts.extend(volume_targets(rec.get("volumes")));
    let have_mounts: BTreeSet<String> = shape
        .get("mounts")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(value_to_py_str).collect())
        .unwrap_or_default();
    let missing_mounts: BTreeSet<String> = want_mounts.difference(&have_mounts).cloned().collect();
    if !missing_mounts.is_empty() {
        found.push(format!(
            "has no mount at {}, which the catalog now declares",
            names(&missing_mounts)
        ));
    }

    // Env
    let have_env: BTreeSet<String> = shape
        .get("env_keys")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(value_to_py_str).collect())
        .unwrap_or_default();
    let cmd_str = docker_conf
        .get("command")
        .map(value_to_py_str)
        .unwrap_or_default();
    let in_command: BTreeSet<String> = var_placeholder_re()
        .captures_iter(&cmd_str)
        .map(|c| c[1].to_owned())
        .collect();
    let mut want_env = BTreeSet::new();
    if let Some(vars) = docker_conf.get("env").and_then(Value::as_array) {
        for var in vars {
            let Some(obj) = var.as_object() else {
                continue;
            };
            let Some(key) = obj
                .get("key")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if in_command.contains(key) {
                continue;
            }
            if obj.get("seed_file").is_some_and(crate::present) {
                continue;
            }
            let required = obj
                .get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let default_nonempty = obj
                .get("default")
                .is_some_and(|d| !value_to_py_str(d).is_empty());
            if required || default_nonempty {
                want_env.insert(key.to_owned());
            }
        }
    }
    let missing_env: BTreeSet<String> = want_env.difference(&have_env).cloned().collect();
    if !missing_env.is_empty() {
        found.push(format!(
            "has no {} setting, which the catalog now sets",
            names(&missing_env)
        ));
    }

    // Command
    if let Some(rec_obj) = recorded.and_then(Value::as_object)
        && rec_obj.contains_key("command")
    {
        let mut env = BTreeMap::new();
        if let Some(vars) = docker_conf.get("env").and_then(Value::as_array) {
            for var in vars {
                if let Some(obj) = var.as_object()
                    && let Some(key) = obj.get("key").and_then(Value::as_str)
                {
                    env.insert(
                        key.to_owned(),
                        obj.get("default").map(value_to_py_str).unwrap_or_default(),
                    );
                }
            }
        }
        if let Some(rec_env) = rec_obj.get("env").and_then(Value::as_object) {
            for (k, v) in rec_env {
                env.insert(k.clone(), value_to_py_str(v));
            }
        }
        if let Ok(expected_cmd) = filled_catalog_command(&cmd_str, &env) {
            let rec_cmd = rec_obj.get("command").and_then(Value::as_str);
            if !same_docker_command(rec_cmd, expected_cmd.as_deref()) {
                found.push("runs an older command; the catalog has changed it since".to_owned());
            }
        }
    }

    // Image
    let want_image = custom_image
        .filter(|s| !s.is_empty())
        .or_else(|| image_for(docker_conf, worker_arch))
        .unwrap_or("");
    let have_image = shape.get("image").map(value_to_py_str).unwrap_or_default();
    if gated && !want_image.is_empty() && !have_image.is_empty() && have_image != want_image {
        found.push(format!("runs {have_image}; the catalog pins {want_image}"));
        return found;
    }
    if want_image.starts_with(OWN_IMAGE_PREFIX) && !have_image.is_empty() {
        let (w_repo, w_tag) = split_ref(want_image);
        let (h_repo, h_tag) = split_ref(&have_image);
        if w_repo == h_repo && !w_tag.is_empty() && !h_tag.is_empty() && w_tag != h_tag {
            found.push(format!(
                "runs {h_repo}:{h_tag}; the catalog now pins {w_tag}"
            ));
        }
    }

    found
}
