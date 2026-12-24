//! This build is not releasable yet for two prerequisites:
//! 1. The `--daemon` holds the helper slot but runs no background workload
//!    (`run_background_workload` in `src/main.rs`), so shipping it would replace
//!    a working 2.x helper with an idle one.
//! 2. Desktop takeover refuses every stock 2.4 install with `backup_missing`
//!    (`takeover.rs`) until the Desktop caller wires PR #1451's
//!    `create_pre_upgrade_backup` into takeover.
//! 3. The table `cashpilot_desktop_app::NOT_READY` names parts that this build does not
//!    fill (`NOT-READY.md`). It has its own test at the end of this file.
//!
//! No release workflow may build or publish `cashpilot-desktop` until BOTH the
//! background workload and the Desktop pre-upgrade backup caller have landed.
//! Delete this test only once both prerequisites are wired in. The test for the table
//! stays.

use std::path::Path;

use cashpilot_desktop_app::NotReady;
use cashpilot_desktop_app::not_ready::{ACCEPTED, NOT_READY, blocks_release};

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

/// The workflow text with every YAML scalar value written as the string it stands for,
/// so the shell words are read from what the runner executes (r15b re-check I1): a
/// single-quoted value (`''` is one quote), a double-quoted one (backslash escapes),
/// either folded over several lines, and a folded (`>`) or literal (`|`) block. A
/// plain value and every other line are kept as written.
fn decode_yaml_scalars(text: &str) -> String {
    decode_yaml(text).0
}

/// [`decode_yaml_scalars`], plus the reasons the gate cannot read the workflow: a
/// double-quoted `run:` value, or a double-quoted key or value inside a `with:` block,
/// that uses a backslash escape. YAML decodes `\x24`, `\u0064` and the rest; this
/// decoder does not, so such a value is refused instead of read (r15c re-check F9).
fn decode_yaml(text: &str) -> (String, Vec<String>) {
    let mut refusals = Vec::new();
    let mut with_indent: Option<usize> = None;
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        let body = line.trim_start();
        let body = body.strip_prefix("- ").map_or(body, str::trim_start);
        let key_indent = line.len() - body.len();
        if !body.is_empty() && with_indent.is_some_and(|w| key_indent <= w) {
            with_indent = None;
        }
        let Some(colon) = body
            .find(": ")
            .or_else(|| body.ends_with(':').then(|| body.len() - 1))
        else {
            out.push(line.to_owned());
            continue;
        };
        let raw_key = body[..colon].trim();
        let key = yaml_scalar(raw_key);
        let value = body[colon + 1..].trim_start();
        if with_indent.is_some() && raw_key.starts_with('"') && raw_key.contains('\\') {
            refusals.push(format!(
                "the with: key {raw_key} uses a backslash escape, which the release gate does not decode"
            ));
        }
        if key == "with" && value.is_empty() {
            with_indent = Some(key_indent);
        }
        let checked = key == "run" || with_indent.is_some();
        match value.chars().next() {
            Some(q @ ('\'' | '"')) => {
                // The quoted scalar runs to its closing quote, possibly over more lines,
                // whose breaks fold to one space (an empty line to a line break).
                let mut raw = value[1..].to_owned();
                let mut decoded = String::new();
                loop {
                    let mut chars = raw.chars().peekable();
                    let mut closed = false;
                    while let Some(c) = chars.next() {
                        match (q, c) {
                            ('\'', '\'') if chars.peek() == Some(&'\'') => {
                                chars.next();
                                decoded.push('\'');
                            }
                            ('"', '\\') => {
                                if checked {
                                    refusals.push(format!(
                                        "the double-quoted {key}: value uses a backslash escape, which the release gate does not decode"
                                    ));
                                }
                                match chars.next() {
                                    Some('n') => decoded.push('\n'),
                                    Some('t') => decoded.push('\t'),
                                    Some(other) => decoded.push(other),
                                    None => {}
                                }
                            }
                            (_, c) if c == q => {
                                closed = true;
                                break;
                            }
                            (_, c) => decoded.push(c),
                        }
                    }
                    if closed || i >= lines.len() {
                        break;
                    }
                    let next = lines[i].trim();
                    i += 1;
                    decoded.push(if next.is_empty() { '\n' } else { ' ' });
                    raw = next.to_owned();
                }
                out.extend(decoded.lines().map(str::to_owned));
            }
            Some(style @ ('|' | '>')) => {
                let own = indent(line);
                let mut block = Vec::new();
                while i < lines.len() && (lines[i].trim().is_empty() || indent(lines[i]) > own) {
                    block.push(lines[i].trim());
                    i += 1;
                }
                if style == '|' {
                    out.extend(block.iter().map(|l| (*l).to_owned()));
                } else {
                    let mut folded = String::new();
                    for l in block {
                        if l.is_empty() {
                            folded.push('\n');
                        } else {
                            if !folded.is_empty() && !folded.ends_with('\n') {
                                folded.push(' ');
                            }
                            folded.push_str(l);
                        }
                    }
                    out.extend(folded.lines().map(str::to_owned));
                }
            }
            _ => out.push(line.to_owned()),
        }
    }
    (out.join("\n"), refusals)
}

