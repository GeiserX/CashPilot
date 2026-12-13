//! Pure public-data previews. The host provides a synthetic catalog in display order.
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
pub enum Selection<'a> {
    Single(&'a str),
    Multi(&'a [String]),
    All,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PreviewError {
    NotFound(String),
    Invalid(String),
}

use PreviewError::{Invalid, NotFound};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Inventory {
    services: Vec<Service>,
    workers: Vec<Worker>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Worker {
    id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Service {
    slug: String,
    name: Option<String>,
    category: Option<String>,
    status: Option<String>,
    docker: Option<Definition>,
}

// An excluded definition must never turn into a partial service. Keep only the
// fact that it was excluded, so an all-services preview can skip it.
#[derive(Deserialize)]
#[serde(untagged)]
enum Definition {
    Public(Box<Docker>),
    Excluded(IgnoredAny),
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Docker {
    image: String,
    image_by_arch: HashMap<String, String>,
    fence_gated: bool,
    env: Vec<Setting>,
    init: Option<bool>,
    stop_timeout: Value,
    resources: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setting {
    key: String,
    #[serde(default)]
    required: bool,
    label: Option<String>,
    #[serde(default)]
    default: String,
}

const EXCLUDED: &str = "Unsupported service in public Compose preview";

fn architecture(raw: Option<&str>) -> Result<Option<&'static str>, PreviewError> {
    let raw = raw.unwrap_or_default();
    match raw.trim().to_ascii_lowercase().as_str() {
        "" => Ok(None),
        "amd64" | "x86_64" => Ok(Some("amd64")),
        "aarch64" | "arm64" | "arm64-v8a" | "armv8l" => Ok(Some("arm64")),
        "arm" | "armv7l" | "armv6l" | "armhf" | "armeabi-v7a" => Ok(Some("arm")),
        _ => Err(Invalid(format!(
            "Unknown architecture '{}': use one of amd64, arm, arm64",
            public_identifier(raw)
        ))),
    }
}

// Only public identifiers are echoed in errors or interpolated into comments.
fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn public_identifier(s: &str) -> &str {
    if identifier(s.trim()) {
        s.trim()
    } else {
        "<invalid>"
    }
}

fn synthetic_image(image: &str) -> bool {
    let (name, tag) = image.split_once(':').unwrap_or((image, "default"));
    name.strip_prefix("preview-").is_some_and(identifier) && identifier(tag)
}

impl Docker {
    fn image(&self, arch: Option<&str>) -> &str {
        arch.and_then(|family| self.image_by_arch.get(family))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.image)
    }

    fn environment(&self) -> Result<Map<String, Value>, PreviewError> {
        let mut env = Map::new();
        for setting in &self.env {
            let key = setting.key.as_str();
            if !matches!(
                key,
                "THEME" | "COLOR" | "BANNER" | "DISPLAY_NAME" | "MESSAGE"
            ) {
                return Err(Invalid(EXCLUDED.into()));
            }
            let value = if !setting.default.is_empty() {
                setting.default.replace("{hostname}", "preview")
            } else if setting.required {
                format!("<{}>", setting.label.as_deref().unwrap_or(key))
            } else {
                continue;
            };
            env.insert(key.into(), Value::String(value.replace('$', "$$")));
        }
        Ok(env)
    }

    /// As Python `int()`: booleans count as 0 or 1 and floats truncate toward zero.
    fn grace(&self) -> i64 {
        let whole = |f: f64| (f.is_finite() && f.abs() < i64::MAX as f64).then(|| f.trunc() as i64);
        match &self.stop_timeout {
            Value::Bool(b) => Some(i64::from(*b)),
            Value::Number(n) => n.as_i64().or_else(|| whole(n.as_f64()?)),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        }
        .filter(|n| *n > 0)
        .unwrap_or(30)
    }

    fn render(&self, service: &Service, image: &str) -> Result<Value, PreviewError> {
        let slug = &service.slug;
        let category = service.category.as_deref().unwrap_or("bandwidth");
        if !identifier(slug) || !identifier(category) || !synthetic_image(image) {
            return Err(Invalid(EXCLUDED.into()));
        }
        let mut block = json!({
            "image": image,
            "container_name": format!("cashpilot-{slug}"),
            "restart": "unless-stopped",
            "labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": slug,
                "cashpilot.version": "1",
                "cashpilot.category": category,
                "cashpilot.deployed-by": "compose"
            },
            "logging": {
                "driver": "json-file",
                "options": {"max-size": "10m", "max-file": "3"}
            },
            "hostname": format!("cashpilot-{slug}")
        });
        let env = self.environment()?;
        if !env.is_empty() {
            block["environment"] = Value::Object(env);
        }
        block["init"] = json!(self.init.unwrap_or(true));
        block["stop_grace_period"] = json!(format!("{}s", self.grace()));
        // A missing, null or non-mapping resources section contributes no keys.
        for key in [
            "mem_limit",
            "mem_reservation",
            "cpu_shares",
            "oom_score_adj",
        ] {
            let Some(value) = self.resources.get(key).filter(|v| !v.is_null()) else {
                continue;
            };
            let size = matches!(key, "mem_limit" | "mem_reservation")
                && value
                    .as_str()
                    .is_some_and(|s| s.bytes().all(|b| b.is_ascii_alphanumeric()));
            if !size && !value.is_i64() {
                return Err(Invalid(EXCLUDED.into()));
            }
            block[key] = value.clone();
        }
        Ok(block)
    }
}

impl Service {
    fn block(
        &self,
        selection: Selection<'_>,
        arch: Option<&str>,
    ) -> Result<Option<Value>, PreviewError> {
        let single = matches!(selection, Selection::Single(_));
        let all = matches!(selection, Selection::All);
        let slug = &self.slug;
        if let Some(status @ ("broken" | "dead" | "dropped")) = self.status.as_deref() {
            return if single {
                Err(Invalid(format!(
                    "Service {slug} is no longer available ({status})"
                )))
            } else {
                Ok(None)
            };
        }
        let docker = match &self.docker {
            Some(Definition::Public(d)) => Some(d.as_ref()),
            Some(Definition::Excluded(_)) if all => return Ok(None),
            Some(Definition::Excluded(_)) => return Err(Invalid(EXCLUDED.into())),
            None => None,
        };
        if docker.is_some_and(|d| d.fence_gated) {
            if !single {
                return Ok(None);
            }
            let name = self
                .name
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(slug);
            return Err(Invalid(format!(
                "{name} runs only behind a CashPilot worker's LAN fence, so it has no Compose export. Deploy it from the dashboard."
            )));
        }
        // The all route preselects only entries with a base image.
        let Some(docker) = docker
            .filter(|d| !all || !d.image.is_empty())
            .filter(|d| !d.image(arch).is_empty())
        else {
            return if single {
                Err(Invalid(format!("Service {slug} has no Docker image")))
            } else {
                Ok(None)
            };
        };
        match docker.render(self, docker.image(arch)) {
            Ok(block) => Ok(Some(block)),
            Err(_) if all => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl Inventory {
    fn check_worker(&self, worker: Option<i64>) -> Result<(), PreviewError> {
        if worker.is_some_and(|id| !self.workers.iter().any(|w| w.id == id)) {
            return Err(NotFound("Worker not found".into()));
        }
        Ok(())
    }

    /// Shared by the HTTP surface and offline callers. No filesystem or machine lookups.
    pub fn preview(
        &self,
        selection: Selection<'_>,
        arch: Option<&str>,
        worker: Option<i64>,
    ) -> Result<String, PreviewError> {
        let by_slug: HashMap<_, _> = self.services.iter().map(|s| (s.slug.as_str(), s)).collect();
        if let Selection::Single(slug) = selection
            && !by_slug.contains_key(slug)
        {
            return Err(NotFound(format!(
                "Service '{}' not found",
                public_identifier(slug)
            )));
        }
        // GET resolves the worker first. POST evaluates its arch argument first.
        let family = if matches!(selection, Selection::Multi(_)) {
            let family = architecture(arch)?;
            self.check_worker(worker)?;
            family
        } else {
            self.check_worker(worker)?;
            architecture(arch)?
        };
        let mut services = Map::new();
        let mut append = |service: &Service| -> Result<(), PreviewError> {
            if let Some(block) = service.block(selection, family)? {
                services.insert(format!("cashpilot-{}", service.slug), block);
            }
            Ok(())
        };
        match selection {
            Selection::Single(slug) => append(by_slug[slug])?,
            Selection::Multi(slugs) => {
                let mut seen = HashSet::new();
                for slug in slugs {
                    if seen.insert(slug)
                        && let Some(service) = by_slug.get(slug.as_str())
                    {
                        append(service)?;
                    }
                }
            }
            Selection::All => {
                for service in &self.services {
                    append(service)?;
                }
            }
        }
        if services.is_empty() {
            return Err(Invalid("No deployable services found".into()));
        }
        let name = match selection {
            Selection::Single(slug) => slug,
            _ => "cashpilot-services",
        };
        let yaml = serde_norway::to_string(&json!({"services": services}))
            .map_err(|_| Invalid("Cannot render Compose preview".into()))?;
        Ok(format!(
            "# Generated by CashPilot for: {name}\n\
             # https://github.com/GeiserX/CashPilot\n\
             #\n\
             # Replace <placeholder> values with your actual credentials.\n\
             # Deploy with: docker compose up -d\n\
             #\n\
             # CashPilot labels are included so the dashboard can discover\n\
             # and monitor these containers even without Docker socket access.\n\n\
             {yaml}"
        ))
    }
}
