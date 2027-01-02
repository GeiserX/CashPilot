//! Lead-side deploy spec for a remote worker (**F11**), ported line for line from Go.
//!
//! Sources (CashPilot-Desktop `25918aa`):
//! - `internal/workerapi/client_spec.go:58-165` `BuildDeploySpec`, `:172-201`
//!   `checkWorkerGPUGrant`, `:224-283` `deployEnv`/`prefilled`/`typedValues`/
//!   `missingRequired`/`invalidValues`, `:294-302` `fill`, `:305-334` `parsePort`,
//!   `:339-366` `fenceGatedPorts`, `:368-373` `resources`, `:394-410`
//!   `PerDeviceKeys`/`KeepsIdentity`, `:419-436` `DeviceName`.
//! - `internal/workerapi/client.go:497-512` `StopTimeout`, `DeployTimeout`, `CommandTimeout`.
//! - `internal/catalog/envvalue.go:17-44` `AcceptsValue`, `IsPortRange`.
//! - `internal/catalog/gpu.go:46-171` `GPU.Grant`, `GPUGrants`, `GPUProblems`.
//! - `internal/catalog/netshape.go:36-111` `UDPPortRange.Cap`, `UIBindings`, `ExpandUDPRange`.
//! - `internal/catalog/catalog.go:950-981` `SerialDevice`, `:1077-1080` `IsRetired`,
//!   `:1112-1150` `splitImage`/`HasDigestPin`; `seedfile.go:38-45` `SeedVar`.
//! - `internal/runtime/arch.go:31-63,191-199` `archFamily`, `ImageForArch`.
//! - `internal/services/manager.go:236-252` `imageRef`, `ValidateImage`.
//!
//! [`LeadServiceMeta::from_catalog`] reads one entry of the real catalog
//! (`services/**/*.yml`, loaded by `cashpilot-catalog`) the way Go's `catalog.Load`
//! decodes it into `catalog.Service`.

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::sync::LazyLock;
use std::time::Duration;

/// One volume mount matching Go `workerapi.Mount` (`{"bind": target, "mode": "rw"}`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct MountSpec {
    pub bind: String,
    pub mode: String,
}

/// Go `workerapi.Resources`: only the limits the catalog sets go out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SpecResources {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mem_limit: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mem_reservation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oom_score_adj: Option<i64>,
    #[serde(skip_serializing_if = "is_zero")]
    pub cpu_shares: i64,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

/// One declared catalog env variable (Go `catalog.EnvVar`, the fields a deploy reads).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvVarMeta {
    pub key: String,
    pub label: String,
    pub default: String,
    pub required: bool,
    pub secret: bool,
    pub per_device: bool,
    pub pattern: String,
    pub port_range: bool,
    /// `seed_file` is set (Go `EnvVar.SeedFile != nil`).
    pub seed_file: bool,
}

/// Go `catalog.GPU`: `count` and `rocm` stay raw so a wrong type is a refusal reason.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuMeta {
    pub vendor: String,
    pub count: Option<Value>,
    pub rocm: Option<Value>,
}

/// The catalog entry fields a remote deploy reads (Go `catalog.Service` subset).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LeadServiceMeta {
    pub slug: String,
    pub name: String,
    pub status: String,
    pub custom: bool,
    pub manual_only: bool,
    /// `docker.image`.
    pub default_image: String,
    /// `docker.image_by_arch` (keys `amd64`, `arm64`, `arm`).
    pub arch_images: BTreeMap<String, String>,
    pub env_vars: Vec<EnvVarMeta>,
    /// `docker.ports`, raw mappings (`[ADDRESS:]HOST:CONTAINER[/proto]`).
    pub ports: Vec<String>,
    /// `docker.volumes`, raw mappings (`source:target[:mode]`).
    pub volumes: Vec<String>,
    pub network_mode: String,
    pub cap_add: Vec<String>,
    pub devices: Vec<String>,
    pub privileged: bool,
    pub command: String,
    pub stop_timeout: i64,
    pub fence_gated: bool,
    /// `docker.ui_port`: `(env, port)`.
    pub ui_port: Option<(String, i64)>,
    /// `docker.udp_port_range`: `(env, max_ports)`.
    pub udp_port_range: Option<(String, i64)>,
    pub serial_devices: bool,
    pub resources: SpecResources,
    /// `docker.critical_volumes` targets.
    pub critical_volumes: Vec<String>,
    pub gpu: Option<GpuMeta>,
    pub requirements_gpu: bool,
    pub runtime: String,
}

fn scalar_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn get_str(obj: &Value, key: &str) -> String {
    obj.get(key).map(scalar_string).unwrap_or_default()
}

