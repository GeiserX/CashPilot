//! First-run provider list from the pinned, read-only service catalog.
use cashpilot_catalog::{Catalog, Overlay, match_locale};
use serde_json::Value;
use std::{cmp::Reverse, io, path::PathBuf, sync::OnceLock};

// Only a catalog that loaded with services is kept. As Python's get_services(),
// an empty or failed load is tried again on the next request.
static SERVICES: OnceLock<Catalog> = OnceLock::new();

pub(super) struct Provider {
    pub slug: String,
    pub name: String,
    pub category: String,
    pub grade: String,
    pub signup_url: String,
    pub bonus: String,
    pub code_entry: String,
}

pub(super) fn providers(locale: &str) -> io::Result<Vec<Provider>> {
    let fresh;
    let services = match SERVICES.get() {
        Some(cached) => cached,
        None => {
            let loaded = Catalog::load_entries(
                cashpilot_bundled_assets::service_entries().map(|(p, b)| (PathBuf::from(p), b)),
                cashpilot_bundled_assets::ratings_yml(),
            )?;
            if loaded.services().is_empty() {
                fresh = loaded;
                &fresh
            } else {
                SERVICES.get_or_init(|| loaded)
            }
        }
    };
    let canonical = match_locale(locale);
    let overlay = Overlay::from_bytes(
        canonical,
        cashpilot_bundled_assets::catalog_overlay_yml(canonical),
    );
    Ok(rank(
        services.services().iter().map(|s| (s.data(), s.rating())),
        &overlay,
    ))
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn rank<'a>(
    services: impl Iterator<Item = (&'a Value, &'a Value)>,
    overlay: &Overlay,
) -> Vec<Provider> {
    let mut rows = Vec::new();
    for (service, rating) in services {
        let referral = &service["referral"];
        if !matches!(text(&service["status"]), "active" | "beta")
            || service["requirements"]["container_prohibited"] == true
            || referral["account"] == false
        {
            continue;
        }
        let signup = text(&referral["signup_url"]);
        let link = if signup.is_empty() {
            text(&service["website"])
        } else {
            signup
        };
        if link.is_empty() {
            continue;
        }
        let slug = text(&service["slug"]);
        let name = service["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(slug);
        let rated = rating["rated"] == true;
        let grade = if rated { text(&rating["grade"]) } else { "" };
        let grade_index = ["A", "B", "C", "D", "F"]
            .iter()
            .position(|g| *g == grade)
            .unwrap_or(5);
        let key = (
            !rated,
            grade_index,
            Reverse(rating["score"].as_u64().unwrap_or_default()),
            rating["unknown_count"].as_u64().unwrap_or_default(),
            name.to_lowercase(),
        );
        let bonus = if !signup.is_empty() && !text(&referral["code"]).is_empty() {
            let english = text(&referral["bonus"]["referee"]);
            overlay
                .translate(&format!("{slug}.referral.bonus.referee"), english)
                .trim()
                .to_owned()
        } else {
            String::new()
        };
        rows.push((
            key,
            Provider {
                slug: slug.into(),
                name: name.into(),
                category: text(&service["category"]).into(),
                grade: grade.into(),
                signup_url: link.into(),
                bonus,
                code_entry: text(&referral["code_entry"]).trim().into(),
            },
        ));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows.into_iter().map(|(_, row)| row).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ranking_and_account_eligibility_are_independent_of_catalog_priority() {
        let mut services = json!([
            {"slug":"late","status":"active","priority":1,"website":"/fallback"},
            {"slug":"alpha","status":"active","website":"/alpha"},
            {"slug":"early","status":"beta","website":"/fallback","referral":{
                "signup_url":"/exact?a=1&b=2","code":"PUBLIC","bonus":{"referee":" New "}}},
            {"slug":"blocked","status":"active","website":"/no","requirements":{"container_prohibited":true}},
            {"slug":"none","status":"active","website":"/no","referral":{"account":false}},
            {"slug":"missing","status":"active"},
            {"slug":"old","status":"retired","website":"/no"},
            {"slug":"unknown","status":"active","website":"/unknown"},
            {"slug":"lower","status":"active","website":"/lower"}
        ]);
        let best = json!({"rated":true,"grade":"A","score":7,"unknown_count":0});
        let weaker = json!({"rated":true,"grade":"B","score":10});
        let mut ratings = vec![best; 9];
        ratings[0] = Value::Null;
        ratings[1]["unknown_count"] = json!(1);
        ratings[7] = weaker;
        ratings[8]["score"] = json!(6);
        let overlay = Overlay::from_bytes("en", None);
        let rows = rank(services.as_array().unwrap().iter().zip(&ratings), &overlay);
        assert_eq!(
            rows.iter().map(|p| p.slug.as_str()).collect::<Vec<_>>(),
            ["early", "alpha", "lower", "unknown", "late"]
        );
        assert_eq!(rows[0].signup_url, "/exact?a=1&b=2");
        assert_eq!(rows[0].bonus, "New");
        assert_eq!(rows[4].signup_url, "/fallback");
        assert!(rows[4].grade.is_empty());
        services[2]["referral"]["code"] = Value::Null;
        let rows = rank(services.as_array().unwrap().iter().zip(&ratings), &overlay);
        assert!(rows[0].bonus.is_empty());
    }
}
