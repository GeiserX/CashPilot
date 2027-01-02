use data_encoding::BASE32_NOPAD;
use ring::{
    rand::SystemRandom,
    signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey},
};
use std::{
    fs,
    process::{Command, Output},
};

fn issue() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cashpilot-tools-release"));
    c.arg("issue-supporter-key")
        .env_remove("CPC_SUPPORTER_SIGNING_KEY");
    c
}

fn check(out: Output, key: &Ed25519KeyPair) -> String {
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).unwrap();
    let body = text.trim().strip_prefix("CPC1-").unwrap();
    let groups: Vec<_> = body.split('-').collect();
    assert!(groups[..groups.len() - 1].iter().all(|s| s.len() == 8));
    let bytes = BASE32_NOPAD.decode(groups.concat().as_bytes()).unwrap();
    let (payload, signature) = bytes.split_at(bytes.len() - 64);
    UnparsedPublicKey::new(&ED25519, key.public_key())
        .verify(payload, signature)
        .unwrap();
    String::from_utf8(payload.to_owned()).unwrap()
}

#[test]
fn file_and_environment_issue_verifiable_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let key_file = tmp.path().join("test.pem");
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let pem = pem::encode(&pem::Pem::new("PRIVATE KEY", pkcs8.as_ref()));
    fs::write(&key_file, &pem).unwrap();
    let out = issue()
        .arg("--key-file")
        .arg(key_file)
        .args([
            "--kid",
            "t1",
            "--name",
            "  Zoë\t Smith ",
            "--date",
            "2026-12-09",
        ])
        .output()
        .unwrap();
    assert_eq!(
        check(out, &key),
        r#"{"v":1,"kid":"t1","iat":"2026-12-09","name":"Zoë Smith"}"#
    );
    let out = issue()
        .env("CPC_SUPPORTER_SIGNING_KEY", pem)
        .output()
        .unwrap();
    let raw = check(out, &key);
    let doc: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(doc["kid"], "k1");
    assert!(doc.get("name").is_none());
    assert!(
        doc["iat"]
            .as_str()
            .unwrap()
            .parse::<chrono::NaiveDate>()
            .is_ok()
    );
}

#[test]
fn bad_input_never_emits_a_key() {
    assert_eq!(issue().output().unwrap().status.code(), Some(2));
    for args in [
        &["--name", "Ada\u{202e}Bob"][..],
        &["--name", "\x1b"],
        &["--name", &"x".repeat(65)],
        &["--date", "2026-02-29"],
    ] {
        let out = issue()
            .env("CPC_SUPPORTER_SIGNING_KEY", "invalid-input")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
    }
    let out = issue()
        .env("CPC_SUPPORTER_SIGNING_KEY", "invalid-input")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("invalid-input"));
    assert!(out.stdout.is_empty());
    assert!(!include_str!("../src/issuer.rs").contains("PRIVATE KEY-----"));
}
