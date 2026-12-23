//! Deploy rules, command tokenization (CWE-78), dynamic port expansion, copy identity derivation,
//! and LAN-fence gating.
//!
//! Mirrors Go `internal/runtime/runtime.go`, `internal/runtime/copies.go`,
//! `internal/runtime/deviceid.go`, `internal/runtime/lanfence.go`, and `internal/catalog/netshape.go`
//! (`9aeb83bc`).

use crate::catalog_ops::ServiceRecord;
use cashpilot_desktop_app::{FenceStatus, LanFence, PortMapping, RuntimeStatus};
use cashpilot_docker_engine::{
    CatalogDockerSpec, DaemonFacts, SeedFileHint, SettleSignal, is_serial_device,
};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use tokio_util::sync::CancellationToken;

/// Docker network name used by the LAN fence (`internal/runtime/lanfence.go:78`).
pub const FENCE_NETWORK: &str = cashpilot_docker_engine::FENCE_NETWORK;

/// Maximum UDP ports allowed in one `udp_port_range` (`internal/catalog/netshape.go:20`).
pub const MAX_UDP_PORTS: i32 = 300;

/// Environment variable key for USB serial receivers (`internal/catalog/catalog.go:953`).
pub const SERIAL_DEVICE_KEY: &str = "SERIAL_DEVICE";

/// Report whether a service status is retired and cannot be deployed or exported
/// (Go `internal/catalog/catalog.go:1056`: `dead | broken | dropped`).
pub fn is_retired_status(status: &str) -> bool {
    matches!(status, "dead" | "broken" | "dropped")
}

/// Extract [`DaemonFacts`] from [`RuntimeStatus::tools`] populated by `DockerEngine::status()`
/// (N8, M3).
pub fn daemon_facts_from_status(status: &RuntimeStatus) -> DaemonFacts {
    DaemonFacts {
        daemon_host: status.tools.get("daemon.host").cloned().unwrap_or_default(),
        hostname: status
            .tools
            .get("daemon.hostname")
            .cloned()
            .unwrap_or_default(),
        kernel_version: status
            .tools
            .get("daemon.kernel")
            .cloned()
            .unwrap_or_default(),
        architecture: status.tools.get("daemon.arch").cloned().unwrap_or_default(),
        os_type: status
            .tools
            .get("daemon.os_type")
            .cloned()
            .unwrap_or_default(),
    }
}

/// Report whether the LAN fence is actively on and applied.
pub fn fence_is_active(status: &FenceStatus) -> bool {
    status.mode == "on" && status.state == "applied"
}

/// Go `podmanUnsupported` (`lanfence.go`, `go.runtime.fence.podmanUnsupported`).
pub const PODMAN_UNSUPPORTED: &str = "CashPilotClub cannot fence earners off the LAN on Podman yet: its Docker-compatible API does not keep the network settings the fence relies on";
/// Go `fenceOffHint` (`go.runtime.fence.offHint`).
pub const FENCE_OFF_HINT: &str = "Set LAN isolation to off in Settings to deploy on Docker's default bridge instead, without the fence.";
/// Go `fenceGatedHint` (`go.runtime.fence.gatedHint`).
pub const FENCE_GATED_HINT: &str = "This service runs only behind the LAN fence, so setting LAN isolation to off would not let it run. Fix what stops the fence, then try again.";

/// The fence's own words for an apply that did not take (Go `go.runtime.fence.applyFailed`,
/// `applyFailedBackend`).
fn apply_failed_text(status: &FenceStatus) -> String {
    let error = status.error.trim().trim_end_matches('.');
    match (status.backend.trim(), error) {
        (backend, err) if !backend.is_empty() && !err.is_empty() => {
            format!("The LAN fence could not be applied on this machine ({backend}): {err}.")
        }
        _ => "The LAN fence could not be applied on this machine.".to_owned(),
    }
}

fn apply_failed_untouched(error: &str, gated: bool) -> String {
    let hint = if gated {
        FENCE_GATED_HINT
    } else {
        FENCE_OFF_HINT
    };
    // Go go.runtime.fence.applyFailedUntouched.
    format!("{error} The running container was not touched. {hint}")
}

