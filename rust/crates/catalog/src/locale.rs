use crate::{Catalog, Service};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, fs, io, path::Path};

const STORJ_SETUP_KEY: &str = "storj.docker.setup";
const STORJ_SETUP_PLACEHOLDER: &str = "${STORJ_SETUP_COMMAND}";
const STORJ_SETUP_MARKER: &str = "docker run ";

/// Keep the executable Storj command out of translations and their freshness hashes.
fn setup_template<'a>(key: &str, text: &'a str) -> (Cow<'a, str>, &'a str) {
    if key == STORJ_SETUP_KEY
        && let Some(idx) = text.find(STORJ_SETUP_MARKER)
    {
        let command = text[idx..].trim_end();
        return (
            Cow::Owned(text.replace(command, STORJ_SETUP_PLACEHOLDER)),
            command,
        );
    }
    (Cow::Borrowed(text), "")
}

pub const LOCALES: &[&str] = &[
    "en", "es", "pt-BR", "fr", "de", "it", "nl", "pl", "ru", "uk", "tr", "ar", "hi", "id", "vi",
    "th", "fil", "zh-Hans", "ja", "ko",
];

pub fn match_locale(tag: &str) -> &'static str {
    let tag = tag.trim().replace('_', "-").to_ascii_lowercase();
    match tag.split('-').next().unwrap_or_default() {
        "pt" => "pt-BR",
        "zh" => "zh-Hans",
        "tl" => "fil",
        "in" => "id",
        language => LOCALES
            .iter()
            .copied()
            .find(|&loc| loc == language)
            .unwrap_or("en"),
    }
}

/// Preferred supported language, with ties resolved in header order.
pub fn negotiate_locale(header: &str) -> &'static str {
    let mut best = "en";
    let mut weight = 0.0;
    for part in header.split(',') {
        let mut fields = part.trim().split(';');
        let tag = fields.next().unwrap_or_default().trim();
        let mut q = 1.0;
        for param in fields {
            let (key, value) = param.trim().split_once('=').unwrap_or((param.trim(), ""));
            if key.trim().eq_ignore_ascii_case("q") {
                q = value.trim().parse::<f64>().unwrap_or(0.0);
            }
        }
        let locale = match_locale(tag);
        if q > weight
            && (locale != "en"
                || tag
                    .split('-')
                    .next()
                    .unwrap_or_default()
                    .eq_ignore_ascii_case("en"))
        {
            weight = q;
            best = locale;
        }
    }
    best
}

/// A reusable, read-only translation table. An absent or malformed table
/// behaves like an empty table. The English source stays in the service.
pub struct Overlay {
    locale: &'static str,
    entries: Value,
}

impl Overlay {
    pub fn load(root: impl AsRef<Path>, tag: &str) -> io::Result<Self> {
        let locale = match_locale(tag);
        let path = root.as_ref().join("_i18n").join(format!("{locale}.yml"));
        let raw = if locale != "en" && path.is_file() {
            Some(fs::read(path)?)
        } else {
            None
        };
        Ok(Self::from_bytes(tag, raw.as_deref()))
    }

    /// Build a translation overlay directly from YAML bytes without touching the filesystem.
    pub fn from_bytes(tag: &str, bytes: Option<&[u8]>) -> Self {
        let locale = match_locale(tag);
        let entries = if locale != "en" {
            bytes
                .and_then(|raw| serde_norway::from_slice(raw).ok())
                .unwrap_or_default()
        } else {
            Value::Null
        };
        Self { locale, entries }
    }

