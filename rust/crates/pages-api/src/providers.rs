//! First-run provider list from the pinned, read-only service catalog.
use cashpilot_catalog::{Catalog, Overlay, match_locale};
use icu_normalizer::DecomposingNormalizerBorrowed;
use icu_properties::{CodePointMapData, props::GeneralCategory};
use serde_json::Value;
use std::{io, path::PathBuf, sync::OnceLock};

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

fn fold_name_utf16(name: &str) -> Vec<u16> {
    let nfd = DecomposingNormalizerBorrowed::new_nfd();
    let gc = CodePointMapData::<GeneralCategory>::new();
    let lower = name.to_lowercase();
    let mut out = Vec::with_capacity(lower.len());
    for ch in nfd.normalize_iter(lower.chars()) {
        if !matches!(
            gc.get(ch),
            GeneralCategory::NonspacingMark
                | GeneralCategory::SpacingMark
                | GeneralCategory::EnclosingMark
        ) {
            let mut buf = [0u16; 2];
            out.extend_from_slice(ch.encode_utf16(&mut buf));
        }
    }
    out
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
        let raw_name = text(&service["name"]);
        let name = if raw_name.is_empty() { slug } else { raw_name };
        let category = text(&service["category"]);
        let rated = rating["rated"] == true;
        let grade = if rated { text(&rating["grade"]) } else { "" };
        let priority = service.get("priority").and_then(Value::as_i64);
        let key = (
            priority.is_none(),
            priority.unwrap_or(0),
            category.to_owned(),
            fold_name_utf16(raw_name),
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
                category: category.into(),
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
    fn onboarding_providers_follow_catalog_order_and_referral_rules() {
        let mut services = json!([
            {"slug":"zeta","name":"Zeta","category":"bandwidth","status":"active","website":"/zeta"},
            {"slug":"storage","name":"Alpha Storage","category":"storage","status":"active","website":"/alpha"},
            {"slug":"first","name":"First","category":"storage","status":"active","priority":1,"website":"/fallback","referral":{
                "signup_url":"/exact?a=1&b=2","code":"PUBLIC","bonus":{"referee":" New "}}},
            {"slug":"blocked","name":"Blocked","category":"bandwidth","status":"active","website":"/no","requirements":{"container_prohibited":true}},
            {"slug":"none","name":"None","category":"bandwidth","status":"active","website":"/no","referral":{"account":false}},
            {"slug":"missing","name":"Missing","category":"bandwidth","status":"active"},
            {"slug":"old","name":"Old","category":"bandwidth","status":"retired","website":"/no"},
            {"slug":"accented","name":"Éclair","category":"bandwidth","status":"beta","website":"/accented"},
            {"slug":"plain","name":"eclair","category":"bandwidth","status":"active","website":"/plain"}
        ]);
        let graded_a = json!({"rated":true,"grade":"A","score":7,"unknown_count":0});
        let graded_d = json!({"rated":true,"grade":"D","score":3,"unknown_count":0});
        let mut ratings = vec![graded_a; 9];
        ratings[2] = graded_d;
        ratings[7] = Value::Null;
        let overlay = Overlay::from_bytes("en", None);
        let rows = rank(services.as_array().unwrap().iter().zip(&ratings), &overlay);
        assert_eq!(
            rows.iter().map(|p| p.slug.as_str()).collect::<Vec<_>>(),
            ["first", "accented", "plain", "zeta", "storage"]
        );
        assert_eq!(rows[0].signup_url, "/exact?a=1&b=2");
        assert_eq!(rows[0].bonus, "New");
        assert_eq!(rows[0].grade, "D");
        assert!(rows[1].grade.is_empty());
        assert_eq!(rows[3].signup_url, "/zeta");
        services[2]["referral"]["code"] = Value::Null;
        let rows = rank(services.as_array().unwrap().iter().zip(&ratings), &overlay);
        assert!(rows[0].bonus.is_empty());
    }
}