fn get_bool(obj: &Value, key: &str) -> bool {
    obj.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn get_int(obj: &Value, key: &str) -> i64 {
    obj.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn get_list(obj: &Value, key: &str) -> Vec<String> {
    obj.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().map(scalar_string).collect())
        .unwrap_or_default()
}

/// Go `catalog.CustomPrefix`.
pub const CUSTOM_PREFIX: &str = "custom-";

impl LeadServiceMeta {
    /// Read one real catalog entry as Go `catalog.Load` decodes `catalog.Service`
    /// (`catalog.go:995-1043`): `manual_only` is "no `docker.image` and no native binary".
    pub fn from_catalog(service: &cashpilot_catalog::Service) -> Self {
        Self::from_value(service.data())
    }

    /// [`Self::from_catalog`] over the entry's YAML as a JSON value.
    pub fn from_value(data: &Value) -> Self {
        let empty = Value::Object(Map::new());
        let docker = data.get("docker").unwrap_or(&empty);
        let env_vars = docker
            .get("env")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| EnvVarMeta {
                        key: get_str(item, "key"),
                        label: get_str(item, "label"),
                        default: get_str(item, "default"),
                        required: get_bool(item, "required"),
                        secret: get_bool(item, "secret"),
                        per_device: get_bool(item, "per_device"),
                        pattern: get_str(item, "pattern"),
                        port_range: get_bool(item, "port_range"),
                        seed_file: item.get("seed_file").is_some_and(|v| !v.is_null()),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let arch_images = docker
            .get("image_by_arch")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), scalar_string(v)))
                    .collect()
            })
            .unwrap_or_default();
        let ui_port = docker
            .get("ui_port")
            .filter(|v| v.is_object())
            .map(|v| (get_str(v, "env"), get_int(v, "port")));
        let udp_port_range = docker
            .get("udp_port_range")
            .filter(|v| v.is_object())
            .map(|v| (get_str(v, "env"), get_int(v, "max_ports")));
        let res = docker.get("resources").unwrap_or(&empty);
        let resources = SpecResources {
            mem_limit: get_str(res, "mem_limit"),
            mem_reservation: get_str(res, "mem_reservation"),
            oom_score_adj: res.get("oom_score_adj").and_then(Value::as_i64),
            cpu_shares: get_int(res, "cpu_shares"),
        };
        let critical_volumes = docker
            .get("critical_volumes")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| get_str(v, "target")).collect())
            .unwrap_or_default();
        let gpu = docker
            .get("gpu")
            .filter(|v| v.is_object())
            .map(|g| GpuMeta {
                vendor: get_str(g, "vendor"),
                count: g.get("count").filter(|v| !v.is_null()).cloned(),
                rocm: g.get("rocm").filter(|v| !v.is_null()).cloned(),
            });
        let default_image = get_str(docker, "image");
        let has_native = data
            .get("native")
            .and_then(|n| n.get("binaries"))
            .and_then(Value::as_array)
            .is_some_and(|b| !b.is_empty());
        let slug = get_str(data, "slug");
        Self {
            custom: slug.starts_with(CUSTOM_PREFIX),
            slug,
            name: get_str(data, "name"),
            status: get_str(data, "status"),
            manual_only: default_image.is_empty() && !has_native,
            default_image,
            arch_images,
            env_vars,
            ports: get_list(docker, "ports"),
            volumes: get_list(docker, "volumes"),
            network_mode: get_str(docker, "network_mode"),
            cap_add: get_list(docker, "cap_add"),
            devices: get_list(docker, "devices"),
            privileged: get_bool(docker, "privileged"),
            command: get_str(docker, "command"),
            stop_timeout: get_int(docker, "stop_timeout"),
            fence_gated: get_bool(docker, "fence_gated"),
            ui_port,
            udp_port_range,
            serial_devices: get_bool(docker, "serial_devices"),
            resources,
            critical_volumes,
            gpu,
            requirements_gpu: data.get("requirements").is_some_and(|r| get_bool(r, "gpu")),
            runtime: get_str(docker, "runtime"),
        }
    }

    fn display_name(&self) -> &str {
        &self.name
    }

    /// Go `PerDeviceKeys` (`client_spec.go:394-402`).
    pub fn per_device_keys(&self) -> Vec<String> {
        self.env_vars
            .iter()
            .filter(|v| v.per_device)
            .map(|v| v.key.clone())
            .collect()
    }

    /// Go `KeepsIdentity` (`client_spec.go:406-408`).
    pub fn keeps_identity(&self) -> bool {
        !self.custom && !self.critical_volumes.is_empty()
    }

    /// Go `Service.SeedVar` (`seedfile.go:38-45`).
    pub fn seed_var(&self) -> Option<&EnvVarMeta> {
        self.env_vars
            .iter()
            .find(|v| v.seed_file && !v.key.is_empty())
    }

    /// Go `envLabel` (`lead_workers.go:532-539`).
    pub fn env_label(&self, key: &str) -> String {
        self.env_vars
            .iter()
            .find(|v| v.key == key && !v.label.is_empty())
            .map(|v| v.label.clone())
            .unwrap_or_else(|| key.to_owned())
    }
}

/// Go `workerapi.DeploySpec` (`client.go:50-75`), field for field.
/// Custom `Debug` redacts `env` and `approval`.
#[derive(Clone, Default, PartialEq, Serialize)]
pub struct RemoteDeploySpec {
    pub image: String,
    pub env: BTreeMap<String, String>,
    pub hostname: Option<String>,
    pub ports: BTreeMap<String, Value>,
    pub volumes: BTreeMap<String, MountSpec>,
    pub network_mode: Option<String>,
    pub cap_add: Option<Vec<String>>,
    pub devices: Option<Vec<String>>,
    pub privileged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resources: Option<SpecResources>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub moved_mounts: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub approval: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub replace_existing: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub expected_container: String,
}

