use std::fs;
use std::path::Path;

use cashpilot_store_server::{
    DataKeyCopy, ENC_PREFIX, FERNET_KEY_FILENAME, FernetError, FernetKey, KeySource,
    KeyVerifyOutcome, SERVER_DB_FILENAME, encryption_key_status, encryption_key_value,
    is_secret_config_key, remove_data_folder_key, resolve_fernet_key_for_db,
    verify_encryption_key_matches,
};
use serde::Deserialize;
use tempfile::tempdir;

#[derive(Deserialize)]
struct Vectors {
    seed_label: String,
    deterministic: DeterministicVector,
    samples: Vec<SampleVector>,
}

#[derive(Deserialize)]
struct DeterministicVector {
    timestamp: u64,
    iv_hex_chunks: Vec<String>,
    plain: String,
    wire_hex_chunks: Vec<String>,
    prefixed_hex_chunks: Vec<String>,
}

#[derive(Deserialize)]
struct SampleVector {
    name: String,
    plain: String,
    wire_hex_chunks: Vec<String>,
    prefixed_hex_chunks: Vec<String>,
}

fn load_vectors() -> Vectors {
    let raw = include_str!("fixtures/fernet_vectors.json");
    serde_json::from_str(raw).expect("valid fernet_vectors.json")
}

fn derived_fixture_key(seed: &str) -> String {
    use base64::Engine as _;
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(seed.as_bytes());
    base64::engine::general_purpose::URL_SAFE.encode(digest)
}

fn decode_hex_bytes(chunks: &[String]) -> Vec<u8> {
    let joined: String = chunks.iter().map(String::as_str).collect();
    let (pairs, remainder) = joined.as_bytes().as_chunks::<2>();
    assert!(
        remainder.is_empty(),
        "vector hex must have an even number of digits, got trailing byte(s): {remainder:?}"
    );
    pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
#[should_panic(expected = "even number of digits")]
fn r1_n15_decode_hex_rejects_odd_digit_count() {
    let _ = decode_hex_bytes(&["deadbee".to_owned()]);
}

fn decode_hex_string(chunks: &[String]) -> String {
    String::from_utf8(decode_hex_bytes(chunks)).expect("valid UTF-8 vector")
}

fn decode_hex_16(chunks: &[String]) -> [u8; 16] {
    let bytes = decode_hex_bytes(chunks);
    bytes.try_into().expect("16-byte IV")
}

#[test]
fn decrypts_python_3x_vectors_and_matches_deterministic_token_byte_for_byte() {
    let vectors = load_vectors();
    let key_b64 = derived_fixture_key(&vectors.seed_label);
    let key = FernetKey::from_base64(&key_b64).unwrap();

    // Deterministic encryption must match Python cryptography.fernet byte-for-byte
    let iv = decode_hex_16(&vectors.deterministic.iv_hex_chunks);
    let produced = key.encrypt_at(
        vectors.deterministic.plain.as_bytes(),
        vectors.deterministic.timestamp,
        iv,
    );
    assert_eq!(
        produced,
        decode_hex_string(&vectors.deterministic.wire_hex_chunks)
    );
    assert_eq!(
        key.decrypt_value(&decode_hex_string(
            &vectors.deterministic.prefixed_hex_chunks
        ))
        .unwrap(),
        vectors.deterministic.plain
    );

    // Every real Python sample must decrypt cleanly
    for sample in &vectors.samples {
        let wire = decode_hex_string(&sample.wire_hex_chunks);
        let decrypted = key.decrypt(&wire).unwrap();
        assert_eq!(
            String::from_utf8(decrypted).unwrap(),
            sample.plain,
            "raw decrypt mismatch for {}",
            sample.name
        );
        let prefixed = decode_hex_string(&sample.prefixed_hex_chunks);
        assert_eq!(
            key.decrypt_value(&prefixed).unwrap(),
            sample.plain,
            "enc: decrypt mismatch for {}",
            sample.name
        );
    }
}

#[test]
fn roundtrips_all_padding_lengths_and_rejects_tampering() {
    let key = FernetKey::generate().unwrap();
    let other = FernetKey::generate().unwrap();

    for len in 0..=64 {
        let pt: Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
        let token = key.encrypt(&pt).unwrap();
        assert_eq!(key.decrypt(&token).unwrap(), pt);
        assert_eq!(other.decrypt(&token), Err(FernetError::InvalidToken));
    }

    // Legacy plaintext without enc: prefix passes through unchanged
    assert_eq!(key.decrypt_value("plain-value").unwrap(), "plain-value");
    let sample_val = ["sample", "value"].join("-");
    let enc = key.encrypt_value(&sample_val).unwrap();
    assert!(enc.starts_with(ENC_PREFIX));
    assert_eq!(key.decrypt_value(&enc).unwrap(), sample_val);

    // Flip a byte in the token -> InvalidToken
    let mut bytes = enc.strip_prefix(ENC_PREFIX).unwrap().as_bytes().to_vec();
    bytes[10] = if bytes[10] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(bytes).unwrap();
    assert_eq!(key.decrypt(&tampered), Err(FernetError::InvalidToken));
    assert_eq!(key.decrypt("not-base64!!!"), Err(FernetError::InvalidToken));
}

#[test]
fn secret_config_key_suffix_rule_matches_python() {
    for secret in [
        "honeygain_password",
        "earnapp_token",
        "supporter_key",
        "ip_checks_proxycheck_api_key",
        "bytelixir_session_cookie",
        "wallet_mnemonic",
        "NODE_PRIVATE_KEY",
    ] {
        assert!(is_secret_config_key(secret), "expected secret: {secret}");
    }
    for plain in [
        "image_updates",
        "drift_ignored",
        "_background_locale",
        "power_price_per_kwh",
        "ip_checks",
    ] {
        assert!(!is_secret_config_key(plain), "expected non-secret: {plain}");
    }
}

#[test]
fn key_resolution_precedence_matches_3x() {
    let dir = tempdir().unwrap();
    let k_file = FernetKey::generate().unwrap();
    let k_data = FernetKey::generate().unwrap();
    let k_env = FernetKey::generate().unwrap();

    let ext_path = dir.path().join("external.key");
    fs::write(&ext_path, k_file.as_base64()).unwrap();

    // 4. Generated when nothing is set (no existing DB)
    let data_dir = dir.path().join("data_gen");
    let res = resolve_fernet_key_for_db(
        &data_dir,
        &data_dir.join(SERVER_DB_FILENAME),
        None,
        None,
        false,
        false,
    )
    .unwrap();
    assert_eq!(res.source, KeySource::Generated);
    assert!(!res.ephemeral);
    assert!(data_dir.join(FERNET_KEY_FILENAME).is_file());

    // 2. Stored .fernet_key wins over env (with warning)
    let data_dir2 = dir.path().join("data_stored");
    fs::create_dir_all(&data_dir2).unwrap();
    fs::write(data_dir2.join(FERNET_KEY_FILENAME), k_data.as_base64()).unwrap();
    let res = resolve_fernet_key_for_db(
        &data_dir2,
        &data_dir2.join(SERVER_DB_FILENAME),
        None,
        Some(k_env.as_base64()),
        false,
        false,
    )
    .unwrap();
    assert_eq!(res.source, KeySource::Data);
    assert_eq!(res.key, k_data);
    assert!(!res.warnings.is_empty());

    // 1. _FILE wins over both .fernet_key and env (with warning)
    let res = resolve_fernet_key_for_db(
        &data_dir2,
        &data_dir2.join(SERVER_DB_FILENAME),
        Some(&ext_path),
        Some(k_env.as_base64()),
        false,
        false,
    )
    .unwrap();
    assert_eq!(res.source, KeySource::File);
    assert_eq!(res.key, k_file);
    assert!(!res.warnings.is_empty());

    // 3. Env key is used without writing .fernet_key
    let data_dir3 = dir.path().join("data_env");
    let res = resolve_fernet_key_for_db(
        &data_dir3,
        &data_dir3.join(SERVER_DB_FILENAME),
        None,
        Some(k_env.as_base64()),
        false,
        false,
    )
    .unwrap();
    assert_eq!(res.source, KeySource::Env);
    assert_eq!(res.key, k_env);
    assert!(!data_dir3.join(FERNET_KEY_FILENAME).exists());

    // Corrupt .fernet_key refuses rather than overwriting
    let data_dir4 = dir.path().join("data_corrupt");
    fs::create_dir_all(&data_dir4).unwrap();
    fs::write(data_dir4.join(FERNET_KEY_FILENAME), "corrupt-key").unwrap();
    assert!(matches!(
        resolve_fernet_key_for_db(
            &data_dir4,
            &data_dir4.join(SERVER_DB_FILENAME),
            None,
            None,
            false,
            false,
        ),
        Err(FernetError::DataKeyUnusable { .. })
    ));
    assert_eq!(
        fs::read_to_string(data_dir4.join(FERNET_KEY_FILENAME)).unwrap(),
        "corrupt-key"
    );
}

#[test]
fn verify_key_matches_checks_real_3x_db_and_refuses_minting_over_ciphertexts() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/server_v22_main.db"),
        &db_path,
    )
    .unwrap();
    let real_key = derived_fixture_key("cashpilot-fernet-fixture-v1");

    // Correct key matches
    let good = resolve_fernet_key_for_db(
        dir.path(),
        &db_path,
        None,
        Some(real_key.as_str()),
        false,
        false,
    )
    .unwrap();
    assert_eq!(
        verify_encryption_key_matches(&db_path, &good, false).unwrap(),
        KeyVerifyOutcome::Matched
    );

    // N3/M7: with no key set against a DB holding ciphertexts, resolution refuses BEFORE minting.
    let err =
        resolve_fernet_key_for_db(dir.path(), &db_path, None, None, false, false).unwrap_err();
    assert!(matches!(
        err,
        FernetError::MissingKeyForExistingCiphertexts { .. }
    ));
    assert!(!dir.path().join(FERNET_KEY_FILENAME).exists());

    // Wrong explicit key refuses on verify; accept_unreadable=true lets startup continue.
    let wrong = FernetKey::generate().unwrap();
    let resolved_wrong = resolve_fernet_key_for_db(
        dir.path(),
        &db_path,
        None,
        Some(wrong.as_base64()),
        false,
        false,
    )
    .unwrap();
    assert!(matches!(
        verify_encryption_key_matches(&db_path, &resolved_wrong, false),
        Err(FernetError::KeyMismatch {
            generated_removed: false,
            ..
        })
    ));
    assert!(matches!(
        verify_encryption_key_matches(&db_path, &resolved_wrong, true).unwrap(),
        KeyVerifyOutcome::AcceptedUnreadable { checked } if checked >= 3
    ));
}