/// `text` without its `${{ ... }}` expressions.
fn without_expressions(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("${{") {
        out.push_str(&rest[..at]);
        rest = rest[at..]
            .find("}}")
            .map_or("", |end| &rest[at + end + 2..]);
    }
    out.push_str(rest);
    out
}

/// The decoded workflow with shell line continuations joined and every run of
/// whitespace, line breaks included, made one space: a folded or literal `run:` reads
/// as the words it joins.
fn joined_words(text: &str) -> String {
    logical_lines(&decode_yaml_scalars(text))
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Why the release gate cannot read a workflow, so that a publishing workflow with it
/// fails closed (r15c re-check F9, F10):
/// - a double-quoted `run:` or `with:` scalar with a backslash escape;
/// - a `download-artifact` step written with a YAML flow mapping (`{ ... }`);
/// - `gh run download` once a folded or multi-line command is joined with spaces;
/// - a local reusable workflow named by a `uses:` that is not its line's own key (a
///   flow mapping such as `build: { uses: ./.github/workflows/x.yml }`), which
///   `local_workflow_calls` does not follow.
fn yaml_refusals(text: &str) -> Vec<String> {
    let mut refusals = decode_yaml(text).1;
    if text.lines().any(|l| {
        let key = l.trim().trim_start_matches("- ").trim_start();
        l.contains("uses:") && l.contains("./.github/workflows/") && !key.starts_with("uses:")
    }) {
        refusals.push(
            "a reusable workflow is called from a YAML flow mapping, which the release gate does not follow"
                .to_owned(),
        );
    }
    if download_steps(text)
        .iter()
        .any(|step| without_expressions(&step.join("\n")).contains('{'))
    {
        refusals.push(
            "a download-artifact step uses a YAML flow mapping, which the release gate does not read"
                .to_owned(),
        );
    }
    if joined_words(text).contains("gh run download") {
        refusals.push("a run: command joins to gh run download".to_owned());
    }
    refusals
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
    for line in logical_lines(&decode_yaml_scalars(text)) {
        for tokens in shell_commands(&line) {
            let names_pkg = line_has_flag_value(&tokens, &["-p", "--package"], "cashpilot-desktop");
            let names_bin = line_has_flag_value(&tokens, &["--bin"], "cashpilot-desktop");
            if names_pkg || names_bin {
                return true;
            }
            if let Some((sub, sub_idx)) = cargo_subcommand(&tokens) {
                let tail = &tokens[sub_idx + 1..];
                if matches!(sub, "build" | "b" | "zigbuild") {
                    // A package chosen through a variable (`-p "$PACKAGE"`,
                    // `--package ${{ matrix.pkg }}`) may be Desktop: it is never proof that
                    // the build leaves Desktop out.
                    let unresolved = (0..tail.len()).any(|i| {
                        ["-p", "--package", "--bin"].iter().any(|flag| {
                            flag_value_at(tail, i, flag).is_some_and(|v| v.contains('$'))
                        })
                    });
                    if unresolved {
                        return true;
                    }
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
        "cargo build --release --features gui -p \"$PACKAGE\"",
        "cargo build --release --package=${{ matrix.package }}",
        "cargo build --release --bin $BIN",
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

/// The items of the block or flow list at the key path `path` of a YAML document, read
/// by indentation (comments and blank lines skipped). `None` when the path is absent.
fn yaml_list_at(text: &str, path: &[&str]) -> Option<Vec<String>> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .collect();
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mut stack: Vec<(usize, String)> = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        let body = line.trim();
        if body.starts_with("- ") {
            continue;
        }
        let Some((key, value)) = body.split_once(':') else {
            continue;
        };
        let level = indent(line);
        while stack.last().is_some_and(|(i, _)| *i >= level) {
            stack.pop();
        }
        stack.push((level, yaml_scalar(key)));
        if stack.len() != path.len() || !stack.iter().zip(path).all(|((_, k), p)| k == p) {
            continue;
        }
        let value = yaml_scalar(value);
        if let Some(flow) = value.strip_prefix('[') {
            let inner = flow.strip_suffix(']')?;
            return Some(inner.split(',').map(yaml_scalar).collect());
        }
        return Some(
            lines[n + 1..]
                .iter()
                .take_while(|l| indent(l) > level)
                .filter_map(|l| l.trim().strip_prefix("- ").map(yaml_scalar))
                .collect(),
        );
    }
    None
}

/// Whether a workflow starts for pull requests that change only workflow files: the
/// glob must sit in `on.pull_request.paths`, not in `push.paths` or a comment.
fn watches_workflows_on_pull_request(text: &str) -> bool {
    yaml_list_at(text, &["on", "pull_request", "paths"])
        .is_some_and(|paths| paths.iter().any(|p| p == ".github/workflows/**"))
}

#[test]
fn rust_ci_workflow_runs_release_gate_when_any_workflow_changes() {
    let rust_yml =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.github/workflows/rust.yml");
    let text = std::fs::read_to_string(&rust_yml).expect("read .github/workflows/rust.yml");
    assert!(
        watches_workflows_on_pull_request(&text),
        "rust.yml on.pull_request.paths must watch .github/workflows/** so a PR adding a publishing workflow runs release_gate"
    );
}

/// CodeRabbit #1434 release_gate.rs:303: only `on.pull_request.paths` counts.
#[test]
fn r15_workflow_glob_must_sit_under_pull_request_paths() {
    let on = |body: &str| format!("name: Rust\n\non:\n{body}\njobs:\n  a:\n    runs-on: x\n");
    assert!(watches_workflows_on_pull_request(&on(
        "  pull_request:\n    paths:\n      - \"rust/**\"\n      - \".github/workflows/**\" # gate\n  push:\n    branches: [main]"
    )));
    assert!(watches_workflows_on_pull_request(&on(
        "  pull_request:\n    paths: ['rust/**', '.github/workflows/**']"
    )));
    for wrong in [
        "  pull_request:\n    paths:\n      - \"rust/**\"\n  push:\n    paths:\n      - \".github/workflows/**\"",
        "  pull_request:\n    paths:\n      - \"rust/**\"\n      # - \".github/workflows/**\"",
        "  pull_request:\n    branches:\n      - \".github/workflows/**\"",
    ] {
        assert!(!watches_workflows_on_pull_request(&on(wrong)), "{wrong}");
    }
}

/// Whether a workflow publishes a release. `gh release` is also looked for in the
/// decoded text with folded and continued lines joined, so a command split over the
/// lines of a `run: >-` block counts as it runs.
fn publishes(text: &str) -> bool {
    text.contains("release:")
        || text.contains("tags:")
        || text.contains("softprops/action-gh-release")
        || text.contains("gh release")
        || joined_words(text).contains("gh release")
}

/// The value of a one-line YAML scalar: a double- or single-quoted string up to its
/// closing quote, or a plain value up to an inline ` #` comment.
fn yaml_scalar(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => out.extend(chars.next()),
                c => out.push(c),
            }
        }
        return out;
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        return rest.split('\'').next().unwrap_or_default().to_owned();
    }
    let plain = match raw.find(" #") {
        Some(at) => &raw[..at],
        None => raw,
    };
    plain.trim().to_owned()
}

/// The local reusable workflows a workflow calls (`uses: ./.github/workflows/<file>`).
fn local_workflow_calls(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim().trim_start_matches("- ").trim();
            let value = yaml_scalar(l.strip_prefix("uses:")?);
            let file = value.strip_prefix("./.github/workflows/")?;
            Some(file.split('@').next()?.trim().to_owned())
        })
        .collect()
}

