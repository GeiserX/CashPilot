//! Offline Ed25519 verification of CashPilot supporter keys, matching `app/supporter_key.py`.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::NaiveDate;
use regex::Regex;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde_json::Value;

use crate::profile::{View, tidy_name};

pub const CONFIG_KEY: &str = "supporter_key";
pub const PREFIX: &str = "CPC1";
pub const SIGNATURE_BYTES: usize = 64;
pub const MAX_KEY_CHARS: usize = 1024;
pub const MAX_NAME_CHARS: usize = 64;

/// Production Ed25519 public keys (`app/supporter_key.py:48-50`).
pub const PUBLIC_KEYS: &[(&str, &str)] = &[("k1", "peFRx/srja2HUlZUy1krqjzKKIADhxd7s8l/9Zt9Xyo=")];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Supporter {
    pub kid: String,
    pub issued: String,
    pub name: Option<String>,
}

/// Remove whitespace and dashes and uppercase, matching `app/supporter_key.py:normalize`.
pub fn normalize(text: &str) -> String {
    static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\-]+").unwrap());
    SEPARATORS.replace_all(text, "").to_ascii_uppercase()
}

/// Decode RFC 4648 base32 (A-Z, 2-7) with optional padding, matching `base64.b32decode`.
fn decode_base32(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim_end_matches('=');
    let pad_len = (8 - (trimmed.len() % 8)) % 8;
    // Python's `b32decode(body + "=" * (-len(body) % 8))` rejects lengths mod 8 in {1, 3, 6}
    // because those cannot represent an integral number of octets.
    if matches!(trimmed.len() % 8, 1 | 3 | 6) {
        return None;
    }
    let mut out = Vec::with_capacity((trimmed.len() + pad_len) * 5 / 8);
    let mut buf: u64 = 0;
    let mut bits: u32 = 0;
    for byte in trimmed.bytes() {
        let val = match byte {
            b'A'..=b'Z' => (byte - b'A') as u64,
            b'2'..=b'7' => (byte - b'2' + 26) as u64,
            _ => return None,
        };
        buf = (buf << 5) | val;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    // Non-zero trailing padding bits are invalid in strict RFC 4648.
    if bits > 0 && (buf & ((1u64 << bits) - 1)) != 0 {
        return None;
    }
    Some(out)
}

/// Parse a JSON object while rejecting duplicate keys at any object level,
/// matching Python's `json.loads(..., object_pairs_hook=_no_duplicate_keys)`.
fn parse_json_no_duplicates(bytes: &[u8]) -> Option<BTreeMap<String, Value>> {
    struct UniqueValue(Value);

    impl<'de> de::Deserialize<'de> for UniqueValue {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct ValVisitor;
            impl<'de> Visitor<'de> for ValVisitor {
                type Value = UniqueValue;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("any valid JSON value without duplicate object keys")
                }
                fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                    Ok(UniqueValue(Value::Bool(v)))
                }
                fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                    Ok(UniqueValue(Value::Number(v.into())))
                }
                fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                    Ok(UniqueValue(Value::Number(v.into())))
                }
                fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                    serde_json::Number::from_f64(v)
                        .map(|n| UniqueValue(Value::Number(n)))
                        .ok_or_else(|| E::custom("non-finite float"))
                }
                fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(UniqueValue(Value::String(v.to_owned())))
                }
                fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                    Ok(UniqueValue(Value::String(v)))
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(UniqueValue(Value::Null))
                }
                fn visit_unit<E>(self) -> Result<Self::Value, E> {
                    Ok(UniqueValue(Value::Null))
                }
                fn visit_seq<A: de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut items = Vec::new();
                    while let Some(UniqueValue(v)) = seq.next_element()? {
                        items.push(v);
                    }
                    Ok(UniqueValue(Value::Array(items)))
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut seen = HashSet::new();
                    let mut out = serde_json::Map::new();
                    while let Some((k, UniqueValue(v))) = map.next_entry::<String, UniqueValue>()? {
                        if !seen.insert(k.clone()) {
                            return Err(de::Error::custom("duplicate key"));
                        }
                        out.insert(k, v);
                    }
                    Ok(UniqueValue(Value::Object(out)))
                }
            }
            deserializer.deserialize_any(ValVisitor)
        }
    }

    let text = std::str::from_utf8(bytes).ok()?;
    let UniqueValue(Value::Object(map)) = serde_json::from_str::<UniqueValue>(text).ok()? else {
        return None;
    };
    Some(map.into_iter().collect())
}

/// Verify a supporter key against the built-in production public keys.
pub fn verify(text: &str) -> Option<Supporter> {
    let keys: BTreeMap<&str, &str> = PUBLIC_KEYS.iter().copied().collect();
    verify_with_keys(text, &keys)
}

/// Verify a supporter key against an explicit `kid -> base64(ed25519_pub)` map.
pub fn verify_with_keys(text: &str, keys: &BTreeMap<&str, &str>) -> Option<Supporter> {
    if text.chars().count() > MAX_KEY_CHARS {
        return None;
    }
    let flat = normalize(text);
    let body = flat.strip_prefix(PREFIX)?;
    let blob = decode_base32(body)?;
    if blob.len() <= SIGNATURE_BYTES {
        return None;
    }
    let split = blob.len() - SIGNATURE_BYTES;
    let (payload, signature) = (&blob[..split], &blob[split..]);
    let data = parse_json_no_duplicates(payload)?;

    // Exact integer v == 1 (reject bool/float/string).
    let version = data.get("v")?;
    if version.as_i64() != Some(1) || !version.is_i64() {
        return None;
    }

    let kid = data.get("kid")?.as_str()?;
    let public_b64 = keys.get(kid)?;
    let public_bytes = STANDARD.decode(public_b64).ok()?;
    UnparsedPublicKey::new(&ED25519, &public_bytes)
        .verify(payload, signature)
        .ok()?;

    let issued = data.get("iat")?.as_str()?;
    if issued.len() != 10
        || !issued.as_bytes().iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return None;
    }
    NaiveDate::parse_from_str(issued, "%Y-%m-%d").ok()?;

    let name = match data.get("name") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => tidy_name(s),
        Some(_) => return None,
    };

    Some(Supporter {
        kid: kid.to_owned(),
        issued: issued.to_owned(),
        name,
    })
}

/// Build the public Settings > About view from a stored key string.
pub fn view_with_keys(stored: Option<&str>, keys: &BTreeMap<&str, &str>) -> View {
    let has_stored = stored.is_some_and(|s| !s.is_empty());
    let supporter = stored
        .filter(|s| !s.is_empty())
        .and_then(|s| verify_with_keys(s, keys));
    match supporter {
        Some(s) => View {
            supporter: true,
            name: s.name,
            issued: Some(s.issued),
            stored: has_stored,
        },
        None => View {
            supporter: false,
            name: None,
            issued: None,
            stored: has_stored,
        },
    }
}

/// Build the public Settings > About view using the production public keys.
pub fn view(stored: Option<&str>) -> View {
    let keys: BTreeMap<&str, &str> = PUBLIC_KEYS.iter().copied().collect();
    view_with_keys(stored, &keys)
}
