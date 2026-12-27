//! Every lock file that the Desktop names in its code is left out of the copy of the app folder.

use cashpilot_desktop_runtime::final_backup::LOCK_FILES;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Lock files that a copy of the app folder never meets.
const ELSEWHERE: [&str; 9] = [
    // In the folder of the system for this account.
    "com.cashpilot.desktop.keychain.lock",
    "keychain.lock",
    ".{DEFAULT_LABEL}.registration.lock",
    ".{LINUX_UNIT_NAME}.registration.lock",
    "helper-registration.lock",
    // In the identity folder of a node.
    ".cashpilot.lock",
    // In `.takeover.run`, which is left out as a whole.
    "3x-processes.lock",
    // The path of `pairing.json`, with the end added.
    "{}.lock",
    // An end only.
    ".lock",
];

/// The names of lock files in the program text of one file, without its tests.
fn named(text: &str) -> Vec<String> {
    // Git writes CRLF on Windows.
    let text = text.replace('\r', "");
    let text = text
        .split("\n#[cfg(test)]\nmod ")
        .next()
        .unwrap_or_default();
    let lines = text.lines().filter(|l| !l.trim_start().starts_with("//"));
    let ends = lines.flat_map(|l| l.match_indices(".lock\"").map(move |(at, _)| &l[..at]));
    ends.map(|before| {
        let name = before.rsplit(['"', '/', ' ']).next().unwrap_or_default();
        let name = name
            .replace("{PAIRING_FILE}", "pairing.json")
            .replace("{CLIENT_ID_FILE}", ".client_id")
            .replace("{FIREWALL_PROMPT_FILE}", "server-commands-firewall.json");
        format!("{name}.lock")
    })
    .collect()
}

#[test]
fn a_lock_file_of_the_tests_is_not_meant_on_any_system() {
    let text =
        "const A: &str = \"a.lock\";\n// \"b.lock\"\n\n#[cfg(test)]\nmod tests {\n    \"c.lock\"";
    assert_eq!(named(text), ["a.lock"]);
    assert_eq!(named(&text.replace('\n', "\r\n")), ["a.lock"]);
}

fn sources(dir: &Path, found: &mut BTreeSet<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|e| e == "rs") {
            found.extend(named(&fs::read_to_string(&path).unwrap()));
        }
    }
}

#[test]
fn the_copy_of_the_app_folder_knows_every_lock_file() {
    let rust = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = BTreeSet::new();
    sources(&rust.join("apps/desktop/src"), &mut found);
    for entry in fs::read_dir(rust.join("crates")).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        if name.starts_with("desktop-") || ["docker-engine", "store-desktop"].contains(&&*name) {
            sources(&entry.path().join("src"), &mut found);
        }
    }
    let known = LOCK_FILES.map(|path| path.rsplit('/').next().unwrap());
    let known: BTreeSet<&str> = known.into_iter().chain(ELSEWHERE).collect();
    assert!(found.len() > 12, "the search finds too little: {found:?}");
    found.retain(|name| !known.contains(&**name));
    assert!(found.is_empty(), "add them to LOCK_FILES: {found:?}");
}
