//! docs/configuration.md names each setting that the server and the worker read, and says which
//! source of a key wins.
use cashpilot_config::schema::{Kind, Role, keys, lookup, platform};
use cashpilot_tools_docs::{flat, re, read};
use std::collections::BTreeSet;

const PAGE: &str = "docs/configuration.md";
/// The server and the worker check this one and then do nothing with it.
const WITHOUT_EFFECT: &str = "CASHPILOT_LOG";

fn named(text: &str) -> BTreeSet<String> {
    let mut names: BTreeSet<_> = re(r"CASHPILOT_[A-Z0-9_]+")
        .find_iter(text)
        .map(|name| name.as_str().to_owned())
        .collect();
    // One row stands for the address of each chain.
    if text.contains("| `CASHPILOT_ONCHAIN_URL_<CHAIN>` |") {
        names.remove("CASHPILOT_ONCHAIN_URL_");
        let chains = keys().iter().map(|key| key.name);
        let chains = chains.filter(|name| name.starts_with("CASHPILOT_ONCHAIN_URL_"));
        names.extend(chains.map(str::to_owned));
    }
    names
}

/// The settings for an owner that the page does not name.
fn missing(text: &str) -> Vec<&'static str> {
    let named = named(text);
    keys()
        .iter()
        .filter(|key| key.current() && key.kind != Kind::Hidden)
        .filter(|key| {
            matches!(
                key.role,
                Role::Server | Role::Worker | Role::Both | Role::Compose
            )
        })
        .filter(|key| key.platforms & platform::STANDARD != 0)
        .map(|key| key.name)
        .filter(|name| name.starts_with("CASHPILOT_") && !named.contains(*name))
        .collect()
}

/// What the page names although nothing reads it.
fn unknown(text: &str) -> Vec<String> {
    named(text)
        .into_iter()
        .filter(|name| lookup(name).is_none())
        .collect()
}

#[test]
fn the_page_names_each_setting_and_no_other() {
    let page = read(PAGE);
    assert!(named(&page).len() >= 60);
    assert_eq!(missing(&page), [WITHOUT_EFFECT]);
    assert_eq!(unknown(&page), [""; 0]);

    let gone = page.replace("CASHPILOT_PIDS_LIMIT", "the limit");
    assert!(missing(&gone).contains(&"CASHPILOT_PIDS_LIMIT"));
    let chains = page.replace("CASHPILOT_ONCHAIN_URL_<CHAIN>", "the chains");
    assert!(missing(&chains).contains(&"CASHPILOT_ONCHAIN_URL_KASPA"));
    let old = format!("{page}\n| `CASHPILOT_LOG_LEVEL` | `info` |\n");
    assert_eq!(unknown(&old), ["CASHPILOT_LOG_LEVEL"]);
}

/// The server proves the two orders in its own tests: `key_resolution_precedence_matches_3x` and
/// `the_session_key_of_the_environment_wins`.
#[test]
fn the_page_says_which_key_wins() {
    let page = flat(&read(PAGE));
    for said in [
        "not uniform",
        "`CASHPILOT_ENCRYPTION_KEY_FILE` beats `/data/.fernet_key`, which beats `CASHPILOT_ENCRYPTION_KEY`",
        "`CASHPILOT_SECRET_KEY` takes precedence and the file is only a fallback",
        "**Env wins**, then `/data/.secret_key`",
        "**File wins.**",
    ] {
        assert!(page.contains(said), "{said}");
    }
}

/// An owner who sets CASHPILOT_PORT alone gets a worker that the server cannot reach.
#[test]
fn the_page_says_that_the_port_is_announced_only() {
    let page = read(PAGE);
    assert!(page.contains("`CASHPILOT_PORT` does not change the port the worker listens on"));
    assert!(page.contains("The listen port is fixed at `8081`"));
    let worker = read("rust/apps/worker/src/lib.rs");
    assert!(worker.contains("pub const DEFAULT_WORKER_PORT: u16 = 8081;"));
    let start = read("rust/apps/worker/src/main.rs");
    assert!(start.contains("let mut port = cashpilot_worker::DEFAULT_WORKER_PORT;"));
    assert!(!start.contains("CASHPILOT_PORT"));
}
