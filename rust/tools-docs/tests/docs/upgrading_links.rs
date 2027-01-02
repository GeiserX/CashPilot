//! Every link into a section of UPGRADING.md lands on a heading that exists.
use cashpilot_tools_docs::{files, re, read};
use std::collections::BTreeSet;

/// The id that GitHub gives a heading: lower case, no punctuation, hyphens for spaces.
fn anchor(heading: &str) -> String {
    re(r"[^\w\- ]")
        .replace_all(&heading.trim().to_lowercase(), "")
        .replace(' ', "-")
}

/// The headings of a Markdown text. A `# comment` in fenced code is none.
fn headings(text: &str) -> Vec<String> {
    let fence = re(r"^ {0,3}(`{3,}|~{3,})");
    let heading = re(r"^ {0,3}#{1,6} +(.+?)(?: +#+)? *$");
    let (mut found, mut open) = (Vec::new(), String::new());
    for line in text.lines() {
        if let Some(mark) = fence.captures(line) {
            if open.is_empty() {
                open = mark[1].to_owned();
            } else if mark[1].starts_with(&open) {
                open.clear();
            }
        } else if let Some(title) = heading.captures(line).filter(|_| open.is_empty()) {
            found.push(title[1].to_owned());
        }
    }
    found
}

/// The sections that `text` links, each up to the character that ends the link.
fn linked(text: &str) -> Vec<String> {
    re(r#"(?i)upgrading\.md#([^\s)\]>"'`]+)"#)
        .captures_iter(text)
        .map(|link| link[1].to_owned())
        .collect()
}

fn anchors() -> BTreeSet<String> {
    // The site includes this file word for word, so both addresses have the same headings.
    assert!(read("docs/upgrading.md").contains(r#"--8<-- "UPGRADING.md""#));
    headings(&read("UPGRADING.md"))
        .iter()
        .map(|heading| anchor(heading))
        .collect()
}

#[test]
fn each_link_lands_on_a_heading() {
    let mut pages = vec![
        "README.md".to_owned(),
        "ROADMAP.md".into(),
        "zensical.toml".into(),
    ];
    pages.extend(files("docs", &[".md"]));
    pages.extend(files("app", &[".py", ".html", ".js", ".json"]));
    pages.extend(files("rust", &[".rs", ".ts", ".md"]));
    let (anchors, mut links) = (anchors(), 0);
    let mut wrong = Vec::new();
    for page in &pages {
        for target in linked(&read(page)) {
            links += 1;
            if !anchors.contains(&target) {
                wrong.push(format!("{page}: {target}"));
            }
        }
    }
    assert!(links > 20, "only {links} links were found");
    assert!(!linked(&read("docs/guides/onocoy.md")).is_empty());
    // The examples below are links too.
    wrong.retain(|link| !link.starts_with("rust/tools-docs/"));
    assert_eq!(wrong, [""; 0]);
}

#[test]
fn a_link_is_read_to_its_end() {
    let wrong = "after-301-the-read-only-key-and-metrics-work-from-env.obsolete";
    let text = format!("[a](../upgrading.md#{wrong}) <UPGRADING.md#x-y>");
    assert_eq!(linked(&text), [wrong, "x-y"]);
    let anchors = anchors();
    assert!(!anchors.contains(wrong));
    assert!(anchors.contains(wrong.trim_end_matches(".obsolete")));
}

#[test]
fn the_rule_for_ids_is_that_of_github() {
    assert_eq!(
        anchor("After 3.0.1: move the socket proxy to sockguard 2.4.10"),
        "after-301-move-the-socket-proxy-to-sockguard-2410"
    );
    assert_eq!(
        anchor("After 3.0.1: the read-only key and metrics work from `.env`"),
        "after-301-the-read-only-key-and-metrics-work-from-env"
    );
}

#[test]
fn a_comment_in_fenced_code_is_no_heading() {
    let text = "# Before\n\n```sh\n# After\nrun\n```\n\n~~~\n# Also code\n~~~\n## Real one\n";
    assert_eq!(headings(text), ["Before", "Real one"]);
}
