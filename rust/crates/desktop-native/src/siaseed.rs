//! Port of Go `internal/siaseed`: checks a Sia wallet seed phrase and derives the
//! wallet's address (key index 0), on blake2b and ed25519 as Go re-implements it.
//! Nothing here logs a phrase or puts one in an error.

use crate::i18n::{Arg, t};
use blake2::Blake2b;
use blake2::digest::{Digest, consts::U32};
use sha2::{Sha256, Sha512};
use std::collections::HashMap;
use std::sync::OnceLock;

type Blake2b256 = Blake2b<U32>;

/// How many words a Sia phrase has. Go: siaseed.go:32.
pub const WORDS: usize = 12;

const ENGLISH_LIST: &str = include_str!("english.txt");

fn wordlist() -> &'static HashMap<&'static str, usize> {
    static INDEX: OnceLock<HashMap<&'static str, usize>> = OnceLock::new();
    INDEX.get_or_init(|| {
        ENGLISH_LIST
            .split_whitespace()
            .enumerate()
            .map(|(i, w)| (w, i))
            .collect()
    })
}

/// Go `Normalize` (siaseed.go:54-56): lowercase words, one space apart. Go's
/// `strings.Fields` splits on Unicode white space, as `split_whitespace` does.
pub fn normalize(phrase: &str) -> String {
    phrase
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Go `Problem` (siaseed.go:60-66): why phrase is not valid, or "".
pub fn problem(phrase: &str, words: usize) -> String {
    match entropy(phrase, words) {
        Ok(_) => String::new(),
        Err(e) => e,
    }
}

fn blake(data: &[u8]) -> [u8; 32] {
    let mut h = Blake2b256::new();
    h.update(data);
    h.finalize().into()
}

/// Go `entropy` (siaseed.go:69-106).
fn entropy(phrase: &str, words: usize) -> Result<[u8; 16], String> {
    if words != WORDS {
        return Err(t(
            "go.siaseed.onlyWords",
            &[("words", Arg::N(WORDS as i64))],
        ));
    }
    let normalized = normalize(phrase);
    let found: Vec<&str> = normalized.split_whitespace().collect();
    if found.len() != words {
        return Err(t(
            "go.siaseed.wordCount",
            &[
                ("want", Arg::N(words as i64)),
                ("got", Arg::N(found.len() as i64)),
            ],
        ));
    }
    let list = wordlist();
    let unknown: Vec<String> = found
        .iter()
        .enumerate()
        .filter(|(_, w)| !list.contains_key(**w))
        .map(|(n, _)| (n + 1).to_string())
        .collect();
    if !unknown.is_empty() {
        let sep = t("go.siaseed.wordSeparator", &[]);
        return Err(t(
            "go.siaseed.unknownWords",
            &[
                ("count", Arg::N(unknown.len() as i64)),
                ("words", Arg::S(&unknown.join(&sep))),
            ],
        ));
    }
    // 12 words x 11 bits = 132 bits: 128 of entropy, then 4 of checksum.
    let mut bits = [0u8; 17];
    let mut pos = 0usize;
    for word in &found {
        let index = list[*word];
        for b in (0..=10).rev() {
            if (index >> b) & 1 == 1 {
                bits[pos / 8] |= 0x80 >> (pos % 8);
            }
            pos += 1;
        }
    }
    let mut out = [0u8; 16];
    out.copy_from_slice(&bits[..16]);
    let sum = Sha256::digest(out);
    if sum[0] >> 4 != bits[16] >> 4 {
        return Err(t("go.siaseed.checksum", &[]));
    }
    Ok(out)
}

/// Go `Address` (siaseed.go:110-152): 76 hex characters, the unlock hash and its
/// 6-byte checksum.
pub fn address(phrase: &str) -> Result<String, String> {
    let ent = entropy(phrase, WORDS)?;
    let seed = blake(&ent);
    // KeyFromSeed: blake2b(seed || uint64le(index)) is the ed25519 seed.
    let mut buf = [0u8; 40];
    buf[..32].copy_from_slice(&seed);
    let key_seed = blake(&buf);
    // ed25519.NewKeyFromSeed: the public key is the clamped SHA-512 scalar times B.
    let h = Sha512::digest(key_seed);
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(&h[..32]);
    let public = curve25519_dalek::EdwardsPoint::mul_base_clamped(scalar)
        .compress()
        .to_bytes();

    let leaf = |data: &[u8]| {
        let mut v = Vec::with_capacity(data.len() + 1);
        v.push(0x00);
        v.extend_from_slice(data);
        blake(&v)
    };
    let node = |a: [u8; 32], b: [u8; 32]| {
        let mut v = Vec::with_capacity(65);
        v.push(0x01);
        v.extend_from_slice(&a);
        v.extend_from_slice(&b);
        blake(&v)
    };
    let mut specifier = [0u8; 16];
    specifier[..7].copy_from_slice(b"ed25519");
    let mut key = Vec::with_capacity(56);
    key.extend_from_slice(&specifier);
    key.extend_from_slice(&(public.len() as u64).to_le_bytes());
    key.extend_from_slice(&public);
    let root = node(
        node(leaf(&0u64.to_le_bytes()), leaf(&key)),
        leaf(&1u64.to_le_bytes()),
    );
    let checksum = blake(&root);
    Ok(hex::encode(root) + &hex::encode(&checksum[..6]))
}

/// Word indices of the BIP-39 test vectors (Go siaseed_test.go:14-21): all "the
/// first word" but the checksum word, a mixed phrase, and all "the last word".
#[cfg(test)]
pub(crate) const ALL_FIRST: [usize; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3];
#[cfg(test)]
pub(crate) const MIXED: [usize; 12] = [
    1019, 2015, 1790, 2039, 1983, 1533, 2031, 1919, 1019, 2015, 1790, 2040,
];
#[cfg(test)]
pub(crate) const ALL_LAST: [usize; 12] = [
    2047, 2047, 2047, 2047, 2047, 2047, 2047, 2047, 2047, 2047, 2047, 2037,
];

/// A phrase built from the word list at run time, for tests.
#[cfg(test)]
pub(crate) fn phrase_of(indices: &[usize]) -> String {
    let words: Vec<&str> = ENGLISH_LIST.split_whitespace().collect();
    indices
        .iter()
        .map(|i| words[*i])
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capitalized(w: &str) -> String {
        let mut c = w.chars();
        c.next()
            .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
            .unwrap_or_default()
    }

    // Go: siaseed_test.go:14-21, addresses derived by go.sia.tech/coreutils v0.25.4.
    // The phrases are built from the word list by index at run time, so no test
    // literal is shaped like a seed.
    fn vectors() -> [(String, &'static str); 3] {
        [
            (
                phrase_of(&ALL_FIRST),
                "a2a3773f76136bdb05a0ff79a0f4fcc2826436794f8db36db6408355c5ca32345002db43c2eb",
            ),
            (
                phrase_of(&MIXED),
                "5a7da9320b1d8cb37801eafa7065175df235be95096e401a187b5a98fda50428ef9e7566c29f",
            ),
            (
                phrase_of(&ALL_LAST),
                "d11e064b51f75444c2d0fc1083f9009cf87a8d21bb7a1c5d43cb87b6793544ea488908c3000d",
            ),
        ]
    }

    #[test]
    fn address_is_the_one_coreutils_derives() {
        for (phrase, want) in vectors() {
            assert_eq!(address(&phrase).unwrap(), want);
        }
    }

    // Go: siaseed_test.go:35-47.
    #[test]
    fn phrase_is_read_as_hostd_reads_it() {
        // The second vector, with its case and white space disturbed.
        let words: Vec<String> = phrase_of(&MIXED).split(' ').map(str::to_owned).collect();
        let messy = format!(
            "  {} {} {} {}\t{} {} {}\n{} {} ",
            capitalized(&words[0]),
            words[1].to_uppercase(),
            words[2],
            words[3],
            words[4],
            words[5],
            words[6],
            words[7],
            words[8..].join(" ")
        );
        assert_eq!(problem(&messy, WORDS), "");
        assert_eq!(address(&messy).unwrap(), vectors()[1].1);
        assert_eq!(normalize(&messy), vectors()[1].0);
    }

    // Go: siaseed_test.go:49-73, with the English messages in full.
    #[test]
    fn problem_names_what_is_wrong_without_repeating_a_word() {
        assert_eq!(
            problem("abandon abandon abandon", WORDS),
            "a seed phrase has 12 words; this one has 3"
        );
        assert_eq!(
            problem(&"abandon ".repeat(12), WORDS),
            "the words are all valid, but the phrase does not check out. One of them is probably wrong"
        );
        let mut words: Vec<String> = phrase_of(&ALL_FIRST)
            .split(' ')
            .map(str::to_owned)
            .collect();
        words[10] = "qwertyzz".into();
        assert_eq!(
            problem(&words.join(" "), WORDS),
            "word 11 is not a BIP-39 word. Check its spelling"
        );
        words[0] = "zzzz".into();
        assert_eq!(
            problem(&words.join(" "), WORDS),
            "words 1, 11 are not BIP-39 words. Check their spelling"
        );
        assert!(address(&"abandon ".repeat(12)).is_err());
        assert_eq!(
            problem(&vectors()[0].0, 24),
            "only 12-word phrases are supported"
        );
    }

    // Go: siaseed_test.go:76-84.
    #[test]
    fn wordlist_is_bip39_english() {
        // A Windows checkout may turn the file's line ends into CRLF; Go hashes the
        // LF file, and the parse splits on any white space.
        let lf = ENGLISH_LIST.replace("\r\n", "\n");
        assert_eq!(
            hex::encode(Sha256::digest(lf.as_bytes())),
            "2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda"
        );
        assert_eq!(wordlist().len(), 2048);
    }
}
