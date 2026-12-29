//! The catalog slice the earnings bindings read (Go `internal/catalog` at `9aeb83bc`).
//!
//! B19a's `CatalogProvider` carries only the fields its own rows need, so this
//! crate asks for the credential, seed and cash-out fields through its own trait.
//! B19b supplies the live catalog; tests use [`FakeEarningsCatalog`].

use crate::stall::TrafficStall;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

/// Go `catalog.CustomPrefix`.
pub const CUSTOM_PREFIX: &str = "custom-";

/// Go `catalog.IsCustomSlug` (`internal/catalog/catalog.go:43`).
pub fn is_custom_slug(slug: &str) -> bool {
    slug.starts_with(CUSTOM_PREFIX)
}

/// One `docker.env` or `native.env` item (Go `catalog.EnvVar`), reduced to what
/// the credential bindings read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvField {
    pub key: String,
    pub secret: bool,
    /// True when the item carries a `seed_file:` block (Go `EnvVar.SeedFile != nil`).
    pub seed_file: bool,
    pub required: bool,
    pub default: String,
}

/// Go `catalog.Cashout` (`internal/catalog/catalog.go:736-751`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Cashout {
    pub method: String,
    pub dashboard_url: String,
    pub min_amount: f64,
    pub min_after_first: f64,
    pub min_exclusive: bool,
    pub currency: String,
    pub prefer_payout_currency: bool,
    pub currency_aliases: Vec<String>,
    pub notes: String,
}

impl Cashout {
    /// Go `Cashout.CanonicalCurrency` (`internal/catalog/catalog.go:754-761`):
    /// a retired ticker resolves to the declared currency.
    pub fn canonical_currency(&self, currency: &str) -> String {
        for alias in &self.currency_aliases {
            if !self.currency.is_empty() && currency.to_lowercase() == alias.to_lowercase() {
                return self.currency.clone();
            }
        }
        currency.to_owned()
    }
}

/// The catalog fields of one service that the earnings bindings use.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceMeta {
    pub slug: String,
    pub name: String,
    pub docker_env: Vec<EnvField>,
    pub native_env: Vec<EnvField>,
    pub cashout: Cashout,
    /// `collector.node_read` declared (E13).
    pub node_read: Option<NodeReadSpec>,
    /// `status:` (`dead` gets no reminders).
    pub status: String,
    /// A user's custom service.
    pub custom: bool,
    pub website: String,
    /// `referral.signup_url`.
    pub signup_url: String,
    /// `referral.code`.
    pub referral_code: String,
    /// `referral.account` (defaults to `true` when omitted in YAML).
    pub referral_account: bool,
    /// `referral.account_fields` (e.g. Mysterium: `["email", "password"]`).
    /// When non-empty, the service is in use only once they are saved (`in_use`).
    pub referral_account_fields: Vec<String>,
    /// `referral.account_group`: services that run on one provider account.
    pub referral_account_group: String,
    /// Computed provider rating from `services/_ratings.yml` (grade, label, etc.).
    pub rating: serde_json::Value,
    /// `obligations:`, in the window's language from [`EarningsCatalog::list_in`] only.
    pub obligations: Vec<cashpilot_desktop_obligations::Rule>,
    /// `docker.traffic_stall`: when a quiet copy is told to the user.
    pub traffic_stall: Option<TrafficStall>,
}

impl Default for ServiceMeta {
    fn default() -> Self {
        Self {
            slug: String::new(),
            name: String::new(),
            docker_env: Vec::new(),
            native_env: Vec::new(),
            cashout: Cashout::default(),
            node_read: None,
            status: String::new(),
            custom: false,
            website: String::new(),
            signup_url: String::new(),
            referral_code: String::new(),
            referral_account: true,
            referral_account_fields: Vec::new(),
            referral_account_group: String::new(),
            rating: serde_json::Value::Null,
            obligations: Vec::new(),
            traffic_stall: None,
        }
    }
}

/// Go `catalog.NodeRead`: the command run inside a running container to read a
/// node, and the patterns that pick its figures out of the answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeReadSpec {
    pub command: Vec<String>,
    pub node: String,
    pub balance: String,
    pub lifetime: String,
    pub settled_net: String,
    pub settled_fees: String,
}

impl ServiceMeta {
    /// Whether the provider ended the service.
    pub fn discontinued(&self) -> bool {
        self.status == "dead"
    }

    /// Go `Service.SeedVar` (`internal/catalog/seedfile.go:38-45`): the first
    /// `docker.env` item with a seed file and a key.
    pub fn seed_key(&self) -> Option<&str> {
        self.docker_env
            .iter()
            .find(|item| item.seed_file && !item.key.is_empty())
            .map(|item| item.key.as_str())
    }
}

/// The catalog as the earnings bindings see it.
pub trait EarningsCatalog: Send + Sync {
    /// Go `Catalog.Get`.
    fn get(&self, slug: &str) -> Option<ServiceMeta>;

    /// Go `Catalog.List`, in catalog order.
    fn list(&self) -> Vec<ServiceMeta>;

    /// [`Self::list`] with the texts of the reminders in `locale` (Go `Catalog.Localized`).
    /// What a reminder is known by stays the same.
    fn list_in(&self, _locale: &str) -> Vec<ServiceMeta> {
        self.list()
    }

    /// Go `services.Manager.RequiredCredentialsMet` (`services/manager.go:1624`,
    /// `validateRequired:1517`). The default checks the required fields and
    /// their defaults; B19b's live catalog adds each field's pattern and port
    /// range (`EnvVar.AcceptsValue`).
    fn required_credentials_met(&self, slug: &str, creds: &BTreeMap<String, String>) -> bool {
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

/// An empty production catalog, wired until B19b supplies the live one. Every
/// slug is unknown, so the bindings refuse instead of guessing.
#[derive(Debug, Default, Clone, Copy)]
pub struct EmptyEarningsCatalog;

impl EarningsCatalog for EmptyEarningsCatalog {
    fn get(&self, _slug: &str) -> Option<ServiceMeta> {
        None
    }

    fn list(&self) -> Vec<ServiceMeta> {
        Vec::new()
    }
}

/// In-memory catalog for tests and early wiring.
#[derive(Debug, Default, Clone)]
pub struct FakeEarningsCatalog {
    services: Arc<RwLock<Vec<ServiceMeta>>>,
}

impl FakeEarningsCatalog {
    pub fn new(services: impl IntoIterator<Item = ServiceMeta>) -> Self {
        let fake = Self::default();
        for svc in services {
            fake.insert(svc);
        }
        fake
    }

    pub fn insert(&self, svc: ServiceMeta) {
        if let Ok(mut list) = self.services.write() {
            match list.iter_mut().find(|s| s.slug == svc.slug) {
                Some(slot) => *slot = svc,
                None => list.push(svc),
            }
        }
    }
}

impl EarningsCatalog for FakeEarningsCatalog {
    fn get(&self, slug: &str) -> Option<ServiceMeta> {
        self.services
            .read()
            .ok()?
            .iter()
            .find(|s| s.slug == slug)
            .cloned()
    }

    fn list(&self) -> Vec<ServiceMeta> {
        self.services.read().map(|l| l.clone()).unwrap_or_default()
    }
}
