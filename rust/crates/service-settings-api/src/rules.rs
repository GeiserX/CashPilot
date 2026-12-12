//! Public settings replay. Validation and comparison happen before mutation.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use crate::health::{HealthRow, Service};

pub type Preferences = BTreeMap<String, String>;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seed {
    #[serde(default)]
    pub config: Preferences,
    #[serde(default)]
    pub services: Vec<Service>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Tariff {
    pub price: String,
    pub currency: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigUpdate {
    pub data: Preferences,
    pub expected_tariff: Option<Tariff>,
}

#[derive(Serialize)]
pub struct MaskedConfig<'a> {
    #[serde(flatten)]
    pub config: &'a Preferences,
    #[serde(rename = "_secrets")]
    pub presence: BTreeMap<String, bool>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Saved,
    Cleared,
    Conflict {
        saved: bool,
        power_price_per_kwh: String,
        power_currency: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum RuleError {
    Unsupported,
    UnknownService,
    UpgradeMode,
    IpChecks,
    RentCurrency,
    HeatMonths,
}

impl RuleError {
    pub fn detail(&self) -> &'static str {
        match self {
            Self::Unsupported => "Unsupported setting or value",
            Self::UnknownService => "Unknown service",
            Self::UpgradeMode => "The update mode must be announce or managed.",
            Self::IpChecks => "IP checks must be off, local or online",
            Self::RentCurrency => "A rent currency must be a three-letter code, such as EUR.",
            Self::HeatMonths => "Pick the months you heat.",
        }
    }
}

const PRICE: &str = "power_price_per_kwh";
const LEGACY: &str = "electricity_price_per_kwh";
const CURRENCY: &str = "power_currency";

fn tariff(config: &Preferences) -> Tariff {
    Tariff {
        price: config
            .get(PRICE)
            .filter(|s| !s.is_empty())
            .or_else(|| config.get(LEGACY))
            .cloned()
            .unwrap_or_default(),
        currency: config.get(CURRENCY).cloned().unwrap_or_default(),
    }
}

pub(crate) fn identifier(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn machine<'a>(key: &'a str, suffix: &str) -> Option<&'a str> {
    let prefix = key.strip_suffix(suffix)?;
    let id = prefix
        .strip_prefix("worker_")
        .or_else(|| prefix.strip_prefix("power_device_"))?;
    identifier(id).then_some(prefix)
}

fn worker(key: &str, suffix: &str) -> bool {
    key.starts_with("worker_") && machine(key, suffix).is_some()
}

fn months(value: &str) -> bool {
    value
        .split(',')
        .map(str::trim)
        .all(|n| n.bytes().all(|c| c.is_ascii_digit()) && matches!(n.parse::<u8>(), Ok(1..=12)))
}

fn number(value: &str) -> bool {
    value.is_empty() || (value.len() <= 64 && value.parse::<f64>().is_ok_and(f64::is_finite))
}

fn currency(value: &str) -> bool {
    value.is_empty() || (value.len() == 3 && value.bytes().all(|b| b.is_ascii_alphabetic()))
}

enum Preference {
    Number,
    Currency,
    IpChecks,
    UpgradeMode,
    Toggle,
    Heat,
    HeatMonths,
}

impl Preference {
    fn classify(key: &str, services: &[Service]) -> Option<Self> {
        Some(match key {
            PRICE | LEGACY => Self::Number,
            CURRENCY => Self::Currency,
            "ip_checks" => Self::IpChecks,
            _ if worker(key, "_upgrade_mode") => Self::UpgradeMode,
            _ if worker(key, "_rent_currency") => Self::Currency,
            _ if worker(key, "_dedicated") || worker(key, "_unmetered") => Self::Toggle,
            _ if machine(key, "_heat").is_some() => Self::Heat,
            _ if machine(key, "_heat_months").is_some() => Self::HeatMonths,
            _ if worker(key, "_rent")
                || ["_watts", "_heat_cop", "_heat_price"]
                    .iter()
                    .any(|suffix| machine(key, suffix).is_some()) =>
            {
                Self::Number
            }
            _ if key
                .strip_suffix("_signup_bonus")
                .is_some_and(|slug| services.iter().any(|s| s.slug == slug)) =>
            {
                Self::Number
            }
            _ => return None,
        })
    }

    fn accepts(&self, value: &str) -> bool {
        match self {
            Self::Number => number(value),
            Self::Currency => currency(value),
            Self::IpChecks => matches!(value, "off" | "local" | "online"),
            Self::UpgradeMode => matches!(value, "announce" | "managed"),
            Self::Toggle => matches!(value, "true" | "false" | ""),
            Self::Heat => matches!(
                value.to_ascii_lowercase().as_str(),
                "" | "none" | "fuel" | "heat_pump" | "resistive"
            ),
            Self::HeatMonths => value.is_empty() || months(value),
        }
    }
}

fn public_values(config: &Preferences, services: &[Service]) -> bool {
    config.iter().all(|(key, value)| {
        Preference::classify(key, services).is_some_and(|kind| kind.accepts(value))
    })
}

fn normalize(data: &mut Preferences) -> Result<(), RuleError> {
    // Mode is checked before peeling paired quotes, as in api_set_config.
    for (key, value) in data.iter_mut() {
        if worker(key, "_upgrade_mode") {
            *value = value.trim().to_ascii_lowercase();
            if !matches!(value.as_str(), "announce" | "managed") {
                return Err(RuleError::UpgradeMode);
            }
        }
        let mut text = value.trim();
        for quote in ['"', '\''] {
            if let Some(inner) = text.strip_prefix(quote).and_then(|s| s.strip_suffix(quote)) {
                text = inner;
            }
        }
        *value = text.to_owned();
    }
    if let Some(mode) = data.get_mut("ip_checks") {
        *mode = mode.trim().to_ascii_lowercase();
        if !matches!(mode.as_str(), "off" | "local" | "online") {
            return Err(RuleError::IpChecks);
        }
    }
    let mut clears = Vec::new();
    for (key, value) in data.iter_mut() {
        if worker(key, "_rent_currency") {
            *value = value.trim().to_ascii_uppercase();
            if !currency(value) {
                return Err(RuleError::RentCurrency);
            }
        }
        if worker(key, "_rent") && value.trim().is_empty() {
            clears.push((format!("{key}_currency"), String::new()));
        }
    }
    data.extend(clears);
    Ok(())
}

pub struct Settings {
    config: Preferences,
    services: Vec<Service>,
}

impl Settings {
    pub fn new(seed: Seed) -> Result<Self, RuleError> {
        let mut slugs = BTreeSet::new();
        let mut flags = BTreeSet::new();
        for service in &seed.services {
            if !identifier(&service.slug) || !slugs.insert(&service.slug) {
                return Err(RuleError::Unsupported);
            }
            for field in &service.fields {
                let key = format!("{}_{}", service.slug, field.name);
                if !field.valid()
                    || Preference::classify(&key, &seed.services).is_some()
                    || !flags.insert(key)
                {
                    return Err(RuleError::Unsupported);
                }
            }
        }
        if !public_values(&seed.config, &seed.services) {
            return Err(RuleError::Unsupported);
        }
        Ok(Self {
            config: seed.config,
            services: seed.services,
        })
    }

    pub fn masked(&self) -> MaskedConfig<'_> {
        let mut presence = BTreeMap::new();
        for service in &self.services {
            for field in &service.fields {
                if let Some(flag) = field.present {
                    presence.insert(format!("{}_{}", service.slug, field.name), flag);
                }
            }
        }
        MaskedConfig {
            config: &self.config,
            presence,
        }
    }

    pub fn health(&self) -> Vec<HealthRow<'_>> {
        self.services.iter().flat_map(Service::rows).collect()
    }

    pub fn clear(&mut self, slug: &str) -> Result<Outcome, RuleError> {
        let service = self
            .services
            .iter_mut()
            .find(|s| s.slug == slug && !s.fields.is_empty())
            .ok_or(RuleError::UnknownService)?;
        for field in &mut service.fields {
            field.present = None;
            field.health = None;
        }
        self.config.remove(&format!("{slug}_signup_bonus"));
        Ok(Outcome::Cleared)
    }

    pub fn save(&mut self, update: ConfigUpdate) -> Result<Outcome, RuleError> {
        let ConfigUpdate {
            mut data,
            expected_tariff,
        } = update;
        if data
            .keys()
            .any(|key| Preference::classify(key, &self.services).is_none())
        {
            return Err(RuleError::Unsupported);
        }
        normalize(&mut data)?;
        let merged = |key: &str| {
            data.get(key)
                .or_else(|| self.config.get(key))
                .map(String::as_str)
                .unwrap_or("")
        };
        for key in data.keys() {
            if let Some(prefix) = machine(key, "_heat").or_else(|| machine(key, "_heat_months")) {
                let source = merged(&format!("{prefix}_heat"));
                if !source.is_empty()
                    && !source.eq_ignore_ascii_case("none")
                    && !months(merged(&format!("{prefix}_heat_months")))
                {
                    return Err(RuleError::HeatMonths);
                }
            }
        }
        if !public_values(&data, &self.services) {
            return Err(RuleError::Unsupported);
        }

        let check = expected_tariff.is_some()
            && (data.is_empty()
                || [PRICE, LEGACY, CURRENCY]
                    .iter()
                    .any(|k| data.contains_key(*k)));
        let clearing = [PRICE, LEGACY]
            .iter()
            .all(|k| data.get(*k).is_some_and(String::is_empty));
        let before = tariff(&self.config);
        if check && expected_tariff.as_ref() != Some(&before) {
            return Ok(Outcome::Conflict {
                saved: false,
                power_price_per_kwh: before.price,
                power_currency: before.currency,
            });
        }
        let cleared = (clearing || check)
            && !before.price.is_empty()
            && merged(PRICE).is_empty()
            && merged(LEGACY).is_empty();
        self.config.extend(data);
        Ok(if cleared {
            Outcome::Cleared
        } else {
            Outcome::Saved
        })
    }
}