/// The network a bridge-networked earner joins: `None` for the default bridge (fence off
/// or legacy), [`FENCE_NETWORK`] once the fence is applied. With isolation on, the fence is
/// applied first and a fence that cannot be applied refuses the deploy before the running
/// container is touched (Go `networkForDeploy`, `lanfence.go:1045-1072`). `gated` changes
/// only the advice. The answer is the ID of that network, which can be empty for a service
/// that is not `gated`: a gated one is refused then, since its start is bound to the ID.
///
/// A fence that reports no mode (no fence on this build, `UnavailableLanFence`) while the
/// setting is `on` is refused the same way: the owner asked for isolation and none can be
/// given.
pub async fn network_for_deploy(
    fence: &dyn LanFence,
    gated: bool,
    cancel: CancellationToken,
) -> Result<Option<String>, String> {
    let status = fence.status(cancel.clone()).await;
    match status.mode.as_str() {
        "unsupported" => {
            if status.setting == "on" {
                // Go go.runtime.fence.podmanOn.
                return Err(format!(
                    "LAN isolation is set to on, but {PODMAN_UNSUPPORTED}. The running container was not touched. Set LAN isolation to auto or off in Settings to deploy on Podman's default network, without the fence"
                ));
            }
            Ok(None)
        }
        "on" => match fence.reconcile(cancel).await {
            Ok(applied)
                if applied.mode == "on"
                    && applied.state == "applied"
                    && !(gated && applied.network_id.is_empty()) =>
            {
                Ok(Some(applied.network_id))
            }
            Ok(not_applied) => Err(apply_failed_untouched(
                &apply_failed_text(&not_applied),
                gated,
            )),
            Err(err) => Err(apply_failed_untouched(
                &format!("The LAN fence could not be applied on this machine: {err}."),
                gated,
            )),
        },
        "" if status.setting == "on" => {
            Err(apply_failed_untouched(&apply_failed_text(&status), gated))
        }
        _ => Ok(None),
    }
}

/// Explain why a `fence_gated` service cannot be deployed, or `None` when allowed
/// (Go `fenceGateProblem`, `runtime.go:1813-1831`, with its English texts).
pub fn fence_gate_problem(
    svc: &ServiceRecord,
    network_mode: &str,
    fenced_network: Option<&str>,
    os_type: &str,
    fence_mode: &str,
) -> Option<String> {
    if !svc.docker.fence_gated
        || (fenced_network == Some(FENCE_NETWORK) && network_mode == FENCE_NETWORK)
    {
        return None;
    }
    let bridge = network_mode.is_empty() || network_mode == "default" || network_mode == "bridge";
    let why = if !os_type.is_empty() && !os_type.eq_ignore_ascii_case("linux") {
        "the container runtime runs Windows containers, which have no LAN fence".to_owned()
    } else if !bridge && network_mode != FENCE_NETWORK {
        format!("its network mode {network_mode:?} is outside the fence")
    } else if fence_mode == "unsupported" {
        PODMAN_UNSUPPORTED.to_owned()
    } else if fence_mode == "legacy" {
        "LAN isolation is not on yet on this machine. Press \"Turn on isolation\" in the dashboard's notice, which moves the other earners behind the fence, then deploy it again".to_owned()
    } else {
        "LAN isolation is off in Settings. Set it to auto or on, then deploy it again".to_owned()
    };
    // Go go.runtime.fence.gatedRefused.
    Some(format!(
        "{} runs only behind the LAN fence: {why}. The running container was not touched",
        svc.name
    ))
}