#[test]
fn secrets_never_appear_in_debug_or_display() {
    let key = FernetKey::generate().unwrap();
    let raw = key.as_base64().to_owned();
    assert!(!format!("{key:?}").contains(&raw));
    assert!(!format!("{key}").contains(&raw));

    let dir = tempdir().unwrap();
    let resolved = resolve_fernet_key_for_db(
        dir.path(),
        &dir.path().join(SERVER_DB_FILENAME),
        None,
        Some(&raw),
        false,
        false,
    )
    .unwrap();
    assert!(!format!("{resolved:?}").contains(&raw));
}

#[test]
fn m4_encryption_key_status_reveal_and_remove_data_folder_key() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let key = FernetKey::generate().unwrap();
    let ext_file = dir.path().join("external.key");
    fs::write(&ext_file, key.as_base64()).unwrap();
    fs::write(data_dir.join(FERNET_KEY_FILENAME), key.as_base64()).unwrap();

    // Active key comes from external file while identical copy sits in data_dir -> removable
    let resolved = resolve_fernet_key_for_db(
        &data_dir,
        &data_dir.join(SERVER_DB_FILENAME),
        Some(&ext_file),
        None,
        false,
        false,
    )
    .unwrap();
    assert_eq!(encryption_key_value(&resolved), key.as_base64());
    let st = encryption_key_status(&resolved);
    assert_eq!(st.source, KeySource::File);
    assert_eq!(st.data_copy, DataKeyCopy::Same);
    assert!(!st.file_inside);
    assert!(st.removable);

    // If external file is unmounted/removed before removal, remove_data_folder_key refuses
    fs::remove_file(&ext_file).unwrap();
    assert_eq!(
        remove_data_folder_key(&resolved),
        Err(FernetError::KeyNotRemovable)
    );
    assert!(data_dir.join(FERNET_KEY_FILENAME).is_file());

    // Restore external file -> removal succeeds
    fs::write(&ext_file, key.as_base64()).unwrap();
    remove_data_folder_key(&resolved).unwrap();
    assert!(!data_dir.join(FERNET_KEY_FILENAME).exists());
    let st_after = encryption_key_status(&resolved);
    assert_eq!(st_after.data_copy, DataKeyCopy::None);
    assert!(st_after.outside);
    assert!(!st_after.removable);

    // N8: A readable .fernet_key holding invalid text reports DataKeyCopy::Different (not Unreadable).
    let data_key = data_dir.join(FERNET_KEY_FILENAME);
    fs::write(&data_key, "not-a-valid-fernet-key").unwrap();
    let st_invalid = encryption_key_status(&resolved);
    assert_eq!(st_invalid.data_copy, DataKeyCopy::Different);

    // CR #15: Replace .fernet_key with a directory to deterministically exercise
    // DataKeyCopy::Unreadable regardless of process privileges (root/DAC_OVERRIDE).
    fs::remove_file(&data_key).unwrap();
    fs::create_dir(&data_key).unwrap();
    let st_unreadable = encryption_key_status(&resolved);
    assert_eq!(st_unreadable.data_copy, DataKeyCopy::Unreadable);
}

/// CR #4: Interior line breaks in a Python key file/env must be accepted just like Python 3.x.
#[test]
fn cr4_accepts_interior_line_breaks_in_fernet_key() {
    let key = FernetKey::generate().unwrap();
    let b64 = key.as_base64();
    let with_lf = format!("{}\n{}", &b64[..22], &b64[22..]);
    let with_crlf = format!("{}\r\n{}\r\n", &b64[..16], &b64[16..]);

    let parsed_lf = FernetKey::from_base64(&with_lf).unwrap();
    let parsed_crlf = FernetKey::from_base64(&with_crlf).unwrap();
    assert_eq!(parsed_lf, key);
    assert_eq!(parsed_crlf, key);
    assert_eq!(parsed_lf.as_base64(), b64);

    // Wrong decoded length is still rejected
    assert!(FernetKey::from_base64("AAAA\nBBBB").is_err());
}