impl std::fmt::Debug for RemoteDeploySpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteDeploySpec")
            .field("image", &self.image)
            .field("env", &"<hidden>")
            .field("ports", &self.ports)
            .field("volumes", &self.volumes)
            .field("network_mode", &self.network_mode)
            .field("cap_add", &self.cap_add)
            .field("devices", &self.devices)
            .field("privileged", &self.privileged)
            .field("resources", &self.resources)
            .field("command", &self.command)
            .field("moved_mounts", &self.moved_mounts)
            .field("expected_container", &self.expected_container)
            .field("replace_existing", &self.replace_existing)
            .field(
                "approval",
                &if self.approval.is_empty() {
                    ""
                } else {
                    "<hidden>"
                },
            )
            .finish()
    }
}

/// Go `workerapi.SpecInput` (`client_spec.go:20-44`).
#[derive(Debug, Clone)]
pub struct SpecInput<'a> {
    pub typed: &'a BTreeMap<String, String>,
    pub stored: &'a BTreeMap<String, String>,
    pub local_hostname: &'a str,
    pub device_name: &'a str,
    pub worker_arch: &'a str,
    pub worker_features: &'a [String],
    /// `None` when the worker sent no `gpu_grants`.
    pub worker_gpu_grants: Option<&'a BTreeMap<String, Value>>,
    pub custom_image: &'a str,
}

// ---------------------------------------------------------------------------
// Small Go helpers.

/// Go `strconv.Quote` for the strings these messages quote.
pub fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{b}' => out.push_str("\\v"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c if c.is_control() => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Go `%v` of a YAML scalar decoded into `any`.
fn go_v(v: &Value) -> String {
    match v {
        Value::Null => "<nil>".to_owned(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn go_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace())
}

/// Go `strconv.Atoi` over ASCII digits (with an optional sign); `None` on any error.
fn atoi(s: &str) -> Option<i64> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok()
}

// ---------------------------------------------------------------------------
// Architecture (internal/runtime/arch.go).

/// Go `runtime.ArchFamily` (`arch.go:31-63`): `amd64`, `arm64`, `arm`, or `""`.
pub fn arch_family(machine: &str) -> &'static str {
    match go_trim(machine).to_lowercase().as_str() {
        "x86_64" | "x86-64" | "amd64" => "amd64",
        "aarch64" | "arm64" | "arm64-v8a" | "armv8l" => "arm64",
        "armv7l" | "armv6l" | "armv5l" | "armhf" | "armeabi-v7a" | "arm" => "arm",
        _ => "",
    }
}

/// Go `runtime.ImageForArch` (`arch.go:191-199`).
pub fn image_for_arch(service: &LeadServiceMeta, machine: &str) -> String {
    let family = arch_family(machine);
    if family.is_empty() || service.arch_images.is_empty() {
        return service.default_image.clone();
    }
    match service.arch_images.get(family).map(|s| go_trim(s)) {
        Some(o) if !o.is_empty() => o.to_owned(),
        _ => service.default_image.clone(),
    }
}

// ---------------------------------------------------------------------------
// Image references.

static IMAGE_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        "^",
        r"(?:[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?(?::[0-9]{1,5})?/)?",
        r"[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*",
        r"(?:/[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*)*",
        r"(?::[A-Za-z0-9_][A-Za-z0-9_.-]{0,127})?",
        r"(?:@sha256:[a-f0-9]{64})?",
        "$"
    ))
    .expect("image regex")
});

/// Go `services.ValidateImage` (`manager.go:236-252`). `""` is valid: the catalog image.
pub fn validate_image(image: &str) -> Result<(), String> {
    let image = go_trim(image);
    if !image.is_empty() && (image.len() > 255 || !IMAGE_REF.is_match(image)) {
        return Err("image is not a valid image reference (repository[:tag][@digest])".to_owned());
    }
    Ok(())
}

/// Go `catalog.splitImage` (`catalog.go:1112-1121`).
fn split_image(reference: &str) -> (&str, &str, &str) {
    let (rest, digest) = match reference.find('@') {
        Some(i) => (&reference[..i], &reference[i + 1..]),
        None => (reference, ""),
    };
    let last_slash = rest.rfind('/').map_or(-1, |i| i as isize);
    match rest.rfind(':') {
        Some(c) if c as isize > last_slash => (&rest[..c], &rest[c + 1..], digest),
        _ => (rest, "", digest),
    }
}

