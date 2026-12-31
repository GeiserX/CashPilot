//! Collector registry, credential argument rules, lifetimes, and login fingerprints,
//! ported from `app/collectors/__init__.py`.

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_store_server::is_secret_config_key;
use sha2::{Digest, Sha256};

/// All 23 server collectors matching `app/collectors/__init__.py:COLLECTOR_MAP`.
pub const COLLECTOR_SLUGS: &[&str] = &[
    "anyone-protocol",
    "honeygain",
    "earnapp",
    "iproyal",
    "mysterium",
    "storj",
    "traffmonetizer",
    "repocket",
    "proxyrack",
    "bitping",
    "earnfm",
    "packetstream",
    "grass",
    "bytelixir",
    "salad",
    "ocean",
    "supportxmr",
    "herominers-kas",
    "herominers-prl",
    "herominers-quantus",
    "2miners-etc",
    "unmineable",
    "idlepay",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialLifetime {
    pub hours: Option<u32>,
    pub durable: bool,
    pub why: &'static str,
}

/// Exact port of `app/collectors/__init__.py:_COLLECTOR_ARGS`.
/// Entries prefixed with `?` are optional.
pub fn collector_args(slug: &str) -> Option<&'static [&'static str]> {
    Some(match slug {
        "anyone-protocol" => &["fingerprints"],
        "honeygain" => &["email", "password"],
        "earnapp" => &["oauth_token"],
        "iproyal" => &["email", "password"],
        "mysterium" => &["email", "password"],
        "storj" => &["?api_url"],
        "traffmonetizer" => &["token"],
        "repocket" => &["email", "password"],
        "proxyrack" => &["api_key"],
        "bitping" => &["email", "password"],
        "earnfm" => &["email", "password"],
        "idlepay" => &["email", "password"],
        "packetstream" => &["auth_token"],
        "grass" => &["access_token"],
        "bytelixir" => &["session_cookie", "?remember_web", "?xsrf_token"],
        "salad" => &["auth_cookie"],
        "ocean" => &["address"],
        "supportxmr" => &["address"],
        "herominers-kas" => &["address"],
        "herominers-prl" => &["address"],
        "herominers-quantus" => &["address"],
        "2miners-etc" => &["address"],
        "unmineable" => &["address", "coin"],
        _ => return None,
    })
}

/// Exact port of `app/collectors/__init__.py:CREDENTIAL_LIFETIMES`.
pub fn credential_lifetime(slug: &str, field: &str) -> Option<CredentialLifetime> {
    match (slug, field) {
        ("bytelixir", "session_cookie") => Some(CredentialLifetime {
            hours: Some(2),
            durable: false,
            why: "Bytelixir's session cookie expires about 2 hours after it is issued. On its own this collector stops working the same afternoon you set it up.",
        }),
        ("bytelixir", "remember_web") => Some(CredentialLifetime {
            hours: Some(24 * 365),
            durable: true,
            why: "The durable 'remember me' cookie, good for about a year. Supply this alongside the session cookie so the session can be re-established instead of dying in a couple of hours.",
        }),
        ("bytelixir", "xsrf_token") => Some(CredentialLifetime {
            hours: Some(24 * 365),
            durable: true,
            why: "Needed alongside the remember-me cookie to re-establish a session.",
        }),
        ("earnapp", "oauth_token") => Some(CredentialLifetime {
            hours: None,
            durable: true,
            why: "Lasts until you sign out of EarnApp or revoke the session.",
        }),
        ("packetstream", "auth_token") => Some(CredentialLifetime {
            hours: None,
            durable: true,
            why: "A browser session JWT. Lasts until you log out of PacketStream.",
        }),
        ("grass", "access_token") => Some(CredentialLifetime {
            hours: None,
            durable: true,
            why: "Bearer token from browser localStorage, a JWT that states its own expiry (about a year); the date shown comes from the token.",
        }),
        ("traffmonetizer", "token") => Some(CredentialLifetime {
            hours: None,
            durable: false,
            why: "The dashboard's authToken from browser localStorage expires after some days, with no fixed lifetime, and the login form is captcha-gated, so only a person can renew it. It shows as expired once Traffmonetizer rejects it.",
        }),
        ("salad", "auth_cookie") => Some(CredentialLifetime {
            hours: None,
            durable: true,
            why: "Salad's auth cookie. Lasts until you log out.",
        }),
        _ => None,
    }
}

/// Fields for `slug` that outlive its short-lived credential (`durable_alternative`).
pub fn durable_alternative(slug: &str) -> Vec<&'static str> {
    match slug {
        "bytelixir" => vec!["remember_web", "xsrf_token"],
        "earnapp" => vec!["oauth_token"],
        "packetstream" => vec!["auth_token"],
        "grass" => vec!["access_token"],
        "salad" => vec!["auth_cookie"],
        _ => Vec::new(),
    }
}

