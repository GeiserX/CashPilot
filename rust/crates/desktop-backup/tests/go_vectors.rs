//! Go fixed vectors (CashPilot-Desktop 9aeb83bc), made by
//! `tests/fixtures/generate_go_vectors.sh`:
//!
//! - `go_vectors.json`: `statebackup.SplitArchives` (B03's pre-check, B14's split),
//!   `Judge` and `Fingerprint` (the B01-B03 card), and two Go-sealed bundles (B14).
//! - `go_cpbackup_vectors.json`: the `cpbackup` command's exit code and output (B14).
//!
//! The secrets are derived here at run time exactly as the generator derives them.

use std::collections::BTreeMap;
use std::path::Path;

use cashpilot_backup::{OpenCredential, RecipientPrivateKey};
use cashpilot_desktop_backup::cpbackup;
use cashpilot_desktop_backup::split::{MAX_ARCHIVE_ENTRIES, read_entries, split_archives};
use cashpilot_desktop_backup::status::{Confirmation, MountFact, fingerprint, judge};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn vectors() -> Value {
    serde_json::from_str(include_str!("fixtures/go_vectors.json")).unwrap()
}

fn b64(s: &str) -> Vec<u8> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes().filter(|c| *c != b'=') {
        let v = ALPHABET.iter().position(|a| *a == c).expect("base64") as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

fn passphrase() -> String {
    "b19h-vector-".repeat(2)
}

fn private_key_hex() -> String {
    Sha256::digest(b"b19h-recipient")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A ustar archive of `n` folder entries under `node/`, for the entry-cap cases the
/// fixture does not carry (their payloads are megabytes).
fn dirs_tar(n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..n {
        let mut b = [0u8; 512];
        let name = format!("node/{i}/");
        b[..name.len()].copy_from_slice(name.as_bytes());
        b[100..108].copy_from_slice(b"0000755\0");
        b[108..116].copy_from_slice(b"0000000\0");
        b[116..124].copy_from_slice(b"0000000\0");
        b[124..136].copy_from_slice(b"00000000000\0");
        b[136..148].copy_from_slice(b"00000000000\0");
        b[156] = b'5';
        b[257..265].copy_from_slice(b"ustar\x0000");
        b[148..156].copy_from_slice(b"        ");
        let sum: u32 = b.iter().map(|c| u32::from(*c)).sum();
        b[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend_from_slice(&b);
    }
    out.extend_from_slice(&[0u8; 1024]);
    out
}

#[test]
fn split_matches_go_split_archives() {
    let v = vectors();
    let cases = v["split"].as_array().unwrap();
    assert!(cases.len() >= 30, "the fixture lost its cases");
    let mut refused = 0;
    for c in cases {
        let name = c["name"].as_str().unwrap();
        let payload = match name {
            "entry cap" => dirs_tar(MAX_ARCHIVE_ENTRIES + 1),
            "entry cap control" => dirs_tar(MAX_ARCHIVE_ENTRIES),
            _ => b64(c["payload"].as_str().unwrap()),
        };
        let got = split_archives(&payload);
        match c.get("err").and_then(Value::as_str) {
            Some(want) => {
                refused += 1;
                assert_eq!(got.as_ref().err().map(String::as_str), Some(want), "{name}");
            }
            None => {
                let got = got.unwrap_or_else(|e| panic!("{name}: Go split it, Rust refused: {e}"));
                if name.starts_with("entry cap") {
                    // The Rust-built archive differs from Go's only in uid/gid names.
                    assert_eq!(got.len(), 1, "{name}");
                    assert_eq!(
                        read_entries(&got["node"]).unwrap().len(),
                        MAX_ARCHIVE_ENTRIES
                    );
                    continue;
                }
                // Go's `omitempty` drops the empty map an empty payload splits into.
                let none = serde_json::Map::new();
                let want = c["out"].as_object().unwrap_or(&none);
                assert_eq!(
                    got.keys().collect::<Vec<_>>(),
                    want.keys().collect::<Vec<_>>(),
                    "{name}: folders"
                );
                for (folder, entries) in want {
                    let have = read_entries(&got[folder]).unwrap();
                    let want = entries.as_array().unwrap();
                    assert_eq!(have.len(), want.len(), "{name}/{folder}: entry count");
                    for (h, w) in have.iter().zip(want) {
                        let ctx = format!("{name}/{folder}/{}", h.name);
                        assert_eq!(h.name, w["name"].as_str().unwrap(), "{ctx}");
                        assert_eq!(h.kind.to_string(), w["kind"].as_str().unwrap(), "{ctx}");
                        assert_eq!(h.mode, w["mode"].as_i64().unwrap(), "{ctx}: mode");
                        assert_eq!(h.uid, w["uid"].as_i64().unwrap(), "{ctx}: uid");
                        assert_eq!(h.gid, w["gid"].as_i64().unwrap(), "{ctx}: gid");
                        assert_eq!(h.mtime, w["mtime"].as_i64().unwrap(), "{ctx}: mtime");
                        assert_eq!(h.linkname, w["linkname"].as_str().unwrap(), "{ctx}");
                        assert_eq!(h.data, b64(w["data"].as_str().unwrap()), "{ctx}: data");
                    }
                }
            }
        }
    }
    // Control: the table holds both outcomes, so neither side can pass by default.
    assert!((20..cases.len()).contains(&refused), "refused {refused}");
}

#[test]
fn judge_matches_go_judge() {
    let v = vectors();
    for (i, j) in v["judge"].as_array().unwrap().iter().enumerate() {
        let found = j["found"].as_bool().unwrap().then(|| Confirmation {
            slug: String::new(),
            state_id: j["stateId"].as_str().unwrap().to_owned(),
            method: String::new(),
            confirmed_at: j["confirmedAt"].as_i64(),
        });
        let got = judge(
            found.as_ref(),
            j["live"].as_str().unwrap(),
            j["now"].as_i64().unwrap(),
        );
        assert_eq!(got, j["want"].as_str().unwrap(), "judge case {i}: {j}");
    }
}

#[test]
fn fingerprint_matches_go_fingerprint() {
    let v = vectors();
    for p in v["fingerprint"].as_array().unwrap() {
        let facts: BTreeMap<String, MountFact> = p["facts"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, f)| {
                (
                    k.clone(),
                    MountFact {
                        mounted: f["mounted"].as_bool().unwrap(),
                        kind: f["type"].as_str().unwrap().to_owned(),
                        name: f["name"].as_str().unwrap().to_owned(),
                        source: f["source"].as_str().unwrap().to_owned(),
                        created: f["created"].as_str().unwrap().to_owned(),
                    },
                )
            })
            .collect();
        assert_eq!(
            fingerprint(&facts, p["container"].as_str().unwrap()),
            p["want"].as_str().unwrap(),
            "{p}"
        );
    }
}

#[test]
fn go_sealed_bundles_open_and_split() {
    let v = vectors();
    let payload = b64(v["payload"].as_str().unwrap());
    let pass = b64(v["passphraseBundle"].as_str().unwrap());
    let opened =
        cashpilot_backup::open_bundle(&pass, OpenCredential::Passphrase(&passphrase())).unwrap();
    assert_eq!(opened, payload);
    let key = RecipientPrivateKey::from_hex(&private_key_hex()).unwrap();
    let recip = b64(v["recipientBundle"].as_str().unwrap());
    let opened =
        cashpilot_backup::open_bundle(&recip, OpenCredential::RecipientPrivateKey(&key)).unwrap();
    assert_eq!(opened, payload);
    let header = cashpilot_backup::read_header(&recip).unwrap();
    assert_eq!(header.metadata.unwrap()["worker"], "vector-box");
    // Control: a wrong passphrase fails, so the open above is not vacuous.
    let wrong = format!("{}x", passphrase());
    assert!(cashpilot_backup::open_bundle(&pass, OpenCredential::Passphrase(&wrong)).is_err());
    let names: Vec<_> = split_archives(&opened).unwrap().into_keys().collect();
    assert_eq!(names, ["identity", "mysterium-node"]);
}

/// Go and Rust word an OS error differently (`open X: file exists` against
/// `File exists (os error 17)`); these runs compare everything around it.
const OS_TEXT: &[&str] = &["missing file", "again into the same folder"];

#[test]
fn cpbackup_matches_the_go_command() {
    let v = vectors();
    let runs: Value =
        serde_json::from_str(include_str!("fixtures/go_cpbackup_vectors.json")).unwrap();
    let bundles = tempfile::tempdir().unwrap();
    let outs = tempfile::tempdir().unwrap();
    // The paths as given, not canonicalized: the command only echoes what it is
    // given, and a Windows `\\?\` path refuses the `/` the vectors use.
    let bundles_dir = bundles.path().to_path_buf();
    let outs_dir = outs.path().to_path_buf();
    let write = |name: &str, data: &[u8]| std::fs::write(bundles_dir.join(name), data).unwrap();
    write(
        "pass.cpbackup",
        &b64(v["passphraseBundle"].as_str().unwrap()),
    );
    write(
        "recip.cpbackup",
        &b64(v["recipientBundle"].as_str().unwrap()),
    );
    write("junk.cpbackup", b"not a backup");
    let v9 = br#"{"magic":"CASHPILOT-BACKUP","version":9}"#;
    let mut v9_file = vec![0, 0, 0, v9.len() as u8];
    v9_file.extend_from_slice(v9);
    write("v9.cpbackup", &v9_file);

    let swap = |s: &str| {
        let s = s
            .replace("BUNDLES", &bundles_dir.to_string_lossy())
            .replace("OUT", &outs_dir.to_string_lossy());
        if cfg!(windows) {
            s.replace('/', "\\")
        } else {
            s
        }
    };
    let back = |s: &str| {
        s.replace(&*bundles_dir.to_string_lossy(), "BUNDLES")
            .replace(&*outs_dir.to_string_lossy(), "OUT")
            .replace('\\', "/")
    };
    for run in runs["runs"].as_array().unwrap() {
        let name = run["name"].as_str().unwrap();
        let args: Vec<String> = run["args"]
            .as_array()
            .map(|a| a.iter().map(|x| swap(x.as_str().unwrap())).collect())
            .unwrap_or_default();
        let secret = derive_secret(name, run["secret"].as_str().unwrap());
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = cpbackup::run(
            &args,
            &mut stdout,
            &mut stderr,
            &mut |_| Ok(secret.clone()),
            &mut cpbackup::create_archive,
        );
        let (stdout, stderr) = (
            back(&String::from_utf8(stdout).unwrap()),
            back(&String::from_utf8(stderr).unwrap()),
        );
        assert_eq!(
            i64::from(code),
            run["code"].as_i64().unwrap(),
            "{name}: code, stderr {stderr}"
        );
        assert_eq!(stdout, run["stdout"].as_str().unwrap(), "{name}: stdout");
        let want = run["stderr"].as_str().unwrap();
        if OS_TEXT.contains(&name) {
            let cut = want.rfind("open ").expect("Go names the failed open");
            assert!(
                stderr.starts_with(&want[..cut]),
                "{name}: {stderr:?} vs {want:?}"
            );
            let tail = &want[want.rfind(')').map_or(want.len(), |i| i + 1)..];
            assert!(stderr.ends_with(tail), "{name}: {stderr:?} vs {want:?}");
        } else {
            assert_eq!(stderr, want, "{name}: stderr");
        }
    }
    let mut files = Vec::new();
    collect(&outs_dir, &outs_dir, &mut files);
    files.sort();
    let want: Vec<String> = runs["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(files, want, "the archives left behind");
}

/// M4: when the new archive's access rules cannot be confirmed private, the command says
/// so in Go's words (`main.go` `errArchivePermissions`), writes no plaintext and leaves no
/// archive behind.
#[test]
fn an_unverifiable_private_archive_refuses_in_go_words() {
    let v = vectors();
    let bundles = tempfile::tempdir().unwrap();
    let outs = tempfile::tempdir().unwrap();
    let bundle = bundles.path().join("pass.cpbackup");
    std::fs::write(&bundle, b64(v["passphraseBundle"].as_str().unwrap())).unwrap();
    let out = outs.path().join("p");
    let args: Vec<String> = vec![
        "decrypt".into(),
        bundle.to_string_lossy().into_owned(),
        "--out".into(),
        out.to_string_lossy().into_owned(),
    ];
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut calls = 0;
    let code = cpbackup::run(
        &args,
        &mut stdout,
        &mut stderr,
        &mut |_| Ok(passphrase()),
        &mut |path: &Path| -> std::io::Result<std::fs::File> {
            calls += 1;
            Err(std::io::Error::other(cpbackup::ArchivePermissionsError(
                format!(
                    "secure create {}: could not verify private archive permissions\nexpected one private access rule",
                    path.display()
                ),
            )))
        },
    );
    let stderr = String::from_utf8(stderr).unwrap();
    assert_eq!(code, 1, "{stderr}");
    assert_eq!(calls, 1, "stops at the first archive");
    assert!(stdout.is_empty());
    let path = out.join("identity.tar");
    assert_eq!(
        stderr,
        format!(
            "error: secure create {}: could not verify private archive permissions\nexpected one private access rule. Choose an --out folder on a drive that supports Windows permissions.\n",
            path.display()
        )
    );
    assert!(!path.exists());
}

/// The secret each run typed. The fixture records "DERIVED" for anything longer than
/// a few characters, so no working secret sits in the repo.
fn derive_secret(run: &str, recorded: &str) -> String {
    match run {
        "passphrase" | "again into the same folder" | "out first" => passphrase(),
        "wrong passphrase" => format!("{}x", passphrase()),
        "recipient" => format!("  {}\t", private_key_hex()),
        "key too short" => private_key_hex()[..62].to_owned(),
        "wrong key" => "11".repeat(32),
        _ => {
            assert_ne!(recorded, "DERIVED", "{run}: no derivation for this secret");
            recorded.to_owned()
        }
    }
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            collect(root, &p, out);
        } else {
            out.push(
                p.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
}