/// Go `catalog.HasDigestPin` (`catalog.go:1138-1150`).
pub fn has_digest_pin(image: &str) -> bool {
    let (_, _, digest) = split_image(go_trim(image));
    let Some(hex) = digest.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// ---------------------------------------------------------------------------
// Values.

/// Go `catalog.IsPortRange` (`envvalue.go:35-44`).
pub fn is_port_range(value: &str) -> bool {
    let Some((start, end)) = value.split_once(':') else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match (atoi(start), atoi(end)) {
        (Some(lo), Some(hi)) => digits(start) && digits(end) && 1 <= lo && lo <= hi && hi <= 65535,
        _ => false,
    }
}

/// Go `EnvVar.AcceptsValue` (`envvalue.go:17-30`).
pub fn accepts_value(var: &EnvVarMeta, value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    if !var.pattern.is_empty() {
        match Regex::new(&format!("^(?:{})$", var.pattern)) {
            Ok(re) if re.is_match(value) => {}
            _ => return false,
        }
    }
    !var.port_range || is_port_range(value)
}

/// Go `catalog.IsRetired` (`catalog.go:1077-1080`).
pub fn is_retired(status: &str) -> bool {
    matches!(
        go_trim(status).to_lowercase().as_str(),
        "dead" | "broken" | "dropped"
    )
}

static VAR_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{([0-9A-Za-z_]+)\}").expect("var regex"));

/// Go `fill` (`client_spec.go:294-302`): `${VAR}` becomes its env value; unknown stays.
pub fn fill(template: &str, env: &BTreeMap<String, String>) -> String {
    VAR_PATTERN
        .replace_all(template, |caps: &regex::Captures<'_>| {
            env.get(&caps[1])
                .cloned()
                .unwrap_or_else(|| caps[0].to_owned())
        })
        .into_owned()
}

static PORT_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:([^:]+):)?([0-9]+):([0-9]+)(?:/(tcp|udp))?$").expect("port regex")
});
static IPV4_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])(\.(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])){3}$")
        .expect("ipv4 regex")
});

/// Go `parsePort` (`client_spec.go:309-332`): `"9981:9981"` gives `("9981/tcp", 9981)`,
/// `"127.0.0.1:9980:9980"` gives `("9980/tcp", ["127.0.0.1", 9980])`.
pub fn parse_port(mapping: &str) -> Result<(String, Value), String> {
    let raw = go_trim(mapping);
    let Some(m) = PORT_PATTERN.captures(raw) else {
        return Err(format!(
            "port {} must be HOST:CONTAINER or ADDRESS:HOST:CONTAINER, optionally ending in /tcp or /udp",
            go_quote(raw)
        ));
    };
    // Go Atoi saturates out of range; anything that large is outside 1-65535.
    let num = |s: &str| s.parse::<u64>().unwrap_or(u64::MAX);
    let host = num(&m[2]);
    let container = num(&m[3]);
    if !(1..=65535).contains(&host) || !(1..=65535).contains(&container) {
        return Err(format!("port {} is outside 1-65535", go_quote(raw)));
    }
    let protocol = m.get(4).map_or("tcp", |p| p.as_str());
    let key = format!("{container}/{protocol}");
    match m.get(1) {
        None => Ok((key, Value::from(host))),
        Some(addr) if IPV4_PATTERN.is_match(addr.as_str()) => Ok((
            key,
            Value::Array(vec![Value::from(addr.as_str()), Value::from(host)]),
        )),
        Some(addr) => Err(format!(
            "port {} must bind to an IPv4 address, not {}",
            go_quote(raw),
            go_quote(addr.as_str())
        )),
    }
}

/// Go `catalog.MaxUDPPorts`.
pub const MAX_UDP_PORTS: i64 = 300;

/// Go `UDPPortRange.Cap` (`netshape.go:36-41`).
pub fn udp_cap(max_ports: i64) -> i64 {
    if !(1..=MAX_UDP_PORTS).contains(&max_ports) {
        MAX_UDP_PORTS
    } else {
        max_ports
    }
}

/// Go `catalog.UIBindings` (`netshape.go:54-80`).
pub fn ui_bindings(value: &str) -> Result<Vec<Ipv4Addr>, String> {
    let mut found: Vec<Ipv4Addr> = Vec::new();
    for raw in value.split(',') {
        let mut address = go_trim(raw);
        if address.is_empty() {
            continue;
        }
        if address == "localhost" {
            address = "127.0.0.1";
        }
        let Ok(addr) = address.parse::<Ipv4Addr>() else {
            return Err(format!("{} is not an IPv4 address", go_quote(address)));
        };
        if !found.contains(&addr) {
            found.push(addr);
        }
    }
    if found.is_empty() {
        found.push(Ipv4Addr::LOCALHOST);
    }
    Ok(found)
}

/// Go `catalog.ExpandUDPRange` (`netshape.go:86-111`).
pub fn expand_udp_range(value: &str, limit: i64) -> Result<Vec<i64>, String> {
    let value = go_trim(value);
    if value.is_empty() {
        return Ok(Vec::new());
    }
    if !is_port_range(value) {
        return Err(format!(
            "{} is not a port range start:end with start <= end <= 65535",
            go_quote(value)
        ));
    }
    let (start, end) = value.split_once(':').unwrap_or_default();
    let first = atoi(start).unwrap_or(0);
    let last = atoi(end).unwrap_or(0);
    let n = last - first + 1;
    if n > limit {
        return Err(format!(
            "{} spans {n} ports; at most {limit} can be published, since every published port \
slows the container's start. Choose a range of {limit} ports or fewer, such as {first}:{}, and forward the \
same range on your router",
            go_quote(value),
            (first + limit - 1).min(65535)
        ));
    }
    Ok((first..=last).collect())
}

