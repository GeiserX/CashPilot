//! The files generated from the schema must match their committed copies.
//! `CPTEST_BLESS=1 cargo test -p cashpilot-config --test generated` rewrites them.
use cashpilot_config::{generate, schema};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
};

fn folder() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/config")
}

#[test]
fn generated_files_match_the_schema() {
    let bless = std::env::var_os("CPTEST_BLESS").is_some_and(|v| v == "1");
    let mut drift = Vec::new();
    for (name, content) in generate::files() {
        let path = folder().join(name);
        if bless {
            fs::write(&path, &content).unwrap();
            continue;
        }
        // A Windows checkout may turn LF into CRLF.
        let committed = fs::read_to_string(&path)
            .map(|text| text.replace("\r\n", "\n"))
            .unwrap_or_default();
        if committed != content {
            drift.push(name);
        }
    }
    assert!(
        drift.is_empty(),
        "{drift:?} drifted from rust/crates/config/src/schema.rs; run `CPTEST_BLESS=1 cargo test -p cashpilot-config --test generated` and commit the result"
    );
    let expected: BTreeSet<_> = generate::files()
        .into_iter()
        .map(|(name, _)| name.to_owned())
        .chain(["README.md".to_owned()])
        .collect();
    let present: BTreeSet<_> = fs::read_dir(folder())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(
        present, expected,
        "a stale or unknown file in rust/packaging/config"
    );
}

// An empty value turns these keys off, so no generated file may hand one an
// empty value: Unraid passes `-e KEY=""` for an empty field.
#[test]
fn no_generated_file_turns_an_empty_off_key_off() {
    let keys: Vec<_> = schema::keys().iter().filter(|k| k.empty_off).collect();
    assert_eq!(keys.len(), 7);
    let mut bad = Vec::new();
    for (file, content) in generate::files() {
        for key in &keys {
            let name = key.name;
            for line in content.lines() {
                let line = line.trim();
                let empty = line.contains(&format!("Target=\"{name}\" Default=\"\""))
                    || [
                        format!("# {name}="),
                        format!("{name}="),
                        format!("- {name}="),
                    ]
                    .contains(&line.to_owned())
                    || line.contains(&format!("{name}=${{{name}:-}}"));
                if empty {
                    bad.push(format!("{file}: {line}"));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

// The env examples name every exception to "an empty value means unset".
#[test]
fn the_env_examples_name_the_empty_value_exceptions() {
    for (file, content) in generate::files() {
        if !file.ends_with(".env.example") {
            continue;
        }
        let header: String = content
            .lines()
            .take_while(|l| l.starts_with('#'))
            .collect::<Vec<_>>()
            .join(" ");
        for name in [
            "CASHPILOT_UPGRADE_MODE",
            "CASHPILOT_ACTIVITY_ASN_URL",
            "CASHPILOT_ONCHAIN_URL_<CHAIN>",
        ] {
            assert!(header.contains(name), "{file}: {header}");
        }
    }
}

// The reference must say what each key really takes and does.
#[test]
fn the_reference_matches_the_readers() {
    let docs = generate::docs();
    let row = |name: &str| {
        docs.lines()
            .find(|l| l.starts_with(&format!("| `{name}` |")))
            .unwrap_or_else(|| panic!("{name}"))
            .to_owned()
    };
    assert!(
        row("CASHPILOT_IP_REPUTATION_URL").contains("| an https URL |"),
        "{}",
        row("CASHPILOT_IP_REPUTATION_URL")
    );
    for proxy in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        assert!(
            row(proxy).contains("| an http, https, socks5 or socks5h URL |"),
            "{}",
            row(proxy)
        );
    }
    let secrets = docs
        .lines()
        .find(|l| l.starts_with("| Every other secret |"))
        .unwrap();
    assert!(
        secrets.contains("built-in default") && secrets.contains("CASHPILOT_ONCHAIN_URL_<CHAIN>"),
        "{secrets}"
    );
    // A fallback reads as a value: "warns and uses auto", never "uses no lookups".
    for line in docs.lines() {
        for bad in ["warns and uses no ", "warns and uses not "] {
            assert!(!line.contains(bad), "{line}");
        }
    }
}

// An owner who reads that the fence lets these addresses through lists one to allow it, and the
// fence drops it.
#[test]
fn the_fence_exits_are_described_as_dropped() {
    let doc = schema::lookup("CASHPILOT_FENCE_EXITS").unwrap().doc;
    assert!(doc.contains("The fence drops"), "{doc}");
    assert!(!doc.contains("reach"), "{doc}");
}

/// The name and description of each setting in an Unraid template, by variable.
fn unraid_texts(xml: &str) -> BTreeMap<String, (String, String)> {
    let value = |line: &str, attribute: &str| {
        let (_, rest) = line.split_once(&format!(" {attribute}=\"")).unwrap();
        rest.split_once('"').unwrap().0.to_owned()
    };
    xml.lines()
        .filter(|line| line.trim_start().starts_with("<Config ") && line.contains(" Target=\""))
        .map(|line| {
            let texts = (value(line, "Name"), value(line, "Description"));
            (value(line, "Target"), texts)
        })
        .collect()
}

/// The settings a published template describes in other words than the schema does.
fn stale_texts(published: &str, generated: &str) -> Vec<String> {
    let generated = unraid_texts(generated);
    unraid_texts(published)
        .into_iter()
        .filter(|(name, texts)| generated.get(name).is_some_and(|new| new != texts))
        .map(|(name, _)| name)
        .collect()
}

// Unraid shows `unraid/*.xml`, a copy that a person edits. It must not keep a text that the schema
// has corrected.
#[test]
fn the_published_unraid_templates_carry_the_generated_texts() {
    let files: BTreeMap<_, _> = generate::files().into_iter().collect();
    for (published, generated) in [
        ("cashpilot.xml", "unraid-ui.xml"),
        ("cashpilot-worker.xml", "unraid-worker.xml"),
        ("cashpilot-socket-proxy.xml", "unraid-socket-proxy.xml"),
    ] {
        let path = folder().join("../../../unraid").join(published);
        let published = fs::read_to_string(path).unwrap();
        let generated = &files[generated];
        assert_eq!(stale_texts(&published, generated), Vec::<String>::new());

        let (name, (_, text)) = unraid_texts(generated).pop_first().unwrap();
        assert!(published.contains(&text), "{name} is not in the template");
        let old = published.replace(&text, "An old text.");
        assert_eq!(stale_texts(&old, generated), [name]);
    }
}

// CR 4909564483: a worker never writes a fleet key, and an enrolling worker
// with no key set uses none, so its example must not promise a generated key.
#[test]
fn the_worker_example_tells_the_worker_key_order() {
    let files = generate::files();
    let worker = &files
        .iter()
        .find(|(n, _)| *n == "worker.env.example")
        .unwrap()
        .1;
    let block: Vec<_> = worker
        .split("\n\n")
        .filter(|b| b.contains("# CASHPILOT_API_KEY="))
        .collect();
    assert_eq!(block.len(), 1);
    let block = block[0];
    assert!(
        !block.contains("generated") && !block.contains("new key"),
        "{block}"
    );
    assert!(
        block.contains("<fleet>/.fleet_key") && block.contains("CASHPILOT_ENROLL_TOKEN"),
        "{block}"
    );
    let ui = &files
        .iter()
        .find(|(n, _)| *n == "ui.env.example")
        .unwrap()
        .1;
    assert!(
        ui.contains("then a new key written there"),
        "the server still generates one"
    );
}
