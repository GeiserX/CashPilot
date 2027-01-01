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

const REFERRAL_NOTE: &str =
    "<small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>";

/// What a guide does wrong with the referral link of its service: the reader is told that
/// the maintainer may earn from it right under the link, and meets no link without it first.
fn referral_faults(guide: &str, link: &str, website: &str) -> Vec<&'static str> {
    let Some((before, after)) = guide.split_once(link) else {
        return vec!["no referral link"];
    };
    let mut faults = Vec::new();
    let under = after.lines().skip(1).take(3);
    let mut under = under.map(|line| line.trim_start_matches(['>', ' ']).trim());
    if under.find(|line| !line.is_empty()) != Some(REFERRAL_NOTE) {
        faults.push("no note under the link");
    }
    let plain = website.trim_end_matches('/');
    if re(r"\]\(([^)\s]+)\)")
        .captures_iter(before)
        .any(|found| found[1].trim_end_matches('/') == plain)
    {
        faults.push("a link without the referral comes first");
    }
    faults
}

#[test]
fn a_guide_says_that_its_link_is_a_referral() {
    let mut checked = 0;
    for path in files("services", &[".yml"]) {
        if path.split('/').any(|part| part.starts_with('_')) {
            continue;
        }
        let entry: Value =
            serde_norway::from_str(&read(&path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let guide = format!("docs/guides/{}.md", text(&entry["slug"]));
        let live = matches!(entry["status"].as_str(), Some("active" | "beta"));
        let code = text(&entry["referral"]["code"]);
        if !live || code.is_empty() || !root().join(&guide).is_file() {
            continue;
        }
        let link = text(&entry["referral"]["signup_url"]);
        let website = text(&entry["website"]);
        assert!(!link.is_empty() && !website.is_empty(), "{path}");
        let page = read(&guide);
        assert_eq!(referral_faults(&page, &link, &website), [""; 0], "{guide}");
        checked += 1;

        let silent = page.replace(REFERRAL_NOTE, "");
        assert_eq!(
            referral_faults(&silent, &link, &website),
            ["no note under the link"],
            "{guide}"
        );
        if website.contains(&link) {
            continue; // the website is the referral link itself
        }
        let plain = format!("[Website]({website})\n\n{page}");
        assert_eq!(
            referral_faults(&plain, &link, &website),
            ["a link without the referral comes first"],
            "{guide}"
        );
    }
    assert!(checked >= 20, "{checked}");
    let faults = referral_faults("no link", "https://x.example/r/A1", "https://x.example");
    assert_eq!(faults, ["no referral link"]);
}

/// The reader looks in the log for the words that the page shows.
#[test]
fn getting_started_shows_the_line_of_the_setup_token() {
    let source = read("rust/crates/store-server/src/keys.rs");
    let marker = re(r#"SETUP_TOKEN_LOG_MARKER: &str = "([^"]+)""#);
    let marker = &marker.captures(&source).expect("the words of the log")[1];
    let page = read("docs/getting-started.md");
    assert!(page.contains(&format!("{marker}: <token>")), "{marker}");
    assert!(page.contains("ssh -L 8080:localhost:8080 <your-server>"));
}