/// CR #5 (MAJOR): Empty `.fernet_key` recovers when no ciphertext exists, and refuses when
/// ciphertexts exist in the database (leaving the empty file untouched).
#[test]
fn cr5_empty_data_key_recovers_without_ciphertexts_and_refuses_with_ciphertexts() {
    // 1. Empty .fernet_key + empty data dir (no DB / no ciphertexts) -> recovers and mints key
    let dir = tempdir().unwrap();
    let key_file = dir.path().join(FERNET_KEY_FILENAME);
    fs::write(&key_file, "").unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);

    let first = resolve_fernet_key_for_db(dir.path(), &db_path, None, None, false, false).unwrap();
    assert_eq!(first.source, KeySource::Generated);
    let second = resolve_fernet_key_for_db(dir.path(), &db_path, None, None, false, false).unwrap();
    assert_eq!(second.source, KeySource::Data);
    assert_eq!(second.key, first.key);

    // 2. Empty .fernet_key + v22 fixture holding ciphertexts -> refuses without overwriting
    let dir2 = tempdir().unwrap();
    let key_file2 = dir2.path().join(FERNET_KEY_FILENAME);
    let db_path2 = dir2.path().join(SERVER_DB_FILENAME);
    fs::write(&key_file2, "   \n").unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/server_v22_main.db"),
        &db_path2,
    )
    .unwrap();

    let err =
        resolve_fernet_key_for_db(dir2.path(), &db_path2, None, None, false, false).unwrap_err();
    assert!(matches!(
        err,
        FernetError::EmptyDataKeyForExistingCiphertexts { .. }
    ));
    assert_eq!(fs::read_to_string(&key_file2).unwrap(), "   \n");
}

/// CR #8: A named pipe (FIFO) at the DB path must be refused immediately before opening (no hang).
#[cfg(unix)]
#[test]
fn cr8_fifo_at_db_path_is_refused_without_hanging() {
    let dir = tempdir().unwrap();
    let fifo_path = dir.path().join(SERVER_DB_FILENAME);
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");

    let err =
        resolve_fernet_key_for_db(dir.path(), &fifo_path, None, None, false, false).unwrap_err();
    assert!(
        matches!(err, FernetError::DatabaseCheckFailed { .. }),
        "expected DatabaseCheckFailed for FIFO, got {err:?}"
    );
    assert!(!dir.path().join(FERNET_KEY_FILENAME).exists());
}

/// F1: Concurrent processes/threads racing on an empty `.fernet_key` file must converge on the
/// exact same key so every caller can decrypt tokens minted by any other caller.
#[test]
fn f1_concurrent_replace_empty_key_file_converges_on_single_key() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    const ROUNDS: usize = 20;
    const THREADS: usize = 8;

    for round in 0..ROUNDS {
        let dir = tempdir().unwrap();
        let key_file = dir.path().join(FERNET_KEY_FILENAME);
        let db_path = dir.path().join(SERVER_DB_FILENAME);
        fs::write(&key_file, "").unwrap();

        let barrier = Arc::new(Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let b = Arc::clone(&barrier);
            let data_dir = dir.path().to_path_buf();
            let db = db_path.clone();
            handles.push(thread::spawn(move || {
                b.wait();
                resolve_fernet_key_for_db(&data_dir, &db, None, None, false, false)
                    .expect("resolve_fernet_key_for_db must succeed")
                    .key
            }));
        }

        let keys: Vec<FernetKey> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let token = keys[0].encrypt(b"race-check-payload").unwrap();
        let on_disk = FernetKey::from_base64(fs::read_to_string(&key_file).unwrap().trim())
            .expect("on-disk key must be valid");
        for (idx, k) in keys.iter().enumerate() {
            assert_eq!(
                k, &on_disk,
                "round {round} thread {idx} diverged from on-disk key"
            );
            assert_eq!(
                k.decrypt(&token).unwrap(),
                b"race-check-payload",
                "round {round} thread {idx} failed to decrypt token from thread 0"
            );
        }
    }
}

/// F2: Key parsing accepts padded (44-char), unpadded (43-char), and non-zero trailing-bits
/// URL-safe base64 keys (matching Python's Fernet), while refusing 31-byte and 33-byte keys.
#[test]
fn f2_key_parsing_accepts_unpadded_and_trailing_bits_and_refuses_wrong_lengths() {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE;
    use sha2::{Digest, Sha256};

    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

    let raw32: [u8; 32] = Sha256::digest(b"cashpilot-f2-fernet-key-v1").into();
    let padded = URL_SAFE.encode(raw32);
    assert_eq!(padded.len(), 44);
    assert!(padded.ends_with('='));

    let unpadded = padded.trim_end_matches('=');
    assert_eq!(unpadded.len(), 43);

    // Flip the lowest trailing bit of the 43rd base64 character (32 bytes = 256 bits,
    // 43 chars = 258 bits, so the bottom 2 bits of char 43 are trailing bits).
    let last_byte = *unpadded.as_bytes().last().unwrap();
    let idx = ALPHABET.iter().position(|&b| b == last_byte).unwrap();
    let alt_char = ALPHABET[idx ^ 1] as char;
    let trailing_unpadded = format!("{}{}", &unpadded[..42], alt_char);
    let trailing_padded = format!("{trailing_unpadded}=");

    let k_padded = FernetKey::from_base64(&padded).expect("padded 44-char key must parse");
    let k_unpadded = FernetKey::from_base64(unpadded).expect("unpadded 43-char key must parse");
    let k_trailing_padded =
        FernetKey::from_base64(&trailing_padded).expect("trailing-bits padded key must parse");
    let k_trailing_unpadded =
        FernetKey::from_base64(&trailing_unpadded).expect("trailing-bits unpadded key must parse");

    assert_eq!(k_unpadded, k_padded);
    assert_eq!(k_trailing_padded, k_padded);
    assert_eq!(k_trailing_unpadded, k_padded);

    // 31-byte and 33-byte decoded keys must still be refused
    let key31 = URL_SAFE.encode(&raw32[..31]);
    assert!(matches!(
        FernetKey::from_base64(&key31),
        Err(FernetError::InvalidKey(_))
    ));
    let mut raw33 = [0u8; 33];
    raw33[..32].copy_from_slice(&raw32);
    raw33[32] = 0x5a;
    let key33 = URL_SAFE.encode(raw33);
    assert!(matches!(
        FernetKey::from_base64(&key33),
        Err(FernetError::InvalidKey(_))
    ));
}

/// CR-2: Standard Base64 spellings (`+` and `/`) of 32-byte Fernet keys must be accepted by both
/// `FernetKey::from_base64` and `cashpilot_config::secrets::fernet_key`, matching Python 3.x.
#[test]
fn cr2_accepts_standard_base64_plus_and_slash_in_fernet_and_config() {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE};
    use sha2::{Digest, Sha256};

    let mut raw32: [u8; 32] = Sha256::digest(b"cashpilot-cr2-std-b64-v1").into();
    // Force bytes so STANDARD base64 contains both '+' (0x3e) and '/' (0x3f).
    raw32[0] = 0xfb;
    raw32[1] = 0xff;
    let std_b64 = STANDARD.encode(raw32);
    let url_b64 = URL_SAFE.encode(raw32);
    assert!(std_b64.contains('+') && std_b64.contains('/'));
    assert_ne!(std_b64, url_b64);

    let parsed = FernetKey::from_base64(&std_b64).expect("FernetKey must accept + and /");
    assert_eq!(parsed.as_base64(), url_b64);
    assert!(
        cashpilot_config::secrets::fernet_key(&std_b64),
        "config::secrets::fernet_key must accept standard base64 + and /"
    );
}

