//! The table of what this build does not fill, against the page, the screens and the
//! window.

use cashpilot_desktop_app::not_ready::{ACCEPTED, NOT_READY, NotReady, Place};
use std::sync::LazyLock;

static PAGE: LazyLock<String> = LazyLock::new(|| lf(include_str!("../NOT-READY.md")));
static TYPES: LazyLock<String> = LazyLock::new(|| lf(include_str!("../frontend/src/wails.d.ts")));
static WINDOW: LazyLock<String> = LazyLock::new(|| lf(include_str!("../src/gui.rs")));

/// A file of the repository as every system reads it here: Git writes CRLF on Windows.
fn lf(file: &str) -> String {
    file.replace('\r', "")
}

/// The rows of the Markdown table below `heading`, without its two head lines.
fn rows(page: &str, heading: &str) -> Vec<String> {
    let below = page.split_once(heading).map_or("", |(_, rest)| rest);
    let section = below.split("\n## ").next().unwrap_or_default();
    let lines = section.lines().filter(|l| l.starts_with('|')).skip(2);
    lines.map(str::to_owned).collect()
}

fn row(e: &NotReady) -> String {
    let filled = match e.filled {
        [] => String::new(),
        parts => parts.join(", "),
    };
    format!("| `{}` | {} | {} | {filled} |", e.name, e.why, e.later)
}

#[test]
fn the_page_lists_the_same_names_as_the_table() {
    let expected: Vec<String> = NOT_READY.iter().map(row).collect();
    assert_eq!(rows(&PAGE, "\n## Not ready\n"), expected);
    let accepted: Vec<String> = ACCEPTED
        .iter()
        .map(|(name, why)| format!("| `{name}` | {why} |"))
        .collect();
    assert_eq!(rows(&PAGE, "\n## Accepted for a release\n"), accepted);
}

/// The names of the fields of a TypeScript interface.
fn interface_fields(types: &str, name: &str) -> Vec<String> {
    let head = format!("\nexport interface {name} {{\n");
    let body = types.split_once(&head).expect("the interface is there").1;
    let body = body.split_once("\n}").expect("it ends").0;
    body.lines()
        .filter_map(|line| {
            let field = line.strip_prefix("  ")?.split_once(':')?.0;
            let field = field.trim_end_matches('?');
            let plain = field.chars().all(|c| c.is_ascii_alphanumeric());
            (plain && !field.is_empty()).then(|| field.to_owned())
        })
        .collect()
}

/// A field that the screens know and Rust does not send is in the table.
#[test]
fn each_field_the_screens_know_is_sent_or_named() {
    let named = |name: &str| {
        NOT_READY
            .iter()
            .any(|e| e.name == name && e.place == Place::NotSent)
    };
    let state = lf(include_str!("../../../crates/desktop-app/src/state.rs"));
    let config = lf(include_str!("../../../crates/desktop-app/src/settings.rs"));
    // Not read by any screen: the older app sent them.
    let unread = ["config.autoUpdate", "config.timezone"];
    let mut missing = Vec::new();
    for (types, source, item, prefix) in [
        ("AppState", state, "pub struct AppState {", ""),
        (
            "AppConfig",
            config,
            "pub struct DesktopConfigView {",
            "config.",
        ),
    ] {
        let body = source.split_once(item).expect("the struct is there").1;
        let body = body.split_once("\n}").expect("it ends").0;
        let fields = interface_fields(&TYPES, types);
        assert!(fields.len() > 10, "{types}: only {fields:?}");
        for field in fields {
            let mut snake = String::new();
            for c in field.chars() {
                if c.is_ascii_uppercase() {
                    snake.push('_');
                }
                snake.push(c.to_ascii_lowercase());
            }
            let sent = body.contains(&format!("    pub {snake}: "));
            let name = format!("{prefix}{field}");
            if sent == named(&name) && !unread.contains(&name.as_str()) {
                missing.push(name);
            }
        }
    }
    assert_eq!(missing, [""; 0], "neither sent nor named, or both");
}

/// The window uses the engines that the table is compared with, fills the seven fields that
/// the state answer leaves to it, and adds the balances of the services that ended.
#[test]
fn the_window_uses_the_shipped_engines_and_fills_its_seven_fields() {
    assert!(WINDOW.contains("let engines = Engines::product();"));
    assert!(!WINDOW.contains("Engines {"));
    let body = |head: &str| {
        let rest = WINDOW.split_once(head).unwrap().1;
        rest.split_once("\n}").unwrap().0
    };
    let answer = body("async fn get_app_state(");
    assert!(answer.contains("with_catalog(&app, state, &locale)"));
    let answer = [answer, body("fn with_catalog(")].concat();
    assert!(answer.contains("state.guides ="));
    assert!(answer.contains("state.release_notice ="));
    assert!(answer.contains("state.services ="));
    assert!(answer.contains("state.in_use ="));
    assert!(answer.contains("state.in_use_unknown ="));
    assert!(answer.contains("state.in_use_all_unknown ="));
    assert!(answer.contains("state.not_offered ="));
    // The state answer leaves out the services that ended.
    assert!(answer.contains("state.earnings = with_ended_balances("));
    assert!(WINDOW.contains("opts.discontinued = shipped().discontinued();"));
}
