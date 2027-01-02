//! Catalog lookup and custom service management (S01, S02, S21, S22, S23).
//!
//! Mirrors Go `app.go` (`ListServices`, `GetService`) and `internal/services/custom.go`
//! (`ListCustom`, `SaveCustom`, `DeleteCustom`, `ValidateCustom`, `MakeCustomSlug`,
//! `CustomVolumeName`, `CustomImageWarnings`).

use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{
    CatalogEntryMeta, CatalogProvider, DesktopApp, DeviceLinkMeta, decrypt_field, encrypt_field,
};
use cashpilot_desktop_earnings::DesktopOverlay;
use cashpilot_desktop_runtime::crypto::EncryptedColumn;
use cashpilot_docker_engine::{
    CatalogDockerSpec, CatalogEnvField, CatalogUdpPortRange, CatalogUiPort, GpuGrant,
};
use chrono::Utc;
use regex::Regex;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};

pub const CUSTOM_PREFIX: &str = "custom-";
pub const CUSTOM_DEFAULT_MEM_LIMIT: &str = "512m";

const CUSTOM_MAX_NAME: usize = 60;
const CUSTOM_MAX_ENV: usize = 50;
const CUSTOM_MAX_ENV_NAME: usize = 128;
const CUSTOM_MAX_ENV_VALUE: usize = 4096;
const CUSTOM_MAX_COMMAND: usize = 1024;
const CUSTOM_MEM_MIN_MB: u64 = 32;
const CUSTOM_MEM_MAX_MB: u64 = 16 * 1024;
const GPU_ENV_PREFIX: &str = "NVIDIA_";

/// One environment variable of a custom service.
/// Custom `Debug` redacts secret values so they are never logged.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomEnv {
    pub key: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub secret: bool,
}

impl fmt::Debug for CustomEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = if self.secret { "<hidden>" } else { &self.value };
        f.debug_struct("CustomEnv")
            .field("key", &self.key)
            .field("value", &shown)
            .field("secret", &self.secret)
            .finish()
    }
}

/// Stored definition of a user-added custom service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomDefinition {
    pub name: String,
    pub image: String,
    #[serde(default)]
    pub env: Vec<CustomEnv>,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub data_path: String,
    #[serde(default)]
    pub mem_limit: String,
}

/// Editor view of a custom service environment variable (secret values are always blank).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomEnvView {
    pub key: String,
    pub value: String,
    pub secret: bool,
    pub is_set: bool,
}

/// UI view of a custom service (S21, S22).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomServiceView {
    pub slug: String,
    pub name: String,
    pub image: String,
    pub env: Vec<CustomEnvView>,
    pub command: String,
    pub data_path: String,
    pub mem_limit: String,
    pub volume: String,
    pub warnings: Vec<String>,
}

/// Service record returned by `list_services` (S01) and `get_service` (S02).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceRecord {
    pub slug: String,
    pub name: String,
    pub category: String,
    pub status: String,
    pub description: String,
    pub short_description: String,
    pub custom: bool,
    pub docker: CatalogDockerSpec,
    pub raw: Value,
}

/// Report whether `slug` is a custom-service slug.
pub fn is_custom_slug(slug: &str) -> bool {
    slug.starts_with(CUSTOM_PREFIX)
}

/// Deterministic named volume for a custom service's `dataPath`.
pub fn custom_volume_name(slug: &str) -> String {
    format!("cashpilot-{slug}-data")
}

/// Split an OCI image reference into `(repo, tag, digest)`.
pub fn split_image_ref(raw: &str) -> (&str, &str, &str) {
    let (without_digest, digest) = match raw.split_once('@') {
        Some((a, b)) => (a, b),
        None => (raw, ""),
    };
    let slash = without_digest.rfind('/');
    let colon = without_digest.rfind(':');
    let (repo, tag) = match (colon, slash) {
        (Some(c), Some(s)) if c > s => (&without_digest[..c], &without_digest[c + 1..]),
        (Some(c), None) => (&without_digest[..c], &without_digest[c + 1..]),
        _ => (without_digest, ""),
    };
    (repo, tag, digest)
}

/// Warnings shown for a custom image reference (unpinned or `:latest`).
pub fn custom_image_warnings(image: &str) -> Vec<String> {
    let (_, tag, digest) = split_image_ref(image);
    if digest.is_empty() && (tag.is_empty() || tag == "latest") {
        vec![say("go.services.custom.unpinned", &[])]
    } else {
        Vec::new()
    }
}

