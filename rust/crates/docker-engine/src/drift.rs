//! Container shape inspection and drift detection (R41, S24).
//!
//! Mirrors Go `internal/runtime/container_drift.go` (`9aeb83bc`):
//! compares what a running managed container was created with (`ContainerShape`)
//! against what a redeploy from the current catalog would build, and computes the
//! byte-compatible 16-hex-character `shape_fingerprint` used by `IgnoreDrift`.

use crate::gpu::{GpuGrant, KFD_DEVICE, is_allowed_render_node};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Prefix of CashPilot's own images whose tags are pinned in the catalog.
pub const OWN_IMAGE_PREFIX: &str = "drumsergio/cashpilot-";

/// Label set by exported compose files or the web worker (never by Desktop deploy).
pub const LABEL_DEPLOYED_BY: &str = "cashpilot.deployed-by";

/// Podman's default capability set (mirrors Go `podmanDefaultCaps`).
const PODMAN_DEFAULT_CAPS: &[&str] = &[
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "FSETID",
    "KILL",
    "NET_BIND_SERVICE",
    "SETFCAP",
    "SETGID",
    "SETPCAP",
    "SETUID",
    "SYS_CHROOT",
];

/// Defined beside the `ContainerRuntime` trait that reads it.
pub use cashpilot_desktop_app::ContainerShape;

/// Catalog environment variable metadata judged by drift detection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEnvField {
    pub key: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: String,
    #[serde(default, skip_serializing)]
    pub secret: bool,
    #[serde(default, skip_serializing)]
    pub pattern: String,
    #[serde(default, skip_serializing)]
    pub per_device: bool,
    #[serde(default, skip_serializing)]
    pub has_seed_file: bool,
}

/// Catalog UI port declaration (matches Go `internal/catalog/netshape.go:23-26`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogUiPort {
    #[serde(default)]
    pub env: String,
    pub port: u16,
}

/// Catalog UDP port range declaration (matches Go `internal/catalog/netshape.go:30-33`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogUdpPortRange {
    #[serde(default)]
    pub env: String,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub max_ports: i32,
}

fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

/// Subset of a catalog service's `docker` section judged by `shape_drift` and `shape_fingerprint`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogDockerSpec {
    pub image: String,
    #[serde(default)]
    pub image_by_arch: BTreeMap<String, String>,
    #[serde(default)]
    pub cap_add: Vec<String>,
    #[serde(default)]
    pub devices: Vec<String>,
    #[serde(default)]
    pub privileged: bool,
    #[serde(default)]
    pub entrypoint: Vec<String>,
    #[serde(default)]
    pub network_mode: String,
    #[serde(default)]
    pub ports: Vec<String>,
    #[serde(default)]
    pub volumes: Vec<String>,
    #[serde(default)]
    pub env: Vec<CatalogEnvField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_port: Option<CatalogUiPort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp_port_range: Option<CatalogUdpPortRange>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub runtime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<GpuGrant>,
    #[serde(default)]
    pub serial_devices: bool,
    #[serde(default, skip_serializing)]
    pub fence_gated: bool,
    #[serde(default, skip_serializing)]
    pub command: String,
    #[serde(default, skip_serializing)]
    pub mem_limit: String,
    #[serde(default, skip_serializing)]
    pub mem_reservation: String,
    #[serde(default, skip_serializing)]
    pub oom_score_adj: Option<i64>,
    #[serde(default, skip_serializing)]
    pub cpu_shares: i64,
    #[serde(default, skip_serializing)]
    pub init: Option<bool>,
    #[serde(default, skip_serializing)]
    pub stop_timeout: i32,
    #[serde(default, skip_serializing)]
    pub volume_per_copy: bool,
    /// Presence flags matching Go YAML unmarshaling (`[]` vs `null` in `ShapeFingerprint`).
    #[serde(default, skip_serializing)]
    pub image_by_arch_present: bool,
    #[serde(default, skip_serializing)]
    pub cap_add_present: bool,
    #[serde(default, skip_serializing)]
    pub devices_present: bool,
    #[serde(default, skip_serializing)]
    pub entrypoint_present: bool,
    #[serde(default, skip_serializing)]
    pub ports_present: bool,
    #[serde(default, skip_serializing)]
    pub volumes_present: bool,
}

