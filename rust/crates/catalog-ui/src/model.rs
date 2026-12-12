use serde_json::Value;
use std::collections::HashSet;

pub(crate) const CATEGORIES: [&str; 6] = [
    "bandwidth",
    "depin",
    "storage",
    "compute",
    "mining",
    "sensors",
];

/// A shipped service identifier that can be passed unchanged as a query value.
/// Exclude the catalog's reserved names and deployment suffixes.
pub fn valid_slug(slug: &str) -> bool {
    !slug.starts_with("custom-")
        && slug != "tunnel"
        && !slug.starts_with("tunnel-")
        && !matches!(slug.rsplit('-').next(), Some("next" | "moving"))
        && slug.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Provider {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub category: Option<&'static str>,
    pub grade: Option<String>,
    pub deployed: bool,
    pub manual_only: bool,
    pub third_party_image: bool,
    pub selected: bool,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct CatalogView {
    pub providers: Vec<Provider>,
    pub query: String,
    pub category: Option<&'static str>,
    pub can_setup: bool,
}

fn category(value: &Value) -> Option<&'static str> {
    CATEGORIES.into_iter().find(|&key| value == key)
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn selected(value: &Value, slug: &str) -> bool {
    value == slug
        || value
            .as_array()
            .is_some_and(|items| items.iter().any(|s| s == slug))
}

/// Accept the available-services array or an envelope with `services`, `q`,
/// `category`, `service` (one slug or an array) and optional `can_setup`.
/// A composite host snapshot may also put the rows under `catalog`.
/// The host supplies already localized service text and controls permissions.
pub fn project(data: &Value) -> CatalogView {
    let rows = data
        .as_array()
        .or_else(|| data["services"].as_array())
        .or_else(|| data["catalog"].as_array());
    let can_setup = data["can_setup"].as_bool().unwrap_or(true);
    let mut seen = HashSet::new();
    let providers = rows
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let slug = row["slug"].as_str()?;
            if !valid_slug(slug)
                || (row.get("status").is_some()
                    && !matches!(row["status"].as_str(), Some("active" | "beta")))
                || !seen.insert(slug)
            {
                return None;
            }
            let docker = &row["docker"];
            let manual_only = row["manual_only"]
                .as_bool()
                .unwrap_or_else(|| text(&docker["image"]).is_none())
                || row["requirements"]["container_prohibited"] == true;
            let rating = &row["rating_result"];
            let grade = text(&rating["grade"])
                .filter(|grade| {
                    rating["rated"] == true && matches!(*grade, "A" | "B" | "C" | "D" | "F")
                })
                .map(str::to_owned);
            Some(Provider {
                slug: slug.to_owned(),
                name: text(&row["name"]).unwrap_or(slug).to_owned(),
                description: text(&row["short_description"])
                    .or_else(|| text(&row["description"]))
                    .unwrap_or_default()
                    .to_owned(),
                category: category(&row["category"]),
                grade,
                deployed: row["deployed"] == true,
                manual_only,
                third_party_image: !manual_only
                    && (row["third_party_image"] == true || docker["official"] == false),
                selected: can_setup && !manual_only && selected(&data["service"], slug),
            })
        })
        .collect();
    CatalogView {
        providers,
        query: text(&data["q"]).unwrap_or_default().to_owned(),
        category: category(&data["category"]),
        can_setup,
    }
}
