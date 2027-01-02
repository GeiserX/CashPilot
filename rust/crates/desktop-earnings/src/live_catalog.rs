//! Live Desktop earnings catalog (`LiveEarningsCatalog`) and desktop-only
//! catalog overlay loader (`DesktopOverlay`).
//!
//! Wraps `Arc<cashpilot_catalog::Catalog>` (which loads shared `services/`
//! including `services/_ratings.yml`) and applies the Desktop-only overlay
//! (`catalog-overlay/append/`). The server never loads this overlay.
//!
//! Safety rules enforced by [`DesktopOverlay::load`]:
//! - Fixed top-level allowed field list: `native` and `guest` only.
//! - A referral field in an overlay is always an error.
//! - A field already present in the shared service document is an error.
//! - An overlay for an unknown service slug is an error.
//! - `guest.refused` (`honeygain`, `uprock`: `terms`; `spide`, `noderr`:
//!   `unsigned`) blocks Secure VM placement.
//! - When the overlay cannot be read or parsed, NO app is allowed into a
//!   Secure VM (fail-closed).

use crate::catalog::{Cashout, EarningsCatalog, EnvField, NodeReadSpec, ServiceMeta};
use crate::stall::TrafficStall;
use cashpilot_catalog::{Catalog, Overlay};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

/// Only these top-level fields may be added by a desktop overlay.
pub const OVERLAY_ALLOWED_FIELDS: &[&str] = &["native", "guest"];

/// Errors returned when loading or validating a Desktop catalog overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayError {
    /// Directory missing, unreadable, or YAML parse error.
    Unreadable(String),
    /// Overlay file contains a `referral` field (never allowed in overlay).
    ReferralDisallowed { slug: String },
    /// Overlay file contains a top-level field outside [`OVERLAY_ALLOWED_FIELDS`].
    DisallowedField { slug: String, field: String },
    /// Overlay targets a service slug that does not exist in the shared catalog.
    UnknownService { slug: String },
    /// Overlay declares a top-level field already present in the shared file.
    FieldCollision { slug: String, field: String },
}

impl std::fmt::Display for OverlayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(msg) => write!(f, "desktop overlay unreadable: {msg}"),
            Self::ReferralDisallowed { slug } => {
                write!(f, "desktop overlay for {slug} must not declare referral")
            }
            Self::DisallowedField { slug, field } => {
                write!(f, "desktop overlay for {slug} has disallowed field {field}")
            }
            Self::UnknownService { slug } => {
                write!(f, "desktop overlay targets unknown service {slug}")
            }
            Self::FieldCollision { slug, field } => {
                write!(
                    f,
                    "desktop overlay for {slug} collides with shared field {field}"
                )
            }
        }
    }
}

impl std::error::Error for OverlayError {}

/// Secure VM guest policy extracted from a service's Desktop overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestPolicy {
    /// Explicitly refused (e.g. `"terms"` or `"unsigned"`). Never allowed in a VM.
    Refused(String),
    /// Allowed on at least one guest OS (`windows` and/or `macos`).
    Allowed,
    /// No `guest:` block declared.
    NotDeclared,
}

/// Parsed overlay data for a single service.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceOverlay {
    pub native: Option<Value>,
    pub guest: Option<Value>,
    pub guest_policy: GuestPolicy,
}

/// Validated Desktop-only catalog overlay (`catalog-overlay/append/`).
#[derive(Debug, Clone, Default)]
pub struct DesktopOverlay {
    entries: BTreeMap<String, ServiceOverlay>,
}

