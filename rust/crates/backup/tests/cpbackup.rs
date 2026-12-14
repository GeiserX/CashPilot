use cashpilot_backup::{
    BackupError, MODE_PASSPHRASE, MODE_RECIPIENT, OpenCredential, RecipientPrivateKey, SealTarget,
    generate_recipient_keypair, open_bundle, read_header, seal, verify,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
struct Vectors {
    seed_label: String,
    label_p: String,
    payload_hex_chunks: Vec<String>,
    pass_bundle_hex_chunks: Vec<String>,
    recip_bundle_hex_chunks: Vec<String>,
}

fn decode_hex_chunks(chunks: &[String]) -> Vec<u8> {
    let hex: String = chunks.iter().map(String::as_str).collect();
    assert_eq!(hex.len() % 2, 0, "hex length must be even");
    hex.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn derive_label_hex(label: &str) -> String {
    let digest = Sha256::digest(label.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex[..32].to_owned()
}

fn derive_recipient_private_key(seed_label: &str) -> RecipientPrivateKey {
    let digest = Sha256::digest(seed_label.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    RecipientPrivateKey::from_hex(&hex).unwrap()
}

/// Matrix row 23: decrypt and verify real Python 3.x-sealed .cpbackup files
/// in both passphrase mode and X25519 recipient mode.
#[test]
fn matrix_row_23_opens_real_python_3x_cpbackup_fixtures() {
    let vectors: Vectors =
        serde_json::from_str(include_str!("fixtures/cpbackup_vectors.json")).unwrap();
    let expected_payload = decode_hex_chunks(&vectors.payload_hex_chunks);

    // Passphrase bundle from Python 3.x
    let pass_bundle = decode_hex_chunks(&vectors.pass_bundle_hex_chunks);
    let header = read_header(&pass_bundle).unwrap();
    assert_eq!(header.mode, MODE_PASSPHRASE);
    assert_eq!(
        header.metadata.get("service"),
        Some(&Value::String("mystnode".into()))
    );
    let opened = open_bundle(
        &pass_bundle,
        OpenCredential::Passphrase(&derive_label_hex(&vectors.label_p)),
    )
    .unwrap();
    assert_eq!(opened, expected_payload);
    assert_eq!(
        open_bundle(
            &pass_bundle,
            OpenCredential::Passphrase(&derive_label_hex("cpbackup-mismatch-v1"))
        ),
        Err(BackupError::DecryptFailed)
    );

    let verified = verify(
        &pass_bundle,
        &expected_payload,
        OpenCredential::Passphrase(&derive_label_hex(&vectors.label_p)),
    );
    assert!(verified.ok && verified.matches);

    // Recipient bundle from Python 3.x
    let recip_bundle = decode_hex_chunks(&vectors.recip_bundle_hex_chunks);
    let header = read_header(&recip_bundle).unwrap();
    assert_eq!(header.mode, MODE_RECIPIENT);
    let priv_key = derive_recipient_private_key(&vectors.seed_label);
    let opened = open_bundle(
        &recip_bundle,
        OpenCredential::RecipientPrivateKey(&priv_key),
    )
    .unwrap();
    assert_eq!(opened, expected_payload);
}

#[test]
fn roundtrips_passphrase_and_recipient_and_rejects_tampered_aad_and_low_order_keys() {
    let payload = b"wallet-seed-and-node-cert";
    let mut meta = Map::new();
    meta.insert("service".into(), Value::String("storj".into()));

    // Passphrase too short rejected
    assert_eq!(
        seal(payload, SealTarget::Passphrase("short"), meta.clone()),
        Err(BackupError::PassphraseTooShort)
    );

    // Passphrase roundtrip + AAD tamper detection
    let mut bundle = seal(
        payload,
        SealTarget::Passphrase(&derive_label_hex("cpbackup-roundtrip-v1")),
        meta.clone(),
    )
    .unwrap();
    assert_eq!(
        open_bundle(
            &bundle,
            OpenCredential::Passphrase(&derive_label_hex("cpbackup-roundtrip-v1"))
        )
        .unwrap(),
        payload
    );
    // Tamper with header byte (AAD) -> must fail authentication
    let idx = bundle
        .windows(5)
        .position(|w| w == b"storj")
        .expect("metadata in header");
    bundle[idx] = b'X';
    assert_eq!(
        open_bundle(
            &bundle,
            OpenCredential::Passphrase(&derive_label_hex("cpbackup-roundtrip-v1"))
        ),
        Err(BackupError::DecryptFailed)
    );

    // Recipient roundtrip + private key Debug redaction
    let (priv_key, pub_hex) = generate_recipient_keypair().unwrap();
    assert!(!format!("{priv_key:?}").contains(&priv_key.to_hex()));
    assert!(!format!("{priv_key}").contains(&priv_key.to_hex()));

    let recip_bundle = seal(payload, SealTarget::RecipientPublicKeyHex(&pub_hex), meta).unwrap();
    assert_eq!(
        open_bundle(
            &recip_bundle,
            OpenCredential::RecipientPrivateKey(&priv_key)
        )
        .unwrap(),
        payload
    );

    // All-zero low-order X25519 point must be rejected
    let zero_pub = "00".repeat(32);
    assert!(matches!(
        seal(
            payload,
            SealTarget::RecipientPublicKeyHex(&zero_pub),
            Map::new()
        ),
        Err(BackupError::InvalidKey(_))
    ));
}