/// Resolve constructor kwargs and missing required keys from `config`,
/// matching `app/collectors/__init__.py:_collector_kwargs`.
pub fn collector_kwargs(
    slug: &str,
    config: &BTreeMap<String, String>,
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut kwargs = BTreeMap::new();
    let mut missing = Vec::new();
    let Some(args) = collector_args(slug) else {
        return (kwargs, missing);
    };
    for &arg in args {
        let optional = arg.starts_with('?');
        let arg_name = arg.trim_start_matches('?');
        let config_key = format!("{slug}_{arg_name}");
        let val = config.get(&config_key).map(String::as_str).unwrap_or("");
        if val.is_empty() && !optional {
            missing.push(config_key);
        } else if !val.is_empty() {
            kwargs.insert(arg_name.to_owned(), val.to_owned());
        }
    }
    (kwargs, missing)
}

/// The login setting whose replacement starts a new collection stream (`account_setting`).
pub fn account_setting(
    slug: &str,
    config: &BTreeMap<String, String>,
    account_setting_optional: bool,
) -> Option<String> {
    let args = collector_args(slug)?;
    let first = args.first()?.trim_start_matches('?');
    let key = format!("{slug}_{first}");
    if config.contains_key(&key) || account_setting_optional {
        Some(key)
    } else {
        None
    }
}

/// Whether every required credential of `slug`'s collector is saved (`has_credentials`).
pub fn has_credentials(slug: &str, config: &BTreeMap<String, String>) -> bool {
    COLLECTOR_SLUGS.contains(&slug) && collector_kwargs(slug, config).1.is_empty()
}

/// SHA-256 of the non-secret required login identity (`login_fingerprint`).
pub fn login_fingerprint(slug: &str, config: &BTreeMap<String, String>) -> Option<String> {
    if !has_credentials(slug, config) {
        return None;
    }
    let mut parts = vec![slug.to_owned()];
    for &arg in collector_args(slug)? {
        if arg.starts_with('?') {
            continue;
        }
        let key = format!("{slug}_{arg}");
        if is_secret_config_key(&key) {
            continue;
        }
        let val = config
            .get(&key)
            .map(|v| v.trim().to_lowercase())
            .unwrap_or_default();
        parts.push(format!("{arg}={val}"));
    }
    let joined = parts.join("\n");
    let digest = Sha256::digest(joined.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Some(hex)
}

/// Whether the saved login is now another account than the one auto-claim was switched on for
/// (`app/routers/claims.py:_login_changed`).
///
/// Returns `false` when no full login is saved (that case is handled as `no_credentials`).
/// When a full login IS saved and no fingerprint was stored (`stored_login_fp == None`),
/// the consent is for an unknown login and counts as changed (`true`).
pub fn login_changed(
    slug: &str,
    stored_login_fp: Option<&str>,
    config: &BTreeMap<String, String>,
) -> bool {
    let current = login_fingerprint(slug, config);
    current.is_some() && current.as_deref() != stored_login_fp
}

/// Why the consented login is confirmed gone (`"no_credentials"` or `"login_changed"`), or `None`
/// (`app/routers/claims.py:_login_gone`).
///
/// Returns `None` when credentials are missing only because a `{slug}_*` key could not be
/// decrypted (not removed by the owner).
pub fn login_gone_reason(
    slug: &str,
    stored_login_fp: Option<&str>,
    config: &BTreeMap<String, String>,
    unreadable_keys: &std::collections::BTreeSet<String>,
) -> Option<&'static str> {
    if !has_credentials(slug, config) {
        let prefix = format!("{slug}_");
        if unreadable_keys.iter().any(|k| k.starts_with(&prefix)) {
            None
        } else {
            Some("no_credentials")
        }
    } else if login_changed(slug, stored_login_fp, config) {
        Some("login_changed")
    } else {
        None
    }
}

/// Slugs whose every REQUIRED credential key has a value in `config` (`fully_configured_slugs`).
/// A collector with no required args (like `storj`) is NOT included.
pub fn fully_configured_slugs(config: &BTreeMap<String, String>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for &slug in COLLECTOR_SLUGS {
        let Some(args) = collector_args(slug) else {
            continue;
        };
        let required: Vec<String> = args
            .iter()
            .filter(|a| !a.starts_with('?'))
            .map(|a| format!("{slug}_{a}"))
            .collect();
        if !required.is_empty()
            && required
                .iter()
                .all(|k| config.get(k).is_some_and(|v| !v.is_empty()))
        {
            out.insert(slug.to_owned());
        }
    }
    out
}
