//! Claims that must not come back on any page, and claims about other projects.
use cashpilot_tools_docs::{files, flat, re, read, root};
use std::{collections::BTreeMap, fs};

fn top_level(folder: &str) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(root().join(folder))
        .expect("a folder")
        .map(|entry| {
            entry
                .expect("a file")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    names.sort();
    names
}

// --- The worker has no Docker socket: cashpilot-socket-proxy holds it.

const TWO_CONTAINERS: &str = r"\btwo (docker )?containers\b";
const WORKER_HOLDS: &str = r"\bworker (itself )?(holds|mounts|touches|has) the docker socket\b";
const REQUIRING: &str = r"\brequiring (docker )?socket access\b";
const REQUIRES: &str = r"\b(must|requires?) (have )?docker socket access\b";
const STALE: [&str; 8] = [
    TWO_CONTAINERS,
    WORKER_HOLDS,
    r"\bonly the worker (holds|mounts|touches) the docker socket\b",
    r"\bboth can command the docker socket\b",
    r"\bdoes not keep the containers off your lan by itself\b",
    REQUIRING,
    REQUIRES,
    r"\bworkers must be privileged\b",
];
/// True on these pages. Some app stores do not ship the proxy, and a proxied copy is two containers.
const TRUE_THERE: [(&str, &str); 5] = [
    ("docs/app-stores.md", TWO_CONTAINERS),
    ("docs/app-stores.md", WORKER_HOLDS),
    ("docs/app-stores.md", REQUIRING),
    ("docs/app-stores.md", REQUIRES),
    ("docs/proxies.md", TWO_CONTAINERS),
];

/// The pages that describe an install of today. CLAUDE.md is one: every agent reads it.
fn pages() -> Vec<String> {
    let docs = top_level("docs")
        .into_iter()
        .filter(|name| name.ends_with(".md"));
    ["README.md".to_owned(), "CLAUDE.md".to_owned()]
        .into_iter()
        .chain(docs.map(|name| format!("docs/{name}")))
        .collect()
}

fn stale(page: &str, text: &str) -> Vec<&'static str> {
    let text = flat(text).to_lowercase();
    STALE
        .into_iter()
        .filter(|claim| !TRUE_THERE.contains(&(page, claim)) && re(claim).is_match(&text))
        .collect()
}

fn says_unraid_has_no_proxy(text: &str) -> bool {
    re(r"\bunraid\b[^.]{0,60}\bdo(es)? not ship the proxy\b").is_match(&flat(text).to_lowercase())
}

#[test]
fn no_page_says_that_the_worker_holds_the_docker_socket() {
    let compose = read("docker-compose.yml");
    assert!(compose.contains("cashpilot-socket-proxy:"));
    assert!(compose.contains("DOCKER_HOST=unix:///run/cashpilot-docker/docker.sock"));
    assert!(root().join("unraid/cashpilot-socket-proxy.xml").is_file());
    let pages = pages();
    assert!(pages.len() > 30);
    for page in &pages {
        let text = read(page);
        assert_eq!(stale(page, &text), [""; 0], "{page}");
        assert!(!says_unraid_has_no_proxy(&text), "{page}");
    }
}

#[test]
fn the_check_finds_each_old_claim_about_the_socket() {
    for claim in [
        "It is two Docker containers: a UI and a worker.",
        "A worker holds the Docker socket on its server.",
        "Only the worker\ntouches the Docker socket.",
        "It does not keep the containers off your LAN by itself.",
        "cashpilot-worker (port 8081, Docker agent requiring socket access)",
        "Agent running on each server. It must have Docker socket access.",
        "- Worker requires Docker socket access (`/var/run/docker.sock`)",
        "2. **Workers must be privileged.** A worker without Docker socket is useless.",
    ] {
        assert!(!stale("docs/index.md", claim).is_empty(), "{claim}");
    }
    let unraid = "The Unraid worker requires Docker socket access, which is root on the host.";
    assert_eq!(stale("docs/app-stores.md", unraid), [""; 0]);
    assert!(!stale("docs/index.md", unraid).is_empty());
    for claim in [
        "The Unraid and TrueNAS apps do not ship the proxy yet",
        "The Unraid template and the TrueNAS app do not ship the proxy yet",
    ] {
        assert!(says_unraid_has_no_proxy(claim), "{claim}");
    }
}

// --- No page has the reader publish the worker's port or install the tag `latest`.