/// Go `fenceGatedPorts` (`client_spec.go:339-366`).
fn fence_gated_ports(
    service: &LeadServiceMeta,
    env: &BTreeMap<String, String>,
    ports: &mut BTreeMap<String, Value>,
) -> Result<(), String> {
    if let Some((ui_env, ui_port)) = &service.ui_port {
        let addrs = ui_bindings(env.get(ui_env).map_or("", String::as_str))?;
        let mut bindings: Vec<Value> = addrs
            .iter()
            .map(|a| Value::Array(vec![Value::from(a.to_string()), Value::from(*ui_port)]))
            .collect();
        let key = format!("{ui_port}/tcp");
        if bindings.len() == 1 {
            ports.insert(key, bindings.remove(0));
        } else {
            ports.insert(key, Value::Array(bindings));
        }
    }
    if let Some((rng_env, max_ports)) = &service.udp_port_range {
        let list = expand_udp_range(
            env.get(rng_env).map_or("", String::as_str),
            udp_cap(*max_ports),
        )?;
        for p in list {
            ports.insert(format!("{p}/udp"), Value::from(p));
        }
    }
    Ok(())
}

/// Go `catalog.SerialDeviceKey`.
pub const SERIAL_DEVICE_KEY: &str = "SERIAL_DEVICE";

static SERIAL_DEVICE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/dev/tty(?:USB|ACM)[0-9]$").expect("serial regex"));

/// Go `Service.SerialDevice` (`catalog.go:960-972`).
pub fn serial_device(
    service: &LeadServiceMeta,
    env: &BTreeMap<String, String>,
) -> Result<String, String> {
    if !service.serial_devices {
        return Ok(String::new());
    }
    let dev = go_trim(env.get(SERIAL_DEVICE_KEY).map_or("", String::as_str));
    if dev.is_empty() {
        return Ok(String::new());
    }
    if !SERIAL_DEVICE_RE.is_match(dev) {
        return Err(format!(
            "{SERIAL_DEVICE_KEY}={} is not a USB serial receiver (/dev/ttyUSB0-9 or /dev/ttyACM0-9)",
            go_quote(dev)
        ));
    }
    Ok(dev.to_owned())
}

// ---------------------------------------------------------------------------
// GPU (internal/catalog/gpu.go).

const GPU_VENDORS: [&str; 3] = ["nvidia", "amd", "intel"];
const GPU_ENV_PREFIX: &str = "NVIDIA_";
const KFD_DEVICE: &str = "/dev/kfd";

/// Go `gpuCountAll`: `(all, ok)`.
fn gpu_count_all(count: Option<&Value>) -> (bool, bool) {
    match count {
        None => (false, true),
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => (false, n.as_i64() == Some(1)),
        Some(Value::String(s)) => (s == "all", s == "all"),
        Some(_) => (false, false),
    }
}

/// Go `GPUSpec` in the web catalog's shape: `(vendor, all, rocm)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuGrant {
    pub vendor: String,
    pub all: bool,
    pub rocm: bool,
}

/// Go `GPU.Grant` (`gpu.go:63-80`).
fn gpu_grant(g: &GpuMeta) -> Option<GpuGrant> {
    if !GPU_VENDORS.contains(&g.vendor.as_str()) {
        return None;
    }
    let (all, ok) = gpu_count_all(g.count.as_ref());
    if !ok {
        return None;
    }
    let rocm = match &g.rocm {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return None,
    };
    if rocm && g.vendor != "amd" {
        return None;
    }
    Some(GpuGrant {
        vendor: g.vendor.clone(),
        all,
        rocm,
    })
}

/// Go `GPUProblems` (`gpu.go:115-171`).
pub fn gpu_problems(svc: &LeadServiceMeta) -> Vec<String> {
    let mut problems = Vec::new();
    for item in &svc.env_vars {
        if item.key.to_uppercase().starts_with(GPU_ENV_PREFIX) {
            problems.push(format!(
                "docker.env key {}: CashPilot Club sets the {GPU_ENV_PREFIX} variables itself",
                item.key
            ));
        }
    }
    for raw in &svc.devices {
        let first = go_trim(raw).split(':').next().unwrap_or("");
        let path = first.trim_end_matches('/');
        if path == KFD_DEVICE || path == "/dev/dri" || path.starts_with("/dev/dri/") {
            problems.push(format!(
                "docker.devices {path}: a GPU comes only through docker.gpu"
            ));
        }
    }
    let Some(g) = &svc.gpu else {
        return problems;
    };
    if !GPU_VENDORS.contains(&g.vendor.as_str()) {
        problems.push(format!(
            "docker.gpu.vendor must be one of {}, got {}",
            GPU_VENDORS.join(", "),
            go_quote(&g.vendor)
        ));
    }
    if !gpu_count_all(g.count.as_ref()).1 {
        problems.push(format!(
            "docker.gpu.count must be 1 or \"all\", got {}",
            g.count.as_ref().map_or("<nil>".to_owned(), go_v)
        ));
    }
    match &g.rocm {
        Some(Value::Bool(true)) if g.vendor != "amd" => {
            problems.push("docker.gpu.rocm is for vendor amd only".to_owned());
        }
        Some(Value::Bool(_)) | None => {}
        Some(_) => problems.push("docker.gpu.rocm must be true or false".to_owned()),
    }
    if !svc.requirements_gpu {
        problems.push("docker.gpu needs requirements.gpu: true".to_owned());
    }
    let images = std::iter::once(&svc.default_image).chain(svc.arch_images.values());
    for image in images {
        if !has_digest_pin(image) {
            problems.push(
                "docker.gpu needs an image pinned by digest, including each architecture alternative"
                    .to_owned(),
            );
            break;
        }
    }
    if go_trim(&svc.runtime) != "runc" {
        problems.push("docker.gpu needs docker.runtime: runc".to_owned());
    }
    if go_trim(&svc.network_mode).to_lowercase() == "host" {
        problems.push("docker.gpu cannot be used with network_mode: host".to_owned());
    }
    problems
}