/// Whether a workflow takes artifacts or a trigger from another workflow's run: a
/// `workflow_run` trigger, any mention of `run-id` (the download input, so every YAML
/// quoting of the key counts), a `run_id` key, `gh run download`, a third-party
/// download action, or a `download-artifact` step that passes a token or another
/// repository (r15b re-check I3). `github.run_id`, this run's own id, is not a key.
fn imports_other_runs(text: &str) -> bool {
    text.contains("workflow_run")
        || text.contains("run-id")
        || text.lines().any(|l| {
            let l = l.trim();
            let l = l.strip_prefix("- ").map_or(l, str::trim_start);
            l.split_once(':')
                .is_some_and(|(key, _)| yaml_scalar(key) == "run_id")
        })
        || joined_words(text).contains("gh run download")
        || text.contains("action-download-artifact")
        || download_steps_reach_other_runs(text)
}

/// The lines of every list item (a step, at any depth) that mentions
/// `download-artifact`, however its key and action reference are quoted.
fn download_steps(text: &str) -> Vec<Vec<&str>> {
    let lines: Vec<&str> = text.lines().collect();
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mut steps = Vec::new();
    for i in 0..lines.len() {
        if !lines[i].trim_start().starts_with("- ") {
            continue;
        }
        let own = indent(lines[i]);
        let mut end = i + 1;
        while end < lines.len() && (lines[end].trim().is_empty() || indent(lines[end]) > own) {
            end += 1;
        }
        let step = &lines[i..end];
        if step.iter().any(|l| l.contains("download-artifact")) {
            steps.push(step.to_vec());
        }
    }
    steps
}

