//! Pure BIP-39 English wordlist, wallet seed phrase validation and the phrase's place in a
//! node's config file, shared by `cashpilot-docker-engine` and `cashpilot-worker`.
//!
//! Nothing here ever logs or repeats a word of a seed phrase.
#![forbid(unsafe_code)]

mod file;

pub use file::add_phrase;

use std::{collections::BTreeMap, sync::OnceLock};

use sha2::{Digest, Sha256};

/// Words in a Sia phrase (`wallet_seed.py`, Go `siaseed.Words`).
pub const SIA_WORDS: usize = 12;

/// Valid BIP-39 English phrase lengths.
const BIP39_LENGTHS: &[usize] = &[12, 15, 18, 21, 24];

/// The 2048-word BIP-39 English wordlist mapped to 0..2047 indices.
pub fn wordlist() -> &'static BTreeMap<&'static str, u16> {
    static WORDS: OnceLock<BTreeMap<&'static str, u16>> = OnceLock::new();
    WORDS.get_or_init(|| {
        include_str!("english.txt")
            .split_whitespace()
            .enumerate()
            .map(|(i, w)| (w, i as u16))
            .collect()
    })
}

/// The phrase as hostd reads it: lowercase words, one space apart
/// (`app/wallet_seed.py:normalize`, Go `siaseed.Normalize`).
pub fn normalize_phrase(phrase: &str) -> String {
    phrase
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Why a node gets no new wallet: [`runs_as_root`] says no.
pub const NOT_ROOT: &str = "The node does not run as root, or CashPilotClub could not read which user it runs as, so the node might not be able to read the file with its wallet. Nothing was deployed.";

/// Whether a container runs as root. The file with a new wallet belongs to root and only its owner
/// can read it. `setting` is the user that the service sets for its container, and decides when it
/// names one. `image` is the user of the image: `Some("")` when the image names none, which is
/// root, and `None` when it could not be read, which is not taken for root.
pub fn runs_as_root(setting: Option<&str>, image: Option<&str>) -> bool {
    let Some(user) = setting.filter(|user| !user.is_empty()).or(image) else {
        return false;
    };
    let name = user.split(':').next().unwrap_or_default();
    name == "root" || name.bytes().all(|b| b == b'0')
}

/// Structured reason why a BIP-39 seed phrase is invalid. Never contains any word of the phrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhraseProblem {
    UnsupportedLength { expected: usize },
    WordCount { expected: usize, actual: usize },
    UnknownWords(Vec<usize>),
    InvalidChecksum,
}

/// Validate `phrase` as a BIP-39 English mnemonic of `words` words.
/// Returns `None` when valid, or a structured [`PhraseProblem`] (never repeating any word).
pub fn check_phrase(phrase: &str, words: usize) -> Option<PhraseProblem> {
    if !BIP39_LENGTHS.contains(&words) {
        return Some(PhraseProblem::UnsupportedLength { expected: words });
    }
    let normalized = normalize_phrase(phrase);
    let found: Vec<&str> = normalized.split(' ').filter(|w| !w.is_empty()).collect();
    if found.len() != words {
        return Some(PhraseProblem::WordCount {
            expected: words,
            actual: found.len(),
        });
    }
    let list = wordlist();
    let unknown: Vec<usize> = found
        .iter()
        .enumerate()
        .filter(|(_, w)| !list.contains_key(*w))
        .map(|(n, _)| n + 1)
        .collect();
    if !unknown.is_empty() {
        return Some(PhraseProblem::UnknownWords(unknown));
    }
    if !valid_checksum(&found, list) {
        return Some(PhraseProblem::InvalidChecksum);
    }
    None
}

fn valid_checksum(found: &[&str], list: &BTreeMap<&'static str, u16>) -> bool {
    let total_bits = found.len() * 11;
    let checksum_bits = total_bits / 33;
    let entropy_bytes = (total_bits - checksum_bits) / 8;
    let mut bits = vec![0u8; total_bits.div_ceil(8)];
    let mut pos = 0usize;
    for word in found {
        let index = list[word];
        for b in (0..=10).rev() {
            if (index >> b) & 1 == 1 {
                bits[pos / 8] |= 0x80 >> (pos % 8);
            }
            pos += 1;
        }
    }
    let sum = Sha256::digest(&bits[..entropy_bytes]);
    let expected = sum[0] >> (8 - checksum_bits);
    let actual = bits[entropy_bytes] >> (8 - checksum_bits);
    expected == actual
}

