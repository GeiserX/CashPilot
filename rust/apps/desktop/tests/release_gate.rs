//! This build is not releasable yet for two prerequisites:
//! 1. The `--daemon` holds the helper slot but runs no background workload
//!    (`run_background_workload` in `src/main.rs`), so shipping it would replace
//!    a working 2.x helper with an idle one.
//! 2. Desktop takeover refuses every stock 2.4 install with `backup_missing`
//!    (`takeover.rs`) until the Desktop caller wires PR #1451's
//!    `create_pre_upgrade_backup` into takeover.
//!
//! No release workflow may build or publish `cashpilot-desktop` until BOTH the
//! background workload and the Desktop pre-upgrade backup caller have landed.
//! Delete this test only once both prerequisites are wired in.

use std::path::Path;

/// Join shell line continuations (`\` at end of line) into logical lines.
fn logical_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(prefix) = line.strip_suffix('\\') {
            cur.push_str(prefix);
            cur.push(' ');
        } else {
            cur.push_str(line);
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Split one logical shell line into command segments separated by unquoted `&&`, `||`,
/// `;`, or `|`, resolving single and double quotes (including inline quotes like
/// `--package="cashpilot-desktop"` or `-p "cashpilot-desktop"`).
fn shell_commands(line: &str) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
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
            ';' | '|' | '&' => {
                let is_sep =
                    c == ';' || c == '|' || (c == '&' && chars.peek().copied() == Some('&'));
                if is_sep {
                    if (c == '&' && chars.peek().copied() == Some('&'))
                        || (c == '|' && chars.peek().copied() == Some('|'))
                    {
                        chars.next();
                    }
                    if in_token {
                        tokens.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                    if !tokens.is_empty() {
                        commands.push(std::mem::take(&mut tokens));
                    }
                } else {
                    cur.push(c);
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
    if !tokens.is_empty() {
        commands.push(tokens);
    }
    commands
}

fn flag_value_at<'a>(tokens: &'a [String], i: usize, flag: &str) -> Option<&'a str> {
    let tok = &tokens[i];
    if tok == flag {
        return tokens.get(i + 1).map(String::as_str);
    }
    if let Some(rest) = tok.strip_prefix(flag) {
        if let Some(eq_val) = rest.strip_prefix('=') {
            return Some(eq_val);
        }
        // Short flag with attached value, e.g. `-pcashpilot-desktop` or `-pcashpilot-server`.
        if flag.starts_with('-') && !flag.starts_with("--") && flag.len() == 2 && !rest.is_empty() {
            return Some(rest);
        }
    }
    None
}

fn line_has_flag_value(tokens: &[String], flags: &[&str], value: &str) -> bool {
    for i in 0..tokens.len() {
        for flag in flags {
            if flag_value_at(tokens, i, flag) == Some(value) {
                return true;
            }
        }
    }
    false
}

fn line_has_any_flag(tokens: &[String], flags: &[&str]) -> bool {
    for i in 0..tokens.len() {
        let tok = &tokens[i];
        for flag in flags {
            if tok == flag || flag_value_at(tokens, i, flag).is_some() {
                return true;
            }
        }
    }
    false
}

/// Extract the cargo/cross subcommand after skipping optional `+toolchain`, global flags
/// (such as `--locked`, `--offline`, `--frozen`, `--config <k=v>`, `-C <dir>`, `-Z <flag>`,
/// `--color <when>`), and the `auditable` wrapper.
fn cargo_subcommand(tokens: &[String]) -> Option<(&str, usize)> {
    for (i, tok) in tokens.iter().enumerate() {
        if tok == "cargo" {
            let mut idx = i + 1;
            if tokens.get(idx).is_some_and(|t| t.starts_with('+')) {
                idx += 1;
            }
            while let Some(t) = tokens.get(idx) {
                if !t.starts_with('-') {
                    break;
                }
                if matches!(t.as_str(), "--config" | "--color" | "-C" | "-Z") {
                    idx += 2;
                } else {
                    idx += 1;
                }
            }
            if tokens.get(idx).is_some_and(|t| t == "auditable") {
                idx += 1;
                while let Some(t) = tokens.get(idx) {
                    if !t.starts_with('-') {
                        break;
                    }
                    idx += 1;
                }
            }
            return tokens.get(idx).map(|s| (s.as_str(), idx));
        } else if tok == "cross" {
            let mut idx = i + 1;
            if tokens.get(idx).is_some_and(|t| t.starts_with('+')) {
                idx += 1;
            }
            while let Some(t) = tokens.get(idx) {
                if !t.starts_with('-') {
                    break;
                }
                idx += 1;
            }
            return tokens.get(idx).map(|s| (s.as_str(), idx));
        }
    }
    None
}

/// Whether a workflow builds this crate. The package must match as a whole name after
/// shell quoting and line continuations are resolved, so `-p cashpilot-desktop-runtime`
/// does not count while `-p "cashpilot-desktop"`, `-pcashpilot-desktop`, and
/// `-p cashpilot-desktop` all do. A `cargo [+toolchain] [global flags] [auditable] (build|b|zigbuild)`
/// or `cross (build|b)` that does not restrict packages with `-p`/`--package`/`--bin`
/// also builds the default workspace members, which include `cashpilot-desktop`, unless
/// `--exclude cashpilot-desktop` is passed. `cargo install` targeting `apps/desktop` or
/// `cashpilot-desktop` also counts.
fn builds_desktop(text: &str) -> bool {
    for line in logical_lines(text) {
        for tokens in shell_commands(&line) {
            let names_pkg = line_has_flag_value(&tokens, &["-p", "--package"], "cashpilot-desktop");
            let names_bin = line_has_flag_value(&tokens, &["--bin"], "cashpilot-desktop");
            if names_pkg || names_bin {
                return true;
            }
            if let Some((sub, sub_idx)) = cargo_subcommand(&tokens) {
                let tail = &tokens[sub_idx + 1..];
                if matches!(sub, "build" | "b" | "zigbuild") {
                    let all = tail.iter().any(|w| w == "--workspace" || w == "--all");
                    let has_pkg_or_bin = line_has_any_flag(tail, &["-p", "--package", "--bin"]);
                    let excludes = line_has_flag_value(tail, &["--exclude"], "cashpilot-desktop");
                    if !excludes && (all || !has_pkg_or_bin) {
                        return true;
                    }
                } else if sub == "install" {
                    let installs_desktop_path = (0..tail.len()).any(|i| {
                        flag_value_at(tail, i, "--path").is_some_and(|p| {
                            let clean = p.trim_end_matches('/');
                            clean == "apps/desktop"
                                || clean.ends_with("/apps/desktop")
                                || clean == "."
                        })
                    });
                    let installs_desktop_pkg = tail.iter().any(|t| t == "cashpilot-desktop");
                    if installs_desktop_path || installs_desktop_pkg {
                        return true;
                    }
                }
            }
        }
    }
    text.contains("apps/desktop/")
}

#[test]
fn package_flag_matches_the_whole_crate_name_anywhere_on_a_line() {
    for built in [
        "cargo build --release -p cashpilot-desktop\n",
        "cargo build --release -p cashpilot-desktop",
        "cargo build --release -pcashpilot-desktop",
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
        "cargo build --release --locked",
        "cargo --locked build --release",
        "cargo --config net.git-fetch-with-cli=true build --release",
        "cargo +1.100.1 --locked build --release",
        "cargo auditable build --release",
        "cargo install --path apps/desktop --locked",
        "cargo install --path=rust/apps/desktop --locked",
        "cd rust&&cargo build --release",
        "cargo +1.100.1 build --workspace --release",
        "cargo +1.100.1 build --release",
        "cargo b --workspace --release",
        "cargo +1.100.1 b --release",
        "cargo build --release --manifest-path rust/Cargo.toml",
    ] {
        assert!(builds_desktop(built), "{built:?}");
    }
    for other in [
        "cargo test -p cashpilot-desktop-runtime\n",
        "cargo test -p \"cashpilot-desktop-runtime\"\n",
        "cargo test --package cashpilot-desktop-core --release",
        "cargo build --release -p cashpilot-server",
        "cargo build --release -pcashpilot-server",
        "cargo build --release \\\n  -p cashpilot-server",
        "cargo build --release --bin cashpilot-server",
        "cargo +1.100.1 b --release -p cashpilot-server",
        "cargo install --path apps/server --locked",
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

/// Whether a workflow publishes a release.
fn publishes(text: &str) -> bool {
    text.contains("release:")
        || text.contains("tags:")
        || text.contains("softprops/action-gh-release")
        || text.contains("gh release")
}

/// The local reusable workflows a workflow calls (`uses: ./.github/workflows/<file>`).
fn local_workflow_calls(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim().trim_start_matches("- ").trim();
            let rest = l.strip_prefix("uses:")?.trim().trim_matches(['"', '\'']);
            let file = rest.strip_prefix("./.github/workflows/")?;
            Some(file.split(['@', ' ', '#']).next()?.to_owned())
        })
        .collect()
}

/// Whether a workflow takes artifacts or a trigger from another workflow's run.
fn imports_other_runs(text: &str) -> bool {
    text.contains("workflow_run")
        || text.contains("run-id:")
        || text.contains("run_id:")
        || text.contains("gh run download")
        || text.contains("action-download-artifact")
}

/// Every workflow file (by name) that publishes the Desktop app, however the build and
/// the publish step are split: in one file, through local reusable workflows it calls
/// (followed transitively), or through artifacts or triggers taken from another run of
/// a workflow that builds Desktop and uploads artifacts.
fn workflows_publishing_desktop(files: &[(String, String)]) -> Vec<String> {
    let text_of = |name: &str| {
        files
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, t)| t.as_str())
    };
    let desktop_exporters: Vec<&str> = files
        .iter()
        .filter(|(_, t)| builds_desktop(t) && t.contains("upload-artifact"))
        .map(|(n, _)| n.as_str())
        .collect();
    let mut bad = Vec::new();
    for (name, _) in files {
        // The workflow and every local workflow it calls, transitively.
        let mut seen = vec![name.clone()];
        let mut i = 0;
        while i < seen.len() {
            let calls = text_of(&seen[i])
                .map(local_workflow_calls)
                .unwrap_or_default();
            for call in calls {
                if !seen.contains(&call) {
                    seen.push(call);
                }
            }
            i += 1;
        }
        let texts: Vec<&str> = seen.iter().filter_map(|n| text_of(n)).collect();
        if !texts.iter().any(|t| publishes(t)) {
            continue;
        }
        let builds = texts.iter().any(|t| builds_desktop(t));
        let imports = texts.iter().any(|t| imports_other_runs(t))
            && desktop_exporters
                .iter()
                .any(|e| !seen.iter().any(|s| s == e));
        if builds || imports {
            bad.push(name.clone());
        }
    }
    bad
}