/// Lines for a compose file that give port 8081 to the whole network, or that pin no version.
fn unsafe_lines(text: &str) -> Vec<&str> {
    let port = re(r#"^\s*-\s*"?8081:8081"?\s*$"#);
    let latest = re(r"image:\s*drumsergio/\S+:latest");
    text.lines()
        .filter(|line| port.is_match(line) || latest.is_match(line))
        .collect()
}

#[test]
fn no_page_publishes_the_workers_port_or_installs_latest() {
    // A changelog says what was true once.
    let mut pages: Vec<_> = top_level(".")
        .into_iter()
        .chain(files("docs", &[".md"]))
        .collect();
    pages.retain(|page| page.ends_with(".md") && !page.to_lowercase().contains("changelog"));
    assert!(pages.len() > 100 && pages.contains(&"README.md".to_owned()));
    for page in &pages {
        assert_eq!(unsafe_lines(&read(page)), [""; 0], "{page}");
    }
}

#[test]
fn the_check_finds_a_published_port_and_latest_and_nothing_else() {
    for line in [
        "      - \"8081:8081\"",
        "      - 8081:8081",
        "    image: drumsergio/cashpilot-worker:latest",
    ] {
        assert_eq!(unsafe_lines(&format!("    ports:\n{line}\n")), [line]);
    }
    for line in [
        "      - \"${CASHPILOT_WORKER_BIND_ADDR:-127.0.0.1}:8081:8081\"",
        "      - \"127.0.0.1:8081:8081\"",
        "| cashpilot-worker | 8081 | Docker agent |",
        "reach it at http://server-b:8081",
        "`:latest` is published but deliberately not used",
        "    image: drumsergio/cashpilot-worker:1.19",
    ] {
        assert_eq!(unsafe_lines(line), [""; 0]);
    }
}

// --- A download must not write over the reader's own compose file.

/// The part below each heading of a page.
fn sections(text: &str) -> Vec<String> {
    let heading = re(r"^#{2,4} ");
    let mut found = vec![String::new()];
    for line in text.lines() {
        if heading.is_match(line) {
            found.push(String::new());
        }
        let last = found.last_mut().expect("a section");
        last.push_str(line);
        last.push('\n');
    }
    found
}

/// Downloads onto the name of a file in `live` that the same section has not copied before.
fn overwrites(text: &str, live: &[String]) -> Vec<String> {
    let own_name = re(r"\bcurl\b[^\n]*?\s(?:-[A-Za-z]*O[A-Za-z]*|--remote-name)\s+(\S+)");
    let given_name = re(r"\bcurl\b[^\n]*?\s(?:-[A-Za-z]*o|--output)\s+(\S+)");
    let mut found = Vec::new();
    for section in sections(text) {
        for (pattern, from_address) in [(&own_name, true), (&given_name, false)] {
            for download in pattern.captures_iter(&section) {
                let name = if from_address {
                    download[1]
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                } else {
                    download[1].to_owned()
                };
                let before = &section[..download.get(0).expect("a match").start()];
                if live.contains(&name) && !before.contains(&format!("cp {name} ")) {
                    found.push(name);
                }
            }
        }
    }
    found
}

#[test]
fn no_page_downloads_over_a_compose_file_that_is_in_use() {
    let mut live = top_level(".");
    live.retain(|name| name.starts_with("docker-compose") && name.ends_with(".yml"));
    for name in ["docker-compose.yml", "docker-compose.worker.yml"] {
        assert!(live.contains(&name.to_owned()));
    }
    let mut pages = vec!["UPGRADING.md".to_owned()];
    pages.extend(files("docs/guides", &[".md"]));
    for page in &pages {
        assert_eq!(
            overwrites(&read(page), &live),
            [""; 0],
            "{page}: copy the file first"
        );
    }

    let url = "https://raw.githubusercontent.com/GeiserX/CashPilot/main/docker-compose.yml";
    for flags in [
        "-fsSLO",
        "-fsSL --remote-name",
        "-fsSL -o docker-compose.yml",
        "-fsSLo docker-compose.yml",
        "-fsSL --output docker-compose.yml",
    ] {
        let page = format!("cp docker-compose.yml old\n## Fix\n\ncurl {flags} {url}\n");
        assert_eq!(overwrites(&page, &live), ["docker-compose.yml"], "{flags}");
        let page = page.replace("## Fix\n", "## Fix\ncp docker-compose.yml old\n");
        assert_eq!(overwrites(&page, &live), [""; 0], "{flags}");
    }
    let page = format!("## Fix\n\ncurl -fsSL -o docker-compose.upstream.yml {url}\n");
    assert_eq!(overwrites(&page, &live), [""; 0]);
}

/// The server was recreated before the reader had set the token, so /metrics stayed open.
#[test]
fn the_metrics_guide_recreates_the_server_after_every_setting() {
    let guide = read("docs/guides/prometheus-metrics.md");
    let (_, section) = guide
        .split_once("## Enabling Metrics")
        .expect("the section");
    let section = section.split("\n## ").next().unwrap_or_default();
    let (before, _) = section.split_once("up -d").expect("docker compose up -d");
    for setting in [
        "CASHPILOT_METRICS_ENABLED=true",
        "CASHPILOT_METRICS_TOKEN=a-long-random-string",
        "- CASHPILOT_METRICS_ENABLED=${CASHPILOT_METRICS_ENABLED:-false}",
        "- CASHPILOT_METRICS_TOKEN=${CASHPILOT_METRICS_TOKEN:-}",
        "-o docker-compose.upstream.yml",
    ] {
        assert!(before.contains(setting), "{setting} comes after up -d");
    }
    assert!(section.contains("docker compose -f docker-compose.yml up -d"));
    assert!(!section.contains("docker-compose.fleet.yml"));
}

// --- Claims about other projects link to a fixed commit: a link to a branch moves.

const COMPARISON: &str = "docs/comparison.md";

/// Links to code of other owners, and those of them that name no full commit.
fn source_links(text: &str) -> (usize, Vec<String>) {
    let link = re(
        r"https://(?:github\.com/([^/\s)]+)/([^/\s)]+)/(?:blob|tree|raw)|raw\.githubusercontent\.com/([^/\s)]+)/([^/\s)]+))/([^/\s)#?]+)",
    );
    let commit = re(r"^[0-9a-f]{40}$");
    let others: Vec<_> = link
        .captures_iter(text)
        .filter(|found| {
            let owner = found.get(1).or(found.get(3)).expect("an owner").as_str();
            !owner.eq_ignore_ascii_case("geiserx")
        })
        .collect();
    let moving = others
        .iter()
        .filter(|found| !commit.is_match(&found[5]))
        .map(|found| found[0].to_owned())
        .collect();
    (others.len(), moving)
}

#[test]
fn every_link_to_the_code_of_another_project_names_a_commit() {
    for page in [COMPARISON, "docs/security.md"] {
        let (count, moving) = source_links(&read(page));
        assert!(count > 0, "{page} links no source");
        assert_eq!(moving, [""; 0], "{page}");
    }
    let sample = "https://github.com/MRColorR/money4band/blob/main/README.md \
        https://github.com/XternA/income-generator/tree/65e900dcd4342ba011b7093e9800d300804c2f2e \
        https://github.com/GeiserX/CashPilot/blob/main/README.md \
        https://raw.githubusercontent.com/engageub/InternetIncome/main/internetIncome.sh \
        https://github.com/engageub/InternetIncome/raw/main/internetIncome.sh \
        https://raw.githubusercontent.com/engageub/InternetIncome/db9338ab5a77539db8420476742af647b6cf82e5/internetIncome.sh";
    assert_eq!(
        source_links(sample).1,
        [
            "https://github.com/MRColorR/money4band/blob/main",
            "https://raw.githubusercontent.com/engageub/InternetIncome/main",
            "https://github.com/engageub/InternetIncome/raw/main",
        ]
    );
}

/// What is wrong with the side-by-side table.
fn table_problems(page: &str) -> Vec<String> {
    let (_, section) = page.split_once("## Side by side").expect("the table");
    let section = section.split("\n### ").next().unwrap_or_default();
    let mut rows = section
        .lines()
        .filter(|line| line.starts_with('|'))
        .map(|line| {
            line.trim()
                .trim_matches('|')
                .split(" | ")
                .map(str::trim)
                .collect::<Vec<_>>()
        });
    let header = rows.next().expect("a header");
    assert!(header.contains(&"CashFactory") && header.contains(&"IGM"));
    let rows: BTreeMap<_, _> = rows.skip(1).map(|row| (row[0], row)).collect();
    let mut wrong: Vec<_> = rows
        .iter()
        .filter(|(_, row)| row.len() != header.len())
        .map(|(name, _)| format!("{name}: not one cell for each project"))
        .collect();
    // Every other project still started IPRoyal Pawns when we looked. Ours starts no dead provider.
    match rows
        .iter()
        .find(|(name, _)| name.starts_with("Dead providers"))
    {
        None => wrong.push("no row for dead providers".to_owned()),
        Some((_, row)) => {
            if !row[1].starts_with("None") {
                wrong.push("we start a dead provider".to_owned());
            }
            wrong.extend(
                header
                    .iter()
                    .zip(row)
                    .skip(2)
                    .filter(|(_, cell)| !cell.contains("Pawns"))
                    .map(|(project, _)| format!("{project}: Pawns is not named")),
            );
        }
    }
    wrong
}

#[test]
fn the_comparison_is_complete_dated_and_true() {
    let page = read(COMPARISON);
    assert_eq!(table_problems(&page), [""; 0]);
    assert!(re(r"checked every project on \d{4}-\d{2}-\d{2}").is_match(&page));
    // IGM has had its own isolation since 3.0.0-beta.10.
    assert!(!page.contains("the only one here that keeps earner containers off your LAN"));
    assert!(!table_problems(&page.replace("| Dead providers", "| Other")).is_empty());
    assert!(!table_problems(&page.replace("Pawns", "")).is_empty());
}