/// The grant this computer's catalog would honour for `svc` (Go `GPUGrants([svc])[slug]`).
pub fn catalog_gpu_grant(svc: &LeadServiceMeta) -> Option<GpuGrant> {
    if svc.custom || svc.slug.starts_with(CUSTOM_PREFIX) {
        return None;
    }
    let grant = gpu_grant(svc.gpu.as_ref()?)?;
    if !gpu_problems(svc).is_empty() {
        return None;
    }
    Some(grant)
}

/// The GPU grants of this computer's catalog, by service, as a heartbeat reports them (Go
/// `GPUGrants`). A server checks them before it deploys such a service here.
pub fn gpu_grants(services: &[cashpilot_catalog::Service]) -> Value {
    let grants = services.iter().filter_map(|service| {
        let service = LeadServiceMeta::from_catalog(service);
        let grant = catalog_gpu_grant(&service)?;
        let count = if grant.all { json!("all") } else { json!(1) };
        let grant = json!({"vendor": grant.vendor, "count": count, "rocm": grant.rocm});
        Some((service.slug, grant))
    });
    Value::Object(grants.collect())
}

/// Go `sameGPUGrant` (`client_spec.go:205-221`).
fn same_gpu_grant(raw: Option<&Value>, want: &GpuGrant) -> bool {
    let Some(Value::Object(got)) = raw else {
        return false;
    };
    if got.len() != 3 {
        return false;
    }
    let vendor = got.get("vendor").and_then(Value::as_str).unwrap_or("");
    let Some(rocm) = got.get("rocm").and_then(Value::as_bool) else {
        return false;
    };
    if vendor != want.vendor || rocm != want.rocm {
        return false;
    }
    if want.all {
        return got.get("count").and_then(Value::as_str) == Some("all");
    }
    got.get("count").and_then(Value::as_f64) == Some(1.0)
}

/// Go `checkWorkerGPUGrant` (`client_spec.go:172-201`).
fn check_worker_gpu_grant(
    svc: &LeadServiceMeta,
    custom_image: &str,
    grants: Option<&BTreeMap<String, Value>>,
) -> Result<(), String> {
    if svc.gpu.is_none() {
        return Ok(());
    }
    let name = if svc.name.is_empty() {
        &svc.slug
    } else {
        &svc.name
    };
    if !custom_image.is_empty() {
        return Err(format!(
            "{name} uses a GPU and runs only the catalog image. Clear the Image box"
        ));
    }
    let problems = gpu_problems(svc);
    if !problems.is_empty() {
        return Err(format!(
            "{name} declares a GPU its catalog entry does not describe correctly ({}), so nothing was deployed",
            problems.join("; ")
        ));
    }
    let want = catalog_gpu_grant(svc);
    let raw = grants.and_then(|g| g.get(&svc.slug));
    if let Some(want) = &want
        && same_gpu_grant(raw, want)
    {
        return Ok(());
    }
    if want.is_some() && raw.is_some_and(|r| !r.is_null()) {
        return Err(format!(
            "This worker reported a different GPU grant for {name} than this computer's catalog. \
Update whichever is older, the worker or this app, and wait for the worker's next heartbeat. Nothing was deployed"
        ));
    }
    Err(format!(
        "This worker did not report the catalog GPU grant for {name}. Update the worker and wait for its next heartbeat. Nothing was deployed"
    ))
}

// ---------------------------------------------------------------------------
// Env.

/// Go `prefilled` (`client_spec.go:255-265`).
fn prefilled(value: &str, template: &str, local_hostname: &str) -> bool {
    if value == template {
        return true;
    }
    [local_hostname, "desktop"]
        .iter()
        .any(|name| !name.is_empty() && value == template.replace("{hostname}", name))
}

