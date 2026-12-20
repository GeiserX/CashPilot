//! L28 against Go `cmd/provenancecheck/main_test.go` at `9aeb83bc`, on its fixtures:
//! the v2.3.0 release's real SHA256SUMS and the build provenance GitHub holds for it.

use std::path::{Path, PathBuf};

use base64::Engine;
use cashpilot_desktop_shell::provenance::run;

fn vector(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors")
        .join(name)
        .display()
        .to_string()
}

fn sums() -> String {
    vector("v2.3.0.SHA256SUMS")
}

fn prov() -> String {
    vector("v2.3.0.intoto.jsonl")
}

fn write(dir: &Path, name: &str, body: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    p.display().to_string()
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// Decode the fixture bundle, let `f` change it, and write it back as one line.
fn mutate(dir: &Path, f: impl FnOnce(&mut serde_json::Value, &mut serde_json::Value)) -> String {
    let text = std::fs::read_to_string(prov()).unwrap();
    let mut b: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
    let engine = base64::engine::general_purpose::STANDARD;
    let payload = engine
        .decode(b["dsseEnvelope"]["payload"].as_str().unwrap())
        .unwrap();
    let mut st: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    f(&mut b, &mut st);
    if b.get("dsseEnvelope").is_some() {
        b["dsseEnvelope"]["payload"] =
            serde_json::Value::String(engine.encode(serde_json::to_vec(&st).unwrap()));
    }
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    write(dir, &format!("m{n}.intoto.jsonl"), &format!("{b}\n"))
}

#[test]
fn the_released_provenance_passes() {
    let out = run(&args(&["-sums", &sums(), &prov()])).unwrap();
    assert!(out.contains("covers every file in"), "{out}");
    // Go's flag package also takes --sums and -sums=.
    run(&args(&["--sums", &sums(), &prov()])).unwrap();
    run(&args(&[&format!("-sums={}", sums()), &prov()])).unwrap();
}

#[test]
fn bad_arguments_and_checksums_fail() {
    let dir = tempfile::tempdir().unwrap();
    let missing: PathBuf = dir.path().join("SHA256SUMS");
    let cases: Vec<(&str, Vec<String>, &str)> = vec![
        ("no -sums", args(&[&prov()]), "usage"),
        ("no provenance file", args(&["-sums", &sums()]), "usage"),
        (
            "an unknown flag",
            args(&["-x", "-sums", &sums(), &prov()]),
            "usage",
        ),
        // Go's flag package takes one or two dashes only (main.go:182).
        (
            "three dashes",
            args(&["---sums", &sums(), &prov()]),
            "usage",
        ),
        (
            "three dashes with a value",
            args(&[&format!("---sums={}", sums()), &prov()]),
            "usage",
        ),
        (
            "SHA256SUMS missing",
            args(&["-sums", &missing.display().to_string(), &prov()]),
            "SHA256SUMS",
        ),
        (
            "SHA256SUMS malformed",
            args(&["-sums", &write(dir.path(), "bad", "abc file\n"), &prov()]),
            "is not",
        ),
        (
            "SHA256SUMS empty",
            args(&["-sums", &write(dir.path(), "empty", "\n"), &prov()]),
            "lists no files",
        ),
    ];
    for (name, a, want) in cases {
        let err = run(&a).unwrap_err();
        assert!(err.contains(want), "{name}: {err}");
    }
}

#[test]
fn provenance_that_would_not_prove_the_release_fails() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let sums_text = std::fs::read_to_string(sums()).unwrap();
    let extra = format!(
        "{sums_text}{}  CashPilot-Desktop-darwin-amd64.zip\n",
        "ab".repeat(32)
    );
    let cases: Vec<(&str, String, Option<String>, &str)> = vec![
        (
            "never written",
            d.join("missing.intoto.jsonl").display().to_string(),
            None,
            "does not exist: the release would ship without its provenance",
        ),
        ("empty", write(d, "empty.intoto.jsonl", "\n"), None, "empty"),
        (
            "a download the provenance does not name",
            prov(),
            Some(extra),
            "no provenance for CashPilot-Desktop-darwin-amd64.zip",
        ),
        (
            "a subject whose digest is not the file's",
            mutate(d, |_, st| {
                st["subject"][1]["digest"] = serde_json::json!({"sha256": "0".repeat(64)});
            }),
            None,
            "no provenance for CashPilot-Desktop-linux-amd64.tar.gz",
        ),
        (
            "unsigned",
            mutate(d, |b, _| {
                b["dsseEnvelope"]["signatures"] = serde_json::json!([])
            }),
            None,
            "not signed",
        ),
        (
            "a signature entry that is null",
            mutate(d, |b, _| {
                b["dsseEnvelope"]["signatures"] = serde_json::json!([null])
            }),
            None,
            "signature entry with no signature",
        ),
        (
            "a signature entry with an empty signature",
            mutate(d, |b, _| {
                b["dsseEnvelope"]["signatures"] = serde_json::json!([{"sig": "", "keyid": ""}])
            }),
            None,
            "signature entry with no signature",
        ),
        (
            "no verification material",
            mutate(d, |b, _| {
                b.as_object_mut().unwrap().remove("verificationMaterial");
            }),
            None,
            "no verification material",
        ),
        (
            "not a provenance statement",
            mutate(d, |_, st| {
                st["predicateType"] = serde_json::json!("https://spdx.dev/Document/v2.3")
            }),
            None,
            "want SLSA provenance",
        ),
        (
            "not a Sigstore bundle",
            write(
                d,
                "p2.intoto.jsonl",
                "{\"mediaType\":\"application/json\"}\n",
            ),
            None,
            "not a Sigstore bundle",
        ),
        (
            "no envelope",
            mutate(d, |b, _| {
                b.as_object_mut().unwrap().remove("dsseEnvelope");
            }),
            None,
            "no DSSE envelope",
        ),
        (
            "not in-toto",
            mutate(d, |b, _| {
                b["dsseEnvelope"]["payloadType"] = serde_json::json!("text/plain")
            }),
            None,
            "not an in-toto statement",
        ),
        (
            "an old statement type",
            mutate(d, |_, st| {
                st["_type"] = serde_json::json!("https://in-toto.io/Statement/v0.1")
            }),
            None,
            "statement type",
        ),
        (
            "a checksum file under the provenance name",
            write(d, "p3.intoto.jsonl", &sums_text),
            None,
            "not JSON",
        ),
    ];
    for (name, provenance, custom_sums, want) in cases {
        let sums_path = match custom_sums {
            Some(text) => write(d, "SUMS-custom", &text),
            None => sums(),
        };
        let err = run(&args(&["-sums", &sums_path, &provenance])).unwrap_err();
        assert!(err.contains(want), "{name}: {err}");
    }
}