/// The `seed_file` entry of `svc`'s seed variable, for the engine (Go `Service.SeedVar`).
pub fn seed_file_hint(svc: &ServiceRecord) -> Option<SeedFileHint> {
    let items = svc.raw["docker"]["env"].as_array()?;
    items.iter().find_map(|item| {
        let seed = item["seed_file"].as_object()?;
        Some(SeedFileHint {
            env_key: item["key"].as_str().unwrap_or("").to_owned(),
            path: seed
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned(),
            key: seed
                .get("key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned(),
            words: seed
                .get("words")
                .and_then(|v| v.as_u64())
                .map(|w| w as usize)
                .unwrap_or(0),
        })
    })
}

/// The catalog's failure signals a check period watches for (Go `failureSignal`,
/// `imageupdate.go:262-285`, over `normalizeSignals`/`ValidSignal`, `catalog.go:888-925`):
/// idle signals, those judged over hours and those with no pattern are left out.
pub fn settle_signals(svc: &ServiceRecord) -> Vec<SettleSignal> {
    let Some(items) = svc.raw["docker"]["health_signals"].as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let state = item["state"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let pattern = item["pattern"].as_str().unwrap_or("").to_owned();
        let window = item["window_hours"].as_f64().unwrap_or(0.0);
        let restart = item["restart"].as_bool().unwrap_or(false);
        if restart && (window <= 0.0 || (!state.is_empty() && state != "failing")) {
            continue;
        }
        let valid = match state.as_str() {
            "" | "failing" | "idle" => true,
            "account_disabled" => {
                !pattern.trim().is_empty()
                    && window == 0.0
                    && Regex::new(&format!("(?i){pattern}")).is_ok()
            }
            _ => false,
        };
        if !valid || state == "idle" || window != 0.0 || pattern.is_empty() {
            continue;
        }
        out.push(SettleSignal {
            means: item["means"].as_str().unwrap_or("").trim().to_owned(),
            pattern,
            unless: item["unless"].as_str().unwrap_or("").to_owned(),
        });
    }
    out
}

/// The tag an image update follows for `svc` on `arch`, or `None` when it names none
/// (Go `FollowRef`, `imageupdate.go:56-79`): a catalog image pinned by digest alone
/// follows `latest`; a custom one pinned so does not float.
pub fn follow_ref(svc: &ServiceRecord, arch: &str) -> Option<String> {
    let image = cashpilot_docker_engine::image_for_arch(&svc.docker, arch);
    if image.is_empty() {
        return None;
    }
    let (name, digest) = image.split_once('@').unwrap_or((image.as_str(), ""));
    let (repo, mut tag) = match name.rfind(':') {
        Some(i) if !name[i..].contains('/') => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    };
    if !digest.is_empty() && tag.is_empty() && svc.custom {
        return None;
    }
    if tag.is_empty() {
        tag = "latest";
    }
    Some(format!("{repo}:{tag}"))
}

/// The values a deploy or a save stores, without a typed wallet seed, and the seed key the
/// store carries over from the stored blob (Go `CredentialsToSave`, `services/wallet.go:40-54`).
/// A service with no seed file keeps its values and gets `""`.
pub fn credentials_to_save(
    svc: &ServiceRecord,
    values: &BTreeMap<String, String>,
) -> (BTreeMap<String, String>, String) {
    match seed_file_hint(svc) {
        Some(hint) if !hint.env_key.is_empty() => {
            let mut out = values.clone();
            out.remove(&hint.env_key);
            (out, hint.env_key)
        }
        _ => (values.clone(), String::new()),
    }
}

/// Split a trusted catalog command template into argv tokens WITHOUT expansion or backslash
/// escaping (Go `internal/runtime/runtime.go:2248-2290`, `tokenizeCommand`). Only space, tab,
/// CR and LF separate tokens; an unterminated quote emits its text as a final token.
pub fn tokenize_command(template: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut in_single = false;
    let mut in_double = false;
    for ch in template.chars() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
        } else if in_double {
            if ch == '"' {
                in_double = false;
            } else {
                cur.push(ch);
            }
        } else if ch == '\'' {
            in_single = true;
            started = true;
        } else if ch == '"' {
            in_double = true;
            started = true;
        } else if matches!(ch, ' ' | '\t' | '\n' | '\r') {
            if started {
                tokens.push(std::mem::take(&mut cur));
                started = false;
            }
        } else {
            cur.push(ch);
            started = true;
        }
    }
    if started {
        tokens.push(cur);
    }
    tokens
}

/// Expand `${VAR}` placeholders in a single pass, leaving unknown `${VAR}` placeholders untouched
/// (Go `internal/runtime/runtime.go:2121-2140`, `substitute`).
pub fn substitute_vars(value: &str, env: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("${")
            && let Some(end) = after.find('}')
        {
            let key = &after[..end];
            let valid_key = !key.is_empty()
                && key.bytes().enumerate().all(|(i, b)| {
                    (b.is_ascii_alphabetic() || b == b'_') || (i > 0 && b.is_ascii_digit())
                });
            if valid_key {
                if let Some(val) = env.get(key) {
                    out.push_str(val);
                } else {
                    out.push_str("${");
                    out.push_str(key);
                    out.push('}');
                }
                rest = &after[end + 1..];
                continue;
            }
        }
        let mut chars = rest.chars();
        if let Some(ch) = chars.next() {
            out.push(ch);
            rest = chars.as_str();
        }
    }
    out
}

/// Build container `Cmd` argv by tokenizing the trusted template FIRST, then substituting
/// `${VAR}` per token (Go `internal/runtime/runtime.go:2236-2246`, CWE-78 fix S3).
pub fn build_command_args(template: &str, env: &BTreeMap<String, String>) -> Vec<String> {
    tokenize_command(template)
        .into_iter()
        .map(|tok| substitute_vars(&tok, env))
        .collect()
}

/// Parse a comma-separated list of IPv4 addresses for `docker.ui_port`
/// (Go `internal/catalog/netshape.go:54-80`, `UIBindings`).
pub fn ui_bindings(value: &str) -> Result<Vec<Ipv4Addr>, String> {
    let mut found = Vec::new();
    for raw in value.split(',') {
        let mut addr_str = raw.trim();
        if addr_str.is_empty() {
            continue;
        }
        if addr_str == "localhost" {
            addr_str = "127.0.0.1";
        }
        let addr: Ipv4Addr = addr_str
            .parse()
            .map_err(|_| format!("{addr_str:?} is not an IPv4 address"))?;
        if !found.contains(&addr) {
            found.push(addr);
        }
    }
    if found.is_empty() {
        found.push(Ipv4Addr::LOCALHOST);
    }
    Ok(found)
}

