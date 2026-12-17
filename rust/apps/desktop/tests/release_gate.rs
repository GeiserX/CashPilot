//! The `--daemon` of this build holds the helper slot but runs no background workload
//! (`run_background_workload` in `src/main.rs`). A release that shipped it would replace
//! a working 2.x helper with an idle one, so no release workflow may build or publish
//! this crate until the workload lands. Delete this test in the change that adds it.

use std::path::Path;

/// Whether a workflow builds this crate. The package must match as a whole name, so
/// `-p cashpilot-desktop-runtime` does not count and a flag at the end of a line does.
fn builds_desktop(text: &str) -> bool {
    let names_package = |flag: &str| {
        text.match_indices(flag).any(|(at, _)| {
            !text[at + flag.len()..]
                .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
    };
    // A workspace build compiles every member, `apps/desktop` included, unless it
    // excludes this crate by name.
    let workspace_build = text.lines().any(|line| {
        let excludes = |flag: &str| {
            line.match_indices(flag).any(|(at, _)| {
                !line[at + flag.len()..]
                    .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            })
        };
        let builds = ["cargo build", "cargo zigbuild", "cross build"]
            .iter()
            .any(|cmd| line.contains(cmd));
        let all = line.contains("--workspace") || line.split_whitespace().any(|w| w == "--all");
        builds
            && all
            && !excludes("--exclude cashpilot-desktop")
            && !excludes("--exclude=cashpilot-desktop")
    });
    workspace_build
        || text.contains("apps/desktop/")
        || names_package("-p cashpilot-desktop")
        || names_package("--package cashpilot-desktop")
        || names_package("--package=cashpilot-desktop")
        || text.contains("--bin cashpilot-desktop")
}

#[test]
fn package_flag_matches_the_whole_crate_name_anywhere_on_a_line() {
    for built in [
        "cargo build --release -p cashpilot-desktop\n",
        "cargo build --release -p cashpilot-desktop",
        "cargo build --package cashpilot-desktop\n",
        "cargo build --package=cashpilot-desktop --release",
        "cargo build -p cashpilot-desktop --release",
        "cargo build --workspace --release --locked\n",
        "cargo build --all --release",
        "cargo build --workspace --exclude cashpilot-desktop-runtime --release",
    ] {
        assert!(builds_desktop(built), "{built:?}");
    }
    for other in [
        "cargo test -p cashpilot-desktop-runtime\n",
        "cargo test --package cashpilot-desktop-core --release",
        "cargo build --workspace --exclude cashpilot-desktop --release",
        "cargo build --workspace --exclude=cashpilot-desktop",
        "cargo test --workspace --all-targets --locked",
        "cargo fmt --all --check",
    ] {
        assert!(!builds_desktop(other), "{other:?}");
    }
}

#[test]
fn no_release_workflow_ships_the_desktop_daemon_before_its_workload() {
    let workflows = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.github/workflows");
    let mut checked = 0;
    for entry in std::fs::read_dir(&workflows).expect("workflows folder") {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !(name.ends_with(".yml") || name.ends_with(".yaml")) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        checked += 1;
        let publishes = text.contains("release:")
            || text.contains("tags:")
            || text.contains("softprops/action-gh-release")
            || text.contains("gh release");
        let builds_desktop = builds_desktop(&text);
        assert!(
            !(publishes && builds_desktop),
            "{name} publishes the desktop app, whose daemon has no background workload yet"
        );
    }
    assert!(checked > 0, "no workflow was read");
}
