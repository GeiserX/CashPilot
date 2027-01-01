//! The service list the window shows: the catalog of this repository, in the shape of
//! `Service` in the screens' `wails.d.ts`.
//!
//! A field that no screen reads is not sent, and a test compares the two shapes. The texts
//! are in the user's language. Every address comes from the English entry, letter by
//! letter, because it can carry a referral code.

use crate::{ServiceRecord, host_arch_family};
pub use cashpilot_catalog::LOCALES;
use cashpilot_catalog::{Catalog, Overlay, Service};
use cashpilot_desktop_app::{DesktopApp, NotOffered};
use cashpilot_desktop_earnings::LiveEarningsCatalog;
use cashpilot_desktop_earnings::in_use::{self, InUse};
use cashpilot_desktop_obligations::registrable_domain;
use cashpilot_docker_engine::normalize_arch_family;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct ServiceView {
    pub name: String,
    pub slug: String,
    pub category: String,
    pub status: String,
    pub website: String,
    pub support_url: String,
    pub description: String,
    pub short_description: String,
    pub referral: Referral,
    pub docker: Docker,
    pub requirements: Requirements,
    pub payment: Payment,
    pub cashout: Cashout,
    pub platforms: Vec<String>,
    pub collector: Collector,
    pub payout: Payout,
    pub disclosure: Disclosure,
    pub mining: Option<Mining>,
    pub device_link: Option<DeviceLink>,
    pub daily_reward: Option<DailyReward>,
    #[serde(skip_deserializing)]
    pub rating_result: Rating,
    #[serde(skip_deserializing)]
    pub manual_only: bool,
    #[serde(skip_deserializing)]
    pub this_computer: ThisComputer,
    /// A service of the user, see [`own`]. Those of the catalog do not say it.
    #[serde(skip_deserializing, skip_serializing_if = "std::ops::Not::not")]
    pub custom: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct Referral {
    pub signup_url: String,
    pub code: String,
    /// The code to type by hand, where the sign-up does not read it from the link.
    pub code_entry: String,
    pub bonus: Bonus,
    /// `Some(false)`: the provider has no account to sign up for.
    pub account: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Bonus {
    pub referee: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct Docker {
    pub image: String,
    pub official: Option<bool>,
    pub env: Vec<EnvVar>,
    pub volumes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct EnvVar {
    pub key: String,
    pub label: String,
    pub required: bool,
    pub secret: bool,
    pub description: String,
    #[serde(deserialize_with = "text")]
    pub default: String,
    pub pattern: String,
    pub seed_file: Option<SeedFile>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct SeedFile {
    pub path: String,
    pub key: String,
    pub words: u32,
    pub generate: Vec<String>,
    pub phrase_pattern: String,
    pub address_pattern: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct Requirements {
    pub residential_ip: bool,
    pub vps_ip: bool,
    /// `None`: nobody has documented a limit. That is not 0, "no limit".
    pub devices_per_ip: Option<u64>,
    pub container_prohibited: bool,
    pub gpu: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct Payment {
    pub methods: Vec<String>,
    pub minimum_payout: String,
    pub currency: String,
    pub frequency: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct Cashout {
    pub dashboard_url: String,
    /// `None`: no minimum is documented. That is not 0, "no minimum".
    pub min_amount: Option<f64>,
    pub min_after_first: f64,
    pub min_exclusive: bool,
    pub currency: String,
    pub prefer_payout_currency: bool,
    pub notes: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct Collector {
    #[serde(rename = "type")]
    pub kind: String,
    pub credential_hint: String,
    pub accrual: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Payout {
    pub model: String,
    #[serde(skip_serializing)]
    address_source: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct Disclosure {
    pub sells: String,
    pub third_party_traffic: String,
    pub data_collected: String,
    pub isp_risk: String,
    pub account_rules: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct Mining {
    pub dev_fee_percent: Option<f64>,
    pub dev_fee_source: String,
    pub pool_fee_note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct DeviceLink {
    pub id_env: String,
    /// `${VAR}` in it is filled from the settings of the device, so no button opens it.
    pub url: String,
    pub steps: String,
}

/// Without the verdict on automatic claiming: this app never claims.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DailyReward {
    pub exists: bool,
    pub what: String,
    pub how: String,
    pub window: String,
    pub hours: u32,
    pub claim: String,
    pub url: String,
    /// The domain `url` shares with the provider's own links.
    #[serde(skip_deserializing)]
    pub site: String,
}

/// The grade of the provider. `rated: false` is "not rated yet".
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct Rating {
    pub rated: bool,
    pub grade: String,
    pub score: u32,
    pub max: u32,
    pub caps: Vec<Cap>,
    pub unknown_count: u32,
    pub thin_evidence: bool,
    pub pros: Vec<Evidence>,
    pub top_cons: Vec<Evidence>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Cap {
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all(serialize = "camelCase"))]
pub struct Evidence {
    pub text: String,
    pub source: String,
    pub checked_on: String,
}

/// Whether a service can run on this computer. With an image, its builds and the processor
/// decide. Without one, the systems its own app is for decide.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Build {
    Yes,
    No,
    /// The entry or this computer does not say enough. Never shown as `Yes`.
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ThisComputer {
    pub build: Build,
    /// The processor of this computer: `amd64`, `arm64`, `arm`, or empty when not known.
    pub arch: String,
    /// The processors there is a build for, or the systems of a service without an image.
    pub builds: Vec<String>,
}

/// A YAML scalar as text: a default can be written as a number or as true.
fn text<'de, D: serde::Deserializer<'de>>(value: D) -> Result<String, D::Error> {
    Ok(match Value::deserialize(value)? {
        Value::String(text) => text,
        Value::Null => String::new(),
        other => other.to_string(),
    })
}

/// A key without a value is an absent key.
fn without_nulls(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|_, v| !v.is_null());
            map.values_mut().for_each(without_nulls);
        }
        Value::Array(items) => items.iter_mut().for_each(without_nulls),
        _ => {}
    }
}

/// The values of `platforms` that name a system. Another one, like a browser extension, does
/// not say on which computers the service runs.
const SYSTEMS: [&str; 5] = ["windows", "macos", "linux", "android", "ios"];

/// The systems of a service without an image against `system`, a name of
/// `std::env::consts::OS`.
fn own_app(platforms: &Value, arch: &str, system: &str) -> ThisComputer {
    let listed: BTreeSet<&str> = platforms
        .as_array()
        .into_iter()
        .flatten()
        .map(|platform| platform.as_str().unwrap_or_default())
        .collect();
    let decided = !listed.is_empty() && listed.iter().all(|one| SYSTEMS.contains(one));
    let build = if !SYSTEMS.contains(&system) {
        Build::Unknown
    } else if listed.contains(system) {
        Build::Yes
    } else if decided {
        Build::No
    } else {
        Build::Unknown
    };
    let systems = SYSTEMS.iter().filter(|one| listed.contains(*one));
    ThisComputer {
        build,
        arch: arch.to_owned(),
        builds: systems.map(|one| (*one).to_owned()).collect(),
    }
}

/// The builds of an image against the processor `arch` (a family, or empty).
fn image_builds(docker: &Value, arch: &str) -> ThisComputer {
    let family = |platform: &Value| {
        let platform = platform.as_str().unwrap_or_default();
        // `linux/arm/v7`: the processor is the second part. A bare name is the processor.
        normalize_arch_family(platform.split('/').nth(1).unwrap_or(platform)).to_owned()
    };
    let listed = docker["platforms"].as_array().into_iter().flatten();
    let own = docker["image_by_arch"].as_object().into_iter().flatten();
    let builds: BTreeSet<String> = listed
        .map(family)
        .chain(own.map(|(arch, _)| normalize_arch_family(arch).to_owned()))
        .filter(|family| !family.is_empty())
        .collect();
    let build = if arch.is_empty() || builds.is_empty() {
        Build::Unknown
    } else if builds.contains(arch) {
        Build::Yes
    } else {
        Build::No
    };
    ThisComputer {
        build,
        arch: arch.to_owned(),
        builds: builds.into_iter().collect(),
    }
}

/// One entry as the screens read it. `arch` is the processor family of this computer, and
/// `system` its operating system (`std::env::consts::OS`).
pub fn view(
    service: &Service,
    overlay: &Overlay,
    arch: &str,
    system: &str,
) -> Result<ServiceView, String> {
    let mut data = overlay.localized(service);
    without_nulls(&mut data);
    let mut rating = service.rating().clone();
    // The evidence in the user's language. It has the order of the computed one.
    if rating["rated"] == true {
        let cons = data["rating"]["cons"].as_array().cloned();
        let top: Vec<Value> = cons.into_iter().flatten().take(3).collect();
        rating["top_cons"] = top.into();
        rating["pros"] = data["rating"]["pros"].take();
    }
    without_nulls(&mut rating);
    let read = |e: serde_json::Error| format!("{}: {e}", service.slug());
    let mut view: ServiceView = serde_json::from_value(data).map_err(read)?;
    view.rating_result = serde_json::from_value(rating).map_err(read)?;
    let english = service.data();
    let image = english["docker"]["image"].as_str().unwrap_or_default();
    view.manual_only = image.trim().is_empty();
    view.this_computer = if view.manual_only {
        own_app(&english["platforms"], arch, system)
    } else {
        image_builds(&english["docker"], arch)
    };
    // A pool that pays to an address needs no account with the provider.
    if view.collector.accrual == "pool"
        && view.payout.address_source == "collector"
        && view.referral.account.is_none()
    {
        view.referral.account = Some(false);
    }
    if let Some(reward) = &mut view.daily_reward {
        reward.site = registrable_domain(&reward.url);
    }
    Ok(view)
}

/// A service of the user as the screens read it. Its variables and its command stay here, also when
/// `service` has them: they often are logins. Nobody rated it, and nobody knows its builds.
pub fn own(service: &ServiceRecord) -> Value {
    let view = ServiceView {
        name: service.name.clone(),
        slug: service.slug.clone(),
        category: service.category.clone(),
        status: service.status.clone(),
        description: service.description.clone(),
        short_description: service.short_description.clone(),
        docker: Docker {
            image: service.docker.image.clone(),
            volumes: service.docker.volumes.clone(),
            ..Docker::default()
        },
        custom: true,
        ..ServiceView::default()
    };
    let mut sent = serde_json::to_value(view).unwrap_or_default();
    sent["ratingResult"] = Value::Null;
    sent
}

/// The services shipped in this app.
pub struct Shipped {
    catalog: Arc<Catalog>,
    earnings: LiveEarningsCatalog,
    links: Vec<String>,
    skipped: Vec<(PathBuf, String)>,
    by_locale: Mutex<BTreeMap<&'static str, Arc<Vec<Value>>>>,
}

impl Shipped {
    fn load() -> Self {
        let entries = cashpilot_bundled_assets::service_entries();
        let entries = entries.map(|(path, bytes)| (PathBuf::from(path), bytes));
        Self::from_entries(entries, cashpilot_bundled_assets::ratings_yml())
    }

    /// A broken entry is left out and named in `skipped`. The others stay.
    pub fn from_entries<'a>(
        entries: impl Iterator<Item = (PathBuf, &'a [u8])>,
        ratings: Option<&[u8]>,
    ) -> Self {
        let mut skipped = Vec::new();
        let catalog = Catalog::load_entries(entries, ratings).unwrap_or_else(|e| {
            skipped.push((PathBuf::from("services"), e.to_string()));
            Catalog::default()
        });
        let named = catalog.diagnostics().iter();
        skipped.extend(named.map(|d| (d.path.clone(), d.reason.to_owned())));
        let english = Overlay::from_bytes("en", None);
        let mut links = BTreeSet::new();
        for service in catalog.visible() {
            let terms = service.data()["terms"]["url"].as_str();
            links.extend(
                terms
                    .filter(|url| url.starts_with("https://"))
                    .map(str::to_owned),
            );
            match view(service, &english, "", "") {
                Ok(view) => links.extend(view.links().map(str::to_owned)),
                Err(e) => skipped.push((service.path().to_owned(), e)),
            }
        }
        for (path, why) in &skipped {
            eprintln!(
                "CashPilotClub Desktop: catalog entry {}: {why}",
                path.display()
            );
        }
        let catalog = Arc::new(catalog);
        Self {
            earnings: LiveEarningsCatalog::new(Arc::clone(&catalog), None),
            catalog,
            links: links.into_iter().collect(),
            skipped,
            by_locale: Mutex::default(),
        }
    }

    pub fn catalog(&self) -> Arc<Catalog> {
        Arc::clone(&self.catalog)
    }

    /// Which of its services are in use here. It waits on the disk.
    pub fn in_use(&self, app: &DesktopApp, now_ms: i64) -> InUse {
        in_use::read(app, &self.earnings, now_ms)
    }

    /// What was left out, and why.
    pub fn skipped(&self) -> &[(PathBuf, String)] {
        &self.skipped
    }

    /// Every address of the record that a button of the screens can open.
    pub fn links(&self) -> &[String] {
        &self.links
    }

    /// The services that their provider ended.
    pub fn discontinued(&self) -> BTreeSet<String> {
        let all = self.catalog.services().iter();
        all.filter(|s| s.status() == "dead")
            .map(|s| s.slug().to_owned())
            .collect()
    }

    /// Those of `slugs` that the catalog knows and does not offer, once each: only the name
    /// and the status, so no page can show an address or a code of one.
    pub fn not_offered<'a>(&self, slugs: impl Iterator<Item = &'a str>) -> Vec<NotOffered> {
        let here: BTreeSet<&str> = slugs.collect();
        let all = self.catalog.services().iter();
        all.filter(|s| !s.visible() && here.contains(s.slug()))
            .map(|s| NotOffered {
                slug: s.slug().to_owned(),
                name: s.data()["name"].as_str().unwrap_or(s.slug()).to_owned(),
                status: s.status().to_owned(),
                discontinued: s.status() == "dead",
            })
            .collect()
    }

    /// The services on offer in the language `tag`, in the order of the Catalog page.
    pub fn services(&self, tag: &str) -> Arc<Vec<Value>> {
        let locale = cashpilot_catalog::match_locale(tag);
        let mut kept = self
            .by_locale
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let list = kept.entry(locale).or_insert_with(|| {
            let texts = cashpilot_bundled_assets::catalog_overlay_yml(locale);
            let overlay = Overlay::from_bytes(locale, texts);
            let mut services: Vec<&Service> = self.catalog.visible().collect();
            services.sort_by_key(|s| {
                let priority = s.data()["priority"].as_u64();
                let name = s.data()["name"].as_str().unwrap_or_default();
                (priority.is_none(), priority, s.category(), name)
            });
            let views = services
                .into_iter()
                .filter_map(|s| view(s, &overlay, host_arch_family(), std::env::consts::OS).ok())
                .filter_map(|v| serde_json::to_value(v).ok());
            Arc::new(views.collect())
        });
        Arc::clone(list)
    }
}

impl ServiceView {
    /// The https addresses of this service that a button can open. The sources of the grade
    /// and of the miner's fee are among them.
    pub fn links(&self) -> impl Iterator<Item = &str> {
        let own = [
            &self.website,
            &self.support_url,
            &self.referral.signup_url,
            &self.cashout.dashboard_url,
        ];
        let reward = self.daily_reward.iter().map(|r| &r.url);
        let fee = self.mining.iter().map(|m| &m.dev_fee_source);
        let grade = self.rating_result.pros.iter();
        let grade = grade.chain(&self.rating_result.top_cons).map(|e| &e.source);
        own.into_iter()
            .chain(reward)
            .chain(fee)
            .chain(grade)
            .map(String::as_str)
            .filter(|link| link.starts_with("https://"))
    }
}

/// The catalog of this build, read once.
pub fn shipped() -> &'static Shipped {
    static SHIPPED: LazyLock<Shipped> = LazyLock::new(Shipped::load);
    &SHIPPED
}