/// Whether `image` is a plain image reference, `repository[:tag][@sha256:digest]`, with a registry
/// and its port before it or not: no scheme, no spaces, and nothing that Docker reads as an option
/// (Go `ValidateImage`, `manager.go:233-252`). An empty one is an error here.
pub fn validate_image_ref(image: &str) -> Result<(), String> {
    static IMAGE: OnceLock<Regex> = OnceLock::new();
    let shape = IMAGE.get_or_init(|| {
        let part = "[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*";
        let whole = [
            "^(?:[a-z0-9](?:[a-z0-9.-]*[a-z0-9])?(?::[0-9]{1,5})?/)?",
            &format!("{part}(?:/{part})*"),
            "(?::[A-Za-z0-9_][A-Za-z0-9_.-]{0,127})?(?:@sha256:[a-f0-9]{64})?$",
        ];
        Regex::new(&whole.concat()).expect("valid regex")
    });
    let image = image.trim();
    if image.len() <= 255 && shape.is_match(image) {
        return Ok(());
    }
    let format = [("format", "repository[:tag][@digest]")];
    Err(say("go.services.invalidImage", &format))
}

/// Generate a unique `custom-` slug that never ends in `-<digits>` and never reuses a slug in `taken`.
pub fn make_custom_slug(name: &str, taken: &BTreeSet<String>) -> String {
    let mut base = String::new();
    let mut prev_dash = false;
    for ch in name.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch);
            prev_dash = false;
        } else if !prev_dash && !base.is_empty() {
            base.push('-');
            prev_dash = true;
        }
    }
    let mut base = base.trim_matches('-').to_owned();
    if base.len() > 40 {
        base = base[..40].trim_matches('-').to_owned();
    }
    if base.is_empty() {
        base = "service".to_owned();
    }
    // Merge every trailing `-<digits>` into `<digits>` so the slug never collides with copy N
    // (`cashpilot-<slug>-N`). Go strips only one (`custom.go:139`), so "Foo 1 2" stays
    // `custom-foo-12` there, against the rule its own comment states (`custom.go:124-128`).
    while let Some((prefix, suffix)) = base.rsplit_once('-')
        && !prefix.is_empty()
        && !suffix.is_empty()
        && suffix.chars().all(|c| c.is_ascii_digit())
    {
        base = format!("{prefix}{suffix}");
    }
    // A digits-only base would make `custom-<digits>`, which ends in `-<digits>` itself;
    // Go keeps it (`custom.go:131-140`), against the same rule. Lead it with `service`,
    // the name Go already gives an empty base (`custom.go:136-138`).
    if base.bytes().all(|b| b.is_ascii_digit()) {
        base = format!("service{base}");
    }
    let mut slug = format!("{CUSTOM_PREFIX}{base}");
    let mut n = 2u32;
    while taken.contains(&slug) {
        slug = format!("{CUSTOM_PREFIX}{base}-v{n}");
        n += 1;
    }
    slug
}

/// The text about the limit of a field of a custom service.
fn custom_limit(field: &str, max: usize) -> String {
    let key = format!("go.services.custom.{field}");
    say(&key, &[("max", &max.to_string())])
}

/// There is no such service that the user made.
pub(crate) fn unknown_custom(slug: &str) -> String {
    say("go.services.custom.unknown", &[("slug", slug)])
}

