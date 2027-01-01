//! The guides say the same about the home connection as the catalog (services/).
use cashpilot_tools_docs::{files, re, read, root};
use serde_norway::Value;

/// (service, what the catalog says about a home IP, what its guide says)
fn home_ip_rows() -> Vec<(String, bool, bool)> {
    let mut rows = Vec::new();
    for path in files("services", &[".yml"]) {
        let name = path.rsplit('/').next().unwrap_or_default();
        if path.split('/').any(|part| part.starts_with('_')) {
            continue;
        }
        let entry: Value =
            serde_norway::from_str(&read(&path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        let slug = name.trim_end_matches(".yml").to_owned();
        let guide = format!("docs/guides/{slug}.md");
        let needs = entry["requirements"]["residential_ip"].as_bool();
        if let (Some(needs), true) = (needs, root().join(&guide).is_file())
            && let Some(said) = says(&read(&guide))
        {
            rows.push((slug, needs, said));
        }
    }
    rows
}

/// The Yes or No of the row "Residential IP" in the table of a guide.
fn says(guide: &str) -> Option<bool> {
    let row = re(r"(?m)^\| Residential IP(?: required)? \| (Yes|No)\b");
    row.captures(guide).map(|found| &found[1] == "Yes")
}

#[test]
fn a_guide_says_what_the_catalog_says_about_a_home_ip() {
    let rows = home_ip_rows();
    assert!(rows.len() > 20, "{}", rows.len());
    for (slug, needs, said) in rows {
        assert_eq!(said, needs, "docs/guides/{slug}.md");
    }
    assert_eq!(says("| Residential IP | No |"), Some(false));
    assert_eq!(
        says("| Residential IP required | Yes, always |"),
        Some(true)
    );
    assert_eq!(says("| VPS allowed | No |"), None);
}

/// Traffmonetizer allows a home connection only, and no mobile data.
#[test]
fn the_guide_of_traffmonetizer_keeps_it_on_home_connections() {
    let guide = read("docs/guides/traffmonetizer.md");
    let section = |start: &str, end: &str| {
        let (_, rest) = guide.split_once(start).expect(start);
        rest.split_once(end).expect(end).0
    };
    let moved = section("## Domain move", "## Requirements");
    assert!(moved.contains("Do not run Traffmonetizer on a VPS or a server."));
    assert!(moved.to_lowercase().contains("remove the container"));
    assert!(moved.contains("Redeploy only on residential workers."));
    let earnings = section("## Earning Estimates", "## Cashing out");
    assert!(earnings.contains("residential IP"));
    for never in ["cellular", "mobile data"] {
        assert!(!earnings.to_lowercase().contains(never), "{never}");
    }
}