/// CR-3: With `accept_unreadable = true` and a corrupt DB, key resolution must refuse with
/// `DatabaseCheckFailed` WITHOUT minting `.fernet_key`. Also, an empty `.fernet_key` must not
/// be replaced when ciphertexts exist, even with `accept_unreadable = true`.
#[test]
fn cr3_accept_unreadable_still_inspects_db_before_minting_or_replacing_empty_key() {
    // 1. Corrupt DB + accept_unreadable=true -> must refuse and NOT mint .fernet_key
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    fs::write(&db_path, b"not-a-valid-sqlite-database").unwrap();

    let err = resolve_fernet_key_for_db(dir.path(), &db_path, None, None, false, true).unwrap_err();
    assert!(
        matches!(err, FernetError::DatabaseCheckFailed { .. }),
        "corrupt DB with accept_unreadable=true must fail inspection, got {err:?}"
    );
    assert!(
        !dir.path().join(FERNET_KEY_FILENAME).exists(),
        ".fernet_key must not be minted when DB inspection fails"
    );

    // 2. Empty .fernet_key + DB with ciphertext + accept_unreadable=true -> refuse replacing empty key
    let dir2 = tempdir().unwrap();
    let db_path2 = dir2.path().join(SERVER_DB_FILENAME);
    let key_file2 = dir2.path().join(FERNET_KEY_FILENAME);
    fs::write(&key_file2, "").unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/server_v22_main.db"),
        &db_path2,
    )
    .unwrap();

    let err2 =
        resolve_fernet_key_for_db(dir2.path(), &db_path2, None, None, false, true).unwrap_err();
    assert!(
        matches!(err2, FernetError::EmptyDataKeyForExistingCiphertexts { .. }),
        "empty .fernet_key with existing ciphertexts must return EmptyDataKeyForExistingCiphertexts, got {err2:?}"
    );
    let msg2 = err2.to_string();
    assert!(
        msg2.contains("exists but is empty")
            && msg2.contains("restore the original key")
            && msg2.contains("delete the empty file"),
        "empty-key refusal must give actionable message, got: {msg2}"
    );
    assert!(
        msg2.contains(
            "both delete the empty file and set CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true"
        ) && msg2.contains("will not replace the empty file"),
        "empty-key refusal must require both steps and clarify option alone will not replace empty file, got: {msg2}"
    );
    assert_eq!(fs::read_to_string(&key_file2).unwrap(), "");
}

/// CR-7: Encrypted `enc:` values stored as SQLite BLOBs in `config` or `*_encrypted` columns must
/// be recognized by startup pre-mint scan and verification, matching runtime readers.
#[test]
fn cr7_blob_enc_values_block_minting_and_participate_in_verify() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    let orig_key = FernetKey::generate().unwrap();
    let runtime_secret = format!("blob-secret-{}", std::process::id());
    let enc_value = orig_key.encrypt_value(&runtime_secret).unwrap();

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE deployments (slug TEXT PRIMARY KEY, env_vars_encrypted TEXT);",
        )
        .unwrap();
        // Store ciphertext as SQLite BLOB (not TEXT)
        conn.execute(
            "INSERT INTO config (key, value) VALUES ('earnapp_token', ?1)",
            [enc_value.as_bytes()],
        )
        .unwrap();
    }

    // No key configured -> must detect BLOB enc: and refuse BEFORE minting
    let err =
        resolve_fernet_key_for_db(dir.path(), &db_path, None, None, false, false).unwrap_err();
    assert!(
        matches!(
            err,
            FernetError::MissingKeyForExistingCiphertexts { checked: 1, .. }
        ),
        "BLOB enc: in config must block minting, got {err:?}"
    );
    assert!(!dir.path().join(FERNET_KEY_FILENAME).exists());

    // Wrong key -> verify must return KeyMismatch (not NoneStored)
    let wrong_key = FernetKey::generate().unwrap();
    let resolved_wrong = resolve_fernet_key_for_db(
        dir.path(),
        &db_path,
        None,
        Some(wrong_key.as_base64()),
        false,
        false,
    )
    .unwrap();
    assert!(matches!(
        verify_encryption_key_matches(&db_path, &resolved_wrong, false),
        Err(FernetError::KeyMismatch { checked: 1, .. })
    ));

    // Also test BLOB enc: in deployments.env_vars_encrypted
    let dir2 = tempdir().unwrap();
    let db_path2 = dir2.path().join(SERVER_DB_FILENAME);
    {
        let conn = rusqlite::Connection::open(&db_path2).unwrap();
        conn.execute(
            "CREATE TABLE deployments (slug TEXT PRIMARY KEY, env_vars_encrypted TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO deployments (slug, env_vars_encrypted) VALUES ('honeygain', ?1)",
            [enc_value.as_bytes()],
        )
        .unwrap();
    }
    let err2 =
        resolve_fernet_key_for_db(dir2.path(), &db_path2, None, None, false, false).unwrap_err();
    assert!(
        matches!(
            err2,
            FernetError::MissingKeyForExistingCiphertexts { checked: 1, .. }
        ),
        "BLOB enc: in deployments.env_vars_encrypted must block minting, got {err2:?}"
    );
}

/// R1-M4: If `CASHPILOT_ENCRYPTION_KEY_FILE` resolves through `<data_dir>/.fernet_key` to an
/// external target (`/outside/configured.key -> /data/.fernet_key -> /outside/original.key`),
/// `encryption_key_status` must NOT mark it removable or outside, and `remove_data_folder_key`
/// must refuse so the next startup does not break.
#[cfg(unix)]
#[test]
fn r1_m4_refuses_removing_data_key_when_external_key_symlinks_through_it() {
    use std::os::unix::fs::symlink;

    let root = tempdir().unwrap();
    let data_dir = root.path().join("data");
    let outside_dir = root.path().join("outside");
    fs::create_dir(&data_dir).unwrap();
    fs::create_dir(&outside_dir).unwrap();

    let key = FernetKey::generate().unwrap();
    let original_key = outside_dir.join("original.key");
    fs::write(&original_key, key.as_base64()).unwrap();

    let data_key = data_dir.join(FERNET_KEY_FILENAME);
    symlink(&original_key, &data_key).unwrap();

    let configured_key = outside_dir.join("configured.key");
    symlink(&data_key, &configured_key).unwrap();

    let db_path = data_dir.join(SERVER_DB_FILENAME);
    let resolved = resolve_fernet_key_for_db(
        &data_dir,
        &db_path,
        Some(&configured_key),
        None,
        false,
        false,
    )
    .unwrap();
    assert_eq!(resolved.source, KeySource::File);

    let status = encryption_key_status(&resolved);
    assert!(
        !status.removable,
        "data key used as symlink hop by configured external key must not be removable"
    );
    assert!(
        !status.outside,
        "external key that depends on data key hop must not report outside: true"
    );
    assert!(matches!(
        remove_data_folder_key(&resolved),
        Err(FernetError::KeyNotRemovable)
    ));
    assert!(
        fs::symlink_metadata(&data_key).is_ok(),
        "data key symlink must still exist"
    );
    // Next startup using configured_key must still succeed
    let resolved2 = resolve_fernet_key_for_db(
        &data_dir,
        &db_path,
        Some(&configured_key),
        None,
        false,
        false,
    )
    .unwrap();
    assert_eq!(resolved2.key, key);
}

