use cashpilot_catalog_ui::{project, valid_slug};
use serde_json::{Value, json};

fn example() -> Value {
    serde_json::from_str(include_str!("../fixtures/catalog.json")).unwrap()
}

#[test]
fn shipped_slugs_are_single_query_values() {
    for slug in ["2example", "sample", "sample-2-a"] {
        assert!(valid_slug(slug));
    }
    for slug in [
        "",
        " ",
        "a b",
        "-sample",
        "sample-",
        "a--b",
        "a/b",
        "a?b",
        "a&b",
        "a#b",
        "a%20b",
        "../sample",
        "a\"b",
        "a_b",
        "Sample",
        "a\nb",
        "tunnel",
        "tunnel-2",
        "custom-a",
        "a-next",
        "a-moving",
    ] {
        assert!(!valid_slug(slug), "{slug:?}");
    }
}

#[test]
fn available_rows_preserve_order_and_skip_invalid_or_duplicate_services() {
    let rows = project(&json!([
        null, {"slug":5}, {"slug":"invalid","status":42}, {"slug":"../bad"}, {"slug":"old","status":"dead"},
        {"slug":"first","name":"  First  ","docker":{"image":"sample","official":false}},
        {"slug":"first","name":"Duplicate"},
        {"slug":"second","rating_result":{"rated":false,"grade":"B"}},
        {"slug":"third","manual_only":false,"requirements":{"container_prohibited":true}}
    ]))
    .providers;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].name, "First");
    assert!(rows[0].third_party_image);
    assert!(!rows[0].manual_only);
    assert_eq!(rows[1].name, "second");
    assert!(rows[1].grade.is_none());
    assert!(rows[2].manual_only);
    assert!(project(&Value::Null).providers.is_empty());
    let composite = json!({"catalog": example()["services"]});
    assert_eq!(project(&composite), project(&example()["services"]));
}

#[test]
fn setup_selection_accepts_single_and_repeated_service_fields() {
    let mut data = example();
    let rows = project(&data).providers;
    assert_eq!(rows[0].grade.as_deref(), Some("B"));
    assert!(rows[0].selected);
    assert!(!rows[1].selected);
    assert!(rows[1].deployed);
    data["service"] = json!(["sample-compute", "sample-sensors", "missing"]);
    let rows = project(&data).providers;
    assert!(!rows[0].selected);
    assert!(rows[1].selected);
    assert!(!rows[2].selected);
    data["can_setup"] = json!(false);
    assert!(project(&data).providers.iter().all(|p| !p.selected));
}

#[cfg(feature = "ssr")]
mod ssr {
    use super::*;
    use cashpilot_catalog_ui::screen;
    use cashpilot_i18n::Catalog;
    use leptos::prelude::*;

    fn render(data: &Value, base: &str, setup: bool) -> String {
        let english = json!({"catalog.heading":"Host catalog"});
        let messages = Catalog::web("ar", &english, &Value::Null);
        Owner::new().with(|| screen(data, &messages, base, setup).to_html())
    }

    #[test]
    fn catalog_uses_only_local_navigation_and_escaped_display_fields() {
        let mut data = example();
        data["services"][0]["name"] = json!("<script>test</script>");
        data["services"][0]["website"] = json!("ignored-website");
        data["services"][0]["referral"] = json!({"signup_url":"ignored-signup"});
        let html = render(&data, "/tools/cp/", false);
        assert!(html.contains("Host catalog"));
        assert!(html.contains("dir=\"rtl\""));
        assert!(html.contains("action=\"/tools/cp/catalog\""));
        assert!(html.contains("href=\"/tools/cp/setup?service=sample-storage\""));
        assert!(!html.contains("?service=sample-sensors"));
        assert!(html.contains("Grade B"));
        assert!(html.contains("Third-party image"));
        assert!(html.contains("&lt;script"));
        assert!(!html.contains("<script>"));
        assert!(!html.contains("ignored-"));
        assert!(!render(&data, "//other-host", false).contains("other-host"));
        data["can_setup"] = json!(false);
        assert!(!render(&data, "", false).contains("href="));
        assert!(!render(&data, "", true).contains("type=\"checkbox\""));
    }

    #[test]
    fn setup_keeps_checked_inputs_during_filtering() {
        let mut data = example();
        data["q"] = json!(" SpAre ");
        data["category"] = json!("compute");
        let html = render(&data, "", true);
        assert!(html.contains("action=\"/setup\""));
        assert!(html.contains("Pick services"));
        assert!(html.contains("Services · 1"));
        assert_eq!(html.matches("type=\"checkbox\"").count(), 2);
        assert_eq!(html.matches("name=\"service\"").count(), 2);
        assert!(html.contains("checked"));
        assert!(!html.contains("href="));
        data["category"] = json!("storage");
        assert!(render(&data, "", true).contains("No services match your filters."));
    }

    #[test]
    fn empty_catalog_has_a_live_message_in_both_modes() {
        for setup in [false, true] {
            let html = render(&json!([]), "", setup);
            assert!(html.contains("role=\"status\""));
            assert!(html.contains("No services match your filters."));
            assert!(!html.contains("data-slug="));
        }
    }
}