/// Default container stop grace period in seconds (Go `internal/runtime/mounts.go:19`).
pub const DEFAULT_STOP_TIMEOUT_SECS: u32 = 30;

impl CatalogDockerSpec {
    /// Report whether this container publishes any host port (Go `internal/catalog/netshape.go:46-48`).
    /// Whether the service joins Docker's default bridge: no `network_mode`, `default` or
    /// `bridge` (the earners the LAN fence covers, Go `runtime.go:464`).
    pub fn bridge_network(&self) -> bool {
        let mode = self.network_mode.trim();
        mode.is_empty() || mode == "default" || mode == "bridge"
    }

    pub fn publishes_ports(&self) -> bool {
        !self.ports.is_empty() || self.ui_port.is_some() || self.udp_port_range.is_some()
    }

    /// Report whether each copy mounts its own named volumes (Go `internal/catalog/catalog.go:1314-1316`).
    pub fn per_copy_volumes(&self) -> bool {
        self.volume_per_copy
            && !self.volumes.is_empty()
            && self
                .volumes
                .iter()
                .all(|m| named_volume_source(m).is_some())
    }

    /// Volume mappings as copy `instance` mounts them (Go `internal/catalog/catalog.go:1329-1339`).
    pub fn copy_volumes(&self, instance: u32) -> Vec<String> {
        if instance <= 1 || !self.per_copy_volumes() {
            return self.volumes.clone();
        }
        self.volumes
            .iter()
            .map(|mapping| {
                if let Some(src) = named_volume_source(mapping) {
                    format!("{src}-{instance}{}", &mapping[src.len()..])
                } else {
                    mapping.clone()
                }
            })
            .collect()
    }

    /// Named volumes owned exclusively by copy `instance` (Go `internal/catalog/catalog.go:1344-1354`).
    pub fn own_copy_volumes(&self, instance: u32) -> Vec<String> {
        if instance <= 1 || !self.per_copy_volumes() {
            return Vec::new();
        }
        self.volumes
            .iter()
            .filter_map(|mapping| {
                named_volume_source(mapping).map(|src| format!("{src}-{instance}"))
            })
            .collect()
    }

    /// Grace period in seconds for stopping this service (Go `internal/runtime/mounts.go:23-28`).
    pub fn stop_timeout_seconds(&self) -> u32 {
        if self.stop_timeout > 0 {
            self.stop_timeout as u32
        } else {
            DEFAULT_STOP_TIMEOUT_SECS
        }
    }

    /// Report whether the catalog explicitly opted out of Docker init (`docker.init: false`).
    pub fn disables_init(&self) -> bool {
        self.init == Some(false)
    }
}

fn named_volume_source(mapping: &str) -> Option<&str> {
    let (src, _rest) = mapping.split_once(':')?;
    if src.is_empty()
        || src.starts_with('/')
        || src.starts_with('.')
        || src.starts_with('~')
        || src.starts_with('$')
    {
        return None;
    }
    Some(src)
}

