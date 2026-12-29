//! The table of what this build does not fill, against the page, the screens and the
//! window.

use cashpilot_desktop_app::not_ready::{ACCEPTED, COMMANDS, NOT_READY, NotReady, Place};
use std::collections::BTreeSet;
use std::sync::LazyLock;

static PAGE: LazyLock<String> = LazyLock::new(|| lf(include_str!("../NOT-READY.md")));
static TYPES: LazyLock<String> = LazyLock::new(|| lf(include_str!("../frontend/src/wails.d.ts")));
/// The program of the window, without its own tests.
static WINDOW: LazyLock<String> = LazyLock::new(|| {
    let file = lf(include_str!("../src/gui.rs"));
    let (window, _) = file.split_once("\n#[cfg(test)]\nmod tests {").unwrap();
    window.to_owned()
});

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

/// The commands that `gui.rs` registers.
fn registered(window: &str) -> BTreeSet<String> {
    let list = window.split_once("generate_handler![").map_or("", |s| s.1);
    let list = list.split_once(']').map_or("", |s| s.0);
    let names = list.split(',').map(|c| c.trim().rsplit("::").next());
    let names = names.flatten().filter(|c| !c.is_empty());
    names.map(str::to_owned).collect()
}

/// What is wrong between the calls of the screens (`bridge/app.ts`), the commands of the window,
/// those that it may use, and the entries that wait for one.
fn unanswered(
    screens: &str,
    window: &str,
    allowed: &str,
    waiting: &[(&str, &[&str])],
) -> Vec<String> {
    let calls = screens.lines().filter(|l| l.starts_with("export const "));
    let calls = calls.filter_map(|l| l.split_once(" = command<")?.1.split_once(">(\""));
    let calls = calls.filter_map(|(_, name)| Some(name.split_once('"')?.0.to_owned()));
    let calls: BTreeSet<String> = calls.collect();
    let registered = registered(window);
    let mut wrong = Vec::new();
    for call in &calls {
        let waits = waiting.iter().filter(|(_, c)| c.contains(&call.as_str()));
        match (registered.contains(call), waits.count()) {
            (true, 0) | (false, 1) => {}
            (true, _) => wrong.push(format!("{call} works and still waits")),
            (false, 0) => wrong.push(format!("{call} is missing and no entry says so")),
            (false, _) => wrong.push(format!("{call} waits for two entries")),
        }
    }
    let known = waiting.iter().flat_map(|(_, c)| c.iter());
    let gone = known.filter(|c| !calls.contains(**c));
    wrong.extend(gone.map(|c| format!("no screen calls {c}")));
    let allowed = allowed.split_once("commands.allow = [").map_or("", |s| s.1);
    let allowed = allowed.split_once(']').map_or("", |s| s.0).split('"');
    let allowed: BTreeSet<String> = allowed.skip(1).step_by(2).map(str::to_owned).collect();
    let differ = allowed.symmetric_difference(&registered);
    wrong.extend(differ.map(|c| format!("{c} is registered or allowed, not both")));
    wrong
}

/// A release is kept back for each call that nothing answers.
#[test]
fn every_call_of_the_screens_is_answered_or_waits_for_one_entry() {
    let screens = lf(include_str!("../frontend/src/bridge/app.ts"));
    let allowed = lf(include_str!("../permissions/local.toml"));
    let found = |screens: &str, window: &str, allowed: &str, waiting| {
        unanswered(screens, window, allowed, waiting)
    };
    assert_eq!(registered(&WINDOW).len(), 84);
    assert_eq!(found(&screens, &WINDOW, &allowed, COMMANDS), [""; 0]);

    // Each fault is seen.
    let more = format!("{screens}\nexport const New = command<() => Promise<void>>(\"new_call\");");
    let faults = found(&more, &WINDOW, &allowed, COMMANDS);
    assert_eq!(faults, ["new_call is missing and no entry says so"]);
    let without = &COMMANDS[1..];
    let faults = found(&screens, &WINDOW, &allowed, without);
    assert_eq!(faults.len(), COMMANDS[0].1.len(), "{faults:?}");
    let works: &[(&str, &[&str])] = &[("summary", &["host_check"])];
    let both = [COMMANDS, works].concat();
    let faults = found(&screens, &WINDOW, &allowed, &both);
    assert_eq!(faults, ["host_check works and still waits"]);
    let faults = found(
        &screens,
        &WINDOW,
        &allowed.replace("\"host_check\", ", ""),
        COMMANDS,
    );
    assert_eq!(faults, ["host_check is registered or allowed, not both"]);
}

/// The window has the parts that `desktop-start` puts together, whose test knows what is a
/// stand-in there. It asks the earnings app and the fleet for the state, and fills the four fields
/// that they leave to it.
#[test]
fn the_window_uses_the_real_parts_and_fills_its_four_fields() {
    assert!(WINDOW.contains("let mut parts = Parts::product();\n"));
    assert!(WINDOW.contains("Desktop::new(product_parts(), "));
    assert!(!WINDOW.contains("DesktopApp::new("));
    assert!(!WINDOW.contains("Engines {"));
    let body = |head: &str| {
        let rest = WINDOW.split_once(head).unwrap().1;
        rest.split_once("\n}").unwrap().0
    };
    let command = body("async fn get_app_state(");
    assert!(command.contains("state_of(&here.0, locale)"));
    let answer = body("async fn state_of(");
    // `DesktopApp::get_app_state` leaves out the money and the services that ended.
    assert!(answer.contains("desktop.earnings.get_app_state()"));
    assert!(answer.contains("desktop.fleet.fill(&mut state)?"));
    assert!(answer.contains("desktop.fill_stalls(&mut state)?"));
    assert!(answer.contains("with_catalog(state, &locale)"));
    let answer = [command, answer, body("fn with_catalog(")].concat();
    assert!(answer.contains("state.guides ="));
    assert!(answer.contains("state.release_notice ="));
    assert!(answer.contains("state.services ="));
    assert!(answer.contains("state.not_offered ="));
    assert!(WINDOW.contains("opts.discontinued = shipped().discontinued();"));
}
