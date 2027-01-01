//! UPGRADING.md: what a reader must do for a release, in steps that work word for word.
use cashpilot_tools_docs::{flat, git, re, read, skip};
use std::collections::BTreeMap;

const GUIDE: &str = "UPGRADING.md";

/// The text from `from` up to the next `to`.
fn part<'a>(text: &'a str, from: &str, to: &str) -> &'a str {
    let start = text.find(from).unwrap_or_else(|| panic!("{GUIDE}: {from}"));
    let length = text[start + from.len()..]
        .find(to)
        .unwrap_or_else(|| panic!("{GUIDE}: no end for {from}"));
    &text[start..start + from.len() + length]
}

/// The `## vX.Y.Z` sections by version, each in lower case and without line breaks.
fn releases(text: &str) -> BTreeMap<String, String> {
    let heading = re(r"(?m)^## (v\d+\.\d+\.\d+)");
    let found: Vec<_> = heading.captures_iter(text).collect();
    let ends = found
        .iter()
        .skip(1)
        .map(|next| next.get(0).expect("a heading").start())
        .chain([text.len()]);
    found
        .iter()
        .zip(ends)
        .map(|(found, end)| {
            let start = found.get(0).expect("a heading").end();
            (found[1].to_owned(), flat(&text[start..end]).to_lowercase())
        })
        .collect()
}

/// What a section leaves open: who has to act, what goes wrong without it, and what to type.
fn unanswered(section: &str) -> Vec<&'static str> {
    if section.contains("own page") {
        return Vec::new();
    }
    let has = |text: &str| section.contains(text);
    [
        (has("affects you if"), "who is affected"),
        (
            has("no action is required") || has("nothing."),
            "who can stop reading",
        ),
        (
            has("what breaks if you do nothing") || has("nothing."),
            "what breaks",
        ),
        (has("what to do"), "what to do"),
    ]
    .into_iter()
    .filter_map(|(answered, question)| (!answered).then_some(question))
    .collect()
}

#[test]
fn each_release_says_who_must_act_and_how() {
    let releases = releases(&read(GUIDE));
    for version in ["v1.11.30", "v1.11.4", "v1.5.0", "v1.0.4", "v1.0.0"] {
        assert!(releases.contains_key(version), "{version} needs an action");
    }
    for (version, section) in &releases {
        assert_eq!(unanswered(section), [""; 0], "{version}");
    }
    let empty = self::releases("## v1.2.3\n\nNew colours.\n\n## v1.2.2\n\n**Affects you if**\n");
    assert_eq!(unanswered(&empty["v1.2.3"]).len(), 4);
    assert_eq!(unanswered(&empty["v1.2.2"]).len(), 3);
    // Skipping this one disconnects workers.
    for text in ["24 hours", "401", "worker_id"] {
        assert!(releases["v1.11.30"].contains(text), "v1.11.30: {text}");
    }
}

#[test]
fn each_release_in_the_guide_exists() {
    let tags = git(&["tag"]).unwrap_or_default();
    if tags.is_empty() {
        return skip("this checkout has no tags");
    }
    let unknown = |text: &str| -> Vec<String> {
        releases(text)
            .into_keys()
            .filter(|version| !tags.lines().any(|tag| tag == version))
            .collect()
    };
    let guide = read(GUIDE);
    assert_eq!(unknown(&guide), [""; 0]);
    assert_eq!(unknown(&format!("{guide}\n## v1.999.0\n")), ["v1.999.0"]);
}

#[test]
fn the_guide_keeps_the_notes_that_were_once_lost_in_the_changelog() {
    let guide = read(GUIDE);
    for text in [
        "docker compose pull",
        "CASHPILOT_ALLOW_EPHEMERAL_KEY",
        "CASHPILOT_BIND_ADDR",
        "latest",
        ".fernet_key",
    ] {
        assert!(guide.contains(text), "{text}");
    }
    let lower = guide.to_lowercase();
    assert!(lower.contains("no action") && lower.contains("back up"));
    for page in ["README.md", "CHANGELOG.md"] {
        assert!(read(page).contains(GUIDE), "{page} does not link the guide");
    }
}

/// A 2.x worker never sees `expected_container`, so it cannot refuse a changed container.
#[test]
fn only_a_3_0_worker_is_said_to_check_the_container() {
    let guide = flat(&read(GUIDE));
    assert!(!guide.contains("The worker replaces only those containers."));
    for text in [
        "A 3.0 worker replaces only those containers.",
        "A 2.x worker or a joined Desktop does not check the IDs itself.",
        "No Desktop release closes it yet.",
    ] {
        assert!(guide.contains(text), "{text}");
    }
}