/// Compare `shape` against what a redeploy of `spec` would build today.
///
/// Returns an empty `Vec` when the container matches.
pub fn shape_drift(
    spec: &CatalogDockerSpec,
    shape: &ContainerShape,
    custom_image: &str,
) -> Vec<String> {
    let mut found = Vec::new();

    // 1. Capabilities (only judged on hardened containers that drop capabilities).
    if !shape.cap_drop.is_empty() {
        let want: BTreeSet<String> = cap_names(&spec.cap_add).into_iter().collect();
        let have = held_caps(shape);
        let missing: Vec<String> = want.difference(&have).cloned().collect();
        if !missing.is_empty() {
            found.push(format!("missing capability: {}", missing.join(", ")));
        }
        let have_added: BTreeSet<String> = cap_names(&shape.cap_add).into_iter().collect();
        let extra: Vec<String> = have_added.difference(&want).cloned().collect();
        if !extra.is_empty() {
            found.push(format!("extra capability: {}", extra.join(", ")));
        }
    }

    // 2. Devices & GPU grants.
    let want_devices: BTreeSet<String> = spec
        .devices
        .iter()
        .filter_map(|raw| {
            let t = device_target(raw);
            (!t.is_empty()).then_some(t)
        })
        .collect();
    let mut have_devices: BTreeSet<String> = shape.devices.iter().cloned().collect();
    let missing_devices: Vec<String> = want_devices.difference(&have_devices).cloned().collect();
    if !missing_devices.is_empty() {
        found.push(format!("missing device: {}", missing_devices.join(", ")));
    }

    let nvidia_grant = spec.gpu.as_ref().is_some_and(|g| g.vendor == "nvidia");
    let mut gpu_devices = BTreeSet::new();
    if let Some(grant) = spec.gpu.as_ref()
        && !nvidia_grant
    {
        have_devices.retain(|d| {
            if is_allowed_render_node(d) || (grant.wants_rocm() && d == KFD_DEVICE) {
                gpu_devices.insert(d.clone());
                false
            } else {
                true
            }
        });
    }
    if spec.serial_devices {
        have_devices.retain(|d| !is_serial_device(d));
    }
    let extra_devices: Vec<String> = have_devices.difference(&want_devices).cloned().collect();
    if !extra_devices.is_empty() {
        found.push(format!("extra device: {}", extra_devices.join(", ")));
    }

    let have_gpu: BTreeSet<String> = shape.gpu.iter().cloned().collect();
    let mut want_gpu = BTreeSet::new();
    if nvidia_grant {
        want_gpu.insert("nvidia".to_owned());
    }
    let extra_gpu: Vec<String> = have_gpu.difference(&want_gpu).cloned().collect();
    if !extra_gpu.is_empty() {
        found.push(format!("extra GPU driver: {}", extra_gpu.join(", ")));
    }
    if let Some(grant) = spec.gpu.as_ref() {
        let has_render = gpu_devices.iter().any(|d| is_allowed_render_node(d));
        if (nvidia_grant && !have_gpu.contains("nvidia")) || (!nvidia_grant && !has_render) {
            found.push("missing GPU grant".to_owned());
        } else if grant.wants_rocm() && !gpu_devices.contains(KFD_DEVICE) {
            found.push(format!("missing device: {KFD_DEVICE}"));
        }
    }

    // 3. Runtime.
    let want_rt = spec.runtime.trim();
    if !want_rt.is_empty() && !shape.runtime.is_empty() && shape.runtime != want_rt {
        found.push(format!("runtime is {}, expected {want_rt}", shape.runtime));
    }

    // 4. Privileged.
    if shape.privileged && !spec.privileged {
        found.push("running privileged".to_owned());
    }

    // 5. Entrypoint.
    if !spec.entrypoint.is_empty() && shape.entrypoint != spec.entrypoint {
        found.push("entrypoint differs from catalog".to_owned());
    }

    // 6. Network mode and ports.
    let want_host = spec.network_mode == "host";
    let have_host = shape.network_mode == "host";
    if want_host && !have_host {
        found.push("needs host network".to_owned());
    } else if !want_host && have_host {
        found.push("running on host network".to_owned());
    } else if !want_host {
        let mut want_ports = catalog_port_keys(&spec.ports);
        if let Some(ui) = &spec.ui_port {
            want_ports.insert(format!("{}/tcp", ui.port));
        }
        let have_ports: BTreeSet<String> = shape.ports.iter().cloned().collect();
        let missing_ports: Vec<String> = want_ports.difference(&have_ports).cloned().collect();
        if !missing_ports.is_empty() {
            found.push(format!("missing port: {}", missing_ports.join(", ")));
        }
        if spec.udp_port_range.is_some() && !shape.ports.iter().any(|p| p.ends_with("/udp")) {
            found.push("no UDP ports published".to_owned());
        }
    }

    // 7. Mounts.
    let want_mounts = volume_targets(&spec.volumes);
    let have_mounts: BTreeSet<String> = shape.mounts.iter().cloned().collect();
    let missing_mounts: Vec<String> = want_mounts.difference(&have_mounts).cloned().collect();
    if !missing_mounts.is_empty() {
        found.push(format!("missing mount: {}", missing_mounts.join(", ")));
    }

    // 8. Defaulted env keys.
    let want_env: BTreeSet<String> = spec
        .env
        .iter()
        .filter(|e| !e.key.is_empty() && !e.default.is_empty())
        .map(|e| e.key.clone())
        .collect();
    let have_env: BTreeSet<String> = shape.env_keys.iter().cloned().collect();
    let missing_env: Vec<String> = want_env.difference(&have_env).cloned().collect();
    if !missing_env.is_empty() {
        found.push(format!("missing setting: {}", missing_env.join(", ")));
    }

    // 9. CashPilot-owned image tag drift.
    let want_img = if !custom_image.is_empty() {
        custom_image.to_owned()
    } else {
        image_for_arch(spec, &shape.arch)
    };
    if want_img.starts_with(OWN_IMAGE_PREFIX) && !shape.image.is_empty() {
        let (w_repo, w_tag) = split_ref(&want_img);
        let (h_repo, h_tag) = split_ref(&shape.image);
        if w_repo == h_repo && !w_tag.is_empty() && !h_tag.is_empty() && w_tag != h_tag {
            found.push(format!(
                "image {h_repo} is on tag {h_tag}, catalog pins {w_tag}"
            ));
        }
    }

    found
}