/// Go `deployEnv` (`client_spec.go:231-249`): declared keys only.
fn deploy_env(vars: &[EnvVarMeta], input: &SpecInput<'_>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for v in vars {
        let mut value = v.default.clone();
        if let Some(stored) = input.stored.get(&v.key).map(|s| go_trim(s))
            && !stored.is_empty()
        {
            value = stored.to_owned();
        }
        if let Some(typed) = input.typed.get(&v.key).map(|s| go_trim(s))
            && !typed.is_empty()
        {
            value = typed.to_owned();
        }
        if v.default.contains("{hostname}") && prefilled(&value, &v.default, input.local_hostname) {
            value = v.default.clone();
        }
        env.insert(v.key.clone(), value);
    }
    for value in env.values_mut() {
        *value = value.replace("{hostname}", input.device_name);
    }
    env
}

/// Go `typedValues` (`client_spec.go:269-278`).
fn typed_values(vars: &[EnvVarMeta], typed: &BTreeMap<String, String>) -> BTreeSet<String> {
    vars.iter()
        .filter(|v| {
            let value = go_trim(typed.get(&v.key).map_or("", String::as_str));
            !value.is_empty() && value != go_trim(&v.default)
        })
        .map(|v| v.key.clone())
        .collect()
}

fn label(v: &EnvVarMeta) -> &str {
    if v.label.is_empty() { &v.key } else { &v.label }
}

/// Go `CheckRemoteWalletDeploy` (`client_spec.go:47-52`).
pub fn check_remote_wallet_deploy(service: &LeadServiceMeta) -> Result<(), String> {
    if service.seed_var().is_some() {
        return Err(format!(
            "{} keeps its wallet seed phrase in a file on the machine that runs it",
            service.display_name()
        ));
    }
    Ok(())
}

/// Go `BuildDeploySpec` (`client_spec.go:58-165`).
pub fn build_deploy_spec(
    svc: &LeadServiceMeta,
    input: &SpecInput<'_>,
) -> Result<RemoteDeploySpec, String> {
    let name = svc.display_name();
    if svc.custom {
        return Err(format!(
            "{name} is a custom service, which runs only on this computer for now"
        ));
    }
    if let Err(err) = check_remote_wallet_deploy(svc) {
        return Err(format!(
            "{err}, so it runs only on this computer for now. Choose This computer in Where. Nothing was deployed"
        ));
    }
    if svc.manual_only || go_trim(&svc.default_image).is_empty() {
        return Err(format!(
            "{name} has no Docker image, so a worker cannot run it"
        ));
    }
    if is_retired(&svc.status) {
        return Err(format!(
            "{name} is no longer available for deployment ({})",
            svc.status
        ));
    }
    let env = deploy_env(&svc.env_vars, input);
    let missing: Vec<&str> = svc
        .env_vars
        .iter()
        .filter(|v| v.required && go_trim(env.get(&v.key).map_or("", String::as_str)).is_empty())
        .map(label)
        .collect();
    if !missing.is_empty() {
        return Err(format!("missing required fields: {}", missing.join(", ")));
    }
    let invalid: Vec<&str> = svc
        .env_vars
        .iter()
        .filter(|v| !accepts_value(v, env.get(&v.key).map_or("", String::as_str)))
        .map(label)
        .collect();
    if !invalid.is_empty() {
        return Err(format!("invalid value for: {}", invalid.join(", ")));
    }
    let custom = go_trim(input.custom_image);
    if !custom.is_empty() && svc.fence_gated {
        return Err(format!(
            "{name} runs only the image the catalog pins, since it holds NET_ADMIN in its own namespace; clear the Image box"
        ));
    }
    check_worker_gpu_grant(svc, custom, input.worker_gpu_grants)?;
    let image = if custom.is_empty() {
        image_for_arch(svc, input.worker_arch)
    } else {
        custom.to_owned()
    };

    let mut ports = BTreeMap::new();
    for mapping in &svc.ports {
        let (key, binding) = parse_port(mapping)
            .map_err(|e| format!("invalid catalog port for {}: {e}", svc.slug))?;
        ports.insert(key, binding);
    }
    if svc.fence_gated {
        if !input.worker_features.iter().any(|f| f == "fence_gated") {
            return Err(format!(
                "this worker is too old to run {} behind the LAN fence. Update the worker first; a node it runs keeps running as it is until then",
                svc.slug
            ));
        }
        fence_gated_ports(svc, &env, &mut ports)
            .map_err(|e| format!("invalid value for {}: {e}. Nothing was deployed", svc.slug))?;
    }

    let mut volumes = BTreeMap::new();
    let mut keys_by_target: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for mapping in &svc.volumes {
        let parts: Vec<&str> = mapping.split(':').collect();
        if parts.len() < 2 {
            continue;
        }
        let mode = parts.get(2).copied().unwrap_or("rw");
        volumes.insert(
            fill(parts[0], &env),
            MountSpec {
                bind: parts[1].to_owned(),
                mode: mode.to_owned(),
            },
        );
        for caps in VAR_PATTERN.captures_iter(parts[0]) {
            keys_by_target
                .entry(parts[1].to_owned())
                .or_default()
                .insert(caps[1].to_owned());
        }
    }
    let typed = typed_values(&svc.env_vars, input.typed);
    let mut moved: Vec<String> = keys_by_target
        .iter()
        .filter(|(_, keys)| keys.iter().any(|k| typed.contains(k)))
        .map(|(target, _)| target.clone())
        .collect();
    moved.sort();

    let mut devices = if svc.devices.is_empty() {
        None
    } else {
        Some(svc.devices.clone())
    };
    let serial = serial_device(svc, &env).map_err(|e| format!("{name}: {e}"))?;
    if !serial.is_empty() {
        devices
            .get_or_insert_with(Vec::new)
            .push(format!("{serial}:{serial}:rw"));
    }
    let r = &svc.resources;
    let resources = if r.mem_limit.is_empty()
        && r.mem_reservation.is_empty()
        && r.oom_score_adj.is_none()
        && r.cpu_shares == 0
    {
        None
    } else {
        Some(r.clone())
    };

    Ok(RemoteDeploySpec {
        image,
        command: if svc.command.is_empty() {
            None
        } else {
            Some(fill(&svc.command, &env))
        },
        env,
        hostname: None,
        ports,
        volumes,
        network_mode: if svc.network_mode.is_empty() {
            None
        } else {
            Some(svc.network_mode.clone())
        },
        cap_add: if svc.cap_add.is_empty() {
            None
        } else {
            Some(svc.cap_add.clone())
        },
        devices,
        privileged: svc.privileged,
        resources,
        moved_mounts: moved,
        approval: String::new(),
        replace_existing: false,
        expected_container: String::new(),
    })
}