fn valid_guest(section: &str, v: &Value) -> bool {
    let Some(obj) = v.as_object() else {
        return false;
    };
    let required: &[&str] = match section {
        "windows" => &["process", "publisher", "download_page", "signin"],
        "macos" => &[
            "app",
            "process",
            "team_id",
            "download",
            "signin",
            "signed_in",
        ],
        _ => &[],
    };
    !obj.is_empty()
        && required.iter().all(|k| obj.contains_key(*k))
        && obj.iter().all(|(key, value)| {
            let key = key.as_str();
            match (section, key) {
                ("guest", "windows" | "macos") | ("macos", "signed_in") => valid_guest(key, value),
                ("guest", "refused") => matches!(value.as_str(), Some("terms" | "unsigned")),
                ("macos", "rosetta") | ("signed_in", "process") => value.is_boolean(),
                ("signed_in", "file" | "key" | "log_words")
                | ("macos", "version" | "note" | "sha256") => value.is_string(),
                _ => {
                    required.contains(&key) && value.as_str().is_some_and(|s| !s.trim().is_empty())
                }
            }
        })
}

impl DesktopOverlay {
    /// Load and validate every `*.yml` / `*.yaml` (excluding `_*.yml`) under
    /// `append_dir` against `shared_catalog`.
    pub fn load(append_dir: &Path, shared_catalog: &Catalog) -> Result<Self, OverlayError> {
        if !append_dir.is_dir() {
            return Err(OverlayError::Unreadable(format!(
                "overlay directory does not exist: {}",
                append_dir.display()
            )));
        }
        let mut files = Vec::new();
        collect_yaml_files(append_dir, &mut files)?;
        files.sort();

        let docs = files.into_iter().map(|path| {
            let raw = fs::read(&path)
                .map_err(|e| OverlayError::Unreadable(format!("read {}: {e}", path.display())))?;
            Ok((path, raw))
        });
        Self::parse(docs, shared_catalog)
    }

    /// The overlay that comes with the app.
    pub fn embedded(catalog: &Catalog) -> Result<Self, OverlayError> {
        macro_rules! bundled {
            ($($name:literal),*)=>{[$(Ok((PathBuf::from($name),include_bytes!(concat!("../catalog-overlay/append/",$name)).to_vec()))),*]};
        }
        Self::parse(
            bundled!(
                "bandwidth/honeygain.yml",
                "bandwidth/mysterium.yml",
                "bandwidth/spide.yml",
                "depin/grass.yml",
                "depin/noderr.yml",
                "depin/passiveapp.yml",
                "depin/teneo.yml",
                "depin/theta-edge.yml",
                "depin/uprock.yml",
                "depin/wipter.yml"
            ),
            catalog,
        )
    }

    fn parse(
        docs: impl IntoIterator<Item = Result<(PathBuf, Vec<u8>), OverlayError>>,
        shared_catalog: &Catalog,
    ) -> Result<Self, OverlayError> {
        let mut entries = BTreeMap::new();
        for doc in docs {
            let (path, raw) = doc?;
            let slug = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_owned();
            let doc = serde_norway::from_slice::<serde_norway::Value>(&raw)
                .and_then(serde_norway::from_value::<Value>)
                .map_err(|e| OverlayError::Unreadable(format!("parse {}: {e}", path.display())))?;
            let Some(obj) = doc.as_object() else {
                return Err(OverlayError::Unreadable(format!(
                    "{} is not a YAML mapping",
                    path.display()
                )));
            };

            let shared = shared_catalog
                .services()
                .iter()
                .find(|s| s.slug() == slug)
                .ok_or_else(|| OverlayError::UnknownService { slug: slug.clone() })?;

            for key in obj.keys() {
                if key == "referral" {
                    return Err(OverlayError::ReferralDisallowed { slug: slug.clone() });
                }
                if !OVERLAY_ALLOWED_FIELDS.contains(&key.as_str()) {
                    return Err(OverlayError::DisallowedField {
                        slug: slug.clone(),
                        field: key.clone(),
                    });
                }
                if shared.data().get(key).is_some() {
                    return Err(OverlayError::FieldCollision {
                        slug: slug.clone(),
                        field: key.clone(),
                    });
                }
            }

            let native = obj.get("native").cloned();
            let guest = obj.get("guest").cloned();
            if entries.contains_key(&slug)
                || guest.as_ref().is_some_and(|v| !valid_guest("guest", v))
                || native.as_ref().is_some_and(|v| !v.is_object())
            {
                return Err(OverlayError::Unreadable(format!(
                    "{}: duplicate service or invalid guest/native block",
                    path.display()
                )));
            }
            let guest_policy = match guest.as_ref().and_then(|g| g.as_object()) {
                Some(g) => {
                    if let Some(reason) = g.get("refused").and_then(|v| v.as_str()) {
                        GuestPolicy::Refused(reason.to_owned())
                    } else if g.contains_key("windows") || g.contains_key("macos") {
                        GuestPolicy::Allowed
                    } else {
                        GuestPolicy::NotDeclared
                    }
                }
                None => GuestPolicy::NotDeclared,
            };

            entries.insert(
                slug,
                ServiceOverlay {
                    native,
                    guest,
                    guest_policy,
                },
            );
        }

        Ok(Self { entries })
    }