/// Compute the Go-byte-compatible 16-hex-character fingerprint of the fields `shape_drift` judges
/// (matches Go `internal/runtime/container_drift.go:340-373`, `ShapeFingerprint`).
///
/// Go marshals nil slices/maps as JSON `null` (except `env`, which Go allocates via
/// `make([]envField, 0, len(dc.Env))` so it always marshals as `[]`), and omits `ui_port`,
/// `udp_port_range`, `runtime`, `gpu`, and `serial_devices` when zero.
pub fn shape_fingerprint(spec: &CatalogDockerSpec) -> String {
    #[derive(Serialize)]
    struct EnvField<'a> {
        key: &'a str,
        required: bool,
        default: &'a str,
    }
    #[derive(Serialize)]
    struct Judged<'a> {
        image: &'a str,
        image_by_arch: Option<&'a BTreeMap<String, String>>,
        cap_add: Option<&'a [String]>,
        devices: Option<&'a [String]>,
        privileged: bool,
        entrypoint: Option<&'a [String]>,
        network_mode: &'a str,
        ports: Option<&'a [String]>,
        volumes: Option<&'a [String]>,
        env: Vec<EnvField<'a>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        ui_port: Option<&'a CatalogUiPort>,
        #[serde(skip_serializing_if = "Option::is_none")]
        udp_port_range: Option<&'a CatalogUdpPortRange>,
        #[serde(skip_serializing_if = "str::is_empty")]
        runtime: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        gpu: Option<&'a GpuGrant>,
        #[serde(skip_serializing_if = "is_false")]
        serial_devices: bool,
    }
    fn slice_opt(s: &[String], present: bool) -> Option<&[String]> {
        (present || !s.is_empty()).then_some(s)
    }
    fn map_opt(m: &BTreeMap<String, String>, present: bool) -> Option<&BTreeMap<String, String>> {
        (present || !m.is_empty()).then_some(m)
    }
    let env: Vec<EnvField<'_>> = spec
        .env
        .iter()
        .map(|e| EnvField {
            key: &e.key,
            required: e.required,
            default: &e.default,
        })
        .collect();
    let judged = Judged {
        image: &spec.image,
        image_by_arch: map_opt(&spec.image_by_arch, spec.image_by_arch_present),
        cap_add: slice_opt(&spec.cap_add, spec.cap_add_present),
        devices: slice_opt(&spec.devices, spec.devices_present),
        privileged: spec.privileged,
        entrypoint: slice_opt(&spec.entrypoint, spec.entrypoint_present),
        network_mode: &spec.network_mode,
        ports: slice_opt(&spec.ports, spec.ports_present),
        volumes: slice_opt(&spec.volumes, spec.volumes_present),
        env,
        ui_port: spec.ui_port.as_ref(),
        udp_port_range: spec.udp_port_range.as_ref(),
        runtime: spec.runtime.trim(),
        gpu: spec.gpu.as_ref(),
        serial_devices: spec.serial_devices,
    };
    // Match Go encoding/json default SetEscapeHTML(true): escape '&', '<', '>' as \u0026, \u003c, \u003e.
    let raw = serde_json::to_string(&judged).unwrap_or_default();
    let blob = go_escape_html_json(&raw);
    let sum = Sha256::digest(blob.as_bytes());
    hex::encode(sum)[..16].to_owned()
}