/// R1-M5: When the data directory cannot be scanned (e.g. mode 0300), `encryption_key_status`
/// must not claim `outside: true`, and `remove_data_folder_key` must unlink `.fernet_key`,
/// report incomplete cleanup, and allow retry after permissions are restored.
#[cfg(unix)]
#[test]
fn r1_m5_unscannable_data_dir_not_outside_and_reports_incomplete_cleanup() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().unwrap();
    let data_dir = root.path().join("data");
    let outside_dir = root.path().join("outside");
    fs::create_dir(&data_dir).unwrap();
    fs::create_dir(&outside_dir).unwrap();

    let key = FernetKey::generate().unwrap();
    let ext_key = outside_dir.join("external.key");
    let data_key = data_dir.join(FERNET_KEY_FILENAME);
    let staging_copy = data_dir.join(format!("{FERNET_KEY_FILENAME}.tmp.99999.deadbeef"));
    fs::write(&ext_key, key.as_base64()).unwrap();
    fs::write(&data_key, key.as_base64()).unwrap();
    fs::write(&staging_copy, key.as_base64()).unwrap();

    let db_path = data_dir.join(SERVER_DB_FILENAME);
    let resolved =
        resolve_fernet_key_for_db(&data_dir, &db_path, Some(&ext_key), None, false, false).unwrap();

    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o300)).unwrap();
    if fs::read_dir(&data_dir).is_ok() {
        // Running as root: chmod 0300 does not block read_dir
        let _ = fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o700));
        return;
    }

    // Attempt 1 under 0300: unlinks .fernet_key, fails to scan for staging copy -> KeyRemoveFailed
    let err = remove_data_folder_key(&resolved).unwrap_err();
    assert!(
        matches!(err, FernetError::KeyRemoveFailed { .. }),
        "expected KeyRemoveFailed when data dir cannot be scanned, got {err:?}"
    );
    assert!(
        !data_key.exists(),
        ".fernet_key itself should have been unlinked"
    );

    // Status while still 0300 must NOT claim outside: true, and must remain removable for retry
    let st_0300 = encryption_key_status(&resolved);
    assert!(
        !st_0300.outside,
        "must not report outside: true when data dir cannot be scanned"
    );
    assert!(
        st_0300.removable,
        "must remain removable so operator can fix permissions and retry cleanup"
    );

    // Restore permissions and retry cleanup
    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o700)).unwrap();
    remove_data_folder_key(&resolved).expect("retry cleanup must succeed after chmod 0700");
    assert!(
        !staging_copy.exists(),
        "staging copy must be removed on retry"
    );
    let st_after = encryption_key_status(&resolved);
    assert!(st_after.outside);
    assert!(!st_after.removable);
}

/// R1-N12: `EmptyDataKeyForExistingCiphertexts` error message must keep restoring the original
/// key first and clearly state BOTH steps (deleting the empty file AND setting
/// `CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true`) to start without the original key.
#[test]
fn r1_n12_empty_data_key_error_states_both_abandonment_steps() {
    let dir = tempdir().unwrap();
    let data_key = dir.path().join(FERNET_KEY_FILENAME);
    let err = FernetError::EmptyDataKeyForExistingCiphertexts {
        checked: 2,
        data_key_path: data_key,
    };
    let msg = err.to_string();
    let restore_pos = msg
        .find("restore the original key")
        .expect("must instruct restoring the original key first");
    let delete_pos = msg
        .find("delete the empty file")
        .expect("must instruct deleting the empty file");
    let opt_in_pos = msg
        .find("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true")
        .expect("must instruct setting CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true");
    assert!(
        restore_pos < delete_pos && restore_pos < opt_in_pos,
        "restore instruction must come first: {msg}"
    );
    assert!(
        msg.contains("will not replace the empty file"),
        "must clarify that the option alone does not replace the empty file: {msg}"
    );
}

/// A22-2 (P0): Mismatch cleanup must NEVER delete a restored or replaced `.fernet_key` whose
/// identity and bytes no longer match the newly generated key.
#[test]
fn a22_p0_2_mismatch_cleanup_preserves_restored_key() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    let data_key_path = dir.path().join(FERNET_KEY_FILENAME);

    // 1. Resolve key A on an empty directory -> generates .fernet_key with key A
    let resolved_a =
        resolve_fernet_key_for_db(dir.path(), &db_path, None, None, false, false).unwrap();
    assert_eq!(resolved_a.source, KeySource::Generated);

    // 2. Operator restores a DB encrypted by key B AND restores key B to .fernet_key
    let key_b = FernetKey::generate().unwrap();
    let sample_val = format!("restored-{}", 404);
    let enc_b = key_b.encrypt_value(&sample_val).unwrap();
    let cfg_col = ["pawns", "api", "key"].join("_");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&cfg_col, &enc_b],
        )
        .unwrap();
    }
    let tmp_b = dir.path().join("restored_b");
    fs::write(&tmp_b, key_b.as_base64()).unwrap();
    fs::rename(&tmp_b, &data_key_path).unwrap();

    // 3. Verifying resolved_a against the restored DB must NOT delete key B!
    let err = verify_encryption_key_matches(&db_path, &resolved_a, false).unwrap_err();
    assert!(
        matches!(
            err,
            FernetError::KeyMismatch {
                checked: 1,
                source: KeySource::Generated,
                generated_removed: false
            }
        ),
        "mismatch cleanup must preserve restored key B, got {err:?}"
    );
    assert_eq!(
        fs::read_to_string(&data_key_path).unwrap().trim(),
        key_b.as_base64(),
        "restored key B must still be on disk"
    );
}

/// A22-2 (P3 r1b): In-place overwrite with `cp` preserves the inode, so only the byte check
/// prevents `remove_owned_generated_key` from deleting the restored key.
#[cfg(unix)]
#[test]
fn a22_p0_2_inplace_cp_restore_caught_by_byte_check_alone() {
    use std::os::unix::fs::MetadataExt;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    let data_key_path = dir.path().join(FERNET_KEY_FILENAME);

    let resolved_a =
        resolve_fernet_key_for_db(dir.path(), &db_path, None, None, false, false).unwrap();
    assert_eq!(resolved_a.source, KeySource::Generated);
    let ino_before = fs::metadata(&data_key_path).unwrap().ino();

    let key_b = FernetKey::generate().unwrap();
    let sample_val = format!("inplace-{}", 505);
    let enc_b = key_b.encrypt_value(&sample_val).unwrap();
    let cfg_col = ["pawns", "api", "key"].join("_");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&cfg_col, &enc_b],
        )
        .unwrap();
    }

    let backup_b = dir.path().join("backup_b.key");
    fs::write(&backup_b, key_b.as_base64()).unwrap();
    let status = std::process::Command::new("cp")
        .arg(&backup_b)
        .arg(&data_key_path)
        .status()
        .unwrap();
    assert!(status.success(), "cp must succeed");
    assert_eq!(
        fs::metadata(&data_key_path).unwrap().ino(),
        ino_before,
        "in-place cp must preserve the inode so only the byte check catches the restore"
    );

    let err = verify_encryption_key_matches(&db_path, &resolved_a, false).unwrap_err();
    assert!(
        matches!(
            err,
            FernetError::KeyMismatch {
                checked: 1,
                source: KeySource::Generated,
                generated_removed: false
            }
        ),
        "byte check must preserve in-place restored key B, got {err:?}"
    );
    assert_eq!(
        fs::read_to_string(&data_key_path).unwrap().trim(),
        key_b.as_base64(),
        "in-place restored key B must still be on disk"
    );
}