/// Expand a `"start:end"` UDP port range up to `limit` ports
/// (Go `internal/catalog/netshape.go:86-107`, `ExpandUDPRange`).
pub fn expand_udp_range(value: &str, max_ports: i32) -> Result<Vec<u16>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let limit = if (1..=MAX_UDP_PORTS).contains(&max_ports) {
        max_ports
    } else {
        MAX_UDP_PORTS
    };
    let (start_s, end_s) = trimmed.split_once(':').ok_or_else(|| {
        format!("{trimmed:?} is not a port range start:end with start <= end <= 65535")
    })?;
    let first: u16 = start_s.parse().map_err(|_| {
        format!("{trimmed:?} is not a port range start:end with start <= end <= 65535")
    })?;
    let last: u16 = end_s.parse().map_err(|_| {
        format!("{trimmed:?} is not a port range start:end with start <= end <= 65535")
    })?;
    if first == 0 || first > last {
        return Err(format!(
            "{trimmed:?} is not a port range start:end with start <= end <= 65535"
        ));
    }
    let span = i32::from(last) - i32::from(first) + 1;
    if span > limit {
        return Err(format!(
            "{trimmed:?} spans {span} ports; at most {limit} can be published"
        ));
    }
    Ok((first..=last).collect())
}

/// Build all static, `ui_port`, and `udp_port_range` port mappings for a service
/// (Go `internal/runtime/runtime.go:1689-1782`, `buildServicePorts`).
pub fn build_service_ports(
    docker: &CatalogDockerSpec,
    env: &BTreeMap<String, String>,
) -> Result<Vec<PortMapping>, String> {
    let mut ports = Vec::new();
    for mapping in &docker.ports {
        let (addr_ports, proto) = mapping
            .rsplit_once('/')
            .unwrap_or((mapping.as_str(), "tcp"));
        let (rest, cport_str) = addr_ports
            .rsplit_once(':')
            .ok_or_else(|| format!("malformed port mapping {mapping:?}"))?;
        let container_port: u16 = cport_str
            .parse()
            .map_err(|_| format!("invalid container port in {mapping:?}"))?;
        let (host_ip, hport_str) = match rest.rsplit_once(':') {
            Some((ip, hp)) => (ip.trim_matches(|c| c == '[' || c == ']'), hp),
            None => ("", rest),
        };
        let host_port: u16 = hport_str
            .parse()
            .map_err(|_| format!("invalid host port in {mapping:?}"))?;
        if host_port == 0 || container_port == 0 {
            return Err(format!("port numbers must be positive in {mapping:?}"));
        }
        ports.push(PortMapping {
            host_ip: host_ip.to_owned(),
            host_port,
            container_port,
            protocol: proto.to_owned(),
        });
    }
    if let Some(ui) = &docker.ui_port {
        if ui.port == 0 {
            return Err("ui_port 0 is not a valid port".to_owned());
        }
        let raw = env.get(&ui.env).map(String::as_str).unwrap_or("");
        let addrs = ui_bindings(raw).map_err(|e| format!("{}: {e}", ui.env))?;
        for addr in addrs {
            ports.push(PortMapping {
                host_ip: addr.to_string(),
                host_port: ui.port,
                container_port: ui.port,
                protocol: "tcp".to_owned(),
            });
        }
    }
    if let Some(rng) = &docker.udp_port_range {
        let raw = env.get(&rng.env).map(String::as_str).unwrap_or("");
        let udp = expand_udp_range(raw, rng.max_ports).map_err(|e| format!("{}: {e}", rng.env))?;
        for p in udp {
            ports.push(PortMapping {
                host_ip: String::new(),
                host_port: p,
                container_port: p,
                protocol: "udp".to_owned(),
            });
        }
    }
    Ok(ports)
}