/// Escape `&`, `<`, and `>` the same way Go's `encoding/json.Marshal` does by default.
fn go_escape_html_json(s: &str) -> String {
    if !s.contains(['&', '<', '>']) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len() + 16);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("\\u0026"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            _ => out.push(ch),
        }
    }
    out
}

/// Return mount targets present on `shape` that a redeploy of `spec` would NOT mount.
pub fn loose_mounts(spec: &CatalogDockerSpec, shape: &ContainerShape) -> Vec<String> {
    let want = volume_targets(&spec.volumes);
    shape
        .mounts
        .iter()
        .filter(|m| !want.contains(*m))
        .cloned()
        .collect()
}

/// Pick the catalog image for `arch` (`image_by_arch` override or default `image`).
pub fn image_for_arch(spec: &CatalogDockerSpec, arch: &str) -> String {
    let family = normalize_arch_family(arch);
    if !family.is_empty()
        && let Some(override_img) = spec.image_by_arch.get(family)
        && !override_img.trim().is_empty()
    {
        return override_img.trim().to_owned();
    }
    spec.image.clone()
}

/// Normalize a Docker/OS architecture string into `"amd64"`, `"arm64"`, `"arm"`, or `""`.
pub fn normalize_arch_family(arch: &str) -> &'static str {
    match arch.trim().to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        "armv7l" | "armhf" | "arm" => "arm",
        _ => "",
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn held_caps(shape: &ContainerShape) -> BTreeSet<String> {
    let mut held: BTreeSet<String> = cap_names(&shape.cap_add).into_iter().collect();
    let dropped: BTreeSet<String> = cap_names(&shape.cap_drop).into_iter().collect();
    if dropped.contains("ALL") {
        return held;
    }
    for cap in PODMAN_DEFAULT_CAPS {
        if !dropped.contains(*cap) {
            held.insert((*cap).to_owned());
        }
    }
    held
}

pub fn cap_names(values: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for v in values {
        let upper = v.trim().to_ascii_uppercase();
        let clean = upper.strip_prefix("CAP_").unwrap_or(&upper);
        if !clean.is_empty() {
            set.insert(clean.to_owned());
        }
    }
    set.into_iter().collect()
}

fn device_target(raw: &str) -> String {
    let parts: Vec<&str> = raw.trim().split(':').collect();
    let target = if parts.len() > 1 && !parts[1].trim().is_empty() {
        parts[1].trim()
    } else {
        parts[0].trim()
    };
    target.trim_end_matches('/').to_owned()
}

fn is_serial_device(path: &str) -> bool {
    path.starts_with("/dev/ttyUSB") || path.starts_with("/dev/ttyACM")
}

fn catalog_port_keys(raw: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for mapping in raw {
        let Some(container_port) = mapping.trim().rsplit(':').next() else {
            continue;
        };
        let port = container_port.trim();
        if port.is_empty() {
            continue;
        }
        if port.contains('/') {
            out.insert(port.to_owned());
        } else {
            out.insert(format!("{port}/tcp"));
        }
    }
    out
}