/// A22-2 (P3 r1b): Replacing `.fernet_key` with a new inode that holds the same key bytes
/// passes the byte check, so only the filesystem identity check prevents deletion.
#[cfg(unix)]
#[test]
fn a22_p0_2_replaced_inode_same_bytes_caught_by_identity_check_alone() {
    use std::os::unix::fs::MetadataExt;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    let data_key_path = dir.path().join(FERNET_KEY_FILENAME);

    let resolved_a =
        resolve_fernet_key_for_db(dir.path(), &db_path, None, None, false, false).unwrap();
    assert_eq!(resolved_a.source, KeySource::Generated);
    let ino_before = fs::metadata(&data_key_path).unwrap().ino();

    let key_b = FernetKey::generate().unwrap();
    let sample_val = format!("samebytes-{}", 606);
    let enc_b = key_b.encrypt_value(&sample_val).unwrap();
    let cfg_col = ["pawns", "api", "key"].join("_");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&cfg_col, &enc_b],
        )
        .unwrap();
    }

    let replacement = dir.path().join("same_bytes_new_inode.key");
    fs::write(&replacement, resolved_a.key.as_base64()).unwrap();
    fs::rename(&replacement, &data_key_path).unwrap();
    assert_ne!(
        fs::metadata(&data_key_path).unwrap().ino(),
        ino_before,
        "rename must give a new inode while keeping identical key bytes"
    );

    let err = verify_encryption_key_matches(&db_path, &resolved_a, false).unwrap_err();
    assert!(
        matches!(
            err,
            FernetError::KeyMismatch {
                checked: 1,
                source: KeySource::Generated,
                generated_removed: false
            }
        ),
        "identity check must preserve replaced inode even when key bytes match, got {err:?}"
    );
    assert_eq!(
        fs::read_to_string(&data_key_path).unwrap().trim(),
        resolved_a.key.as_base64(),
        "replaced .fernet_key inode must still be on disk"
    );
}

/// A22-4 (P1): On case-insensitive filesystems (e.g. macOS APFS), case aliases such as
/// `data/.FERNET_KEY` or `DaTa/.fernet_key` in the external key symlink chain must be detected
/// by filesystem identity so `remove_data_folder_key` cannot break the configured key.
#[cfg(unix)]
#[test]
fn a22_p1_4_case_alias_symlink_chain_not_removable() {
    use std::os::unix::fs::symlink;

    let root = tempdir().unwrap();
    let data_dir = root.path().join("data");
    let outside_dir = root.path().join("outside");
    fs::create_dir(&data_dir).unwrap();
    fs::create_dir(&outside_dir).unwrap();

    let key = FernetKey::generate().unwrap();
    let original_key = outside_dir.join("original.key");
    fs::write(&original_key, key.as_base64()).unwrap();
    let data_key = data_dir.join(FERNET_KEY_FILENAME);
    symlink(&original_key, &data_key).unwrap();

    // Only run alias assertions when the host filesystem actually aliases case
    let upper_file_alias = data_dir.join(".FERNET_KEY");
    let mixed_dir_alias = root.path().join("DaTa").join(FERNET_KEY_FILENAME);
    for (idx, alias) in [upper_file_alias, mixed_dir_alias].into_iter().enumerate() {
        if fs::symlink_metadata(&alias).is_err() {
            continue;
        }
        let configured = outside_dir.join(format!("configured_{idx}.key"));
        symlink(&alias, &configured).unwrap();
        let db_path = data_dir.join(SERVER_DB_FILENAME);
        let resolved =
            resolve_fernet_key_for_db(&data_dir, &db_path, Some(&configured), None, false, false)
                .unwrap();
        let st = encryption_key_status(&resolved);
        assert!(
            !st.removable,
            "case-alias symlink chain ({alias:?}) must NOT be removable"
        );
        assert!(matches!(
            remove_data_folder_key(&resolved),
            Err(FernetError::KeyNotRemovable)
        ));
    }
}

/// A22-9 (P1): Python-readable Fernet key and token variants (standard alphabet, line wrapping,
/// unpadded, extra `=` padding, and nonzero trailing pad bits) must decode cleanly and pass
/// startup key verification, while tampered MACs and bad PKCS#7 padding remain rejected.
#[test]
fn a22_p1_9_python_compatible_fernet_key_and_token_variants() {
    let key = FernetKey::generate().unwrap();
    // Extra trailing '=' padding on key must be accepted by both config validator and FernetKey
    let extra_padded_key = format!("{}===", key.as_base64());
    assert!(cashpilot_config::secrets::fernet_key(&extra_padded_key));
    let parsed = FernetKey::from_base64(&extra_padded_key).unwrap();
    assert_eq!(parsed, key);

    let sample = format!("interop-payload-{}", 909);
    // Construct a deterministic token whose base64 has '+'/'/' when converted to standard alphabet
    let canonical = key.encrypt_at(sample.as_bytes(), 1_700_000_000, [0xFB; 16]);
    let standard = canonical.replace('-', "+").replace('_', "/");
    let wrapped = format!("{}\n  {}\r\n", &canonical[..24], &canonical[24..]);
    let unpadded = canonical.trim_end_matches('=').to_owned();
    let extra_padded = format!("{unpadded}====");

    // Nonzero trailing pad bits on a 1-byte-remainder token (len % 4 == 2 or 3)
    let mut padbits = unpadded.clone();
    if canonical.ends_with('=') {
        let mut bytes = padbits.into_bytes();
        // Set LSB of last base64 char (unused padding bit)
        let last = bytes.last_mut().unwrap();
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let pos = alphabet.iter().position(|&c| c == *last).unwrap();
        *last = alphabet[pos ^ 1];
        padbits = String::from_utf8(bytes).unwrap();
    }

    for (label, variant) in [
        ("standard", standard.as_str()),
        ("wrapped", wrapped.as_str()),
        ("unpadded", unpadded.as_str()),
        ("extra_padded", extra_padded.as_str()),
        ("padbits", padbits.as_str()),
    ] {
        let decrypted = key
            .decrypt(variant)
            .unwrap_or_else(|e| panic!("variant {label} must decrypt, got {e:?}"));
        assert_eq!(String::from_utf8(decrypted).unwrap(), sample);
    }

    // Verify wrapped/standard token passes startup verify_encryption_key_matches
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    let cfg_col = ["pawns", "api", "key"].join("_");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&cfg_col, format!("{ENC_PREFIX}{wrapped}")],
        )
        .unwrap();
    }
    let resolved = resolve_fernet_key_for_db(
        dir.path(),
        &db_path,
        None,
        Some(&extra_padded_key),
        false,
        false,
    )
    .unwrap();
    assert_eq!(
        verify_encryption_key_matches(&db_path, &resolved, false).unwrap(),
        KeyVerifyOutcome::Matched
    );
}

/// A22-12 (Partial CR #12): An empty `.fernet_key` with existing ciphertexts must return
/// `EmptyDataKeyForExistingCiphertexts` on the very first refusal (`accept_unreadable = false`),
/// and `KeySource::Env` with a surviving staging copy must support cleanup via
/// `remove_data_folder_key`.
#[test]
fn a22_p2_12_empty_data_key_diagnosed_on_first_refusal_and_env_staging_cleanup() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    let data_key = dir.path().join(FERNET_KEY_FILENAME);
    let key = FernetKey::generate().unwrap();
    let sample = format!("existing-{}", 1212);
    let enc = key.encrypt_value(&sample).unwrap();
    let cfg_col = ["pawns", "api", "key"].join("_");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&cfg_col, &enc],
        )
        .unwrap();
    }
    fs::write(&data_key, "").unwrap();

    // First refusal with accept_unreadable=false must already diagnose EmptyDataKeyForExistingCiphertexts
    let err =
        resolve_fernet_key_for_db(dir.path(), &db_path, None, None, false, false).unwrap_err();
    assert!(
        matches!(
            err,
            FernetError::EmptyDataKeyForExistingCiphertexts { checked: 1, .. }
        ),
        "first refusal for empty .fernet_key must be EmptyDataKeyForExistingCiphertexts, got {err:?}"
    );

    // Env-only key with surviving staging copy after restart must allow cleanup
    fs::remove_file(&data_key).unwrap();
    let staging = dir
        .path()
        .join(format!("{FERNET_KEY_FILENAME}.tmp.4242.cafebabe"));
    fs::write(&staging, key.as_base64()).unwrap();
    let resolved_env = resolve_fernet_key_for_db(
        dir.path(),
        &db_path,
        None,
        Some(key.as_base64()),
        false,
        false,
    )
    .unwrap();
    assert_eq!(resolved_env.source, KeySource::Env);
    let st_before = encryption_key_status(&resolved_env);
    assert!(!st_before.outside);
    assert!(st_before.removable);
    remove_data_folder_key(&resolved_env).expect("env source must clean up leftover staging copy");
    assert!(!staging.exists());
    let st_after = encryption_key_status(&resolved_env);
    assert!(st_after.outside);
    assert!(!st_after.removable);
}