#[test]
fn no_release_workflow_ships_the_desktop_daemon_before_its_workload() {
    let workflows = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.github/workflows");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&workflows).expect("workflows folder") {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !(name.ends_with(".yml") || name.ends_with(".yaml")) {
            continue;
        }
        files.push((name, std::fs::read_to_string(&path).unwrap()));
    }
    assert!(!files.is_empty(), "no workflow was read");
    let bad = workflows_publishing_desktop(&files);
    assert!(
        bad.is_empty(),
        "{bad:?} publish the desktop app, whose daemon has no background workload yet"
    );
}

#[test]
fn desktop_publish_check_follows_builds_split_across_workflows() {
    let f = |n: &str, t: &str| (n.to_owned(), t.to_owned());
    let build = "jobs:\n  b:\n    steps:\n      - run: cargo build --release -p cashpilot-desktop\n      - uses: actions/upload-artifact@v7\n";
    let publish = "on:\n  push:\n    tags: ['v*']\njobs:\n  p:\n    steps:\n      - uses: softprops/action-gh-release@v2\n";
    // One file that builds and publishes.
    assert_eq!(
        workflows_publishing_desktop(&[f("one.yml", &format!("{publish}{build}"))]),
        vec!["one.yml".to_owned()]
    );
    // A publishing workflow that calls a reusable Desktop build.
    let caller = format!("{publish}  build:\n    uses: ./.github/workflows/desk.yml\n");
    assert_eq!(
        workflows_publishing_desktop(&[f("rel.yml", &caller), f("desk.yml", build)]),
        vec!["rel.yml".to_owned()]
    );
    // Through a second level of reusable workflows.
    let mid = "jobs:\n  m:\n    uses: \"./.github/workflows/desk.yml\"\n";
    let caller = format!("{publish}  m:\n    uses: ./.github/workflows/mid.yml\n");
    assert_eq!(
        workflows_publishing_desktop(&[
            f("rel.yml", &caller),
            f("mid.yml", mid),
            f("desk.yml", build)
        ]),
        vec!["rel.yml".to_owned()]
    );
    // A publishing workflow that takes artifacts from another run of a Desktop build.
    for import in [
        "on:\n  workflow_run:\n    workflows: [desk]\n",
        "      - uses: actions/download-artifact@v8\n        with:\n          run-id: 1\n",
        "      - run: gh run download 1\n",
    ] {
        assert_eq!(
            workflows_publishing_desktop(&[
                f("rel.yml", &format!("{publish}{import}")),
                f("desk.yml", build)
            ]),
            vec!["rel.yml".to_owned()],
            "{import:?}"
        );
    }
    // Publishing without Desktop, and building Desktop without publishing, both pass.
    let server =
        "jobs:\n  s:\n    steps:\n      - run: cargo build --release -p cashpilot-server\n";
    assert!(
        workflows_publishing_desktop(&[
            f("rel.yml", &format!("{publish}{server}")),
            f("desk.yml", build)
        ])
        .is_empty()
    );
}
