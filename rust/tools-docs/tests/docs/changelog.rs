//! CHANGELOG.md is public and git-cliff writes it from commit subjects, so a repair belongs in the
//! `commit_preprocessors` of cliff.toml. A repair by hand is gone after the next release.
use cashpilot_tools_docs::{git, re, read, skip, toml};
use regex::Regex;

/// The message of 5a9b0a7 as git-cliff sees it: an empty title, then a body.
const MESSAGE_838: &str = " (#838)\n\nThe full test suite and ruff ran on the fork on this exact head and passed.\nTwo independent reviews found four issues, all fixed with regression checks.\n";

/// The rewrites of cliff.toml. git-cliff runs them through this same `regex` crate.
fn rules() -> Vec<(Regex, String)> {
    toml("cliff.toml")["git"]["commit_preprocessors"]
        .as_array()
        .expect("commit_preprocessors is a list")
        .iter()
        .map(|rule| {
            let text = |key: &str| rule[key].as_str().expect("a text").to_owned();
            (re(&text("pattern")), text("replace"))
        })
        .collect()
}

fn rewrite(message: &str, rules: &[(Regex, String)]) -> String {
    rules
        .iter()
        .fold(message.to_owned(), |text, (pattern, with)| {
            pattern.replace_all(&text, with.as_str()).into_owned()
        })
}

fn private(text: &str) -> Vec<&str> {
    let machine = re(r"(?i)macbook|mac ?mini");
    text.lines().filter(|line| machine.is_match(line)).collect()
}

/// Entries that name only the pull request and not what it changed.
fn bare(text: &str) -> Vec<&str> {
    let entry = re(r"^\s*[-*]?\s*\(#\d+\)\s*$");
    text.lines().filter(|line| entry.is_match(line)).collect()
}

#[test]
fn the_changelog_names_no_private_machine_and_no_entry_without_a_title() {
    let changelog = read("CHANGELOG.md");
    assert!(changelog.contains("\n- "), "the changelog lists nothing");
    assert_eq!(private(&changelog), [""; 0]);
    assert_eq!(bare(&changelog), [""; 0]);
}

#[test]
fn the_check_finds_a_machine_and_an_entry_without_a_title() {
    let broken = "- Run it on the Mac mini (#1)\n- (#838)\n- A MacBook-only path\n- Good (#2)\n";
    assert_eq!(private(broken).len(), 2);
    assert_eq!(bare(broken), ["- (#838)"]);
}

#[test]
fn cliff_rewrites_a_subject_that_names_a_machine() {
    for subject in [
        "chore(beads): drop a MacBook-only lefthook path from the committed hook (#412)",
        "test: run the load check on the Mac mini (#999)",
        "fix: a macmini-only path",
    ] {
        assert_eq!(private(subject).len(), 1, "{subject}");
        let fixed = rewrite(subject, &rules());
        assert_eq!(private(&fixed), [""; 0], "cliff.toml leaves it in place");
    }
}

#[test]
fn cliff_restores_the_title_of_838_and_leaves_other_subjects_alone() {
    let first = |text: &str| text.lines().next().unwrap_or_default().to_owned();
    assert_eq!(bare(&first(MESSAGE_838)).len(), 1);
    assert_eq!(
        first(&rewrite(MESSAGE_838, &rules())),
        "fix(economics): stop charging fixed-price workers for electricity (#838)"
    );
    for subject in [
        "fix(economics): stop counting pool-tracked miners as free electricity (#836)",
        "feat: mention (#838) in passing",
        " (#8380)",
    ] {
        assert_eq!(rewrite(subject, &rules()), subject);
    }
}

/// CHANGELOG.md changes only at a release. This reads the commits that the next one will read.
#[test]
fn no_commit_in_the_history_becomes_an_entry_without_a_title() {
    if git(&["rev-parse", "--is-shallow-repository"])
        .as_deref()
        .map(str::trim)
        != Some("false")
    {
        return skip("the git history is not complete");
    }
    let log = git(&["log", "--format=%h%x1f%B%x1e"]).expect("git log");
    let rules = rules();
    let untitled: Vec<_> = log
        .split('\x1e')
        .filter_map(|record| record.trim_start_matches('\n').split_once('\x1f'))
        .filter(|(_, message)| {
            let message = rewrite(message, &rules);
            !bare(message.lines().next().unwrap_or_default()).is_empty()
        })
        .map(|(sha, _)| sha)
        .collect();
    assert!(log.contains('\x1f'), "git log printed no commit");
    assert_eq!(
        untitled, [""; 0],
        "restore the title in the commit_preprocessors of cliff.toml"
    );
}
