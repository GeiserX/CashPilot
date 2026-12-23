//! Public address validation before any RPC or explorer sees the address.
use sha2::{Digest, Sha256};

pub(super) fn evm(s: &str) -> bool {
    s.len() == 42
        && s.strip_prefix("0x")
            .is_some_and(|v| v.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(super) fn valid(chain: &str, s: &str) -> bool {
    match chain {
        "solana" => {
            (32..=44).contains(&s.len())
                && bs58::decode(s)
                    .into_vec()
                    .is_ok_and(|bytes| bytes.len() == 32)
        }
        "bitcoin" => {
            if s.len() <= 35
                && let Ok(bytes) = bs58::decode(s).into_vec()
                && bytes.len() == 25
                && matches!(bytes[0], 0 | 5)
                && Sha256::digest(Sha256::digest(&bytes[..21]))[..4] == bytes[21..]
            {
                return true;
            }
            if !s.is_ascii() || s.len() > 90 || (s.to_lowercase() != s && s.to_uppercase() != s) {
                return false;
            }
            let Some(groups) = s
                .to_lowercase()
                .strip_prefix("bc1")
                .and_then(base32)
                .filter(|v| v.len() >= 8)
            else {
                return false;
            };
            let version = groups[0];
            let Some(size) = packed(&groups[1..groups.len() - 6]) else {
                return false;
            };
            version <= 16
                && (2..=40).contains(&size)
                && (version != 0 || matches!(size, 20 | 32))
                && polymod(
                    &[3, 3, 0, 2, 3],
                    &groups,
                    25,
                    &[0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3],
                ) == if version == 0 { 1 } else { 0x2bc830a3 }
        }
        "kaspa" => {
            let Some(groups) = s
                .strip_prefix("kaspa:")
                .filter(|s| matches!(s.len(), 61 | 63))
                .and_then(base32)
            else {
                return false;
            };
            let size = match groups[0] << 3 | groups[1] >> 2 {
                0 | 8 => 33,
                1 => 34,
                _ => return false,
            };
            packed(&groups[..groups.len() - 8]) == Some(size)
                && polymod(
                    &[11, 1, 19, 16, 1, 0],
                    &groups,
                    35,
                    &[
                        0x98f2bc8e61,
                        0x79b76d99e2,
                        0xf33e5fb3c4,
                        0xae2eabe2a8,
                        0x1e4f43e470,
                    ],
                ) == 1
        }
        _ => evm(s),
    }
}
fn base32(s: &str) -> Option<Vec<u64>> {
    s.chars()
        .map(|c| "qpzry9x8gf2tvdw0s3jn54khce6mua7l".find(c).map(|i| i as u64))
        .collect()
}
fn packed(groups: &[u64]) -> Option<usize> {
    let bits = groups.len() * 5;
    let padding = bits % 8;
    (padding < 5 && groups.last()? & ((1 << padding) - 1) == 0).then_some(bits / 8)
}
fn polymod(prefix: &[u64], groups: &[u64], shift: u32, generators: &[u64]) -> u64 {
    let mut sum = 1;
    for value in prefix.iter().chain(groups) {
        let top = sum >> shift;
        sum = (sum & ((1 << shift) - 1)) << 5 ^ value;
        for (bit, g) in generators.iter().enumerate() {
            if top & (1 << bit) != 0 {
                sum ^= g
            }
        }
    }
    sum
}