    pub fn locale(&self) -> &'static str {
        self.locale
    }

    pub fn translate<'a>(&'a self, key: &str, english: &'a str) -> Cow<'a, str> {
        let entry = &self.entries[key];
        if let Some(text) = entry["text"].as_str().filter(|s| !s.trim().is_empty()) {
            let (template, command) = setup_template(key, english);
            let digest = format!("{:x}", Sha256::digest(template.as_bytes()));
            if entry["source"] == digest[..12] {
                if !command.is_empty() {
                    if text.matches(STORJ_SETUP_PLACEHOLDER).count() != 1 {
                        return Cow::Borrowed(english);
                    }
                    return Cow::Owned(text.replace(STORJ_SETUP_PLACEHOLDER, command));
                }
                return Cow::Borrowed(text);
            }
        }
        Cow::Borrowed(english)
    }

    pub fn localized(&self, service: &Service) -> Value {
        let mut data = service.data().clone();
        // Match Python's localized_service even for English. Keep the raw record intact.
        if let Some(Value::Object(earnings)) = data.get_mut("earnings") {
            for field in ["monthly_low", "monthly_high", "per"] {
                earnings.shift_remove(field);
            }
        }
        if self.locale != "en" {
            visit(&mut data, |path, text| {
                let key = format!("{}.{path}", service.slug());
                let translated = self.translate(&key, text);
                if translated.as_ref() != text.as_str() {
                    *text = translated.into_owned();
                }
            });
        }
        data
    }

    /// Translated strings keyed by field path, without the slug prefix.
    pub fn service_strings(&self, service: &Service) -> Map<String, Value> {
        let mut result = Map::new();
        visit(&mut service.data().clone(), |path, text| {
            let key = format!("{}.{path}", service.slug());
            result.insert(path, self.translate(&key, text).into_owned().into());
        });
        result
    }
}

impl Catalog {
    /// English translation source for visible services, ordered by slug and field.
    pub fn strings(&self) -> Map<String, Value> {
        let mut services: Vec<_> = self.visible().collect();
        services.sort_by_key(|s| s.slug());
        let mut result = Map::new();
        for service in services {
            visit(&mut service.data().clone(), |path, text| {
                let key = format!("{}.{path}", service.slug());
                let (template, _) = setup_template(&key, text);
                result.insert(key, template.into_owned().into());
            });
        }
        result
    }
}

// Keep the whitelist explicit. In particular, never translate arbitrary strings
// from URLs, commands, environment defaults, or rating evidence sources.
const FIELDS: &[&str] = &[
    "description",
    "short_description",
    "docker.env[key].label",
    "docker.env[key].description",
    "docker.setup",
    "docker.runtime_reason",
    "docker.critical_volumes[].holds",
    "docker.health_signals[].means",
    "docker.health_probe.checks[].means",
    "device_link.steps",
    "earnings.notes",
    "payment.minimum_payout",
    "payment.frequency",
    "cashout.notes",
    "payout.notes",
    "collector.credential_hint",
    "referral.bonus.referrer",
    "referral.bonus.referee",
    "requirements.note",
    "requirements.hosting_note",
    "requirements.min_bandwidth",
    "requirements.min_storage",
    "mining.pool_fee_note",
    "obligations[id].title",
    "obligations[id].loss",
    "obligations[id].how",
    "daily_reward.what",
    "daily_reward.how",
    "disclosure.*",
    "rating.cons[].text",
    "rating.pros[].text",
    "incidents[].title",
    "incidents[].summary",
];

fn visit(data: &mut Value, mut f: impl FnMut(String, &mut String)) {
    for field in FIELDS {
        slots(data, field, "", &mut f);
    }
}

fn slots(node: &mut Value, field: &str, prefix: &str, f: &mut impl FnMut(String, &mut String)) {
    let Some(map) = node.as_object_mut() else {
        return;
    };
    let Some((head, rest)) = field.split_once('.') else {
        for (key, val) in map {
            if (key == field || field == "*")
                && let Value::String(text) = val
                && text.chars().any(char::is_alphabetic)
            {
                f(format!("{prefix}{key}"), text);
            }
        }
        return;
    };
    if let Some((name, ident)) = head.trim_end_matches(']').split_once('[') {
        let Some(Value::Array(items)) = map.get_mut(name) else {
            return;
        };
        for (i, item) in items.iter_mut().enumerate() {
            let label = if ident.is_empty() {
                i.to_string()
            } else {
                match &item[ident] {
                    Value::String(s) if !s.is_empty() && !s.contains('.') => s.clone(),
                    Value::Number(n) if n.is_i64() => n.to_string(),
                    _ => continue,
                }
            };
            slots(item, rest, &format!("{prefix}{name}.{label}."), f);
        }
    } else if let Some(child) = map.get_mut(head) {
        slots(child, rest, &format!("{prefix}{head}."), f);
    }
}