fn volume_targets(raw: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for v in raw {
        let parts: Vec<&str> = v.trim().split(':').collect();
        if parts.len() >= 2 {
            let target = parts[1].trim().trim_end_matches('/');
            if !target.is_empty() {
                out.insert(target.to_owned());
            }
        }
    }
    out
}

/// The digest that a build has in the repository of `reference`, from its `RepoDigests`. Empty
/// when it did not come from there: the digest of another repository says nothing about this one
/// (Go `repoDigest`, `imageupdate.go:145-155`).
pub fn repo_digest(digests: &[String], reference: &str) -> String {
    let want = canonical_repo(split_ref(reference).0);
    let mut named = digests.iter().filter_map(|d| d.split_once('@'));
    let own = named.find(|(repo, _)| canonical_repo(repo) == want);
    own.map(|(_, digest)| digest.to_owned()).unwrap_or_default()
}

pub(crate) fn same_repository(a: &str, b: &str) -> bool {
    canonical_repo(split_ref(a).0) == canonical_repo(split_ref(b).0)
}

/// The full name of a repository, as Docker resolves it (Go `canonicalRepo`).
fn canonical_repo(name: &str) -> String {
    let (host, path) = match name.split_once('/') {
        Some((host, path)) if host.contains(['.', ':']) || host == "localhost" => (host, path),
        _ => ("docker.io", name),
    };
    match (host, path.contains('/')) {
        ("docker.io" | "index.docker.io", false) => format!("docker.io/library/{path}"),
        ("docker.io" | "index.docker.io", true) => format!("docker.io/{path}"),
        _ => format!("{host}/{path}"),
    }
}