/// Whether a step that uses `download-artifact` sets `github-token` or `repository`,
/// however the key and the action reference are quoted.
fn download_steps_reach_other_runs(text: &str) -> bool {
    download_steps(text).iter().any(|step| {
        step.iter()
            .any(|l| l.contains("github-token") || l.contains("repository"))
    })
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
    // The workflow and every local workflow it calls, transitively.
    let closure = |name: &str| {
        let mut seen = vec![name.to_owned()];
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
        seen
    };
    // A run exports Desktop when the workflow, or a reusable workflow it calls, builds
    // Desktop and one of them uploads artifacts, so a delegated build still counts.
    let desktop_exporters: Vec<&str> = files
        .iter()
        .filter(|(n, _)| {
            let texts: Vec<&str> = closure(n).iter().filter_map(|c| text_of(c)).collect();
            texts
                .iter()
                .any(|t| builds_desktop(t) || !yaml_refusals(t).is_empty())
                && texts.iter().any(|t| t.contains("upload-artifact"))
        })
        .map(|(n, _)| n.as_str())
        .collect();
    let mut bad = Vec::new();
    for (name, _) in files {
        let seen = closure(name);
        let texts: Vec<&str> = seen.iter().filter_map(|n| text_of(n)).collect();
        if !texts.iter().any(|t| publishes(t)) {
            continue;
        }
        let builds = texts
            .iter()
            .any(|t| builds_desktop(t) || !yaml_refusals(t).is_empty());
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

/// Every workflow file of the repository, by name.
fn workflow_files() -> Vec<(String, String)> {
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
    files
}

#[test]
fn no_release_workflow_ships_the_desktop_daemon_before_its_workload() {
    let files = workflow_files();
    let bad = workflows_publishing_desktop(&files);
    let reasons: Vec<String> = files
        .iter()
        .filter(|(n, _)| bad.contains(n))
        .flat_map(|(n, t)| {
            yaml_refusals(t)
                .into_iter()
                .map(move |r| format!("{n}: {r}"))
        })
        .collect();
    assert!(
        bad.is_empty(),
        "{bad:?} publish the desktop app, whose daemon has no background workload yet, or the gate cannot read them: {reasons:?}"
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
    // CodeRabbit #1434 release_gate.rs:220: a job-level variable selects the package.
    let by_var = format!(
        "{publish}  r:\n    env:\n      PACKAGE: cashpilot-desktop\n    steps:\n      - run: cargo build --release --features gui -p \"$PACKAGE\"\n"
    );
    assert_eq!(
        workflows_publishing_desktop(&[f("rel.yml", &by_var)]),
        vec!["rel.yml".to_owned()]
    );
    // CodeRabbit #1434 release_gate.rs:323: a quoted reference with an inline comment.
    let caller =
        format!("{publish}  build:\n    uses: \"./.github/workflows/desk.yml\" # native build\n");
    assert_eq!(
        workflows_publishing_desktop(&[f("rel.yml", &caller), f("desk.yml", build)]),
        vec!["rel.yml".to_owned()]
    );
    // CodeRabbit #1434 release_gate.rs:377: a run whose Desktop build is delegated to a
    // reusable workflow and whose upload is its own still exports Desktop.
    let delegated_build =
        "jobs:\n  b:\n    steps:\n      - run: cargo build --release -p cashpilot-desktop\n";
    let exporter = "jobs:\n  b:\n    uses: ./.github/workflows/desk.yml\n  u:\n    steps:\n      - uses: actions/upload-artifact@v7\n";
    assert_eq!(
        workflows_publishing_desktop(&[
            f(
                "rel.yml",
                &format!("{publish}      - run: gh run download 1\n")
            ),
            f("exp.yml", exporter),
            f("desk.yml", delegated_build)
        ]),
        vec!["rel.yml".to_owned()]
    );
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

/// r15b re-check I1: a `run:` value written as a YAML quoted or folded scalar is
/// decoded before the shell words are read, so the variable package is still seen.
#[test]
fn r15b_yaml_quoted_run_values_are_decoded_before_the_shell_reads_them() {
    for run in [
        "      - run: 'cargo build --release --features gui -p \"$PACKAGE\"'\n",
        "      - run: \"cargo build --release --features gui -p \\\"$PACKAGE\\\"\"\n",
        "      - run: 'cargo build --release -p ''cashpilot-desktop'''\n",
        "      - run: >-\n          cargo build --release\n          -p cashpilot-desktop\n",
        "      - run: \"cargo build --release\n          -p cashpilot-desktop\"\n",
    ] {
        let text = format!("jobs:\n  b:\n    steps:\n{run}");
        assert!(builds_desktop(&text), "{run}");
    }
    assert!(!builds_desktop(
        "jobs:\n  b:\n    steps:\n      - run: 'cargo build --release -p cashpilot-server'\n"
    ));
}

/// r15b re-check I3: a download-artifact step that names a run, a token or another
/// repository takes artifacts from another run, whatever the key's YAML quoting. With
/// a Desktop exporter present, the publishing workflow fails.
#[test]
fn r15b_cross_run_downloads_are_seen_under_any_key_spelling() {
    let f = |n: &str, t: &str| (n.to_owned(), t.to_owned());
    let build = "jobs:\n  b:\n    steps:\n      - run: cargo build --release -p cashpilot-desktop\n      - uses: actions/upload-artifact@v7\n";
    let publish = "on:\n  push:\n    tags: ['v*']\njobs:\n  p:\n    steps:\n      - uses: softprops/action-gh-release@v2\n";
    for with in [
        "'run-id': 123",
        "\"run-id\": 123",
        "run-id : 123",
        "'github-token': ${{ secrets.T }}",
        "repository: other/repo",
        "'run_id': 123",
    ] {
        let rel = format!(
            "{publish}      - uses: 'actions/download-artifact@v8'\n        with:\n          {with}\n"
        );
        assert_eq!(
            workflows_publishing_desktop(&[f("rel.yml", &rel), f("desk.yml", build)]),
            vec!["rel.yml".to_owned()],
            "{with}"
        );
    }
    // This run's own id is not another run.
    let own = format!("{publish}      - run: echo ${{{{ github.run_id }}}}\n");
    assert!(workflows_publishing_desktop(&[f("rel.yml", &own), f("desk.yml", build)]).is_empty());
    // A same-run download names no run.
    let same = format!(
        "{publish}      - uses: actions/download-artifact@v8\n        with:\n          name: web\n"
    );
    assert!(workflows_publishing_desktop(&[f("rel.yml", &same), f("desk.yml", build)]).is_empty());
}

/// r15c re-check F9 (I1): a double-quoted `run:` or `with:` value with a backslash
/// escape is not decoded by the gate (`\x24PACKAGE` is `$PACKAGE` to the runner), so a
/// publishing workflow that has one fails, with the reason named.
#[test]
fn r15c_escaped_double_quoted_values_fail_the_gate() {
    let f = |n: &str, t: &str| (n.to_owned(), t.to_owned());
    let publish = "on:\n  push:\n    tags: ['v*']\njobs:\n  p:\n    steps:\n      - uses: softprops/action-gh-release@v2\n";
    for step in [
        "      - run: \"cargo build --release --features gui -p \\x24PACKAGE\"\n",
        "      - run: \"cargo build --release -p cashpilot-\\u0064esktop\"\n",
        "      - uses: actions/download-artifact@v8\n        with:\n          \"run\\x2did\": 123\n",
    ] {
        let rel = format!("{publish}{step}");
        assert_eq!(
            workflows_publishing_desktop(&[f("rel.yml", &rel)]),
            vec!["rel.yml".to_owned()],
            "{step}"
        );
        assert!(
            yaml_refusals(&rel)
                .iter()
                .any(|r| r.contains("backslash escape")),
            "{step}"
        );
    }
    // A plain or single-quoted value with a backslash is read as written.
    let plain =
        format!("{publish}      - run: echo a\\b && cargo build --release -p cashpilot-server\n");
    assert!(workflows_publishing_desktop(&[f("rel.yml", &plain)]).is_empty());
}

/// r15c re-check F10 (I3): with a Desktop exporter present, a publishing workflow
/// fails when a folded or literal `run:` joins to `gh run download`, or when a
/// download step is written as a YAML flow mapping, which the gate does not read.
#[test]
fn r15c_folded_runs_and_flow_mappings_count_as_cross_run_downloads() {
    let f = |n: &str, t: &str| (n.to_owned(), t.to_owned());
    let build = "jobs:\n  b:\n    steps:\n      - run: cargo build --release -p cashpilot-desktop\n      - uses: actions/upload-artifact@v7\n";
    let publish = "on:\n  push:\n    tags: ['v*']\njobs:\n  p:\n    steps:\n      - uses: softprops/action-gh-release@v2\n";
    for step in [
        "      - run: >\n          gh run\n          download 123\n",
        "      - run: |\n          gh run \\\n          download 123\n",
        "      - run: \"gh run\n          download 123\"\n",
        "      - uses: actions/download-artifact@v8\n        with: { run_id: 123 }\n",
        "      - { uses: actions/download-artifact@v8, with: { name: web } }\n",
    ] {
        let rel = format!("{publish}{step}");
        assert_eq!(
            workflows_publishing_desktop(&[f("rel.yml", &rel), f("desk.yml", build)]),
            vec!["rel.yml".to_owned()],
            "{step}"
        );
    }
    // An expression is not a flow mapping.
    let same = format!(
        "{publish}      - uses: actions/download-artifact@v8\n        with:\n          name: ${{{{ matrix.name }}}}\n"
    );
    assert!(workflows_publishing_desktop(&[f("rel.yml", &same), f("desk.yml", build)]).is_empty());
}

/// CodeRabbit #1434 release_gate.rs:564: `gh` and `release create` on separate lines
/// of a folded `run: >-` block run as one `gh release create`, so the workflow
/// publishes and its Desktop build is caught. The one-line spelling still counts, and
/// a folded command that is not a release does not.
#[test]
fn r16_a_folded_gh_release_publishes() {
    let f = |n: &str, t: &str| (n.to_owned(), t.to_owned());
    let manual = "on:\n  workflow_dispatch:\njobs:\n  p:\n    steps:\n      - run: cargo build --release -p cashpilot-desktop\n";
    for step in [
        "      - run: >-\n          gh\n          release create v1 dist/*\n",
        "      - run: gh release create v1 dist/*\n",
    ] {
        let rel = format!("{manual}{step}");
        assert_eq!(
            workflows_publishing_desktop(&[f("manual.yml", &rel)]),
            vec!["manual.yml".to_owned()],
            "{step}"
        );
    }
    let other = format!("{manual}      - run: >-\n          gh\n          issue list\n");
    assert!(workflows_publishing_desktop(&[f("manual.yml", &other)]).is_empty());
}

/// CodeRabbit #1434 release_gate.rs:599: a publishing workflow that calls a local
/// reusable workflow from a flow mapping fails the gate with a named reason instead of
/// skipping the callee's Desktop build. Block-style calls are still followed.
#[test]
fn r16_flow_style_reusable_workflow_calls_fail_the_gate() {
    let f = |n: &str, t: &str| (n.to_owned(), t.to_owned());
    let desk = "on: workflow_call\njobs:\n  b:\n    runs-on: x\n    steps:\n      - run: cargo build --release -p cashpilot-desktop\n";
    let head = "on:\n  push:\n    tags: ['v*']\njobs:\n";
    let publish =
        "  p:\n    runs-on: x\n    steps:\n      - uses: softprops/action-gh-release@v2\n";
    for call in [
        "  build: { uses: ./.github/workflows/desk.yml }\n",
        "  build: {uses: \"./.github/workflows/desk.yml\", secrets: inherit}\n",
    ] {
        let rel = format!("{head}{call}{publish}");
        assert!(
            yaml_refusals(&rel)
                .iter()
                .any(|r| r.contains("flow mapping")),
            "{call}"
        );
        assert_eq!(
            workflows_publishing_desktop(&[f("rel.yml", &rel), f("desk.yml", desk)]),
            vec!["rel.yml".to_owned()],
            "{call}"
        );
    }
    let block = format!("{head}  build:\n    uses: ./.github/workflows/desk.yml\n{publish}");
    assert!(yaml_refusals(&block).is_empty());
    assert_eq!(
        workflows_publishing_desktop(&[f("rel.yml", &block), f("desk.yml", desk)]),
        vec!["rel.yml".to_owned()]
    );
}

/// The workflows that publish the Desktop app while the table names a part that nobody
/// accepted, with those parts.
fn published_too_early<'a>(
    files: &[(String, String)],
    table: &'a [NotReady],
    accepted: &[(&str, &str)],
) -> Option<(Vec<String>, Vec<&'a str>)> {
    let workflows = workflows_publishing_desktop(files);
    let parts = blocks_release(table, accepted);
    (!workflows.is_empty() && !parts.is_empty()).then_some((workflows, parts))
}

#[test]
fn no_release_workflow_ships_a_part_that_is_not_ready() {
    let found = published_too_early(&workflow_files(), NOT_READY, ACCEPTED);
    assert_eq!(found, None, "published while these parts are not ready");
}

#[test]
fn a_part_that_is_not_ready_keeps_a_publishing_workflow_back() {
    let publishing = [(
        "release.yml".to_owned(),
        "on:\n  push:\n    tags: ['v*']\njobs:\n  b:\n    steps:\n      - run: cargo build --release -p cashpilot-desktop\n".to_owned(),
    )];
    let one = |name: &str| [*NOT_READY.iter().find(|e| e.name == name).unwrap()];
    let summary = one("summary");
    let early = |table: &[NotReady], accepted: &[(&str, &str)]| {
        published_too_early(&publishing, table, accepted).is_some()
    };
    assert!(early(NOT_READY, ACCEPTED));
    assert!(early(&summary, &[]));
    assert!(!early(&summary, &[("summary", "a reason")]));
    assert!(!early(&[], &[]));
    // These two hold the release on their own, whatever the list says.
    for name in ["backgroundHelper", "helperUpdate"] {
        assert!(early(&one(name), &[(name, "a reason")]), "{name}");
    }
}