/// Why `phrase` is not a valid 12-word Sia BIP-39 phrase, or `""` (Go `siaseed.Problem`).
/// Never repeats a word of the phrase.
pub fn phrase_problem(phrase: &str, words: usize) -> String {
    if words != SIA_WORDS {
        return format!("only {SIA_WORDS}-word phrases are supported");
    }
    match check_phrase(phrase, words) {
        None => String::new(),
        Some(PhraseProblem::UnsupportedLength { .. }) => {
            format!("only {SIA_WORDS}-word phrases are supported")
        }
        Some(PhraseProblem::WordCount { expected, actual }) => {
            format!("a seed phrase has {expected} words; this one has {actual}")
        }
        Some(PhraseProblem::UnknownWords(unknown)) if unknown.len() == 1 => {
            format!(
                "word {} is not a BIP-39 word. Check its spelling",
                unknown[0]
            )
        }
        Some(PhraseProblem::UnknownWords(unknown)) => {
            let list = unknown
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            format!("words {list} are not BIP-39 words. Check their spelling")
        }
        Some(PhraseProblem::InvalidChecksum) => {
            "the words are all valid, but the phrase does not check out. One of them is probably wrong"
                .to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repeated(word: &str, last: &str) -> String {
        let mut words = vec![word; 11];
        words.push(last);
        words.join(" ")
    }

    #[test]
    fn root_has_a_name_a_number_or_nothing() {
        // Docker takes an empty name for user 0, also with a group behind it.
        for user in ["", "root", "0", "0:0", "0:1000", "root:root", ":", ":1000"] {
            assert!(runs_as_root(None, Some(user)), "{user:?}");
            assert!(runs_as_root(Some(user), Some("")), "{user:?}");
        }
        for user in ["1000", "1000:1000", "1000:0", "hostd", "rooty", "10", " "] {
            assert!(!runs_as_root(None, Some(user)), "{user:?}");
            assert!(!runs_as_root(Some(user), Some("")), "{user:?}");
        }
    }

    #[test]
    fn the_user_of_the_service_comes_before_the_one_of_the_image() {
        assert!(runs_as_root(Some("0:0"), Some("1000")));
        assert!(!runs_as_root(Some("1000"), Some("0:0")));
        // Docker takes an empty setting for none.
        assert!(!runs_as_root(Some(""), Some("1000")));
    }

    #[test]
    fn a_user_that_could_not_be_read_is_not_root() {
        assert!(!runs_as_root(None, None));
        assert!(!runs_as_root(Some(""), None));
        assert!(runs_as_root(Some("root"), None));
    }

    #[test]
    fn wordlist_hash_and_length_match_bip39_english() {
        let sum = Sha256::digest(include_str!("english.txt").as_bytes());
        assert_eq!(
            hex::encode(sum),
            "2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda"
        );
        assert_eq!(wordlist().len(), 2048);
    }

    #[test]
    fn validates_known_bip39_test_vectors_without_repeating_words() {
        let zero = repeated("abandon", "about");
        assert_eq!(check_phrase(&zero, 12), None);
        assert_eq!(phrase_problem(&zero, 12), "");

        let bad_checksum = "abandon ".repeat(12);
        assert_eq!(
            check_phrase(&bad_checksum, 12),
            Some(PhraseProblem::InvalidChecksum)
        );
        assert!(phrase_problem(&bad_checksum, 12).contains("does not check out"));

        let bad_words = "zzzz abandon abandon abandon abandon abandon abandon abandon abandon abandon qwertyzz about";
        assert_eq!(
            check_phrase(bad_words, 12),
            Some(PhraseProblem::UnknownWords(vec![1, 11]))
        );
        let msg = phrase_problem(bad_words, 12);
        assert!(msg.contains("words 1, 11"));
        assert!(!msg.contains("zzzz"));
        assert!(!msg.contains("qwertyzz"));
    }
}
