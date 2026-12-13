//! The files generated from the schema must match their committed copies.
//! `CPTEST_BLESS=1 cargo test -p cashpilot-config --test generated` rewrites them.
use cashpilot_config::generate;
use std::{collections::BTreeSet, fs, path::PathBuf};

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