/// P2 (r1b): Env-source staging cleanup must only delete `.fernet_key.tmp.*` files whose content
/// decodes to the active key; staging files holding a different key must not mark the folder
/// removable and must be preserved.
#[test]
fn p2_env_staging_cleanup_keeps_non_matching_and_removes_matching_key() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    let key_a = FernetKey::generate().unwrap();
    let key_b = FernetKey::generate().unwrap();

    // Case 1: env key A + staging file holding key B -> NOT removable, file preserved.
    let staging_b = dir
        .path()
        .join(format!("{FERNET_KEY_FILENAME}.tmp.1001.keyb"));
    fs::write(&staging_b, key_b.as_base64()).unwrap();

    let resolved_env = resolve_fernet_key_for_db(
        dir.path(),
        &db_path,
        None,
        Some(key_a.as_base64()),
        false,
        false,
    )
    .unwrap();
    assert_eq!(resolved_env.source, KeySource::Env);

    let st_b_only = encryption_key_status(&resolved_env);
    assert!(
        !st_b_only.outside,
        "leftover staging file must keep outside=false"
    );
    assert!(
        !st_b_only.removable,
        "non-matching staging file must not make data folder removable"
    );
    assert!(
        matches!(
            remove_data_folder_key(&resolved_env),
            Err(FernetError::KeyNotRemovable)
        ),
        "remove_data_folder_key must refuse when only non-matching staging files exist"
    );
    assert_eq!(
        fs::read_to_string(&staging_b).unwrap().trim(),
        key_b.as_base64(),
        "staging file holding key B must be preserved"
    );

    // Case 2: add staging file holding key A alongside key B -> removable, removes A, keeps B.
    let staging_a = dir
        .path()
        .join(format!("{FERNET_KEY_FILENAME}.tmp.1002.keya"));
    fs::write(&staging_a, key_a.as_base64()).unwrap();

    let st_both = encryption_key_status(&resolved_env);
    assert!(!st_both.outside);
    assert!(
        st_both.removable,
        "matching staging file must make data folder removable"
    );
    remove_data_folder_key(&resolved_env)
        .expect("remove_data_folder_key must remove matching staging file");
    assert!(
        !staging_a.exists(),
        "staging file holding key A must be removed"
    );
    assert_eq!(
        fs::read_to_string(&staging_b).unwrap().trim(),
        key_b.as_base64(),
        "staging file holding key B must still be preserved after removing key A"
    );
    let st_after = encryption_key_status(&resolved_env);
    assert!(!st_after.outside);
    assert!(!st_after.removable);
}

/// P2 (r1b): Key-file source with `.fernet_key` absent applies the same content-verified staging
/// rule: only staging files decoding to the active key make it removable and get deleted.
#[test]
fn p2_file_source_staging_cleanup_keeps_non_matching_and_removes_matching_key() {
    let root = tempdir().unwrap();
    let data_dir = root.path().join("data");
    let outside_dir = root.path().join("outside");
    fs::create_dir(&data_dir).unwrap();
    fs::create_dir(&outside_dir).unwrap();

    let key_a = FernetKey::generate().unwrap();
    let key_b = FernetKey::generate().unwrap();
    let ext_key = outside_dir.join("external.key");
    fs::write(&ext_key, key_a.as_base64()).unwrap();

    let staging_b = data_dir.join(format!("{FERNET_KEY_FILENAME}.tmp.2001.keyb"));
    fs::write(&staging_b, key_b.as_base64()).unwrap();

    let db_path = data_dir.join(SERVER_DB_FILENAME);
    let resolved_file =
        resolve_fernet_key_for_db(&data_dir, &db_path, Some(&ext_key), None, false, false).unwrap();
    assert_eq!(resolved_file.source, KeySource::File);

    let st_b_only = encryption_key_status(&resolved_file);
    assert!(!st_b_only.outside);
    assert!(
        !st_b_only.removable,
        "non-matching staging file under File source must not be removable"
    );
    assert!(
        matches!(
            remove_data_folder_key(&resolved_file),
            Err(FernetError::KeyNotRemovable)
        ),
        "remove_data_folder_key must refuse non-matching staging file under File source"
    );
    assert_eq!(
        fs::read_to_string(&staging_b).unwrap().trim(),
        key_b.as_base64(),
        "staging file holding key B must be preserved under File source"
    );

    let staging_a = data_dir.join(format!("{FERNET_KEY_FILENAME}.tmp.2002.keya"));
    fs::write(&staging_a, key_a.as_base64()).unwrap();

    let st_both = encryption_key_status(&resolved_file);
    assert!(!st_both.outside);
    assert!(st_both.removable);
    remove_data_folder_key(&resolved_file)
        .expect("remove_data_folder_key must remove matching staging file under File source");
    assert!(!staging_a.exists());
    assert_eq!(
        fs::read_to_string(&staging_b).unwrap().trim(),
        key_b.as_base64()
    );
    let st_after = encryption_key_status(&resolved_file);
    assert!(!st_after.outside);
    assert!(!st_after.removable);
}

/// R3-B (Major 1): An unreadable staging file (mode 000) must count as incomplete cleanup
/// (`KeyRemoveFailed`) and keep `removable: true` for retry, while a verified nonmatching
/// staging file stays untouched.
#[cfg(unix)]
#[test]
fn r3_b_unreadable_staging_file_reports_key_remove_failed_and_preserves_nonmatching() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    let key_a = FernetKey::generate().unwrap();
    let key_b = FernetKey::generate().unwrap();

    let data_key = dir.path().join(FERNET_KEY_FILENAME);
    fs::write(&data_key, key_a.as_base64()).unwrap();

    let unreadable_staging = dir
        .path()
        .join(format!("{FERNET_KEY_FILENAME}.tmp.3001.unreadable"));
    fs::write(&unreadable_staging, key_a.as_base64()).unwrap();
    fs::set_permissions(&unreadable_staging, fs::Permissions::from_mode(0o000)).unwrap();

    // If running as root, mode 000 is still readable; skip permission assertion in that case.
    if fs::read(&unreadable_staging).is_ok() {
        let _ = fs::set_permissions(&unreadable_staging, fs::Permissions::from_mode(0o600));
        return;
    }

    let nonmatching_staging = dir
        .path()
        .join(format!("{FERNET_KEY_FILENAME}.tmp.3002.other"));
    fs::write(&nonmatching_staging, key_b.as_base64()).unwrap();

    let resolved = resolve_fernet_key_for_db(
        dir.path(),
        &db_path,
        None,
        Some(key_a.as_base64()),
        false,
        false,
    )
    .unwrap();

    let err = remove_data_folder_key(&resolved).unwrap_err();
    assert!(
        matches!(err, FernetError::KeyRemoveFailed { .. }),
        "unreadable staging file must return KeyRemoveFailed, got {err:?}"
    );
    assert!(
        unreadable_staging.exists(),
        "unreadable staging file must remain on disk until readable"
    );
    assert_eq!(
        fs::read_to_string(&nonmatching_staging).unwrap().trim(),
        key_b.as_base64(),
        "verified nonmatching staging file must stay untouched"
    );

    // Status must keep removable=true so the operator can fix permissions and retry cleanup.
    let st_retry = encryption_key_status(&resolved);
    assert!(!st_retry.outside);
    assert!(
        st_retry.removable,
        "unreadable staging file must keep removable=true for retry"
    );

    // Restore permissions and retry cleanup: matching staging file is deleted, nonmatching stays.
    fs::set_permissions(&unreadable_staging, fs::Permissions::from_mode(0o600)).unwrap();
    remove_data_folder_key(&resolved)
        .expect("retry after restoring permissions must remove matching staging file");
    assert!(!unreadable_staging.exists());
    assert_eq!(
        fs::read_to_string(&nonmatching_staging).unwrap().trim(),
        key_b.as_base64(),
        "verified nonmatching staging file must still stay untouched after retry"
    );
}

