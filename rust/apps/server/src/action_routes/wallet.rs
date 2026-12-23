//! Wallet seed-file selection, BIP-39 validation, and Desktop phrase retention
//! (`app/main.py:5740`, `6290-6382`, `8106-8120`; `app/wallet_seed.py`; `app/database.py:3549-3602`).
use super::*;
use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const FEATURE: &str = "wallet_seed_file";
const SIA_WORDS: usize = 12;
const UNKNOWN_WALLET_WORKER: i64 = 0;

#[derive(Deserialize, Clone, Debug)]
pub(crate) struct WalletSeedChoice {
    pub(crate) mode: String,
    #[serde(default)]
    pub(crate) phrase: Option<String>,
}

pub(crate) fn seed_key(svc: &Value) -> Option<&str> {
    for var in rows(&svc["docker"]["env"]) {
        if var.get("seed_file").is_some_and(Value::is_object)
            && let Some(k) = var
                .get("key")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            return Some(k);
        }
    }
    None
}

pub(crate) fn normalize(phrase: &str) -> String {
    phrase
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn wordlist() -> &'static BTreeMap<&'static str, u16> {
    static WORDS: OnceLock<BTreeMap<&'static str, u16>> = OnceLock::new();
    WORDS.get_or_init(|| {
        include_str!("../../../../crates/docker-engine/src/english.txt")
            .split_whitespace()
            .enumerate()
            .map(|(i, w)| (w, i as u16))
            .collect()
    })
}

pub(crate) fn phrase_problem(phrase: &str, words: usize, locale: &str) -> Option<String> {
    let normalized = normalize(phrase);
    let found: Vec<&str> = normalized.split(' ').filter(|w| !w.is_empty()).collect();
    if found.len() != words {
        return Some(tr(
            locale,
            "err.wallet_seed.phrase_word_count",
            json!({"words": words, "n": found.len()}),
        ));
    }
    let list = wordlist();
    let unknown: Vec<String> = found
        .iter()
        .enumerate()
        .filter(|(_, w)| !list.contains_key(*w))
        .map(|(n, _)| (n + 1).to_string())
        .collect();
    if !unknown.is_empty() {
        return Some(tr(
            locale,
            "err.wallet_seed.not_bip39_words",
            json!({"n": unknown.len(), "list": unknown.join(", ")}),
        ));
    }
    if words == SIA_WORDS {
        let mut bits = [0u8; 17];
        let mut pos = 0usize;
        for word in &found {
            let Some(&index) = list.get(word) else {
                return Some(tr(locale, "err.wallet_seed.phrase_checksum", Value::Null));
            };
            for b in (0..=10).rev() {
                if (index >> b) & 1 == 1 {
                    bits[pos / 8] |= 0x80 >> (pos % 8);
                }
                pos += 1;
            }
        }
        let sum = Sha256::digest(&bits[..16]);
        if sum[0] >> 4 != bits[16] >> 4 {
            return Some(tr(locale, "err.wallet_seed.phrase_checksum", Value::Null));
        }
    }
    None
}

pub(crate) fn desktop_refusal_error(
    svc: Option<&Value>,
    locale: &str,
    removed: bool,
    retained: bool,
) -> ApiError {
    let name = svc
        .and_then(|s| s["name"].as_str().filter(|v| !v.is_empty()))
        .or_else(|| svc.and_then(|s| s["slug"].as_str().filter(|v| !v.is_empty())))
        .unwrap_or("This service");
    let mut detail = tr(
        locale,
        "api.runs_only_machine_holds_wallet",
        json!({"name": name}),
    );
    if retained {
        detail.push_str(
            " CashPilotClub kept a saved seed phrase because it could be your only copy. If the wallet is in CashPilotClub Desktop, use \"Reveal seed phrase\" there to see it. To clear the saved copy, choose \"Use a wallet I already have\" and enter the phrase.",
        );
    } else if removed {
        detail.push_str(" CashPilotClub cleared the saved seed phrase that you supplied.");
    }
    ApiError::new(StatusCode::CONFLICT, detail)
}

pub(crate) fn desktop_refusal_with_recovery(
    svc: Option<&Value>,
    locale: &str,
    recovery: &str,
) -> ApiError {
    let name = svc
        .and_then(|s| s["name"].as_str().filter(|v| !v.is_empty()))
        .or_else(|| svc.and_then(|s| s["slug"].as_str().filter(|v| !v.is_empty())))
        .unwrap_or("This service");
    let mut detail = tr(
        locale,
        "api.runs_only_machine_holds_wallet",
        json!({"name": name}),
    );
    detail.push_str(recovery);
    ApiError::new(StatusCode::CONFLICT, detail)
}

fn unquote_plus_once(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| -> Option<u8> {
                    match b {
                        b'0'..=b'9' => Some(b - b'0'),
                        b'a'..=b'f' => Some(b - b'a' + 10),
                        b'A'..=b'F' => Some(b - b'A' + 10),
                        _ => None,
                    }
                };
                if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn unescape_lossy(run: &str) -> String {
    let bytes = run.as_bytes();
    let (mut units, mut i) = (Vec::new(), 1);
    while i < bytes.len() {
        if bytes[i] == b'u' {
            units.push(u16::from_str_radix(&run[i + 1..i + 5], 16).unwrap_or(0xFFFD));
            i += 6;
        } else {
            units.push(match bytes[i] {
                b'b' => 8,
                b'f' => 12,
                b'n' => 10,
                b'r' => 13,
                b't' => 9,
                c => c.into(),
            });
            i += 2;
        }
    }
    String::from_utf16_lossy(&units)
}

pub(crate) fn decode_phrase_text(text: &str) -> String {
    static JSON_ESCAPES: OnceLock<regex::Regex> = OnceLock::new();
    let re = JSON_ESCAPES.get_or_init(|| {
        regex::Regex::new(r#"(?:\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))+"#)
            .expect("valid json escape regex")
    });
    let mut cur = text.to_owned();
    for _ in 0..8 {
        let unquoted = unquote_plus_once(&cur);
        let next = re
            .replace_all(&unquoted, |caps: &regex::Captures<'_>| {
                serde_json::from_str::<String>(&format!("\"{}\"", &caps[0]))
                    .unwrap_or_else(|_| unescape_lossy(&caps[0]))
            })
            .into_owned();
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
}

pub(crate) fn phrase_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphabetic() {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn valid_bip39_checksum(indices: &[u16]) -> bool {
    let total_bits = indices.len() * 11;
    let checksum_bits = total_bits / 33;
    let entropy_bits = total_bits - checksum_bits;
    if !entropy_bits.is_multiple_of(8) || checksum_bits == 0 || checksum_bits > 8 {
        return false;
    }
    let total_bytes = total_bits.div_ceil(8);
    let mut buf = vec![0u8; total_bytes];
    let mut bit_pos = 0usize;
    for &idx in indices {
        for shift in (0..11).rev() {
            if ((idx >> shift) & 1) != 0 {
                buf[bit_pos / 8] |= 1 << (7 - (bit_pos % 8));
            }
            bit_pos += 1;
        }
    }
    let entropy_len = entropy_bits / 8;
    let digest = Sha256::digest(&buf[..entropy_len]);
    let expected = digest[0] >> (8 - checksum_bits);
    let mut actual = 0u8;
    for b in 0..checksum_bits {
        let p = entropy_bits + b;
        let bit = (buf[p / 8] >> (7 - (p % 8))) & 1;
        actual = (actual << 1) | bit;
    }
    actual == expected
}

pub(crate) fn contains_pasted_phrase(text: &str) -> bool {
    const BIP39_LENGTHS: &[usize] = &[12, 15, 18, 21, 24];
    let decoded = decode_phrase_text(text);
    let list = wordlist();
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in decoded.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphabetic() {
            cur.push(ch);
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    let indices: Vec<Option<u16>> = words
        .iter()
        .map(|w| list.get(w.as_str()).copied())
        .collect();
    if contains_checked_phrase(&indices, BIP39_LENGTHS, valid_bip39_checksum) {
        return true;
    }
    contains_legacy_sia_phrase(&words)
}

fn contains_checked_phrase(
    indices: &[Option<u16>],
    lengths: &[usize],
    valid_checksum: fn(&[u16]) -> bool,
) -> bool {
    let mut run = 0usize;
    for end in 1..=indices.len() {
        if indices[end - 1].is_some() {
            run += 1;
        } else {
            run = 0;
        }
        for &len in lengths {
            if len > run {
                break;
            }
            let slice: Vec<u16> = indices[end - len..end].iter().flatten().copied().collect();
            if slice.len() == len && valid_checksum(&slice) {
                return true;
            }
        }
    }
    false
}

const LEGACY_SIA_BASE: u32 = 1626;
const LEGACY_SIA_LENGTHS: &[usize] = &[28, 29];

fn legacy_sia_wordlist() -> &'static BTreeMap<&'static str, u16> {
    static PREFIXES: OnceLock<BTreeMap<&'static str, u16>> = OnceLock::new();
    PREFIXES.get_or_init(|| {
        let mut map = BTreeMap::new();
        let mut count = 0usize;
        for line in include_str!("sia_legacy_english.txt").lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            map.insert(&line[..3], count as u16);
            count += 1;
        }
        assert_eq!(count, LEGACY_SIA_BASE as usize);
        assert_eq!(map.len(), LEGACY_SIA_BASE as usize);
        map
    })
}

fn contains_legacy_sia_phrase(words: &[String]) -> bool {
    if words.len() < LEGACY_SIA_LENGTHS[0] {
        return false;
    }
    let list = legacy_sia_wordlist();
    let indices: Vec<Option<u16>> = words
        .iter()
        .map(|w| {
            if (3..=12).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_lowercase()) {
                list.get(&w[..3]).copied()
            } else {
                None
            }
        })
        .collect();
    contains_checked_phrase(&indices, LEGACY_SIA_LENGTHS, valid_legacy_sia_checksum)
}

fn valid_legacy_sia_checksum(indices: &[u16]) -> bool {
    use num_bigint::BigUint;
    let base = BigUint::from(LEGACY_SIA_BASE);
    let mut packed = BigUint::ZERO;
    for &idx in indices.iter().rev() {
        packed = packed * &base + BigUint::from(u32::from(idx) + 1);
    }
    let b256 = BigUint::from(256u32);
    let one = BigUint::from(1u32);
    let mut data = Vec::with_capacity(40);
    while packed > BigUint::ZERO {
        let shifted = &packed - &one;
        let q = &shifted / &b256;
        let r = &shifted % &b256;
        let byte = r.to_bytes_le().first().copied().unwrap_or(0);
        data.push(byte);
        packed = q;
    }
    if data.len() != 38 {
        return false;
    }
    let key: &[u8; 32] = data[..32].try_into().expect("32-byte legacy Sia entropy");
    blake2b_256(key)[..6] == data[32..]
}

fn blake2b_256(input: &[u8; 32]) -> [u8; 32] {
    const IV: [u64; 8] = [
        0x6a09_e667_f3bc_c908,
        0xbb67_ae85_84ca_a73b,
        0x3c6e_f372_fe94_f82b,
        0xa54f_f53a_5f1d_36f1,
        0x510e_527f_ade6_82d1,
        0x9b05_688c_2b3e_6c1f,
        0x1f83_d9ab_fb41_bd6b,
        0x5be0_cd19_137e_2179,
    ];
    const SIGMA: [[usize; 16]; 10] = [
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
        [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
        [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
        [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
        [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
        [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
        [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
        [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
        [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
    ];
    let mut h = IV;
    h[0] ^= 0x0101_0000 ^ 32;
    let mut block = [0u8; 128];
    block[..input.len()].copy_from_slice(input);
    let mut m = [0u64; 16];
    for (i, word) in m.iter_mut().enumerate() {
        *word = u64::from_le_bytes(block[i * 8..i * 8 + 8].try_into().unwrap());
    }
    let mut v = [0u64; 16];
    v[..8].copy_from_slice(&h);
    v[8..].copy_from_slice(&IV);
    v[12] ^= input.len() as u64;
    v[14] = !v[14];
    let g = |v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64| {
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
        v[d] = (v[d] ^ v[a]).rotate_right(32);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(24);
        v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
        v[d] = (v[d] ^ v[a]).rotate_right(16);
        v[c] = v[c].wrapping_add(v[d]);
        v[b] = (v[b] ^ v[c]).rotate_right(63);
    };
    for r in 0..12 {
        let s = &SIGMA[r % 10];
        g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
        g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
        g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
        g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
        g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
        g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
        g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
        g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
    }
    for i in 0..8 {
        h[i] ^= v[i] ^ v[i + 8];
    }
    let mut out = [0u8; 32];
    for (i, word) in h[..4].iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn field_norm(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn push_phrase(raw: &str, out: &mut BTreeSet<String>) {
    let words = phrase_words(&decode_phrase_text(raw));
    if !words.is_empty() {
        out.insert(format!(" {} ", words.join(" ")));
    }
}

fn collect_wallet_phrases_in_value(
    val: &Value,
    wallet_fields: &std::collections::HashSet<String>,
    out: &mut BTreeSet<String>,
) {
    match val {
        Value::Object(map) => {
            for (k, child) in map {
                if wallet_fields.contains(&field_norm(k)) {
                    let phrase = match child {
                        Value::Object(m) => m.get("phrase").and_then(Value::as_str),
                        Value::String(s) => Some(s.as_str()),
                        _ => None,
                    };
                    if let Some(sv) = phrase.filter(|s| !s.is_empty()) {
                        push_phrase(sv, out);
                    }
                }
                collect_wallet_phrases_in_value(child, wallet_fields, out);
            }
        }
        Value::Array(arr) => {
            for child in arr {
                collect_wallet_phrases_in_value(child, wallet_fields, out);
            }
        }
        _ => {}
    }
}

pub(crate) fn saved_wallet_phrases(
    store: &ServerStore,
    wallet_fields: &std::collections::HashSet<String>,
) -> rusqlite::Result<Vec<String>> {
    let mut out = BTreeSet::new();
    let collect_spec = |enc: &str, out: &mut BTreeSet<String>| {
        if enc.is_empty() {
            return;
        }
        let Ok(plain) = store.fernet().decrypt_value(enc) else {
            return;
        };
        let Ok(spec) = serde_json::from_str::<Value>(&plain) else {
            return;
        };
        if spec.is_object() {
            collect_wallet_phrases_in_value(&spec, wallet_fields, out);
        }
    };
    store.with_connection(|c| -> rusqlite::Result<()> {
        {
            let mut stmt = c.prepare("SELECT key, value FROM config")?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let key: String = r.get(0)?;
                let value: Option<String> = r.get(1)?;
                if let Some(val) = value.filter(|s| !s.is_empty()) {
                    let norm = field_norm(&key);
                    if wallet_fields.iter().any(|suffix| norm.ends_with(suffix))
                        && let Ok(plain) = store.fernet().decrypt_value(&val)
                    {
                        push_phrase(&plain, &mut out);
                    }
                }
            }
        }
        for sql in [
            "SELECT spec_encrypted FROM deployments WHERE spec_encrypted <> ''",
            "SELECT env_vars_encrypted FROM deployments WHERE env_vars_encrypted <> ''",
            "SELECT spec_encrypted FROM deployment_specs",
            "SELECT prior_spec_encrypted FROM deployment_specs WHERE prior_spec_encrypted IS NOT NULL",
        ] {
            let mut stmt = c.prepare(sql)?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                if let Some(enc) = r.get::<_, Option<String>>(0)? {
                    collect_spec(&enc, &mut out);
                }
            }
        }
        let mut stmt = c.prepare("SELECT phrases_encrypted FROM retained_wallet_phrases")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            if let Some(enc) = r.get::<_, Option<String>>(0)?
                && let Ok(plain) = store.fernet().decrypt_value(&enc)
                && let Ok(val) = serde_json::from_str::<Value>(&plain)
            {
                let items = val
                    .as_array()
                    .or_else(|| val.get("phrases").and_then(Value::as_array));
                if let Some(arr) = items {
                    for item in arr.iter().filter_map(Value::as_str) {
                        push_phrase(item, &mut out);
                    }
                }
            }
        }
        Ok(())
    })?;
    Ok(out.into_iter().collect())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decide(
    svc: &Value,
    is_custom: bool,
    choice: Option<&WalletSeedChoice>,
    is_desktop: bool,
    features: &[String],
    posted_env: &HashMap<String, String>,
    recorded_env: &HashMap<String, String>,
    locale: &str,
) -> Result<(Option<String>, Option<Value>), ApiError> {
    if is_custom {
        return Ok((None, None));
    }
    let Some(key) = seed_key(svc) else {
        return Ok((None, None));
    };
    if is_desktop {
        return Err(desktop_refusal_error(Some(svc), locale, false, false));
    }
    let capable = features.iter().any(|f| f == FEATURE);
    let posted = posted_env
        .get(key)
        .map(|s| normalize(s))
        .unwrap_or_default();
    let legacy = recorded_env
        .get(key)
        .map(|s| normalize(s))
        .unwrap_or_default();
    if !capable {
        if choice.is_none() && (!posted.is_empty() || !legacy.is_empty()) {
            return Ok((Some(key.to_owned()), None));
        }
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            tr(locale, "api.worker_too_old_keep_wallet", Value::Null),
        ));
    }
    let own = match choice {
        Some(c) if c.mode == "import" => c.phrase.as_deref().map(normalize).unwrap_or_default(),
        _ => posted,
    };
    let wanted = if !legacy.is_empty() {
        if !own.is_empty() && own != legacy {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                json!({
                    "error": "wallet_exists",
                    "message": tr(locale, "api.node_already_runs_another_wallet", Value::Null),
                }),
            ));
        }
        json!({"mode": "migrate", "phrase": legacy})
    } else if !own.is_empty() {
        json!({"mode": "import", "phrase": own})
    } else if let Some(c) = choice {
        if !matches!(c.mode.as_str(), "generate" | "import" | "keep") {
            return Err(ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                tr(
                    locale,
                    "err.wallet_seed.unknown_wallet_choice_nothing_deployed",
                    Value::Null,
                ),
            ));
        }
        json!({"mode": c.mode})
    } else {
        json!({"mode": "keep"})
    };
    if wanted["mode"] == "import" {
        let phrase = wanted["phrase"].as_str().unwrap_or("");
        if let Some(problem) = phrase_problem(phrase, SIA_WORDS, locale) {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                json!({
                    "error": "wallet_phrase",
                    "message": tr(locale, "api.nothing_deployed", json!({"problem": problem})),
                }),
            ));
        }
    }
    Ok((Some(key.to_owned()), Some(wanted)))
}

fn legacy_phrase(store: &ServerStore, encrypted: Option<&str>, key: &str) -> Option<String> {
    let enc = encrypted.filter(|s| !s.is_empty())?;
    let plain = store.fernet().decrypt_value(enc).ok()?;
    let spec: Value = serde_json::from_str(&plain).ok()?;
    let val = spec.get("env")?.get(key)?.as_str()?;
    let norm = normalize(val);
    (!norm.is_empty()).then_some(norm)
}

fn read_retained(
    tx: &Transaction<'_>,
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
) -> rusqlite::Result<BTreeSet<String>> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT phrases_encrypted FROM retained_wallet_phrases WHERE slug = ?1 AND worker_id = ?2",
            params![slug, worker_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(enc) = raw else {
        return Ok(BTreeSet::new());
    };
    let Ok(plain) = store.fernet().decrypt_value(&enc) else {
        return Ok(BTreeSet::new());
    };
    let Ok(val) = serde_json::from_str::<Value>(&plain) else {
        return Ok(BTreeSet::new());
    };
    Ok(val["phrases"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default())
}

fn retain_phrases(
    tx: &Transaction<'_>,
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    phrases: &BTreeSet<String>,
) -> rusqlite::Result<()> {
    if phrases.is_empty() {
        return Ok(());
    }
    let mut saved = read_retained(tx, store, slug, worker_id)?;
    let before = saved.len();
    for p in phrases {
        saved.insert(p.clone());
    }
    if saved.len() > before || before == 0 {
        let sorted: Vec<String> = saved.into_iter().collect();
        let blob = store
            .fernet()
            .encrypt_value(&json!({"phrases": sorted}).to_string())
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        tx.execute(
            "INSERT OR REPLACE INTO retained_wallet_phrases (slug, worker_id, phrases_encrypted) VALUES (?1, ?2, ?3)",
            params![slug, worker_id, blob],
        )?;
    }
    Ok(())
}

/// Port of `app/database.py:_keep_removed_wallet` (`database.py:3584-3602`).
pub(super) fn keep_removed_wallet(
    tx: &Transaction<'_>,
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    key: &str,
) -> rusqlite::Result<()> {
    let worker_specs: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT spec_encrypted, prior_spec_encrypted FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2",
            params![slug, worker_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let mut worker_phrases = BTreeSet::new();
    let mut worker_blobs = Vec::new();
    if let Some((spec_enc, prior_enc)) = worker_specs {
        if let Some(p) = legacy_phrase(store, spec_enc.as_deref(), key) {
            worker_phrases.insert(p);
        }
        if let Some(p) = legacy_phrase(store, prior_enc.as_deref(), key) {
            worker_phrases.insert(p);
        }
        if let Some(s) = spec_enc {
            worker_blobs.push(s);
        }
        if let Some(s) = prior_enc {
            worker_blobs.push(s);
        }
    }

    let fleet: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT container_id, spec_encrypted FROM deployments WHERE slug = ?1",
            [slug],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((cid, fleet_enc)) = fleet
        && let Some(phrase) = legacy_phrase(store, fleet_enc.as_deref(), key)
    {
        let prefix = cid.as_deref().unwrap_or("");
        let mut owners = BTreeSet::new();
        if prefix.len() >= 12 {
            let mut stmt = tx.prepare("SELECT id, containers FROM workers")?;
            let mut rows_iter = stmt.query([])?;
            while let Some(row) = rows_iter.next()? {
                let wid: i64 = row.get(0)?;
                let raw: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
                if let Ok(Value::Array(list)) = serde_json::from_str::<Value>(&raw)
                    && list.iter().any(|entry| {
                        entry["slug"] == slug
                            && entry["container_id"]
                                .as_str()
                                .is_some_and(|id| id.len() >= 12 && prefix.starts_with(id))
                    })
                {
                    owners.insert(wid);
                }
            }
        }
        if (owners.len() == 1 && owners.contains(&worker_id))
            || (owners.is_empty()
                && fleet_enc
                    .as_ref()
                    .is_some_and(|fe| worker_blobs.contains(fe)))
        {
            worker_phrases.insert(phrase);
        } else {
            let owner = if owners.len() == 1 {
                owners
                    .iter()
                    .next()
                    .copied()
                    .unwrap_or(UNKNOWN_WALLET_WORKER)
            } else {
                UNKNOWN_WALLET_WORKER
            };
            let mut other_set = BTreeSet::new();
            other_set.insert(phrase);
            retain_phrases(tx, store, slug, owner, &other_set)?;
        }
    }
    retain_phrases(tx, store, slug, worker_id, &worker_phrases)
}

pub(super) fn seed_to_keep(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    delete_volumes: bool,
) -> Option<String> {
    if delete_volumes {
        return None;
    }
    let cat = load_catalog();
    let svc = cat.get(slug)?;
    let key = seed_key(svc.data())?;
    let worker = load_worker(store, worker_id)?;
    worker.is_desktop().then(|| key.to_owned())
}

/// Port of `app/database.py:_keep_legacy_fleet_wallet` (`database.py:3264-3297`).
/// Called inside `save_deployment_records` before overwriting `deployments`.
pub(super) fn keep_legacy_fleet_wallet(
    tx: &Transaction<'_>,
    store: &ServerStore,
    slug: &str,
    key: &str,
    worker_id: i64,
) -> rusqlite::Result<()> {
    let fleet: Option<(Option<String>, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT container_id, spec_encrypted, deployed_at FROM deployments WHERE slug = ?1",
            [slug],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((cid, fleet_enc, deployed_at)) = fleet else {
        return Ok(());
    };
    let Some(phrase) = legacy_phrase(store, fleet_enc.as_deref(), key) else {
        return Ok(());
    };
    let prefix = cid.as_deref().unwrap_or("");
    let mut owners = BTreeSet::new();
    if prefix.len() >= 12 {
        let mut stmt = tx.prepare("SELECT id, containers FROM workers")?;
        let mut rows_iter = stmt.query([])?;
        while let Some(row) = rows_iter.next()? {
            let wid: i64 = row.get(0)?;
            let raw: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
            if let Ok(Value::Array(list)) = serde_json::from_str::<Value>(&raw)
                && list.iter().any(|entry| {
                    entry["slug"] == slug
                        && entry["container_id"]
                            .as_str()
                            .is_some_and(|id| id.len() >= 12 && prefix.starts_with(id))
                })
            {
                owners.insert(wid);
            }
        }
    }
    let owner = if owners.len() == 1 {
        let single = owners
            .iter()
            .next()
            .copied()
            .unwrap_or(UNKNOWN_WALLET_WORKER);
        let spec: Option<(Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT spec_encrypted, prior_spec_encrypted FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2",
                params![slug, single],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if spec.is_none() {
            if let Some(enc) = fleet_enc.as_deref() {
                tx.execute(
                    "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES (?1, ?2, ?3, COALESCE(?4, datetime('now')))",
                    params![slug, single, enc, deployed_at],
                )?;
            }
            return Ok(());
        }
        let (cur_enc, prior_enc) = spec.unwrap_or((None, None));
        let cur_matches =
            legacy_phrase(store, cur_enc.as_deref(), key).as_deref() == Some(phrase.as_str());
        let prior_matches =
            legacy_phrase(store, prior_enc.as_deref(), key).as_deref() == Some(phrase.as_str());
        if (single == worker_id && cur_matches)
            || (single != worker_id && (cur_matches || prior_matches))
        {
            return Ok(());
        }
        single
    } else {
        let cur_enc: Option<String> = tx
            .query_row(
                "SELECT spec_encrypted FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2",
                params![slug, worker_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if owners.is_empty() && cur_enc.is_some() && cur_enc == fleet_enc {
            return Ok(());
        }
        UNKNOWN_WALLET_WORKER
    };
    let mut set = BTreeSet::new();
    set.insert(phrase);
    retain_phrases(tx, store, slug, owner, &set)
}

fn without_env_key(
    store: &ServerStore,
    encrypted: Option<&str>,
    key: &str,
    confirmed: Option<&str>,
) -> (Option<String>, bool) {
    let Some(enc) = encrypted.filter(|s| !s.is_empty()) else {
        return (None, false);
    };
    let Ok(plain) = store.fernet().decrypt_value(enc) else {
        return (None, false);
    };
    let Ok(mut spec) = serde_json::from_str::<Value>(&plain) else {
        return (None, false);
    };
    let Some(env_obj) = spec.get_mut("env").and_then(Value::as_object_mut) else {
        return (None, false);
    };
    let Some(raw_val) = env_obj.get(key).and_then(Value::as_str) else {
        return (None, false);
    };
    let norm = normalize(raw_val);
    if norm.is_empty() {
        return (None, false);
    }
    if let Some(conf) = confirmed
        && (conf.is_empty() || norm != conf)
    {
        return (None, true);
    }
    env_obj.remove(key);
    let Ok(new_enc) = store.fernet().encrypt_value(&spec.to_string()) else {
        return (None, false);
    };
    (Some(new_enc), false)
}

fn fleet_container_owners(
    tx: &Transaction<'_>,
    slug: &str,
    recorded_id: &str,
) -> rusqlite::Result<BTreeSet<i64>> {
    let mut owners = BTreeSet::new();
    if recorded_id.is_empty() {
        return Ok(owners);
    }
    let mut stmt = tx.prepare("SELECT id, containers FROM workers")?;
    let mut rows_iter = stmt.query([])?;
    while let Some(row) = rows_iter.next()? {
        let wid: i64 = row.get(0)?;
        let raw: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
        if let Ok(Value::Array(list)) = serde_json::from_str::<Value>(&raw)
            && list.iter().any(|entry| {
                entry["slug"] == slug
                    && entry["container_id"]
                        .as_str()
                        .is_some_and(|id| id.len() >= 12 && recorded_id.starts_with(id))
            })
        {
            owners.insert(wid);
        }
    }
    Ok(owners)
}

fn read_retained_phrases(
    tx: &Transaction<'_>,
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
) -> rusqlite::Result<Vec<String>> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT phrases_encrypted FROM retained_wallet_phrases WHERE slug = ?1 AND worker_id = ?2",
            params![slug, worker_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(enc) = existing.filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let Ok(plain) = store.fernet().decrypt_value(&enc) else {
        return Ok(Vec::new());
    };
    let Ok(val) = serde_json::from_str::<Value>(&plain) else {
        return Ok(Vec::new());
    };
    Ok(val["phrases"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(normalize)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default())
}

fn write_retained_phrases(
    tx: &Transaction<'_>,
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    phrases: &[String],
) -> rusqlite::Result<()> {
    if phrases.is_empty() {
        tx.execute(
            "DELETE FROM retained_wallet_phrases WHERE slug = ?1 AND worker_id = ?2",
            params![slug, worker_id],
        )?;
        return Ok(());
    }
    let payload = json!({ "phrases": phrases }).to_string();
    let enc = store
        .fernet()
        .encrypt_value(&payload)
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    tx.execute(
        "INSERT OR REPLACE INTO retained_wallet_phrases (slug, worker_id, phrases_encrypted) VALUES (?1, ?2, ?3)",
        params![slug, worker_id, enc],
    )?;
    Ok(())
}

/// Port of `app/database.py:forget_env_value` (`database.py:7800-7865`).
pub(super) fn forget_env_value(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    key: &str,
    confirmed_wallet_seed: Option<&str>,
) -> rusqlite::Result<(bool, bool)> {
    let mut removed = false;
    let mut retained = false;
    store.with_connection_mut(|c| -> rusqlite::Result<()> {
        c.execute_batch("PRAGMA secure_delete = ON;")?;
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<(Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT spec_encrypted, prior_spec_encrypted FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2",
                params![slug, worker_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((ref cur_enc, ref prior_enc)) = row {
            let (new_cur, kept_cur) =
                without_env_key(store, cur_enc.as_deref(), key, confirmed_wallet_seed);
            let (new_prior, kept_prior) =
                without_env_key(store, prior_enc.as_deref(), key, confirmed_wallet_seed);
            retained |= kept_cur || kept_prior;
            if new_cur.is_some() || new_prior.is_some() {
                tx.execute(
                    "UPDATE deployment_specs SET spec_encrypted = COALESCE(?1, spec_encrypted), prior_spec_encrypted = COALESCE(?2, prior_spec_encrypted) WHERE slug = ?3 AND worker_id = ?4",
                    params![new_cur, new_prior, slug, worker_id],
                )?;
                removed = true;
            }
        }
        let fleet: Option<(Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT container_id, spec_encrypted FROM deployments WHERE slug = ?1",
                [slug],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((ref cid, ref fleet_enc)) = fleet {
            let belongs = if confirmed_wallet_seed.is_none() {
                true
            } else {
                let owners = fleet_container_owners(&tx, slug, cid.as_deref().unwrap_or(""))?;
                if !owners.is_empty() {
                    owners.len() == 1 && owners.contains(&worker_id)
                } else {
                    let blob = fleet_enc.as_deref().unwrap_or("");
                    blob.starts_with("enc:")
                        && row
                            .as_ref()
                            .and_then(|(cur, _)| cur.as_deref())
                            .is_some_and(|cur| cur == blob)
                }
            };
            if belongs {
                let (new_fleet, kept_fleet) =
                    without_env_key(store, fleet_enc.as_deref(), key, confirmed_wallet_seed);
                retained |= kept_fleet;
                if let Some(blob) = new_fleet {
                    tx.execute(
                        "UPDATE deployments SET spec_encrypted = ?1 WHERE slug = ?2",
                        params![blob, slug],
                    )?;
                    removed = true;
                }
            }
        }
        if let Some(conf) = confirmed_wallet_seed {
            for holder in [worker_id, UNKNOWN_WALLET_WORKER] {
                let mut phrases = read_retained_phrases(&tx, store, slug, holder)?;
                if !conf.is_empty() && phrases.iter().any(|p| p == conf) {
                    phrases.retain(|p| p != conf);
                    write_retained_phrases(&tx, store, slug, holder, &phrases)?;
                    removed = true;
                }
                if holder == worker_id && !phrases.is_empty() {
                    retained = true;
                }
            }
        }
        tx.commit()?;
        if removed || confirmed_wallet_seed.is_none() {
            match c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i64>(0)) {
                Ok(0) => {}
                Ok(_) => eprintln!("WAL checkpoint after forgetting {key} of {slug} was busy"),
                Err(err) => eprintln!("WAL checkpoint after forgetting {key} of {slug} failed: {err}"),
            }
        }
        Ok(())
    })?;
    Ok((removed, retained))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn make_valid_phrase(idx11: u16) -> String {
        let words: Vec<&str> = include_str!("../../../../crates/docker-engine/src/english.txt")
            .split_whitespace()
            .collect();
        let prefix = [words[idx11 as usize]; 11].join(" ");
        for last in &words {
            let cand = format!("{prefix} {last}");
            if phrase_problem(&cand, SIA_WORDS, "en").is_none() {
                return cand;
            }
        }
        panic!("no valid checksum word found");
    }

    fn expand(v: &Value, p1: &str, p2: &str) -> Value {
        match v {
            Value::String(s) => Value::String(s.replace("__P1__", p1).replace("__P2__", p2)),
            Value::Array(a) => Value::Array(a.iter().map(|x| expand(x, p1, p2)).collect()),
            Value::Object(m) => Value::Object(
                m.iter()
                    .map(|(k, x)| (k.clone(), expand(x, p1, p2)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    #[test]
    fn matches_3x_wallet_choice_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/deploy_parity/wallet_choice.json");
        let raw = std::fs::read_to_string(&path).expect("wallet_choice.json fixture");
        let cases: Vec<Value> = serde_json::from_str(&raw).expect("valid json");
        let cat = load_catalog();
        let p1 = make_valid_phrase(0);
        let p2 = make_valid_phrase(1);
        for case in cases {
            let case = expand(&case, &p1, &p2);
            let name = case["name"].as_str().unwrap();
            let slug = case["slug"].as_str().unwrap();
            let svc = cat.get(slug).unwrap().data();
            let choice: Option<WalletSeedChoice> = if case["choice"].is_null() {
                None
            } else {
                Some(serde_json::from_value(case["choice"].clone()).unwrap())
            };
            let features: Vec<String> = case["features"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect();
            let posted: HashMap<String, String> = case["posted_env"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect();
            let recorded: HashMap<String, String> = case["recorded_env"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect();
            let res = decide(
                svc,
                false,
                choice.as_ref(),
                case["is_desktop"].as_bool().unwrap(),
                &features,
                &posted,
                &recorded,
                "en",
            );
            if case["expected"]["ok"] == true {
                let (sk, wanted) = res.unwrap_or_else(|e| panic!("case {name} err: {e:?}"));
                let exp_sk = case["expected"]["seed_key"].as_str().map(str::to_owned);
                let exp_wanted = (!case["expected"]["wanted"].is_null())
                    .then(|| case["expected"]["wanted"].clone());
                assert_eq!(sk, exp_sk, "case {name} seed_key");
                assert_eq!(wanted, exp_wanted, "case {name} wanted");
            } else {
                let err = res.expect_err(&format!("case {name} expected err"));
                assert_eq!(
                    err.status.as_u16(),
                    case["expected"]["status"].as_u64().unwrap() as u16,
                    "case {name} status"
                );
                assert_eq!(err.detail, case["expected"]["detail"], "case {name} detail");
            }
        }
    }

    #[test]
    fn matches_3x_desktop_wallet_refusal_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/deploy_parity/d4_desktop_wallet.json");
        let raw = std::fs::read_to_string(&path).expect("d4_desktop_wallet.json fixture");
        let cases: Vec<Value> = serde_json::from_str(&raw).expect("valid json");
        let cat = load_catalog();
        for case in cases {
            let lang = case["lang"].as_str().unwrap();
            let slug = case["slug"].as_str().unwrap();
            let svc = cat.get(slug).unwrap().data();
            let err = decide(
                svc,
                false,
                None,
                true,
                &[],
                &HashMap::new(),
                &HashMap::new(),
                lang,
            )
            .expect_err("desktop deploy must be refused");
            assert_eq!(err.status.as_u16(), case["status"].as_u64().unwrap() as u16);
            assert_eq!(
                err.detail, case["detail"],
                "lang {lang} desktop refusal mismatch"
            );
        }
    }

    fn make_legacy_sia_phrase(entropy: [u8; 32]) -> String {
        use num_bigint::BigUint;
        let words: Vec<&str> = include_str!("sia_legacy_english.txt")
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        let checksum = blake2b_256(&entropy);
        let mut data = [0u8; 38];
        data[..32].copy_from_slice(&entropy);
        data[32..].copy_from_slice(&checksum[..6]);
        let b256 = BigUint::from(256u32);
        let base = BigUint::from(LEGACY_SIA_BASE);
        let one = BigUint::from(1u32);
        let mut n = BigUint::ZERO;
        for &b in data.iter().rev() {
            n = n * &b256 + BigUint::from(u32::from(b) + 1);
        }
        let mut out = Vec::new();
        while n > BigUint::ZERO {
            let shifted = &n - &one;
            let q = &shifted / &base;
            let r = &shifted % &base;
            let idx = r
                .to_bytes_le()
                .iter()
                .enumerate()
                .fold(0usize, |acc, (i, &b)| acc | ((b as usize) << (8 * i)));
            out.push(words[idx]);
            n = q;
        }
        out.join(" ")
    }

    #[test]
    fn legacy_sia_phrase_detected_and_invalid_rejected() {
        let mut ent29 = [0u8; 32];
        for (i, b) in ent29.iter_mut().enumerate() {
            *b = (i + 1) as u8;
        }
        let p29 = make_legacy_sia_phrase(ent29);
        assert_eq!(p29.split_whitespace().count(), 29);
        assert!(contains_pasted_phrase(&p29));
        let p29_short = p29
            .split_whitespace()
            .map(|w| &w[..3])
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            contains_pasted_phrase(&p29_short),
            "3-letter shortened legacy Sia words must be detected"
        );
        assert!(contains_pasted_phrase(&format!("prefix {p29} suffix")));
        let broken = p29.replacen(p29.split_whitespace().next().unwrap(), "abbey", 1);
        assert_ne!(broken, p29);
        assert!(!contains_pasted_phrase(&broken));

        let p28 = (0u8..=255)
            .map(|b| make_legacy_sia_phrase([b; 32]))
            .find(|p| p.split_whitespace().count() == 28)
            .expect("28-word legacy sia phrase");
        assert!(contains_pasted_phrase(&p28));
    }

    #[test]
    fn url_decoding_blocks_percent_encoded_phrase() {
        let phrase = make_valid_phrase(0);
        assert!(contains_pasted_phrase(&phrase.replace(' ', "%20")));
        assert!(contains_pasted_phrase(&phrase.replace(' ', "%2520")));
        assert!(contains_pasted_phrase(&phrase.replace('a', "%61")));
        assert!(contains_pasted_phrase(&phrase.replace('a', "%2561")));
    }

    #[test]
    fn decode_phrase_text_handles_json_and_url_escapes_and_leaves_broken_alone() {
        let bip39 = make_valid_phrase(0);
        let mut ent29 = [0u8; 32];
        for (i, b) in ent29.iter_mut().enumerate() {
            *b = (i + 1) as u8;
        }
        let sia29 = make_legacy_sia_phrase(ent29);

        // Each JSON escape form on BIP-39 and legacy Sia phrases.
        for sep in [
            r"\n", r"\t", r"\r", r"\b", r"\f", r"\/", r#"\" "#, r"\u0020",
        ] {
            assert!(
                contains_pasted_phrase(&bip39.replace(' ', sep)),
                "bip39 missed sep {sep:?}"
            );
            assert!(
                contains_pasted_phrase(&sia29.replace(' ', sep)),
                "sia29 missed sep {sep:?}"
            );
        }
        assert!(contains_pasted_phrase(&bip39.replace('a', r"\u0061")));
        assert!(contains_pasted_phrase(&sia29.replace('a', r"\u0061")));
        // Double-escaped JSON backslash + escape
        assert!(contains_pasted_phrase(&bip39.replace(' ', r"\\n")));
        assert!(contains_pasted_phrase(&sia29.replace(' ', r"\\t")));

        // Mixed with URL escapes (both orders: URL-encoded JSON escape and JSON-escaped URL escape).
        assert!(contains_pasted_phrase(&bip39.replace(' ', "%5Cn")));
        assert!(contains_pasted_phrase(&bip39.replace(' ', "%255Ct")));
        assert!(contains_pasted_phrase(
            &bip39.replace('a', r"\u0061").replace(' ', "+")
        ));
        assert!(contains_pasted_phrase(
            &sia29.replace('a', "%61").replace(' ', r"\u0020")
        ));

        // Non-JSON escapes stay untouched; valid escape runs decode lossily without panicking.
        assert_eq!(decode_phrase_text(r"\uD800"), "\u{FFFD}");
        assert_eq!(decode_phrase_text(r"\uDFFF"), "\u{FFFD}");
        assert_eq!(decode_phrase_text(r"\x41 \z \u006"), r"\x41 \z \u006");
        assert_eq!(
            decode_phrase_text(r"hello\uD800\nworld"),
            "hello\u{FFFD}\nworld"
        );
        assert_eq!(
            decode_phrase_text(r"hello\uD800 \nworld"),
            "hello\u{FFFD} \nworld"
        );
        assert!(contains_pasted_phrase(&bip39.replace(' ', r"\uD83D\n")));
    }

    #[test]
    fn contains_pasted_phrase_reads_kelvin_sign_as_k() {
        let phrase = "legal winner thank year wave sausage worth useful legal winner thank yellow";
        let with_kelvin = phrase.replace('k', "\u{212A}");
        assert_ne!(with_kelvin, phrase);
        assert!(contains_pasted_phrase(&with_kelvin));
    }
}
