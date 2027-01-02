//! zensical.toml: what the documentation site publishes and where it redirects.
use cashpilot_tools_docs::{git, re, read, root, site, skip};
use std::fs;

/// Working notes of an agent. Two of them were once public on the site.
const NOTES: [&str; 3] = ["GOAL.md", "AUTOPILOT-WORKLOG.md", "DEFERRED-QUESTIONS.md"];

/// The address of a page. A folder's README.md and index.md get the same one.
fn url(page: &str) -> String {
    let page = page.split('#').next().unwrap_or_default();
    let (folder, name) = page.rsplit_once('/').unwrap_or(("", page));
    let folder = if folder.is_empty() {
        String::new()
    } else {
        format!("{folder}/")
    };
    let stem = name.strip_suffix(".md").unwrap_or(name);
    if ["index", "readme"].contains(&stem.to_lowercase().as_str()) {
        folder
    } else {
        format!("{folder}{stem}/")
    }
}

/// Redirects that send the browser to their own address. The guide list reloaded itself (#465).
fn loops<'a>(redirects: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<&'a str> {
    redirects
        .into_iter()
        .filter(|(from, to)| url(from) == url(to))
        .map(|(from, _)| from)
        .collect()
}

#[test]
fn no_redirect_points_at_its_own_address() {
    let site = site();
    let maps = site["plugins"]["redirects"]["redirect_maps"]
        .as_table()
        .expect("redirect_maps is a table");
    assert!(!maps.is_empty(), "no redirect was read");
    let pairs = maps
        .iter()
        .map(|(from, to)| (from.as_str(), to.as_str().expect("a page")));
    assert_eq!(loops(pairs), [""; 0]);
}

#[test]
fn the_check_finds_a_redirect_that_loops() {
    assert_eq!(url("guides/README.md"), "guides/");
    assert_eq!(url("contributing.md"), "contributing/");
    let pairs = [
        ("guides/README.md", "guides/index.md"),
        ("upgrade-v1.md", "upgrading.md#v100-per-worker-fleet-keys"),
        ("faq.md", "faq.md#top"),
    ];
    assert_eq!(loops(pairs), ["guides/README.md", "faq.md"]);
}

/// Notes among `names` that `exclude` (the exclude_docs text) does not keep off the site by name.
fn published<'a>(exclude: &str, names: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let listed: Vec<_> = exclude.lines().map(str::trim).collect();
    let note = re(r"(?i)^(GOAL|.*WORKLOG|DEFERRED-QUESTIONS|.*-STATE|NOTES)");
    names
        .into_iter()
        .filter(|name| name.ends_with(".md") && note.is_match(name) && !listed.contains(name))
        .collect()
}

#[test]
fn no_agent_note_reaches_the_site() {
    let site = site();
    let exclude = site["exclude_docs"].as_str().expect("exclude_docs");
    assert_eq!(published(exclude, NOTES), [""; 0]);
    let docs: Vec<_> = fs::read_dir(root().join("docs"))
        .expect("docs/")
        .map(|entry| {
            entry
                .expect("a file")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    assert!(docs.len() > 20, "docs/ was not read");
    assert_eq!(published(exclude, docs.iter().map(String::as_str)), [""; 0]);

    // The same list without its first note, with it in a comment, and with a new note.
    assert_eq!(
        published(&exclude.replace("GOAL.md", ""), NOTES),
        ["GOAL.md"]
    );
    assert_eq!(
        published(&exclude.replace("GOAL.md", "# GOAL.md"), NOTES),
        ["GOAL.md"]
    );
    assert_eq!(
        published(exclude, ["RUN-STATE.md", "index.md"]),
        ["RUN-STATE.md"]
    );
}

#[test]
fn the_reason_stands_beside_the_exclusion() {
    let text = read("zensical.toml");
    let before = text.split("exclude_docs =").next().unwrap_or_default();
    let (_, reason) = before
        .rsplit_once("# Files that live under")
        .expect("the comment above exclude_docs");
    assert!(reason.contains("published"));
}

/// Off the site is not enough: this repository is public.
#[test]
fn no_agent_note_is_tracked_or_can_be_added() {
    if git(&["rev-parse", "HEAD"]).is_none() {
        return skip("not a git checkout");
    }
    for note in NOTES.map(|name| format!("docs/{name}")) {
        assert!(
            git(&["check-ignore", "-q", &note]).is_some(),
            "{note} is not ignored"
        );
        assert_eq!(
            git(&["ls-files", &note]).as_deref(),
            Some(""),
            "{note} is tracked"
        );
    }
    assert!(git(&["check-ignore", "-q", "docs/index.md"]).is_none());
}