/// Resolve and validate the container environment for `svc`
/// (Go `internal/runtime/runtime.go:1636-1678`, `buildEnv`, and `internal/services/manager.go:1520-1563`).
///
/// - Skips `seed_file` items (wallet seeds live in their file, never in container env; N5).
/// - Passes only catalog-declared keys (orphaned stored credentials never leak; N5).
/// - Keeps a saved or submitted empty value as an empty `KEY=`, except `ui_port` / `udp_port_range` /
///   `pattern` keys keep their default when cleared (m-c).
pub fn build_and_validate_env(
    svc: &ServiceRecord,
    saved: &BTreeMap<String, String>,
    submitted: &BTreeMap<String, String>,
    hostname: &str,
) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    let mut declared = BTreeSet::new();
    let mut keep_default_on_blank = BTreeSet::new();

    for field in &svc.docker.env {
        // N5: a wallet seed lives in its file and never enters the container environment.
        if field.has_seed_file {
            continue;
        }
        declared.insert(field.key.as_str());
        if !field.default.is_empty() {
            let val = if !hostname.is_empty() && field.default.contains("{hostname}") {
                field.default.replace("{hostname}", hostname)
            } else {
                field.default.clone()
            };
            env.insert(field.key.clone(), val);
        }
        if !field.pattern.is_empty() {
            keep_default_on_blank.insert(field.key.as_str());
        }
    }
    if let Some(ui) = &svc.docker.ui_port {
        keep_default_on_blank.insert(ui.env.as_str());
    }
    if let Some(rng) = &svc.docker.udp_port_range {
        keep_default_on_blank.insert(rng.env.as_str());
    }

    // Apply saved credentials (only declared non-seed keys).
    for (k, v) in saved {
        if !declared.contains(k.as_str()) {
            continue;
        }
        if keep_default_on_blank.contains(k.as_str()) && v.trim().is_empty() && env.contains_key(k)
        {
            continue;
        }
        // A saved empty value replaces the default and stays as `KEY=` with an empty
        // value: Go passes the stored map as is (`app_credentials.go:99-100`) and
        // `buildEnv` sets every declared override (`runtime.go:1673-1678`), so a command
        // placeholder becomes an empty argument (`runtime.go:2132-2139,2236-2246`).
        // Go expands `{hostname}` in every value, saved ones too (`runtime.go:1679-1685`).
        let val = if !hostname.is_empty() && v.contains("{hostname}") {
            v.replace("{hostname}", hostname)
        } else {
            v.clone()
        };
        env.insert(k.clone(), val);
    }

    // Apply submitted values (m-c: an explicit empty string replaces a non-protected default
    // and stays in the environment as `KEY=`, Go `runtime.go:1673-1678`).
    for (k, v) in submitted {
        if !declared.contains(k.as_str()) {
            continue;
        }
        if keep_default_on_blank.contains(k.as_str()) && v.trim().is_empty() && env.contains_key(k)
        {
            continue;
        }
        let val = if !hostname.is_empty() && v.contains("{hostname}") {
            v.replace("{hostname}", hostname)
        } else {
            v.clone()
        };
        env.insert(k.clone(), val);
    }

    // Validate required non-seed settings and patterns (Go manager.go:1520-1545).
    for field in &svc.docker.env {
        if field.has_seed_file {
            continue;
        }
        let val = env.get(&field.key).map(String::as_str).unwrap_or("");
        if field.required && val.trim().is_empty() {
            return Err(format!(
                "missing required setting {} for {}",
                field.key, svc.name
            ));
        }
        if !field.pattern.is_empty() && !val.trim().is_empty() {
            let pat = format!("^(?:{})$", field.pattern);
            let re = Regex::new(&pat)
                .map_err(|e| format!("invalid catalog pattern for {}: {e}", field.key))?;
            if !re.is_match(val) {
                return Err(format!(
                    "setting {} for {} does not match required format",
                    field.key, svc.name
                ));
            }
        }
    }

    // Validate published ui_port / udp_port_range values early (Go checkPublished).
    let _ = build_service_ports(&svc.docker, &env)?;

    Ok(env)
}

/// Resolve and validate `SERIAL_DEVICE` when `docker.serial_devices: true`
/// (Go `internal/catalog/catalog.go:949-961`, `internal/runtime/runtime.go:1907-1922`).
pub fn resolve_serial_device(
    svc: &ServiceRecord,
    env: &BTreeMap<String, String>,
    instance: u32,
) -> Result<Option<String>, String> {
    if !svc.docker.serial_devices {
        return Ok(None);
    }
    let dev = env.get(SERIAL_DEVICE_KEY).map(|s| s.trim()).unwrap_or("");
    if dev.is_empty() {
        return Ok(None);
    }
    if !is_serial_device(dev) {
        return Err(format!(
            "{SERIAL_DEVICE_KEY}={dev:?} is not a USB serial receiver (/dev/ttyUSB0-9 or /dev/ttyACM0-9)"
        ));
    }
    if instance > 1 {
        return Err(format!(
            "{} can only map a USB serial receiver on its primary copy",
            svc.name
        ));
    }
    Ok(Some(format!("{dev}:{dev}:rw")))
}

/// Apply Go's `copyEnv` (`internal/runtime/copies.go:70-83`) and `renameDeviceIDs`
/// (`internal/runtime/deviceid.go:50-77`) for copy `instance > 1`.
pub fn apply_copy_env(
    svc: &ServiceRecord,
    env: &mut BTreeMap<String, String>,
    instance: u32,
) -> Result<(), String> {
    if instance <= 1 {
        return Ok(());
    }
    for field in &svc.docker.env {
        if field.default.contains("{hostname}")
            && let Some(val) = env.get(&field.key)
            && !val.is_empty()
        {
            env.insert(field.key.clone(), format!("{val}-{instance}"));
        }
    }
    rename_device_ids(svc, env, &instance.to_string())
}

