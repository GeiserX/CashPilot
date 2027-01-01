//! `itsdangerous` `URLSafeTimedSerializer`-compatible signed cookies and tokens.
use std::{
    collections::HashMap,
    io::{Read, Write},
    sync::RwLock,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::http::{HeaderMap, HeaderValue, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use cashpilot_config::secrets::Secret;
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use ring::{
    digest::{SHA1_FOR_LEGACY_USE_ONLY, digest},
    hmac::{self, HMAC_SHA1_FOR_LEGACY_USE_ONLY},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use subtle::ConstantTimeEq;

use crate::{AuthMethod, Principal, Role};

pub const SESSION_COOKIE: &str = "cashpilot_session";
pub const SESSION_COOKIE_PREFIXED: &str = "cashpilot_session_ingress";
pub const SESSION_MAX_AGE_SECS: u64 = 60 * 60 * 24 * 30;
pub const DEFAULT_SALT: &str = "itsdangerous";

/// `itsdangerous` 2.x `URLSafeTimedSerializer` with default `django-concat` + HMAC-SHA1.
#[derive(Clone)]
pub struct ItsDangerousSigner {
    derived_key: Vec<u8>,
}

impl ItsDangerousSigner {
    pub fn new(secret_key: &Secret, salt: &str) -> Self {
        let mut material = Vec::with_capacity(salt.len() + 6 + secret_key.expose().len());
        material.extend_from_slice(salt.as_bytes());
        material.extend_from_slice(b"signer");
        material.extend_from_slice(secret_key.expose().as_bytes());
        let derived = digest(&SHA1_FOR_LEGACY_USE_ONLY, &material);
        Self {
            derived_key: derived.as_ref().to_vec(),
        }
    }

    pub fn dumps<T: Serialize>(
        &self,
        value: &T,
        now_unix: u64,
    ) -> Result<String, serde_json::Error> {
        let json = serde_json::to_vec(value)?;
        let (compressed, payload_bytes) = compress_if_smaller(&json);
        let mut payload_b64 = URL_SAFE_NO_PAD.encode(payload_bytes);
        if compressed {
            payload_b64.insert(0, '.');
        }
        let ts_b64 = encode_timestamp(now_unix);
        let to_sign = format!("{payload_b64}.{ts_b64}");
        let sig = self.sign(to_sign.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig);
        Ok(format!("{to_sign}.{sig_b64}"))
    }

    pub fn loads<T: DeserializeOwned>(
        &self,
        token: &str,
        max_age_secs: u64,
        now_unix: u64,
    ) -> Option<T> {
        let (value_and_ts, sig_b64) = token.rsplit_once('.')?;
        let sig_bytes = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
        let expected_sig = self.sign(value_and_ts.as_bytes());
        if sig_bytes.len() != expected_sig.len()
            || !bool::from(sig_bytes.as_slice().ct_eq(expected_sig.as_slice()))
        {
            return None;
        }
        let (payload_b64, ts_b64) = value_and_ts.rsplit_once('.')?;
        let ts = decode_timestamp(ts_b64)?;
        // itsdangerous rejects a timestamp from the future. `saturating_sub` alone would
        // otherwise accept a forged-but-valid token until its future timestamp catches up.
        if ts > now_unix {
            return None;
        }
        if now_unix.saturating_sub(ts) > max_age_secs {
            return None;
        }
        let (compressed, b64_part) = match payload_b64.strip_prefix('.') {
            Some(stripped) => (true, stripped),
            None => (false, payload_b64),
        };
        let raw = URL_SAFE_NO_PAD.decode(b64_part).ok()?;
        let json = if compressed {
            let mut decoder = ZlibDecoder::new(raw.as_slice());
            let mut out = Vec::new();
            decoder.read_to_end(&mut out).ok()?;
            out
        } else {
            raw
        };
        serde_json::from_slice(&json).ok()
    }

    fn sign(&self, message: &[u8]) -> Vec<u8> {
        let key = hmac::Key::new(HMAC_SHA1_FOR_LEGACY_USE_ONLY, &self.derived_key);
        hmac::sign(&key, message).as_ref().to_vec()
    }
}

fn compress_if_smaller(json: &[u8]) -> (bool, Vec<u8>) {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    if encoder.write_all(json).is_ok()
        && let Ok(compressed) = encoder.finish()
        && compressed.len() < json.len().saturating_sub(1)
    {
        return (true, compressed);
    }
    (false, json.to_vec())
}

fn encode_timestamp(ts: u64) -> String {
    let bytes = ts.to_be_bytes();
    let first_nonzero = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
    URL_SAFE_NO_PAD.encode(&bytes[first_nonzero..])
}

fn decode_timestamp(ts_b64: &str) -> Option<u64> {
    let bytes = URL_SAFE_NO_PAD.decode(ts_b64).ok()?;
    if bytes.len() > 8 {
        return None;
    }
    let mut buf = [0u8; 8];
    buf[8 - bytes.len()..].copy_from_slice(&bytes);
    Some(u64::from_be_bytes(buf))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SessionPayload {
    uid: i64,
    u: String,
    r: String,
    #[serde(default)]
    iat: f64,
}

/// Cookie Secure-flag policy matching `app/auth.py:193-237`.
#[derive(Clone, Debug)]
pub enum SecureCookiePolicy {
    Always,
    Never,
    Auto {
        base_url_https: bool,
        trusted_proxy: bool,
    },
}

impl SecureCookiePolicy {
    pub fn should_set_secure(&self, headers: &HeaderMap) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto {
                base_url_https,
                trusted_proxy,
            } => {
                if *base_url_https {
                    return true;
                }
                if *trusted_proxy {
                    return headers
                        .get("x-forwarded-proto")
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.eq_ignore_ascii_case("https"));
                }
                false
            }
        }
    }
}

/// Session cookie encoder/decoder with global and per-user revocation epochs.
pub struct SessionManager {
    signer: ItsDangerousSigner,
    global_epoch: f64,
    user_pwd_epochs: RwLock<HashMap<i64, f64>>,
    secure_policy: SecureCookiePolicy,
}

impl SessionManager {
    pub fn new(secret_key: &Secret, global_epoch: f64, secure_policy: SecureCookiePolicy) -> Self {
        Self {
            signer: ItsDangerousSigner::new(secret_key, DEFAULT_SALT),
            global_epoch,
            user_pwd_epochs: RwLock::new(HashMap::new()),
            secure_policy,
        }
    }

    pub fn set_user_pwd_epoch(&self, uid: i64, changed_at: f64) {
        // Every request with a cookie comes here, so lock for writing only on a newer value.
        if changed_at <= self.user_pwd_epoch(uid) {
            return;
        }
        // Monotonic: a stale or overlapping update must never lower a revocation cutoff.
        if let Ok(mut guard) = self.user_pwd_epochs.write() {
            let slot = guard.entry(uid).or_insert(changed_at);
            if changed_at > *slot {
                *slot = changed_at;
            }
        }
    }

    pub fn user_pwd_epoch(&self, uid: i64) -> f64 {
        self.user_pwd_epochs
            .read()
            .ok()
            .and_then(|g| g.get(&uid).copied())
            .unwrap_or(0.0)
    }

    pub fn create_token(&self, uid: i64, username: &str, role: Role) -> String {
        let now = now_unix_f64();
        self.create_token_at(uid, username, role, now)
    }

    pub fn create_token_at(&self, uid: i64, username: &str, role: Role, now_unix: f64) -> String {
        let payload = SessionPayload {
            uid,
            u: username.to_owned(),
            r: role.as_str().to_owned(),
            iat: now_unix,
        };
        self.signer
            .dumps(&payload, now_unix.max(0.0) as u64)
            .expect("serialize session payload")
    }

    pub fn decode_token(&self, token: &str) -> Option<Principal> {
        self.decode_token_at(token, now_unix_f64())
    }

    pub fn decode_token_at(&self, token: &str, now_unix: f64) -> Option<Principal> {
        let payload: SessionPayload =
            self.signer
                .loads(token, SESSION_MAX_AGE_SECS, now_unix.max(0.0) as u64)?;
        if payload.iat < self.global_epoch {
            return None;
        }
        if payload.iat < self.user_pwd_epoch(payload.uid) {
            return None;
        }
        let role = Role::parse(&payload.r)?;
        Some(Principal {
            uid: payload.uid,
            username: payload.u,
            role,
            method: AuthMethod::Session,
        })
    }

    pub fn session_cookie_name(base_path: &str) -> &'static str {
        if base_path.is_empty() {
            SESSION_COOKIE
        } else {
            SESSION_COOKIE_PREFIXED
        }
    }

    /// The exact prefix, or `/` when there is none (`app/base_path.py:213-215`).
    pub fn cookie_path(base_path: &str) -> String {
        let trimmed = base_path.trim_end_matches('/');
        if trimmed.is_empty() {
            "/".to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    pub fn extract_cookie_token(headers: &HeaderMap, base_path: &str) -> Option<String> {
        let name = Self::session_cookie_name(base_path);
        // Of several cookies with this name the last one counts, as in Starlette.
        let mut last = None;
        for val in headers.get_all(header::COOKIE) {
            let raw: std::borrow::Cow<'_, str> = match val.to_str() {
                Ok(text) => std::borrow::Cow::Borrowed(text),
                Err(_) => std::borrow::Cow::Owned(
                    val.as_bytes().iter().copied().map(char::from).collect(),
                ),
            };
            for part in raw.split(';') {
                if let Ok(c) = cookie::Cookie::parse(part.trim())
                    && c.name() == name
                {
                    last = Some(c.value().to_owned());
                }
            }
        }
        last
    }

    pub fn has_session_cookie(headers: &HeaderMap, base_path: &str) -> bool {
        Self::extract_cookie_token(headers, base_path).is_some()
    }

    pub fn authenticate_cookie(&self, headers: &HeaderMap, base_path: &str) -> Option<Principal> {
        let token = Self::extract_cookie_token(headers, base_path)?;
        self.decode_token(&token)
    }

    pub fn build_set_cookie_header(
        &self,
        token: &str,
        base_path: &str,
        request_headers: &HeaderMap,
    ) -> HeaderValue {
        let name = Self::session_cookie_name(base_path);
        let path = Self::cookie_path(base_path);
        let secure = self.secure_policy.should_set_secure(request_headers);
        let mut c = cookie::Cookie::build((name, token.to_owned()))
            .path(path)
            .http_only(true)
            .same_site(cookie::SameSite::Lax)
            .max_age(cookie::time::Duration::seconds(SESSION_MAX_AGE_SECS as i64));
        if secure {
            c = c.secure(true);
        }
        HeaderValue::from_str(&c.build().to_string()).expect("valid Set-Cookie header")
    }

    pub fn build_clear_cookie_header(&self, base_path: &str) -> HeaderValue {
        let name = Self::session_cookie_name(base_path);
        let path = Self::cookie_path(base_path);
        let c = cookie::Cookie::build((name, ""))
            .path(path)
            .http_only(true)
            .same_site(cookie::SameSite::Lax)
            .max_age(cookie::time::Duration::ZERO)
            .build();
        HeaderValue::from_str(&c.to_string()).expect("valid clear Set-Cookie header")
    }

    /// Expire the same-name cookie that earlier Rust builds set at the
    /// trailing-slash path (`/ingress/`). A browser sends that more specific
    /// cookie first, so a stale one would shadow the session set at the exact
    /// prefix. 3.x always used the exact prefix (`app/base_path.py:213-215`),
    /// so no cookie exists there to clear when there is no prefix.
    pub fn build_legacy_clear_cookie_header(&self, base_path: &str) -> Option<HeaderValue> {
        let path = Self::cookie_path(base_path);
        if path == "/" {
            return None;
        }
        let c = cookie::Cookie::build((Self::session_cookie_name(base_path), ""))
            .path(format!("{path}/"))
            .http_only(true)
            .same_site(cookie::SameSite::Lax)
            .max_age(cookie::time::Duration::ZERO)
            .build();
        Some(HeaderValue::from_str(&c.to_string()).expect("valid clear Set-Cookie header"))
    }
}

pub fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