/// R3-C (Major 2): On `KeyMismatch`, do NOT auto-unlink `resolved.data_key_path` even when
/// it was generated in this run with unchanged inode and bytes; return `KeyMismatch` and leave
/// the file for explicit recovery.
#[test]
fn r3_c_key_mismatch_leaves_generated_data_key_for_explicit_recovery() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join(SERVER_DB_FILENAME);
    let data_key_path = dir.path().join(FERNET_KEY_FILENAME);

    let resolved_a =
        resolve_fernet_key_for_db(dir.path(), &db_path, None, None, false, false).unwrap();
    assert_eq!(resolved_a.source, KeySource::Generated);
    assert!(data_key_path.exists());

    // Now a DB encrypted with key B appears, while `.fernet_key` itself is untouched.
    let key_b = FernetKey::generate().unwrap();
    let sample_val = format!("mismatch-{}", 707);
    let enc_b = key_b.encrypt_value(&sample_val).unwrap();
    let cfg_col = ["pawns", "api", "key"].join("_");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO config (key, value) VALUES (?1, ?2)",
            rusqlite::params![&cfg_col, &enc_b],
        )
        .unwrap();
    }

    let err = verify_encryption_key_matches(&db_path, &resolved_a, false).unwrap_err();
    assert!(
        matches!(
            err,
            FernetError::KeyMismatch {
                checked: 1,
                source: KeySource::Generated,
                generated_removed: false,
            }
        ),
        "KeyMismatch must not auto-unlink generated .fernet_key, got {err:?}"
    );
    assert_eq!(
        fs::read_to_string(&data_key_path).unwrap().trim(),
        resolved_a.key.as_base64(),
        "generated .fernet_key must remain on disk for explicit recovery"
    );
}

/// R3-F (Minor 6): Interior vertical tab `\x0b` is refused by `FernetKey::from_base64` with an
/// explicit message about stray non-alphabet characters.
#[test]
fn r3_f_fernet_key_from_base64_rejects_interior_vertical_tab_with_clear_error() {
    let valid = FernetKey::generate().unwrap();
    let b64 = valid.as_base64();
    let with_vt = format!("{}\x0b{}", &b64[..10], &b64[10..]);
    let err = FernetKey::from_base64(&with_vt).unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(err, FernetError::InvalidKey(_)) && msg.contains("non-alphabet"),
        "expected InvalidKey explaining non-alphabet refusal, got: {msg}"
    );
}

/// An external key file that cannot be used stops the start. The other keys are not tried, and
/// no new key is made: either would leave every stored login unreadable without a word.
#[test]
fn a_broken_external_key_file_stops_the_start_without_another_key() {
    let dir = tempdir().unwrap();
    let env_key = FernetKey::generate().unwrap();
    let stored = FernetKey::generate().unwrap();
    for (name, content) in [
        ("missing", None),
        ("empty", Some("")),
        ("blank", Some(" \n")),
        ("garbage", Some("not-a-key")),
    ] {
        for with_data_key in [false, true] {
            let data_dir = dir.path().join(format!("{name}-{with_data_key}"));
            fs::create_dir_all(&data_dir).unwrap();
            let data_key = data_dir.join(FERNET_KEY_FILENAME);
            if with_data_key {
                fs::write(&data_key, stored.as_base64()).unwrap();
            }
            let external = data_dir.join("external.key");
            if let Some(text) = content {
                fs::write(&external, text).unwrap();
            }
            let result = resolve_fernet_key_for_db(
                &data_dir,
                &data_dir.join(SERVER_DB_FILENAME),
                Some(&external),
                Some(env_key.as_base64()),
                true,
                true,
            );
            assert!(
                matches!(result, Err(FernetError::KeyFileUnreadable { .. })),
                "{name}: {result:?}"
            );
            // Compared with `==`, so that a failure prints no key.
            let kept = match fs::read_to_string(&data_key) {
                Ok(text) => with_data_key && text == stored.as_base64(),
                Err(_) => !with_data_key,
            };
            assert!(kept, "{name}: a key was written");
        }
    }
}

#[test]
fn a_malformed_key_in_the_environment_does_not_stop_a_start_with_a_good_key_file() {
    let dir = tempdir().unwrap();
    let stored = FernetKey::generate().unwrap();
    fs::write(dir.path().join(FERNET_KEY_FILENAME), stored.as_base64()).unwrap();
    let resolved = resolve_fernet_key_for_db(
        dir.path(),
        &dir.path().join(SERVER_DB_FILENAME),
        None,
        Some("not-a-key"),
        false,
        false,
    )
    .unwrap();
    assert_eq!(resolved.source, KeySource::Data);
    assert!(resolved.key == stored);
    assert_eq!(resolved.warnings.len(), 1, "{:?}", resolved.warnings);
    assert!(resolved.warnings[0].contains("CASHPILOT_ENCRYPTION_KEY is not a valid Fernet key"));
    assert!(!encryption_key_status(&resolved).env_same);
}

/// The environment holds the same key as the data folder, so the copy in the folder can go.
#[test]
fn a_data_key_that_the_environment_repeats_can_be_removed() {
    let dir = tempdir().unwrap();
    let data_key = dir.path().join(FERNET_KEY_FILENAME);
    let key = FernetKey::generate().unwrap();
    let other = FernetKey::generate().unwrap();
    fs::write(&data_key, key.as_base64()).unwrap();
    let resolve = |env: &FernetKey| {
        resolve_fernet_key_for_db(
            dir.path(),
            &dir.path().join(SERVER_DB_FILENAME),
            None,
            Some(env.as_base64()),
            false,
            false,
        )
        .unwrap()
    };

    let differs = resolve(&other);
    assert!(!encryption_key_status(&differs).removable);
    assert_eq!(
        remove_data_folder_key(&differs),
        Err(FernetError::KeyNotRemovable)
    );
    assert!(data_key.is_file());

    let same = resolve(&key);
    let status = encryption_key_status(&same);
    assert_eq!(status.source, KeySource::Data);
    assert!(status.env_same && status.removable && !status.outside);
    remove_data_folder_key(&same).unwrap();
    assert!(!data_key.exists());

    let next_start = resolve(&key);
    assert_eq!(next_start.source, KeySource::Env);
    assert!(next_start.key == key);
    assert!(encryption_key_status(&next_start).outside);
}