/// Derive a per-copy device ID using SHAKE-256 of `"<id>-<seed>"`, matching Go
/// `internal/runtime/deviceid.go:27-44` (`copyDeviceID`) byte-for-byte.
pub fn copy_device_id(device_id: &str, seed: &str, pattern: &str) -> Result<String, String> {
    if device_id.is_empty() {
        return Err("device ID is empty".to_owned());
    }
    let all_lower_hex = device_id
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let all_upper_hex = device_id
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b));
    if !all_lower_hex && !all_upper_hex {
        return Err("device ID must be hexadecimal in a single case".to_owned());
    }
    let input = format!("{device_id}-{seed}");
    let out_bytes = device_id.len().div_ceil(2);
    let digest = shake256(input.as_bytes(), out_bytes);
    let mut derived = String::with_capacity(out_bytes * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut derived, "{b:02x}");
    }
    derived.truncate(device_id.len());
    // Python str.isupper / Go check: at least one letter and no lowercase letter.
    let has_upper = device_id.chars().any(|c| c.is_ascii_uppercase());
    let has_lower = device_id.chars().any(|c| c.is_ascii_lowercase());
    if has_upper && !has_lower {
        derived = derived.to_ascii_uppercase();
    }
    if !pattern.is_empty() {
        let pat = format!("^(?:{pattern})$");
        let re = Regex::new(&pat).map_err(|_| "derived device ID pattern invalid".to_owned())?;
        if !re.is_match(&derived) {
            return Err("derived device ID did not match catalog pattern".to_owned());
        }
    }
    Ok(derived)
}

/// Derive new values for every `per_device: true` env key and replace occurrences across `env`
/// (Go `internal/runtime/deviceid.go:50-77`).
pub fn rename_device_ids(
    svc: &ServiceRecord,
    env: &mut BTreeMap<String, String>,
    seed: &str,
) -> Result<(), String> {
    let mut renamed = Vec::new();
    for field in &svc.docker.env {
        if !field.per_device {
            continue;
        }
        let old = env.get(&field.key).cloned().unwrap_or_default();
        if old.is_empty() {
            if field.required {
                return Err(format!(
                    "missing required per-device setting {} for copy",
                    field.key
                ));
            }
            continue;
        }
        let derived = copy_device_id(&old, seed, &field.pattern)?;
        renamed.push((old, derived));
    }
    if !renamed.is_empty() {
        for val in env.values_mut() {
            for (old, derived) in &renamed {
                *val = val.replace(old, derived);
            }
        }
    }
    Ok(())
}

/// Pure safe Rust SHAKE-256 (FIPS 202, rate = 136 bytes, domain separator = 0x1F).
pub fn shake256(input: &[u8], out_len: usize) -> Vec<u8> {
    const RATE: usize = 136;
    let mut state = [0u64; 25];

    // Absorb full blocks.
    let mut offset = 0;
    while offset + RATE <= input.len() {
        absorb_block(&mut state, &input[offset..offset + RATE]);
        keccak_f1600(&mut state);
        offset += RATE;
    }

    // Pad final block (SHAKE domain suffix 0x1F .. 0x80).
    let mut block = [0u8; RATE];
    let rem = input.len() - offset;
    block[..rem].copy_from_slice(&input[offset..]);
    block[rem] ^= 0x1F;
    block[RATE - 1] ^= 0x80;
    absorb_block(&mut state, &block);
    keccak_f1600(&mut state);

    // Squeeze.
    let mut out = Vec::with_capacity(out_len);
    while out.len() < out_len {
        let mut buf = [0u8; RATE];
        for (i, lane) in state[..RATE / 8].iter().enumerate() {
            buf[i * 8..(i + 1) * 8].copy_from_slice(&lane.to_le_bytes());
        }
        let take = (out_len - out.len()).min(RATE);
        out.extend_from_slice(&buf[..take]);
        if out.len() < out_len {
            keccak_f1600(&mut state);
        }
    }
    out
}

fn absorb_block(state: &mut [u64; 25], block: &[u8]) {
    for (i, chunk) in block.as_chunks::<8>().0.iter().enumerate() {
        state[i] ^= u64::from_le_bytes(*chunk);
    }
}

