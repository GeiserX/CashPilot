//! zensical.toml: what the documentation site publishes and where it redirects.
use ::toml::Value;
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

// --- The menu, and the workflow that publishes the site.

/// The entries of one level of the menu: a title, and a page or the level below it.
fn entries(level: &Value) -> Vec<(&str, &Value)> {
    level
        .as_array()
        .expect("a level of the menu")
        .iter()
        .flat_map(|entry| entry.as_table().expect("a title"))
        .map(|(title, value)| (title.as_str(), value))
        .collect()
}

fn pages_below(level: &Value) -> Vec<String> {
    entries(level)
        .into_iter()
        .flat_map(|(_, value)| match value.as_str() {
            Some(page) => vec![page.to_owned()],
            None => pages_below(value),
        })
        .collect()
}

pub fn pages_in_the_menu() -> Vec<String> {
    pages_below(&site()["nav"])
}

/// What is wrong with the first level. Each of its entries is a tab in the header of the site.
fn menu_problems(menu: &Value) -> Vec<String> {
    let tabs = entries(menu);
    let names: Vec<_> = tabs.iter().map(|(name, _)| *name).collect();
    let mut wrong = Vec::new();
    if names.iter().filter(|name| **name != "Mining").count() > 8 {
        wrong.push(format!("{} tabs", names.len()));
    }
    for name in ["Configuration", "Security", "Operations"] {
        if !names.contains(&name) {
            wrong.push(format!("no tab {name}"));
        }
    }
    // The order of a reader: what it is, how to start, what it runs. The details come last.
    if !names.starts_with(&["Home", "Get started", "Service guides"])
        || !names.ends_with(&["Reference", "Development"])
    {
        wrong.push(format!("the order: {names:?}"));
    }
    wrong.extend(
        tabs.iter()
            .filter(|(_, value)| value.as_array().is_some_and(|pages| pages.len() == 1))
            .map(|(name, _)| format!("{name} holds one page")),
    );
    wrong
}

#[test]
fn the_menu_has_few_tabs_in_the_order_of_a_reader() {
    let mut menu = site()["nav"].clone();
    assert_eq!(menu_problems(&menu), [""; 0]);
    let tabs = menu.as_array_mut().expect("the menu");
    tabs.reverse();
    tabs.push(toml_entry("Alone = [{ Page = \"page.md\" }]"));
    tabs.push(toml_entry("More = \"more.md\""));
    assert_eq!(menu_problems(&menu).len(), 3);
}

fn toml_entry(text: &str) -> Value {
    Value::Table(text.parse().expect("TOML"))
}

#[test]
fn no_page_fell_out_of_the_menu_and_every_entry_has_its_page() {
    let menu = pages_in_the_menu();
    for page in [
        "index.md",
        "getting-started.md",
        "how-it-works.md",
        "configuration.md",
        "roadmap.md",
        "security-defaults.md",
        "isolation.md",
        "fleet.md",
        "backup.md",
        "guides/prometheus-metrics.md",
        "research/idle-network-traffic.md",
        "research/per-ip-device-limits.md",
    ] {
        assert!(menu.iter().any(|entry| entry == page), "{page}");
    }
    let missing: Vec<_> = menu
        .iter()
        .filter(|page| !page.contains("://") && !root().join("docs").join(page).is_file())
        .collect();
    assert_eq!(missing, [""; 0]);
}

/// A pull request builds the site strictly and can never publish it. Anybody can open one.
fn publishing_problems(workflow: &str) -> Vec<&'static str> {
    let doc: serde_norway::Value = serde_norway::from_str(workflow).expect("docs.yml");
    let yaml = |text: &str| serde_norway::from_str::<serde_norway::Value>(text).expect("YAML");
    let (build, deploy) = (&doc["jobs"]["build"], &doc["jobs"]["deploy"]);
    let steps = |job: &serde_norway::Value, key: &str| -> Vec<String> {
        job["steps"]
            .as_sequence()
            .into_iter()
            .flatten()
            .filter_map(|step| Some(step[key].as_str()?.to_owned()))
            .collect()
    };
    let jobs: Vec<_> = doc["jobs"].as_mapping().expect("jobs").values().collect();
    let all = |key: &str| -> Vec<String> { jobs.iter().flat_map(|job| steps(job, key)).collect() };
    let uses = |action: &str| all("uses").iter().any(|used| used.starts_with(action));
    let needs = &deploy["needs"];
    [
        (
            doc["on"].get("pull_request").is_none(),
            "no build on a pull request",
        ),
        (
            !steps(build, "run")
                .iter()
                .any(|run| run.contains("zensical build --clean --strict")),
            "the build is not strict",
        ),
        (
            *needs != yaml("build")
                && !needs
                    .as_sequence()
                    .is_some_and(|jobs| jobs.contains(&yaml("build"))),
            "the deploy does not wait for the build",
        ),
        (
            // The whole condition: == instead of != would publish every pull request.
            deploy["if"].as_str().map(str::trim)
                != Some("github.event_name != 'pull_request' && github.ref == 'refs/heads/main'"),
            "the condition of the deploy",
        ),
        (
            doc["permissions"] != yaml("contents: read")
                || deploy["permissions"] != yaml("{pages: write, id-token: write}")
                || !build["permissions"].is_null(),
            "the permissions",
        ),
        (
            all("run").iter().any(|run| run.contains("gh-deploy"))
                || !uses("actions/upload-pages-artifact@")
                || !uses("actions/deploy-pages@"),
            "the site is not a Pages artifact",
        ),
    ]
    .into_iter()
    .filter_map(|(wrong, what)| wrong.then_some(what))
    .collect()
}

#[test]
fn only_main_publishes_the_site_and_only_after_a_strict_build() {
    let text = read(".github/workflows/docs.yml");
    assert_eq!(publishing_problems(&text), [""; 0]);
    for (from, to, problem) in [
        ("  pull_request:\n", "", "no build on a pull request"),
        (" --strict", "", "the build is not strict"),
        (
            "    needs: build\n",
            "",
            "the deploy does not wait for the build",
        ),
        (
            "    if: github.event_name != 'pull_request' && github.ref",
            "    if: github.event_name == 'pull_request' && github.ref",
            "the condition of the deploy",
        ),
        ("contents: read", "contents: write", "the permissions"),
        (
            "actions/deploy-pages@",
            "other/deploy@",
            "the site is not a Pages artifact",
        ),
    ] {
        let broken = text.replace(from, to);
        assert_ne!(broken, text, "{from} is gone");
        assert_eq!(publishing_problems(&broken), [problem]);
    }
}