/// A compose file, the copy of it that the upgrade keeps, and the option that names it.
const FILES: [(&str, &str, &str); 3] = [
    ("docker-compose.yml", "docker-compose.2.10.yml", ""),
    (
        "docker-compose.fleet.yml",
        "docker-compose.fleet.2.10.yml",
        "-f docker-compose.fleet.yml ",
    ),
    (
        "docker-compose.worker.yml",
        "docker-compose.worker.2.10.yml",
        "-f docker-compose.worker.yml ",
    ),
];

/// Commands that the 3.0 upgrade and its way back need and do not have.
fn missing_3_0_steps(guide: &str) -> Vec<String> {
    let upgrade = part(guide, "### Upgrade from 2.x", "\n### ");
    let back = part(guide, "### Rolling back", "\n---");
    let mut missing = Vec::new();
    for (file, copy, option) in FILES {
        let recreate = format!("docker compose {option}up -d --force-recreate");
        for (place, text, command) in [
            ("upgrade", upgrade, format!("cp {file} {copy}")),
            ("upgrade", upgrade, recreate.clone()),
            ("rollback", back, format!("cp {copy} {file}")),
            ("rollback", back, recreate),
        ] {
            if !text.contains(&command) {
                missing.push(format!("{place}: {command}"));
            }
        }
    }
    missing
}

#[test]
fn the_3_0_upgrade_keeps_each_compose_file_and_the_rollback_restores_it() {
    let guide = read(GUIDE);
    assert_eq!(missing_3_0_steps(&guide), [""; 0]);
    let broken = guide.replace(
        "cp docker-compose.worker.2.10.yml docker-compose.worker.yml",
        "",
    );
    assert_eq!(
        missing_3_0_steps(&broken),
        ["rollback: cp docker-compose.worker.2.10.yml docker-compose.worker.yml"]
    );

    let upgrade = part(&guide, "### Upgrade from 2.x", "\n### ");
    let new_file = r"curl -fsSLO https://raw\.githubusercontent\.com/GeiserX/CashPilot/v3\.0\.\d+/";
    assert!(re(new_file).is_match(upgrade));
    assert!(upgrade.contains("keep your `.env`"));
    assert!(upgrade.contains("v3.0.x and replaces") && !upgrade.contains("v3.0.0 and replaces"));
    let back = part(&guide, "### Rolling back", "\n---");
    for text in [
        "https://raw.githubusercontent.com/GeiserX/CashPilot/v2.10.2/docker-compose.yml",
        "**Settings**, **About and updates**",
        "Unraid",
        "drumsergio/cashpilot:2.10",
        "drumsergio/cashpilot-worker:2.10",
    ] {
        assert!(back.contains(text), "{text}");
    }
    assert!(!back.contains("status page"));
    assert!(read("app/i18n/en.json").contains(r#": "About and updates""#));
}

#[test]
fn the_note_on_the_env_file_shows_each_line_and_keeps_the_readers_file() {
    let guide = read(GUIDE);
    let title = "## After 3.0.1: the read-only key and metrics work from `.env`";
    assert!(guide.find(title) < guide.find("## 3.0: upgrade the UI first"));
    let note = part(&guide, title, "\n---");
    for name in [
        "CASHPILOT_READONLY_API_KEY",
        "CASHPILOT_METRICS_ENABLED",
        "CASHPILOT_METRICS_TOKEN",
    ] {
        assert!(note.contains(&format!("- {name}=${{{name}:-")), "{name}");
    }
    for text in [
        "curl -fsSL -o docker-compose.upstream.yml https://raw.githubusercontent.com/GeiserX/CashPilot/main/",
        "docker compose -f docker-compose.yml up -d",
        "docker compose -f docker-compose.fleet.yml up -d",
        "put that name after `-f`",
    ] {
        assert!(note.contains(text), "{text}");
    }
    // Without -f this starts the default file, also where the fleet file runs.
    assert!(!note.contains("docker compose up -d"));
    assert!(
        part(&guide, "### Upgrade from 2.x", "\n### ")
            .contains("#after-301-the-read-only-key-and-metrics-work-from-env")
    );
}

#[test]
fn the_note_for_scripts_shows_the_answer_that_the_server_gives() {
    let guide = read(GUIDE);
    let note = part(&guide, "### API scripts and cashpilot-mcp", "\n### ");
    for text in [
        r#""detail": {"#,
        "detail.expected_containers",
        "detail.current_container",
        "`p<proxy id>` for a proxied copy",
        "or `none`",
    ] {
        assert!(note.contains(text), "{text}");
    }
    let server = read("rust/apps/server/src/action_routes/confirm.rs");
    assert!(server.contains(r#"vec![format!("p{pid}")]"#));
}