fn keccak_f1600(a: &mut [u64; 25]) {
    const RC: [u64; 24] = [
        0x0000_0000_0000_0001,
        0x0000_0000_0000_8082,
        0x8000_0000_0000_808a,
        0x8000_0000_8000_8000,
        0x0000_0000_0000_808b,
        0x0000_0000_8000_0001,
        0x8000_0000_8000_8081,
        0x8000_0000_0000_8009,
        0x0000_0000_0000_008a,
        0x0000_0000_0000_0088,
        0x0000_0000_8000_8009,
        0x0000_0000_8000_000a,
        0x0000_0000_8000_808b,
        0x8000_0000_0000_008b,
        0x8000_0000_0000_8089,
        0x8000_0000_0000_8003,
        0x8000_0000_0000_8002,
        0x8000_0000_0000_0080,
        0x0000_0000_0000_800a,
        0x8000_0000_8000_000a,
        0x8000_0000_8000_8081,
        0x8000_0000_0000_8080,
        0x0000_0000_8000_0001,
        0x8000_0000_8000_8008,
    ];
    const RHO: [u32; 25] = [
        0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56,
        14,
    ];
    const PI: [usize; 25] = [
        0, 10, 20, 5, 15, 16, 1, 11, 21, 6, 7, 17, 2, 12, 22, 23, 8, 18, 3, 13, 14, 24, 9, 19, 4,
    ];

    for &rc in &RC {
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20];
        }
        let mut d = [0u64; 5];
        for x in 0..5 {
            d[x] = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
        }
        for i in 0..25 {
            a[i] ^= d[i % 5];
        }
        let mut b = [0u64; 25];
        for i in 0..25 {
            b[PI[i]] = a[i].rotate_left(RHO[i]);
        }
        for y in (0..25).step_by(5) {
            for x in 0..5 {
                a[y + x] = b[y + x] ^ ((!b[y + (x + 1) % 5]) & b[y + (x + 2) % 5]);
            }
        }
        a[0] ^= rc;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A saved `{hostname}` template resolves like a submitted one, as Go expands every
    /// value (`runtime.go:1679-1685`), so a deploy with no new value keeps `rack-node1`.
    #[test]
    fn saved_hostname_templates_expand_like_submitted_ones() {
        let svc = ServiceRecord {
            slug: "example".to_owned(),
            name: "Example".to_owned(),
            category: "bandwidth".to_owned(),
            status: "active".to_owned(),
            description: String::new(),
            short_description: String::new(),
            custom: false,
            docker: cashpilot_docker_engine::CatalogDockerSpec {
                image: "example/app:1".to_owned(),
                env: vec![cashpilot_docker_engine::CatalogEnvField {
                    key: "DEVICE_NAME".to_owned(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            raw: serde_json::Value::Null,
        };
        let saved = BTreeMap::from([("DEVICE_NAME".to_owned(), "rack-{hostname}".to_owned())]);
        let env = build_and_validate_env(&svc, &saved, &BTreeMap::new(), "node1").unwrap();
        assert_eq!(env["DEVICE_NAME"], "rack-node1");
        let submitted = BTreeMap::from([("DEVICE_NAME".to_owned(), "fixed".to_owned())]);
        let env = build_and_validate_env(&svc, &saved, &submitted, "node1").unwrap();
        assert_eq!(env["DEVICE_NAME"], "fixed");
    }

    /// A saved empty value replaces a default and stays as an empty `KEY=` on a deploy with
    /// no new values, as Go's `buildEnv` sets it (`runtime.go:1673-1678`); a key with a
    /// pattern keeps its default.
    #[test]
    fn saved_empty_value_stays_empty_except_protected() {
        let svc = ServiceRecord {
            slug: "example".to_owned(),
            name: "Example".to_owned(),
            category: "bandwidth".to_owned(),
            status: "active".to_owned(),
            description: String::new(),
            short_description: String::new(),
            custom: false,
            docker: cashpilot_docker_engine::CatalogDockerSpec {
                image: "example/app:1".to_owned(),
                env: vec![
                    cashpilot_docker_engine::CatalogEnvField {
                        key: "DEVICE_NAME".to_owned(),
                        default: "cashpilot-{hostname}".to_owned(),
                        ..Default::default()
                    },
                    cashpilot_docker_engine::CatalogEnvField {
                        key: "HOME".to_owned(),
                        default: "/data".to_owned(),
                        pattern: ".+".to_owned(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            raw: serde_json::Value::Null,
        };
        let saved = BTreeMap::from([
            ("DEVICE_NAME".to_owned(), String::new()),
            ("HOME".to_owned(), String::new()),
        ]);
        let env = build_and_validate_env(&svc, &saved, &BTreeMap::new(), "node1").unwrap();
        assert_eq!(
            env.get("DEVICE_NAME").map(String::as_str),
            Some(""),
            "{env:?}"
        );
        assert_eq!(env["HOME"], "/data");
    }

    /// The real Honeygain entry, cleared device name: Go keeps `HONEYGAIN_DEVICE_NAME=` in the
    /// environment and hands `-device` an empty argument (`runtime.go:1673-1678`,
    /// `runtime.go:2132-2139,2236-2246,2302-2307`), never the literal placeholder. Both the
    /// submitted clear and the saved clear (`app_credentials.go:99-100`) take that path.
    #[test]
    fn cleared_device_name_is_an_empty_argument_and_empty_env_entry() {
        let services_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
        let catalog = std::sync::Arc::new(cashpilot_catalog::Catalog::load(&services_dir).unwrap());
        let hg = crate::catalog_ops::DesktopCatalogProvider::new(catalog)
            .get("honeygain")
            .expect("real catalog has honeygain");
        let account = BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "alice@example.com".to_owned()),
            (
                "HONEYGAIN_PASSWORD".to_owned(),
                "not-a-real-value".to_owned(),
            ),
        ]);
        let mut cleared = account.clone();
        cleared.insert("HONEYGAIN_DEVICE_NAME".to_owned(), String::new());
        let cases = [
            ("submitted", BTreeMap::new(), cleared.clone()),
            ("saved", cleared, BTreeMap::new()),
        ];
        for (path, saved, submitted) in cases {
            let env = build_and_validate_env(&hg, &saved, &submitted, "node1").unwrap();
            let spec = crate::build_deploy_spec(
                &hg,
                &hg.docker.image,
                &env,
                1,
                &crate::DeployOptions::default(),
                &cashpilot_docker_engine::HostGpus::default(),
                None,
                "off",
                "linux",
            )
            .unwrap();
            let device = spec
                .command
                .iter()
                .position(|a| a == "-device")
                .expect("honeygain command has -device");
            assert_eq!(
                spec.command.get(device + 1).map(String::as_str),
                Some(""),
                "{path} clear: argument after -device: {:?}",
                spec.command
            );
            let env_list: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
            assert!(
                env_list.iter().any(|e| e == "HONEYGAIN_DEVICE_NAME="),
                "{path} clear: environment: {env_list:?}"
            );
        }
    }

    /// Fixed vectors from Go `copyDeviceID` (`internal/runtime/deviceid.go:27-44`), generated
    /// by Go itself (see `tests/fixtures/README.md`). They cover lower, upper, digits-only and
    /// one-character ids, and a 320-hex id that forces multi-block absorb and squeeze.
    #[test]
    fn copy_device_id_matches_go_fixed_vectors() {
        let fixture = include_str!("../tests/fixtures/go_copy_device_ids.txt");
        let mut checked = 0;
        for line in fixture.lines() {
            let mut parts = line.split(' ');
            let (id, seed, want) = (
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap(),
            );
            assert_eq!(
                copy_device_id(id, seed, "").as_deref(),
                Ok(want),
                "copyDeviceID({id}, {seed})"
            );
            checked += 1;
        }
        assert_eq!(checked, 30);
        // Go refuses these the same way (deviceIDShape, and the pattern check at :37-42).
        for bad in ["", "DeadBeef", "xyz", "12-34"] {
            assert!(
                copy_device_id(bad, "2", "").is_err(),
                "{bad:?} must be refused"
            );
        }
        assert!(copy_device_id("deadbeef", "2", "[A-F]+").is_err());
    }

    #[test]
    fn shake256_matches_nist_empty_vector() {
        // NIST FIPS 202 SHAKE256("", 32):
        // 46b9dd2b0ba88d13233b3feb743eeb243fcd52ea62b81b82b50c27646ed5762f
        let out = shake256(b"", 32);
        let hex: String = out.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "46b9dd2b0ba88d13233b3feb743eeb243fcd52ea62b81b82b50c27646ed5762f"
        );
    }

    #[test]
    fn cwe78_command_tokenizes_before_substitution_and_preserves_unknown_vars() {
        let mut env = BTreeMap::new();
        env.insert("HONEYGAIN_EMAIL".to_owned(), "alice@example.com".to_owned());
        env.insert(
            "HONEYGAIN_PASSWORD".to_owned(),
            "pa ss 'quote' -device evil".to_owned(),
        );
        let args = build_command_args(
            "-tou-accept -email ${HONEYGAIN_EMAIL} -pass ${HONEYGAIN_PASSWORD} -extra ${UNKNOWN}",
            &env,
        );
        assert_eq!(
            args,
            vec![
                "-tou-accept",
                "-email",
                "alice@example.com",
                "-pass",
                "pa ss 'quote' -device evil",
                "-extra",
                "${UNKNOWN}",
            ]
        );
    }

    #[test]
    fn ui_bindings_and_udp_range_enforce_go_rules() {
        assert_eq!(ui_bindings("").unwrap(), vec![Ipv4Addr::LOCALHOST]);
        assert_eq!(
            ui_bindings("localhost, 127.0.0.1, 192.168.1.5").unwrap(),
            vec![Ipv4Addr::LOCALHOST, Ipv4Addr::new(192, 168, 1, 5)]
        );
        assert!(ui_bindings("::1").is_err());
        assert_eq!(
            expand_udp_range("23000:23002", 300).unwrap(),
            vec![23000, 23001, 23002]
        );
        assert!(expand_udp_range("23000:23400", 300).is_err());
        assert!(expand_udp_range("23005:23000", 300).is_err());
    }
}
