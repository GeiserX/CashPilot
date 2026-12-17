//! The `--daemon` of this build holds the helper slot but runs no background workload
//! (`run_background_workload` in `src/main.rs`). A release that shipped it would replace
//! a working 2.x helper with an idle one, so no release workflow may build or publish
//! this crate until the workload lands. Delete this test in the change that adds it.

use std::path::Path;

/// Split one shell line into unquoted tokens, resolving single and double quotes
/// (including inline quotes like `--package="cashpilot-desktop"` or `-p "cashpilot-desktop"`).
fn shell_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if q == '"' && c == '\\' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                in_token = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                    in_token = true;
                }
            }
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            _ => {
                cur.push(c);
                in_token = true;
            }
        }
    }
    if in_token {
        tokens.push(cur);
    }
    tokens
}

fn line_has_flag_value(tokens: &[String], flags: &[&str], value: &str) -> bool {
    for (i, tok) in tokens.iter().enumerate() {
        for flag in flags {
            if tok == flag && tokens.get(i + 1).is_some_and(|v| v == value) {
                return true;
            }
            if let Some(rest) = tok.strip_prefix(flag)
                && let Some(eq_val) = rest.strip_prefix('=')
                && eq_val == value
            {
                return true;
            }
        }
    }
    false
}

/// Whether a workflow builds this crate. The package must match as a whole name after
/// shell quoting is resolved, so `-p cashpilot-desktop-runtime` does not count while
/// `-p "cashpilot-desktop"` and `-p cashpilot-desktop` both do.
fn builds_desktop(text: &str) -> bool {
    let mut any_line_builds = false;
    for line in text.lines() {
        let tokens = shell_tokens(line);
        let names_pkg = line_has_flag_value(&tokens, &["-p", "--package"], "cashpilot-desktop");
        let names_bin = line_has_flag_value(&tokens, &["--bin"], "cashpilot-desktop");
        let builds = ["cargo build", "cargo zigbuild", "cross build"]
            .iter()
            .any(|cmd| line.contains(cmd));
        let all = tokens.iter().any(|w| w == "--workspace" || w == "--all");
        let excludes = line_has_flag_value(&tokens, &["--exclude"], "cashpilot-desktop");
        if (builds && all && !excludes) || names_pkg || names_bin {
            any_line_builds = true;
            break;
        }
    }
    any_line_builds || text.contains("apps/desktop/")
}

#[test]
fn package_flag_matches_the_whole_crate_name_anywhere_on_a_line() {
    for built in [
        "cargo build --release -p cashpilot-desktop\n",
        "cargo build --release -p cashpilot-desktop",
        "cargo build --release --features gui -p \"cashpilot-desktop\"",
        "cargo build --release -p 'cashpilot-desktop'",
        "cargo build --package cashpilot-desktop\n",
        "cargo build --package=\"cashpilot-desktop\" --release",
        "cargo build --package='cashpilot-desktop' --release",
        "cargo build --package=cashpilot-desktop --release",
        "cargo build -p cashpilot-desktop --release",
        "cargo build --release --bin \"cashpilot-desktop\"",
        "cargo build --workspace --release --locked\n",
        "cargo build --all --release",
        "cargo build --workspace --exclude cashpilot-desktop-runtime --release",
    ] {
        assert!(builds_desktop(built), "{built:?}");
    }
    for other in [
        "cargo test -p cashpilot-desktop-runtime\n",
        "cargo test -p \"cashpilot-desktop-runtime\"\n",
        "cargo test --package cashpilot-desktop-core --release",
        "cargo build --workspace --exclude cashpilot-desktop --release",
        "cargo build --workspace --exclude \"cashpilot-desktop\" --release",
        "cargo build --workspace --exclude=cashpilot-desktop",
        "cargo build --workspace --exclude=\"cashpilot-desktop\"",
        "cargo test --workspace --all-targets --locked",
        "cargo fmt --all --check",
    ] {
        assert!(!builds_desktop(other), "{other:?}");
    }
}

#[test]
fn rust_ci_workflow_runs_release_gate_when_any_workflow_changes() {
    let rust_yml =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.github/workflows/rust.yml");
    let text = std::fs::read_to_string(&rust_yml).expect("read .github/workflows/rust.yml");
    assert!(
        text.contains("\".github/workflows/**\"") || text.contains("'.github/workflows/**'"),
        "rust.yml pull_request.paths must watch .github/workflows/** so a PR adding a publishing workflow runs release_gate"
    );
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