    pub fn get(&self, slug: &str) -> Option<&ServiceOverlay> {
        self.entries.get(slug)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn collect_yaml_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), OverlayError> {
    let entries = fs::read_dir(dir)
        .map_err(|e| OverlayError::Unreadable(format!("read_dir {}: {e}", dir.display())))?;
    for entry in entries {
        let entry = entry
            .map_err(|e| OverlayError::Unreadable(format!("entry in {}: {e}", dir.display())))?;
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('_') {
            continue;
        }
        if path.is_dir() {
            collect_yaml_files(&path, out)?;
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yml" | "yaml")
        ) {
            out.push(path);
        }
    }
    Ok(())
}

/// The field that stops a service, by the name that the form shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrongField<'a> {
    Missing(&'a str),
    Invalid(&'a str),
}

#[derive(Debug, Clone)]
struct EnvRule {
    field: EnvField,
    /// What the form calls the field.
    label: String,
    pattern: Option<Result<Regex, regex::Error>>,
    port_range: bool,
    is_port: bool,
}

impl EnvRule {
    fn accepts(&self, value: &str) -> bool {
        if matches!(self.pattern, Some(Err(_))) {
            return false;
        }
        if value.trim().is_empty() {
            return !self.field.required || !self.field.default.trim().is_empty();
        }
        if let Some(Ok(re)) = &self.pattern
            && !re.is_match(value)
        {
            return false;
        }
        let port = |v: &str| {
            v.bytes()
                .all(|c| c.is_ascii_digit())
                .then(|| v.parse::<u16>().ok())
                .flatten()
                .filter(|p| *p > 0)
        };
        if self.port_range {
            return value
                .split_once(':')
                .is_some_and(|(lo, hi)| port(lo).zip(port(hi)).is_some_and(|(a, b)| a <= b));
        }
        if self.is_port {
            return port(value).is_some();
        }
        true
    }
}

fn parse_env_rules(arr: Option<&Value>) -> Vec<EnvRule> {
    let Some(items) = arr.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let key = obj
            .get("key")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        if key.is_empty() {
            continue;
        }
        let field = EnvField {
            key,
            secret: obj.get("secret").and_then(|v| v.as_bool()).unwrap_or(false),
            seed_file: obj.get("seed_file").is_some_and(|v| !v.is_null()),
            required: obj
                .get("required")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            default: obj
                .get("default")
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                        .or_else(|| v.as_bool().map(|b| b.to_string()))
                })
                .unwrap_or_default(),
        };
        let pattern = obj
            .get("pattern")
            .and_then(|v| v.as_str())
            .filter(|p| !p.is_empty())
            .map(|p| Regex::new(&format!(r"\A(?:{p})\z")));
        let is_port = obj
            .get("type")
            .and_then(|v| v.as_str())
            .is_some_and(|t| t == "port");
        let label = obj.get("label").and_then(|v| v.as_str());
        out.push(EnvRule {
            label: label
                .filter(|l| !l.is_empty())
                .unwrap_or(&field.key)
                .to_owned(),
            field,
            pattern,
            is_port,
            port_range: item["port_range"] == true,
        });
    }
    out
}

