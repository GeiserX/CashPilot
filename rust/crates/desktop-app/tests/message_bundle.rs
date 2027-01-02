//! The Desktop app and Windows installer ship the same translations.
#[path = "../message_bundle.rs"]
mod message_bundle;

use cashpilot_desktop_app::i18n::table;
use cashpilot_desktop_runtime::keychain::ACCOUNT_SECUREVM_PASSWORDS;
use cashpilot_i18n::{LANGUAGES, source_hash};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

fn app() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn compiled_messages_match_the_sources() {
    let generated = message_bundle::generate(app()).unwrap();
    let embedded = include_bytes!(concat!(env!("OUT_DIR"), "/desktop_messages.json"));
    assert!(
        embedded.as_slice() == generated,
        "embedded messages drifted"
    );
    assert_eq!(table().len(), 20);
}

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("crates/desktop-app");
    fs::create_dir_all(&root).unwrap();
    let [screens, hashes, native] = message_bundle::INPUTS.map(|p| root.join(p));
    for dir in [&screens, &hashes, &native] {
        fs::create_dir_all(dir).unwrap();
    }
    for (code, _) in LANGUAGES {
        let file = format!("{code}.json");
        fs::write(screens.join(&file), r#"{"z":"old","a":"keep"}"#).unwrap();
        fs::write(native.join(&file), r#"{"b":"native"}"#).unwrap();
        if code != "en" {
            fs::write(
                hashes.join(file),
                format!(r#"{{"z":"{}"}}"#, source_hash("old")),
            )
            .unwrap();
        }
    }
    (temp, root)
}

#[test]
fn changing_english_drops_only_stale_translations() {
    let (_temp, root) = fixture();
    let before = String::from_utf8(message_bundle::generate(&root).unwrap()).unwrap();
    assert!(before.starts_with(r#"{"en":{"a":"keep","b":"native","z":"old"},"es":"#));
    let screens = root.join(message_bundle::INPUTS[0]);
    fs::write(screens.join("en.json"), r#"{"z":"changed","a":"keep"}"#).unwrap();
    let after: serde_json::Value =
        serde_json::from_slice(&message_bundle::generate(&root).unwrap()).unwrap();
    assert_eq!(after["en"]["z"], "changed");
    for (code, _) in &LANGUAGES[1..] {
        assert!(after[*code].get("z").is_none(), "{code}");
        assert_eq!(after[*code]["a"], "keep");
        assert_eq!(after[*code]["b"], "native");
    }
}

#[test]
fn duplicates_and_non_text_values_stop_generation() {
    let (_temp, root) = fixture();
    let [screens, hashes, native] = message_bundle::INPUTS.map(|p| root.join(p));
    for (path, bad, why) in [
        (screens.join("en.json"), r#"{"x":7}"#, "not a text: x"),
        (screens.join("ko.json"), r#"{"x":7}"#, "not a text: x"),
        (native.join("es.json"), r#"{"x":null}"#, "not a text: x"),
        (
            screens.join("en.json"),
            r#"{"x":"1","x":"2"}"#,
            "duplicate key: x",
        ),
        (
            native.join("de.json"),
            r#"{"x":"1","x":"2"}"#,
            "duplicate key: x",
        ),
        (
            hashes.join("ko.json"),
            r#"{"x":"1","x":"2"}"#,
            "duplicate key: x",
        ),
        (
            native.join("ko.json"),
            r#"{"a":"collision"}"#,
            "duplicate key in screen and native messages: a",
        ),
    ] {
        let original = fs::read(&path).unwrap();
        fs::write(&path, bad).unwrap();
        let error =
            message_bundle::generate(&root).expect_err("invalid messages must stop the build");
        assert!(error.contains(why), "{error}");
        fs::write(path, original).unwrap();
    }
}

fn scan(dir: &Path, pattern: &Regex, asked: &mut BTreeMap<String, PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            if entry.file_name() != "tests" {
                scan(&path, pattern, asked)
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            for cap in pattern.captures_iter(&fs::read_to_string(&path).unwrap()) {
                let suffix = if &cap[2] == "{" { "*" } else { "" };
                asked.insert(format!("{}{suffix}", &cap[1]), path.clone());
            }
        }
    }
}

#[test]
fn every_requested_key_or_dynamic_prefix_exists_in_english() {
    let mut asked = BTreeMap::new();
    let pattern = Regex::new(r#""(go\.[A-Za-z0-9_.-]+)(["{])"#).unwrap();
    for dir in ["..", "../../apps/desktop/src"] {
        scan(&app().join(dir), &pattern, &mut asked);
    }
    assert!(asked.len() > 300);
    let english = &table()["en"];
    for (key, path) in asked {
        let exists = match key.strip_suffix('*') {
            Some(prefix) => english.keys().any(|k| k.starts_with(prefix)),
            None => english.contains_key(&key),
        };
        assert!(exists, "missing {key} in {}", path.display());
    }
}

#[test]
fn every_credential_cleanup_message_names_the_passwords_to_keep() {
    for (code, messages) in table() {
        let mut found = false;
        for (key, message) in messages {
            if message.contains("CashPilot Desktop:") {
                found = true;
                assert!(
                    message.contains(ACCOUNT_SECUREVM_PASSWORDS),
                    "{code}: {key}"
                );
            }
        }
        assert!(found, "no credential cleanup text for {code}");
    }
}

#[test]
fn windows_setup_warnings_are_translated_in_all_twenty_languages() {
    for key in [
        "installer.stillRunning",
        "installer.stillRunningUninstall",
        "installer.fileBlocked",
    ] {
        let messages: BTreeSet<_> = table().values().map(|m| &m[key]).collect();
        assert_eq!(messages.len(), 20, "{key}");
        let marker = if key == "installer.fileBlocked" {
            "{dir}"
        } else {
            "CashPilot Club"
        };
        assert!(messages.iter().all(|s| s.contains(marker)), "{key}");
    }
}

// Three messages name an existing Windows rule, credential prefix or directory.
// Only that exact mention may use the previous name.
#[test]
fn product_name_exceptions_only_apply_once_to_the_named_windows_items() {
    let firewall: BTreeMap<&str, &str> =
        serde_json::from_str(include_str!("firewall_rule_names.json")).unwrap();
    // People read "CashPilot Club"; the older texts still say "CashPilotClub".
    let name = Regex::new(r"(^|[^A-Za-z])Cash ?Pilot").unwrap();
    let says_old_name = |text: &str| {
        name.find_iter(text).any(|found| {
            let rest = &text[found.end()..];
            !rest.starts_with("Club") && !rest.starts_with(" Club")
        })
    };
    assert!(!says_old_name(
        "CashPilot Club is closing. Open CashPilotClub."
    ));
    assert!(says_old_name("CashPilot is closing") && says_old_name("the CashPilot Desktop data"));
    for (code, messages) in table() {
        let exceptions = BTreeMap::from([
            ("go.app.firewall.cleanupPending", firewall[code.as_str()]),
            (
                "installer.options.deleteDataHelp",
                r#""CashPilot Desktop:""#,
            ),
            ("go.winvm.engine.failed", r"C:\ProgramData\CashPilot"),
        ]);
        for (key, message) in messages {
            let remaining = if let Some(phrase) = exceptions.get(key.as_str()) {
                assert!(message.contains(*phrase), "{code}: {key}");
                message.replacen(*phrase, "", 1)
            } else {
                message.clone()
            };
            assert!(!says_old_name(&remaining), "{code}: {key}");
        }
    }
}