/// Validate a custom service definition, preserving stored secret values when left blank on edit.
pub fn validate_custom(
    input: &CustomDefinition,
    previous: Option<&CustomDefinition>,
) -> Result<(CustomDefinition, Vec<String>), String> {
    let name = input.name.trim();
    let name_len = name.chars().count();
    if !(1..=CUSTOM_MAX_NAME).contains(&name_len) || !name.chars().all(|c| !c.is_control()) {
        return Err(custom_limit("name", CUSTOM_MAX_NAME));
    }
    let image = input.image.trim();
    validate_image_ref(image)?;

    let env = validate_custom_env(&input.env, previous)?;

    let command = input.command.trim();
    if command.len() > CUSTOM_MAX_COMMAND
        || command.chars().any(|c| matches!(c, '\0' | '\n' | '\r'))
    {
        return Err(custom_limit("command", CUSTOM_MAX_COMMAND));
    }

    let data_path = input.data_path.trim();
    if !data_path.is_empty()
        && (!data_path.starts_with('/')
            || data_path == "/"
            || data_path.len() > 201
            || data_path.contains("//")
            || data_path.ends_with('/')
            || data_path.split('/').any(|seg| seg == ".." || seg == ".")
            || !data_path
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')))
    {
        let how = [("example", "/data"), ("parent", "'..'")];
        return Err(say("go.services.custom.dataPath", &how));
    }

    let mem_limit = validate_custom_mem(&input.mem_limit)?;
    let def = CustomDefinition {
        name: name.to_owned(),
        image: image.to_owned(),
        env,
        command: command.to_owned(),
        data_path: data_path.to_owned(),
        mem_limit,
    };
    let warnings = custom_image_warnings(&def.image);
    Ok((def, warnings))
}

fn validate_custom_env(
    input: &[CustomEnv],
    previous: Option<&CustomDefinition>,
) -> Result<Vec<CustomEnv>, String> {
    if input.len() > CUSTOM_MAX_ENV {
        return Err(custom_limit("envMax", CUSTOM_MAX_ENV));
    }
    let mut stored_secrets = BTreeMap::new();
    if let Some(prev) = previous {
        for e in &prev.env {
            if e.secret {
                stored_secrets.insert(e.key.clone(), e.value.clone());
            }
        }
    }
    let mut out = Vec::with_capacity(input.len());
    let mut seen = BTreeSet::new();
    for item in input {
        let key = item.key.trim();
        if !is_valid_env_key(key) {
            return Err(custom_limit("envName", CUSTOM_MAX_ENV_NAME));
        }
        if key.to_ascii_uppercase().starts_with(GPU_ENV_PREFIX) {
            let which = [("prefix", GPU_ENV_PREFIX), ("key", key)];
            return Err(say("go.services.custom.envGPU", &which));
        }
        if !seen.insert(key.to_owned()) {
            return Err(say("go.services.custom.envTwice", &[("key", key)]));
        }
        let value = if item.value.is_empty()
            && let Some(old) = stored_secrets.get(key)
        {
            old.clone()
        } else {
            item.value.clone()
        };
        if value.len() > CUSTOM_MAX_ENV_VALUE || value.contains('\0') {
            return Err(say("go.services.custom.envValue", &[("key", key)]));
        }
        out.push(CustomEnv {
            key: key.to_owned(),
            value,
            secret: item.secret,
        });
    }
    Ok(out)
}

fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    key.len() <= CUSTOM_MAX_ENV_NAME && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn validate_custom_mem(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let val = if trimmed.is_empty() {
        CUSTOM_DEFAULT_MEM_LIMIT.to_owned()
    } else {
        trimmed
    };
    let after = val.find(|c: char| !c.is_ascii_digit());
    let (num_str, unit) = val.split_at(after.unwrap_or(val.len()));
    if num_str.is_empty() || !matches!(unit, "m" | "g") {
        let how = [("small", "512m"), ("large", "2g")];
        return Err(say("go.services.custom.memFormat", &how));
    }
    let range = || {
        say(
            "go.services.custom.memRange",
            &[("min", "32m"), ("max", "16g")],
        )
    };
    let amount: u64 = num_str.parse().map_err(|_| range())?;
    let mb = if unit == "g" {
        if amount > CUSTOM_MEM_MAX_MB / 1024 {
            return Err(range());
        }
        amount * 1024
    } else {
        amount
    };
    if !(CUSTOM_MEM_MIN_MB..=CUSTOM_MEM_MAX_MB).contains(&mb) {
        return Err(range());
    }
    Ok(val)
}

/// Convert a stored custom definition into the masked UI view.
pub fn custom_view(slug: &str, def: &CustomDefinition) -> CustomServiceView {
    let volume = if def.data_path.is_empty() {
        String::new()
    } else {
        custom_volume_name(slug)
    };
    let env = def
        .env
        .iter()
        .map(|e| CustomEnvView {
            key: e.key.clone(),
            value: if e.secret {
                String::new()
            } else {
                e.value.clone()
            },
            secret: e.secret,
            is_set: !e.value.is_empty(),
        })
        .collect();
    CustomServiceView {
        slug: slug.to_owned(),
        name: def.name.clone(),
        image: def.image.clone(),
        env,
        command: def.command.clone(),
        data_path: def.data_path.clone(),
        mem_limit: def.mem_limit.clone(),
        volume,
        warnings: custom_image_warnings(&def.image),
    }
}

/// Convert a custom service definition into a [`ServiceRecord`].
///
/// When `reveal` is false (catalog overlay / UI), env values and command are omitted.
pub fn custom_as_service(slug: &str, def: &CustomDefinition, reveal: bool) -> ServiceRecord {
    let volumes = if def.data_path.is_empty() {
        Vec::new()
    } else {
        vec![format!("{}:{}", custom_volume_name(slug), def.data_path)]
    };
    let env = if reveal {
        def.env
            .iter()
            .map(|e| CatalogEnvField {
                key: e.key.clone(),
                required: false,
                default: e.value.clone(),
                secret: e.secret,
                ..Default::default()
            })
            .collect()
    } else {
        Vec::new()
    };
    let mem_limit = if def.mem_limit.is_empty() {
        CUSTOM_DEFAULT_MEM_LIMIT.to_owned()
    } else {
        def.mem_limit.clone()
    };
    let docker = CatalogDockerSpec {
        image: def.image.clone(),
        volumes,
        env,
        command: if reveal {
            def.command.clone()
        } else {
            String::new()
        },
        mem_limit: mem_limit.clone(),
        ..CatalogDockerSpec::default()
    };
    let raw = json!({
        "slug": slug,
        "name": def.name,
        "category": "custom",
        "status": "custom",
        "custom": true,
        "docker": {
            "image": def.image,
            "command": if reveal { &def.command } else { "" },
            "resources": { "mem_limit": mem_limit }
        }
    });
    ServiceRecord {
        slug: slug.to_owned(),
        name: def.name.clone(),
        category: "custom".to_owned(),
        status: "custom".to_owned(),
        description: format!(
            "Added by you from {}. CashPilot Club has not reviewed this image.",
            def.image
        ),
        short_description: format!("Your image: {}", def.image),
        custom: true,
        docker,
        raw,
    }
}

/// Parse a `CatalogDockerSpec` from a catalog service JSON document.
pub fn parse_catalog_docker(data: &Value) -> CatalogDockerSpec {
    let docker = &data["docker"];
    let image = docker["image"].as_str().unwrap_or("").to_owned();
    let mut image_by_arch = BTreeMap::new();
    if let Some(obj) = docker["image_by_arch"].as_object() {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                image_by_arch.insert(k.clone(), s.to_owned());
            }
        }
    }
    let str_vec = |val: &Value| -> Vec<String> {
        val.as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let env = docker["env"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let key = item["key"].as_str()?.to_owned();
                    Some(CatalogEnvField {
                        key,
                        required: item["required"].as_bool().unwrap_or(false),
                        default: item["default"].as_str().unwrap_or("").to_owned(),
                        secret: item["secret"].as_bool().unwrap_or(false),
                        pattern: item["pattern"].as_str().unwrap_or("").to_owned(),
                        per_device: item["per_device"].as_bool().unwrap_or(false),
                        has_seed_file: item["seed_file"].is_object(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let ui_port = docker["ui_port"].as_object().and_then(|obj| {
        let port = obj
            .get("port")?
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())?;
        let env = obj
            .get("env")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        Some(CatalogUiPort { env, port })
    });
    let udp_port_range = docker["udp_port_range"].as_object().and_then(|obj| {
        let env = obj.get("env")?.as_str()?.to_owned();
        let max_ports = obj
            .get("max_ports")
            .or_else(|| obj.get("maxPorts"))
            .and_then(Value::as_i64)
            .unwrap_or(0) as i32;
        Some(CatalogUdpPortRange { env, max_ports })
    });
    let gpu = docker["gpu"].as_object().and_then(|obj| {
        let vendor = obj.get("vendor")?.as_str()?.to_owned();
        let count = obj.get("count").cloned();
        let rocm = obj.get("rocm").and_then(Value::as_bool);
        Some(GpuGrant {
            vendor,
            count,
            rocm,
        })
    });
    CatalogDockerSpec {
        image,
        image_by_arch,
        cap_add: str_vec(&docker["cap_add"]),
        devices: str_vec(&docker["devices"]),
        privileged: docker["privileged"].as_bool().unwrap_or(false),
        entrypoint: str_vec(&docker["entrypoint"]),
        network_mode: docker["network_mode"].as_str().unwrap_or("").to_owned(),
        ports: str_vec(&docker["ports"]),
        volumes: str_vec(&docker["volumes"]),
        env,
        ui_port,
        udp_port_range,
        runtime: docker["runtime"].as_str().unwrap_or("").to_owned(),
        gpu,
        serial_devices: docker["serial_devices"].as_bool().unwrap_or(false),
        fence_gated: docker["fence_gated"].as_bool().unwrap_or(false),
        command: docker["command"].as_str().unwrap_or("").to_owned(),
        mem_limit: docker["resources"]["mem_limit"]
            .as_str()
            .unwrap_or("")
            .to_owned(),
        mem_reservation: docker["resources"]["mem_reservation"]
            .as_str()
            .unwrap_or("")
            .to_owned(),
        oom_score_adj: docker["resources"]["oom_score_adj"].as_i64(),
        cpu_shares: docker["resources"]["cpu_shares"].as_i64().unwrap_or(0),
        init: docker["init"].as_bool(),
        stop_timeout: docker["stop_timeout"].as_i64().unwrap_or(0) as i32,
        volume_per_copy: docker["volume_per_copy"].as_bool().unwrap_or(false),
        image_by_arch_present: docker["image_by_arch"].is_object(),
        cap_add_present: docker["cap_add"].is_array(),
        devices_present: docker["devices"].is_array(),
        entrypoint_present: docker["entrypoint"].is_array(),
        ports_present: docker["ports"].is_array(),
        volumes_present: docker["volumes"].is_array(),
    }
}

/// Convert a catalog `Service` into a `ServiceRecord`.
pub fn service_from_catalog(svc: &cashpilot_catalog::Service) -> ServiceRecord {
    let data = svc.data();
    ServiceRecord {
        slug: svc.slug().to_owned(),
        name: data["name"].as_str().unwrap_or(svc.slug()).to_owned(),
        category: svc.category().to_owned(),
        status: svc.status().to_owned(),
        description: data["description"].as_str().unwrap_or("").to_owned(),
        short_description: data["short_description"].as_str().unwrap_or("").to_owned(),
        custom: false,
        docker: parse_catalog_docker(data),
        raw: data.clone(),
    }
}

/// Live [`CatalogProvider`] implementation backed by `cashpilot-catalog` + custom service overlay.
pub struct DesktopCatalogProvider {
    catalog: Arc<Catalog>,
    /// What only the Desktop app knows about a service, such as its program for this computer.
    overlay: DesktopOverlay,
    custom: RwLock<Vec<ServiceRecord>>,
}

impl DesktopCatalogProvider {
    pub fn new(catalog: Arc<Catalog>) -> Self {
        // A small catalog of a test lacks services that the overlay names. Those run on Docker.
        let overlay = DesktopOverlay::embedded(&catalog).unwrap_or_else(|e| {
            eprintln!("the programs of the services are not known: {e}");
            DesktopOverlay::default()
        });
        Self::with_overlay(catalog, overlay)
    }

    pub fn with_overlay(catalog: Arc<Catalog>, overlay: DesktopOverlay) -> Self {
        Self {
            catalog,
            overlay,
            custom: RwLock::new(Vec::new()),
        }
    }

    /// The entry of the shared catalog, with the `native` block of the overlay in `raw`. Whoever
    /// reads that block gets the service from here.
    fn record(&self, service: &cashpilot_catalog::Service) -> ServiceRecord {
        let mut record = service_from_catalog(service);
        let native = self.overlay.get(&record.slug);
        if let Some(native) = native.and_then(|o| o.native.clone()) {
            record.raw["native"] = native;
        }
        record
    }

    /// The services that come with the app, without those of the user.
    pub fn shared_catalog(&self) -> Arc<Catalog> {
        Arc::clone(&self.catalog)
    }

    /// Whether that changed anything.
    pub fn set_custom(&self, services: Vec<ServiceRecord>) -> bool {
        let Ok(mut kept) = self.custom.write() else {
            return false;
        };
        let changed = *kept != services;
        *kept = services;
        changed
    }

    /// The services of the user, without their variables and commands.
    pub fn own(&self) -> Vec<ServiceRecord> {
        self.custom
            .read()
            .map(|own| own.clone())
            .unwrap_or_default()
    }

    /// S01: List all visible catalog services plus active custom services.
    pub fn list_visible(&self) -> Vec<ServiceRecord> {
        let mut out: Vec<ServiceRecord> = self.catalog.visible().map(|s| self.record(s)).collect();
        if let Ok(custom) = self.custom.read() {
            out.extend(custom.iter().cloned());
        }
        out
    }

    /// S02: Lookup one service by slug (catalog or custom overlay).
    pub fn get(&self, slug: &str) -> Option<ServiceRecord> {
        if let Some(svc) = self.catalog.get(slug) {
            return Some(self.record(svc));
        }
        if let Ok(custom) = self.custom.read()
            && let Some(found) = custom.iter().find(|s| s.slug == slug)
        {
            return Some(found.clone());
        }
        None
    }

    /// The services that run only behind the LAN fence, also those that are not on offer. One of
    /// the user is never one.
    pub fn gated(&self) -> Vec<String> {
        let all = self.catalog.services().iter().map(service_from_catalog);
        let gated = all.filter(|s| s.docker.fence_gated);
        gated.map(|s| s.slug).collect()
    }
}

impl CatalogProvider for DesktopCatalogProvider {
    fn entries(&self) -> Vec<CatalogEntryMeta> {
        let mut out = Vec::new();
        for svc in self.catalog.services() {
            let data = svc.data();
            let mut meta = CatalogEntryMeta::default();
            meta.slug = svc.slug().to_owned();
            meta.name = data["name"].as_str().unwrap_or(svc.slug()).to_owned();
            meta.image = data["docker"]["image"].as_str().unwrap_or("").to_owned();
            // Keep the service metadata for existing records, but offer no new login in Settings.
            if svc.status() != "dropped" {
                meta.collector_type = data["collector"]["type"].as_str().unwrap_or("").to_owned();
                meta.manual_only = data["collector"]["manual_only"].as_bool().unwrap_or(false);
            }
            if let Some(env_arr) = data["docker"]["env"].as_array() {
                for item in env_arr {
                    if item["required"].as_bool().unwrap_or(false)
                        && let Some(k) = item["key"].as_str()
                    {
                        meta.required_credential_keys.push(k.to_owned());
                    }
                }
            }
            if let Some(dl) = data["device_link"].as_object() {
                meta.device_link = Some(DeviceLinkMeta {
                    id_env: dl
                        .get("id_env")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    steps: dl
                        .get("steps")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    url: dl
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                });
            }
            out.push(meta);
        }
        if let Ok(custom) = self.custom.read() {
            for c in custom.iter() {
                let mut meta = CatalogEntryMeta::default();
                meta.slug = c.slug.clone();
                meta.name = c.name.clone();
                meta.image = c.docker.image.clone();
                out.push(meta);
            }
        }
        out
    }
}

// --- SQLite persistence helpers for custom_services (encrypted with master key) ---

pub fn load_custom_definitions(
    app: &DesktopApp,
) -> Result<Vec<(String, CustomDefinition)>, String> {
    app.with_store_and_key(|store, key| {
        let mut stmt = store
            .connection()
            .prepare("SELECT slug, value FROM custom_services WHERE deleted = 0 ORDER BY slug")
            .map_err(|e| format!("list custom_services: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| format!("query custom_services: {e}"))?;
        let mut out = Vec::new();
        for r in rows {
            let (slug, enc) = r.map_err(|e| format!("read custom_services row: {e}"))?;
            let plain = decrypt_field(key, EncryptedColumn::CustomServicesValue, &enc)
                .map_err(|e| format!("decrypt custom service {slug}: {e}"))?;
            let def: CustomDefinition = serde_json::from_slice(&plain)
                .map_err(|e| format!("decode custom service {slug}: {e}"))?;
            out.push((slug, def));
        }
        Ok(out)
    })?
}

pub fn get_custom_definition(
    app: &DesktopApp,
    slug: &str,
) -> Result<Option<CustomDefinition>, String> {
    app.with_store_and_key(|store, key| {
        let enc: Option<String> = store
            .connection()
            .query_row(
                "SELECT value FROM custom_services WHERE slug = ?1 AND deleted = 0",
                [slug],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| format!("get custom_service {slug}: {e}"))?;
        match enc {
            None => Ok(None),
            Some(blob) => {
                let plain = decrypt_field(key, EncryptedColumn::CustomServicesValue, &blob)
                    .map_err(|e| format!("decrypt custom service {slug}: {e}"))?;
                let def: CustomDefinition = serde_json::from_slice(&plain)
                    .map_err(|e| format!("decode custom service {slug}: {e}"))?;
                Ok(Some(def))
            }
        }
    })?
}

pub fn save_custom_definition(
    app: &DesktopApp,
    slug: &str,
    input: &CustomDefinition,
) -> Result<(String, CustomDefinition), String> {
    let previous = if slug.is_empty() {
        None
    } else {
        if !is_custom_slug(slug) {
            return Err(say("go.services.custom.notCustom", &[("slug", slug)]));
        }
        let Some(prev) = get_custom_definition(app, slug)? else {
            return Err(unknown_custom(slug));
        };
        Some(prev)
    };
    let (def, _warnings) = validate_custom(input, previous.as_ref())?;
    let json_plain =
        serde_json::to_string(&def).map_err(|e| format!("serialize custom service: {e}"))?;
    let now = Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();

    let final_slug = app.with_store_and_key_mut(|store, key| {
        let enc = encrypt_field(
            key,
            EncryptedColumn::CustomServicesValue,
            json_plain.as_bytes(),
        )
        .map_err(|e| format!("encrypt custom service: {e}"))?;
        let saved = store.write(|tx| {
            let (slug, event) = if slug.is_empty() {
                // Taken includes deleted slugs so a deleted custom service's volume is never reused.
                let taken: BTreeSet<String> = tx
                    .prepare("SELECT slug FROM custom_services")?
                    .query_map([], |row| row.get(0))?
                    .collect::<Result<_, _>>()?;
                let new_slug = make_custom_slug(&def.name, &taken);
                tx.execute(
                    "INSERT INTO custom_services (slug, value, deleted, created_at, updated_at) VALUES (?1, ?2, 0, ?3, ?3)",
                    params![new_slug, enc, now],
                )?;
                (new_slug, "custom_created")
            } else {
                let changed = tx.execute(
                    "UPDATE custom_services SET value = ?1, updated_at = ?2 WHERE slug = ?3 AND deleted = 0",
                    params![enc, now, slug],
                )?;
                if changed == 0 {
                    return Ok(None);
                }
                (slug.to_owned(), "custom_updated")
            };
            tx.execute(
                "INSERT INTO runtime_events (slug, event, detail, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![slug, event, def.image, now],
            )?;
            Ok(Some(slug))
        });
        saved
            .map_err(|e| format!("save custom service: {e}"))?
            .ok_or_else(|| unknown_custom(slug))
    })??;

    Ok((final_slug, def))
}

pub fn soft_delete_custom_definition(app: &DesktopApp, slug: &str) -> Result<(), String> {
    let now = Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let changed = crate::lifecycle::write(app, &format!("delete custom service {slug}"), |tx| {
        let changed = tx.execute(
            "UPDATE custom_services SET deleted = 1, value = '', updated_at = ?1 WHERE slug = ?2 AND deleted = 0",
            params![now, slug],
        )?;
        if changed > 0 {
            tx.execute(
                "INSERT INTO runtime_events (slug, event, detail, created_at) VALUES (?1, 'custom_deleted', '', ?2)",
                params![slug, now],
            )?;
        }
        Ok(changed)
    })?;
    if changed == 0 {
        return Err(unknown_custom(slug));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn make_custom_slug_avoids_copy_suffix_and_reused_slugs() {
        let mut taken = BTreeSet::new();
        assert_eq!(make_custom_slug("Foo 2", &taken), "custom-foo2");
        assert_eq!(make_custom_slug("Foo 1 2", &taken), "custom-foo12");
        assert_eq!(make_custom_slug("a 1 2 3", &taken), "custom-a123");
        assert_eq!(make_custom_slug("123", &taken), "custom-service123");
        assert_eq!(make_custom_slug("1 2", &taken), "custom-service12");
        assert_eq!(make_custom_slug("!!", &taken), "custom-service");
        let first = make_custom_slug("My App", &taken);
        assert_eq!(first, "custom-my-app");
        taken.insert(first);
        assert_eq!(make_custom_slug("My App", &taken), "custom-my-app-v2");
    }

    /// Whoever reads the programs of the services gets them from here, and nobody from the shared
    /// catalog, which does not have them.
    #[test]
    fn a_service_has_its_program_for_this_computer() {
        let shipped = crate::catalog_view::shipped().catalog();
        let shared = shipped.get("mysterium").unwrap();
        assert!(shared.data().get("native").is_none());
        let catalog = DesktopCatalogProvider::new(shipped);
        let service = catalog.get("mysterium").unwrap();
        let programs = service.raw["native"]["binaries"].as_array().unwrap();
        assert_eq!(programs.len(), 4);
        let listed = catalog.list_visible();
        let with: Vec<_> = listed
            .iter()
            .filter(|s| s.raw["native"].is_object())
            .collect();
        assert_eq!(with.len(), 1);
        assert_eq!(with[0].raw, service.raw);
    }

    /// Nobody cuts the log of a program while the app is closed, so the node writes few debug lines
    /// there. It takes the option only before its command. Docker limits the log of a container.
    #[test]
    fn the_node_without_docker_keeps_a_small_log() {
        let catalog = DesktopCatalogProvider::new(crate::catalog_view::shipped().catalog());
        let raw = catalog.get("mysterium").unwrap().raw;
        let command = |place: &str| -> Vec<String> {
            let command = raw[place]["command"].as_str().unwrap();
            command.split_whitespace().map(str::to_owned).collect()
        };
        let native = command("native");
        let at = |word: &str| native.iter().position(|arg| arg == word).unwrap();
        assert!(at("--log-level=info") < at("service"), "{native:?}");
        let docker = command("docker");
        assert!(!docker.iter().any(|arg| arg.contains("log-level")));
    }

    /// The form asks for the ports that the user forwards. Without the option the node takes any.
    #[test]
    fn the_node_without_docker_uses_the_ports_of_the_form() {
        let catalog = DesktopCatalogProvider::new(crate::catalog_view::shipped().catalog());
        let raw = catalog.get("mysterium").unwrap().raw;
        let default = |place: &str| {
            let env = raw[place]["env"].as_array().unwrap();
            let ports = env.iter().find(|e| e["key"] == "UDP_PORTS");
            ports.map(|e| e["default"].clone())
        };
        assert!(default("docker").is_some());
        assert_eq!(default("native"), default("docker"));
        for place in ["native", "docker"] {
            let command = raw[place]["command"].as_str().unwrap();
            let (options, _) = command.split_once(" service ").unwrap();
            assert!(options.contains(" --udp.ports=${UDP_PORTS}"), "{command}");
        }
    }

    #[test]
    fn validate_custom_preserves_secret_on_blank_edit_and_blocks_nvidia_env() {
        let prev = CustomDefinition {
            name: "Worker".to_owned(),
            image: "ghcr.io/example/worker:1.0".to_owned(),
            env: vec![CustomEnv {
                key: "API_TOKEN".to_owned(),
                value: "super-secret-token".to_owned(),
                secret: true,
            }],
            command: String::new(),
            data_path: "/data".to_owned(),
            mem_limit: "512m".to_owned(),
        };
        let edit = CustomDefinition {
            env: vec![CustomEnv {
                key: "API_TOKEN".to_owned(),
                value: String::new(),
                secret: true,
            }],
            ..prev.clone()
        };
        let (validated, warnings) = validate_custom(&edit, Some(&prev)).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(validated.env[0].value, "super-secret-token");
        // Debug redacts secrets
        let dbg = format!("{:?}", validated.env[0]);
        assert!(!dbg.contains("super-secret-token"));

        let bad_gpu = CustomDefinition {
            env: vec![CustomEnv {
                key: "NVIDIA_VISIBLE_DEVICES".to_owned(),
                value: "all".to_owned(),
                secret: false,
            }],
            ..prev
        };
        assert!(validate_custom(&bad_gpu, None).is_err());
    }

    #[test]
    fn validate_custom_rejects_path_traversal_and_bad_mem_limit() {
        let bad_path = CustomDefinition {
            name: "App".to_owned(),
            image: "alpine:3.20".to_owned(),
            data_path: "/data/../etc".to_owned(),
            ..CustomDefinition::default()
        };
        assert!(validate_custom(&bad_path, None).is_err());

        let bad_mem = CustomDefinition {
            name: "App".to_owned(),
            image: "alpine:3.20".to_owned(),
            mem_limit: "999g".to_owned(),
            ..CustomDefinition::default()
        };
        assert!(validate_custom(&bad_mem, None).is_err());
    }
}