fn parse_cashout(val: Option<&Value>) -> Cashout {
    let Some(obj) = val.and_then(|v| v.as_object()) else {
        return Cashout::default();
    };
    Cashout {
        method: obj
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
        dashboard_url: obj
            .get("dashboard_url")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
        min_amount: obj
            .get("min_amount")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0),
        min_after_first: obj
            .get("min_after_first")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0),
        min_exclusive: obj
            .get("min_exclusive")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        currency: obj
            .get("currency")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
        prefer_payout_currency: obj
            .get("prefer_payout_currency")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        currency_aliases: obj
            .get("currency_aliases")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        notes: obj
            .get("notes")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
    }
}

fn parse_node_read(val: Option<&Value>) -> Option<NodeReadSpec> {
    let obj = val?.as_object()?;
    let command: Vec<String> = obj
        .get("command")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if command.is_empty() {
        return None;
    }
    let get = |k: &str| {
        obj.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    Some(NodeReadSpec {
        command,
        node: get("node"),
        balance: get("balance"),
        lifetime: get("lifetime"),
        settled_net: get("settled_net"),
        settled_fees: get("settled_fees"),
    })
}

fn parse_traffic_stall(val: Option<&Value>) -> Option<TrafficStall> {
    let obj = val?.as_object()?;
    let number = |k: &str| obj.get(k).and_then(Value::as_f64).unwrap_or_default();
    Some(TrafficStall {
        share: number("share"),
        peer_min_mb_per_hour: number("peer_min_mb_per_hour"),
        hours: obj.get("hours").and_then(Value::as_i64).unwrap_or_default(),
    })
}

/// A rule that cannot be read is a reminder the user never gets, so it is reported.
fn parse_obligations(slug: &str, val: Option<&Value>) -> Vec<cashpilot_desktop_obligations::Rule> {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            serde_json::from_value(item.clone())
                .inspect_err(|error| eprintln!("catalog: {slug}: obligation dropped: {error}"))
                .ok()
        })
        .collect()
}