fn split_ref(r: &str) -> (&str, &str) {
    let (without_digest, digest) = match r.split_once('@') {
        Some((a, b)) => (a, b),
        None => (r, ""),
    };
    let slash = without_digest.rfind('/');
    let colon = without_digest.rfind(':');
    match (colon, slash) {
        (Some(c), Some(s)) if c > s => (&without_digest[..c], &without_digest[c + 1..]),
        (Some(c), None) => (&without_digest[..c], &without_digest[c + 1..]),
        _ => {
            if !digest.is_empty() {
                (without_digest, "")
            } else {
                (without_digest, "latest")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The digest of the repository that was asked for, under each way to write its name.
    #[test]
    fn a_digest_counts_only_for_its_own_repository() {
        let of = |digests: &[&str], reference: &str| {
            let digests: Vec<_> = digests.iter().map(|&d| d.to_owned()).collect();
            repo_digest(&digests, reference)
        };
        let two = [
            "mirror.example/orderly/app@sha256:m",
            "orderly/app@sha256:o",
        ];
        for (reference, want) in [
            ("orderly/app:1", "sha256:o"),
            ("docker.io/orderly/app:1", "sha256:o"),
            ("index.docker.io/orderly/app:1", "sha256:o"),
            ("mirror.example/orderly/app:1", "sha256:m"),
            ("mirror.example:5000/orderly/app:1", ""),
            ("app:1", ""),
        ] {
            assert_eq!(of(&two, reference), want, "{reference}");
        }
        for repo in ["orderly", "library/orderly", "docker.io/library/orderly"] {
            assert_eq!(of(&[&format!("{repo}@sha256:d")], "orderly"), "sha256:d");
        }
        assert_eq!(of(&[], "orderly:1"), "");
    }

    #[test]
    fn detects_missing_capability_and_matches_when_present() {
        let spec = CatalogDockerSpec {
            image: "bitping/bitpingd:latest".to_owned(),
            cap_add: vec!["NET_RAW".to_owned()],
            ..CatalogDockerSpec::default()
        };
        let missing_shape = ContainerShape {
            slug: "bitping".to_owned(),
            image: "bitping/bitpingd:latest".to_owned(),
            cap_drop: vec!["ALL".to_owned()],
            ..ContainerShape::default()
        };
        let findings = shape_drift(&spec, &missing_shape, "");
        assert_eq!(findings.len(), 1);
        assert!(findings[0].contains("NET_RAW"));

        let ok_shape = ContainerShape {
            cap_add: vec!["CAP_NET_RAW".to_owned()],
            ..missing_shape
        };
        assert!(shape_drift(&spec, &ok_shape, "").is_empty());
    }

    #[test]
    fn flags_cashpilot_own_image_tag_drift_but_not_provider_tag() {
        let own_spec = CatalogDockerSpec {
            image: "drumsergio/cashpilot-earner:1.2.0".to_owned(),
            ..CatalogDockerSpec::default()
        };
        let old_shape = ContainerShape {
            image: "drumsergio/cashpilot-earner:1.1.0".to_owned(),
            ..ContainerShape::default()
        };
        assert_eq!(shape_drift(&own_spec, &old_shape, "").len(), 1);

        let provider_spec = CatalogDockerSpec {
            image: "honeygain/honeygain:latest".to_owned(),
            ..CatalogDockerSpec::default()
        };
        let provider_shape = ContainerShape {
            image: "honeygain/honeygain:0.10.0".to_owned(),
            ..ContainerShape::default()
        };
        assert!(shape_drift(&provider_spec, &provider_shape, "").is_empty());
    }

    #[test]
    fn fingerprint_matches_go_shape_fingerprint_golden_bytes() {
        // Exact JSON Go's internal/runtime/container_drift.go:340-373 marshals for
        // a minimal service with image="pawns/cli:latest" and nil slices/maps:
        let go_json = r#"{"image":"pawns/cli:latest","image_by_arch":null,"cap_add":null,"devices":null,"privileged":false,"entrypoint":null,"network_mode":"","ports":null,"volumes":null,"env":[]}"#;
        let expected_fp = hex::encode(Sha256::digest(go_json.as_bytes()))[..16].to_owned();

        let mut spec = CatalogDockerSpec {
            image: "pawns/cli:latest".to_owned(),
            ..CatalogDockerSpec::default()
        };
        let fp1 = shape_fingerprint(&spec);
        assert_eq!(
            fp1, expected_fp,
            "Rust shape_fingerprint must match Go's exact JSON marshaling (nil -> null)"
        );

        // With ui_port and udp_port_range matching Mysterium's Go JSON tags:
        spec.ui_port = Some(CatalogUiPort {
            env: "UI_ADDRESS".to_owned(),
            port: 4449,
        });
        spec.udp_port_range = Some(CatalogUdpPortRange {
            env: "UDP_PORTS".to_owned(),
            max_ports: 300,
        });
        let go_myst_json = r#"{"image":"pawns/cli:latest","image_by_arch":null,"cap_add":null,"devices":null,"privileged":false,"entrypoint":null,"network_mode":"","ports":null,"volumes":null,"env":[],"ui_port":{"env":"UI_ADDRESS","port":4449},"udp_port_range":{"env":"UDP_PORTS","maxPorts":300}}"#;
        let expected_myst = hex::encode(Sha256::digest(go_myst_json.as_bytes()))[..16].to_owned();
        assert_eq!(shape_fingerprint(&spec), expected_myst);
    }

    #[test]
    fn podman_default_caps_account_for_retained_capabilities() {
        let spec = CatalogDockerSpec {
            image: "example/app:1".to_owned(),
            cap_add: vec!["NET_BIND_SERVICE".to_owned()],
            ..CatalogDockerSpec::default()
        };
        let podman_shape = ContainerShape {
            image: "example/app:1".to_owned(),
            cap_drop: vec![
                "CHOWN".to_owned(),
                "DAC_OVERRIDE".to_owned(),
                "FOWNER".to_owned(),
                "FSETID".to_owned(),
                "KILL".to_owned(),
                "SETFCAP".to_owned(),
                "SETGID".to_owned(),
                "SETPCAP".to_owned(),
                "SETUID".to_owned(),
                "SYS_CHROOT".to_owned(),
            ],
            ..ContainerShape::default()
        };
        assert!(shape_drift(&spec, &podman_shape, "").is_empty());
    }
}