// ---------------------------------------------------------------------------
// Names and timeouts.

static UNSAFE_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^a-z0-9-]+").expect("name regex"));

/// Go `workerapi.DeviceName` (`client_spec.go:419-436`).
pub fn device_name(prefix: &str, client_id: &str, worker_id: i64) -> String {
    // Go `strings.ToLower` maps `İ` (U+0130) to a plain `i`; Rust's full mapping gives
    // `i` and a combining dot, which the dash rule below would split off.
    let lowered = prefix.replace('\u{130}', "i").to_lowercase();
    let replaced = UNSAFE_NAME.replace_all(&lowered, "-");
    let mut clean = replaced.trim_matches('-').to_owned();
    if clean.len() > 32 {
        clean = clean[..32].trim_matches('-').to_owned();
    }
    if clean.is_empty() {
        clean = "cashpilot".to_owned();
    }
    let identity = if client_id.is_empty() {
        format!("worker-id:{worker_id}")
    } else {
        client_id.to_owned()
    };
    let digest = hex::encode(Sha256::digest(
        format!("cashpilot-device-name:{identity}").as_bytes(),
    ));
    format!("{clean}-{}", &digest[..8])
}

/// Go `workerapi.StopTimeout` (`client.go:477-482`).
pub fn stop_timeout(catalog_stop_timeout: i64) -> Duration {
    let secs = if catalog_stop_timeout <= 0 {
        30
    } else {
        catalog_stop_timeout
    };
    Duration::from_secs(secs as u64)
}

const START_SETTLE: Duration = Duration::from_secs(120);

/// Go `workerapi.DeployTimeout` (`client.go:490-492`).
pub fn deploy_timeout(catalog_stop_timeout: i64) -> Duration {
    Duration::from_secs(60) + stop_timeout(catalog_stop_timeout) + START_SETTLE
}

/// Go `workerapi.CommandTimeout` (`client.go:497-506`).
pub fn command_timeout(command: &str, catalog_stop_timeout: i64, fence_gated: bool) -> Duration {
    let mut timeout = Duration::from_secs(30);
    if matches!(command, "stop" | "restart" | "remove") {
        timeout += stop_timeout(catalog_stop_timeout);
    }
    if command == "stop" && fence_gated {
        timeout += deploy_timeout(catalog_stop_timeout);
    }
    timeout
}

#[cfg(test)]
mod tests {
    use super::{GpuGrant, same_gpu_grant};
    use serde_json::json;

    /// Go `sameGPUGrant` (`client_spec.go:210-225`): a `count: "all"` grant matches only
    /// the string `"all"`, and `rocm` must be the same boolean.
    #[test]
    fn an_all_gpus_rocm_grant_matches_only_itself() {
        let want = GpuGrant {
            vendor: "amd".to_owned(),
            all: true,
            rocm: true,
        };
        let same = json!({"vendor": "amd", "count": "all", "rocm": true});
        assert!(same_gpu_grant(Some(&same), &want));
        for other in [
            json!({"vendor": "amd", "count": 1, "rocm": true}),
            json!({"vendor": "amd", "count": "all", "rocm": false}),
            json!({"vendor": "amd", "count": "all", "rocm": "true"}),
            json!({"vendor": "nvidia", "count": "all", "rocm": true}),
            json!({"vendor": "amd", "count": "all", "rocm": true, "extra": 1}),
        ] {
            assert!(!same_gpu_grant(Some(&other), &want), "{other}");
        }
        assert!(!same_gpu_grant(None, &want));

        let one = GpuGrant {
            vendor: "amd".to_owned(),
            all: false,
            rocm: true,
        };
        assert!(same_gpu_grant(
            Some(&json!({"vendor": "amd", "count": 1, "rocm": true})),
            &one
        ));
        assert!(!same_gpu_grant(Some(&same), &one));
    }
}
