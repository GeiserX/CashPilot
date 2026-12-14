//! Project synthetic observations in collector and field order.
use crate::rules::identifier;
use chrono::DateTime;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub slug: String,
    pub fields: Vec<Field>,
    #[serde(default)]
    pub rejected: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub name: String,
    pub present: Option<bool>,
    #[serde(default)]
    pub durable: bool,
    pub health: Option<Observation>,
}

#[derive(Clone, Copy, Deserialize, Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    NoKnownExpiry,
    Fresh,
    ExpiringSoon,
    LikelyExpired,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub status: Status,
    pub age_hours: f64,
    pub expected_lifetime_hours: Option<u32>,
    pub expires_at: Option<String>,
}

impl Field {
    pub(crate) fn valid(&self) -> bool {
        identifier(&self.name)
            && self.health.as_ref().is_none_or(|h| {
                h.age_hours.is_finite()
                    && h.expires_at
                        .as_deref()
                        .is_none_or(|s| DateTime::parse_from_rfc3339(s).is_ok())
            })
    }
}

#[derive(Serialize)]
pub struct HealthRow<'a> {
    pub service: &'a str,
    pub field: &'a str,
    pub age_hours: f64,
    pub expected_lifetime_hours: Option<u32>,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub durable_alternative_missing: Vec<&'a str>,
}

impl Service {
    pub(crate) fn rows(&self) -> Vec<HealthRow<'_>> {
        let durable: Vec<_> = self.fields.iter().filter(|f| f.durable).collect();
        let missing: Vec<_> = durable
            .iter()
            .filter(|f| f.present != Some(true))
            .map(|f| f.name.as_str())
            .collect();
        let mut rows = Vec::new();
        for field in &self.fields {
            let (Some(true), Some(obs)) = (field.present, &field.health) else {
                continue;
            };
            let mut status = obs.status;
            let mut lifetime = obs.expected_lifetime_hours;
            let mut why = None;
            if !field.durable
                && !durable.is_empty()
                && missing.is_empty()
                && obs.expires_at.is_none()
            {
                status = Status::NoKnownExpiry;
                lifetime = None;
                let names = durable
                    .iter()
                    .map(|f| f.name.as_str())
                    .collect::<Vec<_>>()
                    .join(" and ");
                why = Some(format!(
                    "Short-lived on its own, but re-created on every run from the saved {names}, so its age does not matter."
                ));
            }
            if self.rejected {
                status = Status::LikelyExpired;
                why = Some("The provider rejected the saved credentials on the last run, so they need replacing whatever their age.".into());
            }
            rows.push(HealthRow {
                service: &self.slug,
                field: &field.name,
                age_hours: format!("{:.1}", obs.age_hours)
                    .parse()
                    .unwrap_or(obs.age_hours),
                expected_lifetime_hours: lifetime,
                status,
                expires_at: obs.expires_at.as_deref(),
                why,
                durable_alternative_missing: if !field.durable && lifetime.is_some() {
                    missing.clone()
                } else {
                    vec![]
                },
            });
        }
        rows
    }
}