/// Live Desktop earnings catalog backed by `cashpilot_catalog::Catalog` plus
/// the validated Desktop-only overlay and optional custom services.
pub struct LiveEarningsCatalog {
    catalog: Arc<Catalog>,
    overlay: Result<DesktopOverlay, OverlayError>,
    metas: Vec<ServiceMeta>,
    by_slug: BTreeMap<String, usize>,
    env_rules: BTreeMap<String, Vec<EnvRule>>,
    custom: RwLock<Vec<ServiceMeta>>,
    /// The last language that was asked for, and `metas` with the reminders in it.
    translated: Mutex<Option<(&'static str, Vec<ServiceMeta>)>>,
}

impl LiveEarningsCatalog {
    /// Build a live catalog from `catalog` and an optional Desktop overlay
    /// directory (`catalog-overlay/append/`).
    ///
    /// If `overlay_dir` is `Some` and fails to load/validate, the error is
    /// retained so [`Self::allow_secure_vm`] fails closed for every app.
    pub fn new(catalog: Arc<Catalog>, overlay_dir: Option<&Path>) -> Self {
        let overlay = match overlay_dir {
            Some(dir) => DesktopOverlay::load(dir, &catalog),
            None => DesktopOverlay::embedded(&catalog),
        };
        if let Err(error) = &overlay {
            eprintln!("Desktop overlay disabled: {error}");
        }
        // The catalog already leaves out a reminder that it cannot accept. Say so.
        for found in catalog.diagnostics() {
            if found.reason.contains("obligation") {
                eprintln!("catalog: {}: {}", found.path.display(), found.reason);
            }
        }

        let mut metas = Vec::with_capacity(catalog.services().len());
        let mut by_slug = BTreeMap::new();
        let mut env_rules = BTreeMap::new();

        for svc in catalog.services() {
            let d = svc.data();
            let slug = svc.slug().to_owned();
            let docker_rules = parse_env_rules(d.pointer("/docker/env"));
            let native_val = overlay
                .as_ref()
                .ok()
                .and_then(|ov| ov.get(&slug))
                .and_then(|s| s.native.as_ref());
            let native_rules = parse_env_rules(native_val.and_then(|n| n.get("env")));

            let docker_env: Vec<EnvField> = docker_rules.iter().map(|r| r.field.clone()).collect();
            let native_env: Vec<EnvField> = native_rules.iter().map(|r| r.field.clone()).collect();

            let mut all_rules = docker_rules;
            all_rules.extend(native_rules);
            env_rules.insert(slug.clone(), all_rules);

            let referral = d.get("referral");
            let signup_url = referral
                .and_then(|r| r.get("signup_url"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            let referral_code = referral
                .and_then(|r| r.get("code"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            let referral_account = referral
                .and_then(|r| r.get("account"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let referral_account_group = referral
                .and_then(|r| r.get("account_group"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            let referral_account_fields = referral
                .and_then(|r| r.get("account_fields"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();

            let meta = ServiceMeta {
                slug: slug.clone(),
                name: d
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&slug)
                    .to_owned(),
                docker_env,
                native_env,
                cashout: parse_cashout(d.get("cashout")),
                node_read: parse_node_read(d.pointer("/collector/node_read")),
                status: svc.status().to_owned(),
                custom: false,
                website: d
                    .get("website")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                signup_url,
                referral_code,
                referral_account,
                referral_account_fields,
                referral_account_group,
                rating: svc.rating().clone(),
                obligations: parse_obligations(&slug, d.get("obligations")),
                traffic_stall: parse_traffic_stall(d.pointer("/docker/traffic_stall")),
            };

            let idx = metas.len();
            by_slug.insert(slug, idx);
            metas.push(meta);
        }

        Self {
            catalog,
            overlay,
            metas,
            by_slug,
            env_rules,
            custom: RwLock::new(Vec::new()),
            translated: Mutex::new(None),
        }
    }

    fn metas_in(&self, locale: &str) -> Vec<ServiceMeta> {
        let locale = cashpilot_catalog::match_locale(locale);
        if locale == "en" {
            return self.metas.clone();
        }
        let mut translated = self
            .translated
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((known, metas)) = translated.as_ref()
            && *known == locale
        {
            return metas.clone();
        }
        let texts = cashpilot_bundled_assets::catalog_overlay_yml(locale);
        let overlay = Overlay::from_bytes(locale, texts);
        let mut metas = self.metas.clone();
        for (meta, service) in metas.iter_mut().zip(self.catalog.services()) {
            let data = overlay.localized(service);
            meta.obligations = parse_obligations(&meta.slug, data.get("obligations"));
            meta.cashout.notes = parse_cashout(data.get("cashout")).notes;
        }
        *translated = Some((locale, metas.clone()));
        metas
    }

    pub fn shared_catalog(&self) -> &Arc<Catalog> {
        &self.catalog
    }

    /// Go `validateRequired`: the first field that is missing or that the service would not
    /// accept. A wallet seed is never one of them.
    pub fn wrong_field(
        &self,
        slug: &str,
        creds: &BTreeMap<String, String>,
    ) -> Option<WrongField<'_>> {
        let rules = self.env_rules.get(slug)?.iter();
        rules.filter(|r| !r.field.seed_file).find_map(|r| {
            let value = creds.get(&r.field.key).map_or("", String::as_str);
            if r.accepts(value) {
                None
            } else if value.trim().is_empty() {
                Some(WrongField::Missing(&r.label))
            } else {
                Some(WrongField::Invalid(&r.label))
            }
        })
    }

    pub fn overlay(&self) -> Result<&DesktopOverlay, &OverlayError> {
        self.overlay.as_ref()
    }

    /// Add or replace a user custom service.
    pub fn upsert_custom(&self, mut svc: ServiceMeta) {
        if !crate::catalog::is_custom_slug(&svc.slug) || self.by_slug.contains_key(&svc.slug) {
            return;
        }
        svc.custom = true;
        let mut guard = self.custom.write().unwrap_or_else(|p| p.into_inner());
        match guard.iter_mut().find(|s| s.slug == svc.slug) {
            Some(slot) => *slot = svc,
            None => guard.push(svc),
        }
    }

    /// Remove a user custom service.
    pub fn remove_custom(&self, slug: &str) {
        if !crate::catalog::is_custom_slug(slug) {
            return;
        }
        let mut guard = self.custom.write().unwrap_or_else(|p| p.into_inner());
        guard.retain(|s| s.slug != slug);
    }

    /// Replace the full set of user custom services.
    pub fn set_custom(&self, services: Vec<ServiceMeta>) {
        let mut guard = self.custom.write().unwrap_or_else(|p| p.into_inner());
        guard.clear();
        for mut svc in services {
            if !crate::catalog::is_custom_slug(&svc.slug) || self.by_slug.contains_key(&svc.slug) {
                continue;
            }
            svc.custom = true;
            match guard.iter_mut().find(|s| s.slug == svc.slug) {
                Some(slot) => *slot = svc,
                None => guard.push(svc),
            }
        }
    }

    /// Safety gate for Secure VM placement (`guest.refused` rule):
    /// - If the Desktop overlay could not be read or parsed, **NO** app is
    ///   allowed into a Secure VM (fail-closed).
    /// - If the app declares `guest.refused` (e.g. `honeygain`/`uprock`:
    ///   `terms`; `spide`/`noderr`: `unsigned`), it is refused.
    /// - Otherwise allowed only when the overlay declares `guest.windows` or
    ///   `guest.macos`.
    pub fn allow_secure_vm(&self, slug: &str) -> Result<(), String> {
        let overlay = self
            .overlay
            .as_ref()
            .map_err(|e| format!("Secure VM placement refused: {e}"))?;
        let Some(entry) = overlay.get(slug) else {
            return Err(format!("{slug} is not declared for Secure VM"));
        };
        match &entry.guest_policy {
            GuestPolicy::Allowed => Ok(()),
            GuestPolicy::Refused(reason) => {
                Err(format!("{slug} is refused for Secure VM ({reason})"))
            }
            GuestPolicy::NotDeclared => Err(format!("{slug} is not declared for Secure VM")),
        }
    }
}

impl EarningsCatalog for LiveEarningsCatalog {
    fn get(&self, slug: &str) -> Option<ServiceMeta> {
        if let Some(&idx) = self.by_slug.get(slug) {
            return Some(self.metas[idx].clone());
        }
        self.custom
            .read()
            .ok()?
            .iter()
            .find(|s| s.slug == slug)
            .cloned()
    }

    fn list(&self) -> Vec<ServiceMeta> {
        self.list_in("en")
    }

    fn list_in(&self, locale: &str) -> Vec<ServiceMeta> {
        let mut out = self.metas_in(locale);
        if let Ok(custom) = self.custom.read() {
            out.extend(custom.iter().cloned());
        }
        out
    }

    fn required_credentials_met(&self, slug: &str, creds: &BTreeMap<String, String>) -> bool {
        if self.env_rules.contains_key(slug) {
            return self.wrong_field(slug, creds).is_none();
        }
        // Fallback for custom services.
        let Some(svc) = self.get(slug) else {
            return false;
        };
        svc.docker_env
            .iter()
            .chain(svc.native_env.iter())
            .filter(|item| !item.seed_file)
            .all(|item| {
                !item.required
                    || !creds.get(&item.key).is_none_or(|v| v.trim().is_empty())
                    || !item.default.trim().is_empty()
            })
    }
}

#[test]
fn validate_complete_values() {
    for (pattern, range, value, ok) in [
        (
            "sdk-node-[0-9a-f]{32}",
            false,
            "xxsdk-node-00000000000000000000000000000000 --flag",
            false,
        ),
        ("[", false, "anything", false),
        ("", true, "9999:1000", false),
        ("", true, "1000:65536", false),
        ("", true, "1000:65535", true),
    ] {
        let fields = serde_json::json!([{"key":"test","pattern":pattern,"port_range":range}]);
        assert_eq!(
            parse_env_rules(Some(&fields))[0].accepts(value),
            ok,
            "{value}"
        );
    }
}
