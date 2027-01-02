//! Real authentication, signed sessions, CSRF protection, and route-level access
//! control for CashPilot 4.0 server and worker listeners.
#![forbid(unsafe_code)]

pub mod bearer;
pub mod csrf;
pub mod password;
pub mod policy;
pub mod rate_limit;
pub mod session;
pub mod worker_auth;

use std::{
    borrow::Cow,
    net::{IpAddr, SocketAddr},
    sync::{Arc, OnceLock},
};

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use cashpilot_config::secrets::Secret;
use cashpilot_store_server::ServerStore;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;

pub use bearer::{AmbiguousKeysError, BearerKeys, BearerOutcome, ct_eq_secret, parse_bearer};
pub use csrf::{is_same_origin, is_unsafe_method, should_refuse_csrf};
pub use password::{DUMMY_HASH, hash_password, verify_password};
pub use policy::{AccessClass, classify_server_route, validates_before_guard};
pub use rate_limit::LoginRateLimiter;
pub use session::{
    ItsDangerousSigner, SESSION_COOKIE, SESSION_COOKIE_PREFIXED, SESSION_MAX_AGE_SECS,
    SecureCookiePolicy, SessionManager,
};
pub use worker_auth::{WorkerPrincipal, authenticate_worker_headers, parse_utc_timestamp};

/// Authenticated user role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Owner,
    Writer,
    Viewer,
    Reader,
    Fleet,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Writer => "writer",
            Self::Viewer => "viewer",
            Self::Reader => "reader",
            Self::Fleet => "fleet",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "owner" => Some(Self::Owner),
            "writer" => Some(Self::Writer),
            "viewer" => Some(Self::Viewer),
            "reader" => Some(Self::Reader),
            "fleet" => Some(Self::Fleet),
            _ => None,
        }
    }
}

/// How the principal authenticated on this request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthMethod {
    Session,
    Bearer,
}

/// Verified caller inserted by [`enforce_server_auth`] into request extensions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Principal {
    pub uid: i64,
    pub username: String,
    pub role: Role,
    pub method: AuthMethod,
}

/// Optional base path extracted by the outer base-path middleware.
#[derive(Clone, Debug, Default)]
pub struct RequestBasePath(pub String);

/// Log line prefix matching `app/setup_token.py::LOG_MARKER`.
pub const SETUP_TOKEN_LOG_MARKER: &str = "Setup token to create the owner account";

/// Generate a URL-safe first-run setup token matching `secrets.token_urlsafe(24)`.
pub fn generate_setup_token() -> String {
    let mut bytes = [0u8; 24];
    SystemRandom::new().fill(&mut bytes).expect("CSPRNG failed");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Announce the setup token to stderr in the exact 3.x log format (`app/setup_token.py:37`).
pub fn announce_setup_token(token: &str) {
    eprintln!(
        "{SETUP_TOKEN_LOG_MARKER}: {token}  (first run: no account exists yet. Enter it on the welcome page or at /register. \
         It is shown only here and never put in a URL, so it stays out of proxy logs and browser history.)"
    );
}

/// Return true if the direct socket peer is a trusted local proxy matching
/// uvicorn's default `forwarded_allow_ips` (`127.0.0.1` and `::1`, unwrapping
/// IPv4-mapped IPv6 `::ffff:127.0.0.1` to `127.0.0.1`).
pub fn is_trusted_local_proxy(peer: IpAddr) -> bool {
    matches!(
        peer.to_canonical(),
        IpAddr::V4(std::net::Ipv4Addr::LOCALHOST) | IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
    )
}

/// Decode raw HTTP header bytes as ISO-8859-1 (latin-1), matching Starlette and uvicorn.
/// Using `HeaderValue::to_str` would drop a header containing any non-ASCII byte and
/// fall back to the proxy's own local/private peer address.
fn decode_header_latin1(value: &axum::http::HeaderValue) -> String {
    value.as_bytes().iter().map(|&b| char::from(b)).collect()
}

/// Port of uvicorn `ProxyHeadersMiddleware._parse_host_port`: strips an optional
/// port from bare IPv4 `host:port` or bracketed IPv6 `[host]:port`.
///
/// For bracketed IPv6, any `:...` suffix still yields `host` (matching uvicorn).
/// For IPv4 `host:port`, `i64::parse` is slightly stricter than Python's `int()`
/// (e.g. `1_0` or arbitrary-precision integers); only the host is used here.
fn parse_forwarded_host(value: &str) -> &str {
    if let Some(after_open) = value.strip_prefix('[') {
        let Some(bracket_end) = after_open.find(']') else {
            return value;
        };
        let host = &after_open[..bracket_end];
        let remainder = &after_open[bracket_end + 1..];
        if remainder.is_empty() || remainder.starts_with(':') {
            return host;
        }
        return value;
    }
    if value.bytes().filter(|&b| b == b':').count() == 1
        && let Some((host, port)) = value.rsplit_once(':')
        && port.parse::<i64>().is_ok()
    {
        return host;
    }
    value
}

/// All `X-Forwarded-For` lines as one list, in order (RFC 9110, 5.3): a proxy may add its
/// entry to the line it received or send its own line after it.
fn forwarded_for(headers: &HeaderMap) -> Option<String> {
    let lines: Vec<String> = headers
        .get_all("x-forwarded-for")
        .iter()
        .map(decode_header_latin1)
        .collect();
    (!lines.is_empty()).then(|| lines.join(", "))
}

/// Read one address: an IPv6 zone (`fe80::1%eth0`) only names a local interface.
pub fn parse_client_ip(raw: &str) -> Option<IpAddr> {
    raw.split('%').next()?.parse().ok()
}

/// Port of uvicorn `ProxyHeadersMiddleware` `X-Forwarded-For` extraction for
/// local proxy peers (`127.0.0.1` and `::1`).
fn uvicorn_forwarded_client(headers: &HeaderMap) -> Option<String> {
    let joined = forwarded_for(headers)?;
    let hosts: Vec<&str> = joined.split(',').map(str::trim).collect();
    for item in hosts.iter().rev() {
        let host = parse_forwarded_host(item);
        let trusted = host.parse::<IpAddr>().is_ok_and(is_trusted_local_proxy);
        if !trusted {
            return (!host.is_empty()).then(|| host.to_owned());
        }
    }
    let first = hosts.first().copied().unwrap_or("");
    let host = parse_forwarded_host(first);
    (!host.is_empty()).then(|| host.to_owned())
}

/// Resolve the real client IP matching `app/deps.py:client_ip` plus uvicorn's
/// default local-proxy `X-Forwarded-For` handling.
///
/// Behind a trusted reverse proxy (`CASHPILOT_TRUSTED_PROXY=1`), uses the last entry of all
/// `X-Forwarded-For` lines (decoded as latin-1): the one that proxy added. A port and the
/// brackets of an IPv6 address are removed. An entry that is not an IP address is returned as
/// the proxy wrote it (`unknown` when it is blank), so a caller that needs an address sees
/// that there is none; it never falls back to an earlier entry or to the proxy's own address.
/// Without the header, the direct peer is the client.
/// When `CASHPILOT_TRUSTED_PROXY` is off, trusts `X-Forwarded-For` only from a direct
/// local proxy peer (`127.0.0.1` or `::1`, matching uvicorn's default) and ignores
/// `X-Forwarded-For` from any other peer.
pub fn client_ip(
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    trusted_proxy: bool,
) -> Option<String> {
    if trusted_proxy {
        let Some(joined) = forwarded_for(headers) else {
            return peer.map(|addr| addr.ip().to_string());
        };
        let last = parse_forwarded_host(joined.rsplit(',').next().unwrap_or("").trim());
        return Some(match parse_client_ip(last) {
            Some(ip) => ip.to_string(),
            None if last.is_empty() => "unknown".to_owned(),
            None => last.to_owned(),
        });
    }
    if peer.is_some_and(|addr| is_trusted_local_proxy(addr.ip()))
        && let Some(forwarded) = uvicorn_forwarded_client(headers)
    {
        return Some(forwarded);
    }
    peer.map(|addr| addr.ip().to_string())
}

/// Return true if `ip` is loopback or private, matching Python `ip.is_loopback or ip.is_private`.
pub fn is_private_or_loopback(ip: IpAddr) -> bool {
    match ip {
        // CPython 3.15 `ipaddress` `_IPv4Constants._private_networks` minus its exceptions
        // (the image runs `python:3.15-alpine`).
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if matches!(o, [192, 0, 0, 9 | 10]) {
                return false;
            }
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || matches!(
                    o,
                    [0, ..]
                        | [192, 0, 0, _]
                        | [192, 0, 2, _]
                        | [198, 18..=19, _, _]
                        | [198, 51, 100, _]
                        | [203, 0, 113, _]
                        | [240..=255, _, _, _]
                )
        }
        IpAddr::V6(v6) => {
            // `IPv6Address.is_private`: an IPv4-mapped address takes its IPv4 answer.
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_private_or_loopback(IpAddr::V4(mapped));
            }
            let bits = u128::from(v6);
            let within = |&(base, len): &(u128, u32)| {
                let mask = u128::MAX << (128 - len);
                bits & mask == base & mask
            };
            V6_PRIVATE.iter().any(within) && !V6_PRIVATE_EXCEPTIONS.iter().any(within)
        }
    }
}

/// CPython 3.15 `ipaddress` `_IPv6Constants._private_networks` (the image runs
/// `python:3.15-alpine`). `::ffff:0:0/96` is handled by the IPv4-mapped branch.
const V6_PRIVATE: &[(u128, u32)] = &[
    (
        std::net::Ipv6Addr::new(0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x1).to_bits(),
        128,
    ),
    (
        std::net::Ipv6Addr::new(0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        128,
    ),
    (
        std::net::Ipv6Addr::new(0x64, 0xff9b, 0x1, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        48,
    ),
    (
        std::net::Ipv6Addr::new(0x100, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        64,
    ),
    (
        std::net::Ipv6Addr::new(0x2001, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        23,
    ),
    (
        std::net::Ipv6Addr::new(0x2001, 0xdb8, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        32,
    ),
    (
        std::net::Ipv6Addr::new(0x2002, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        16,
    ),
    (
        std::net::Ipv6Addr::new(0x3fff, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        20,
    ),
    (
        std::net::Ipv6Addr::new(0xfc00, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        7,
    ),
    (
        std::net::Ipv6Addr::new(0xfe80, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        10,
    ),
];

/// CPython 3.15 `_IPv6Constants._private_networks_exceptions`.
const V6_PRIVATE_EXCEPTIONS: &[(u128, u32)] = &[
    (
        std::net::Ipv6Addr::new(0x2001, 0x1, 0x0, 0x0, 0x0, 0x0, 0x0, 0x1).to_bits(),
        128,
    ),
    (
        std::net::Ipv6Addr::new(0x2001, 0x1, 0x0, 0x0, 0x0, 0x0, 0x0, 0x2).to_bits(),
        128,
    ),
    (
        std::net::Ipv6Addr::new(0x2001, 0x3, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        32,
    ),
    (
        std::net::Ipv6Addr::new(0x2001, 0x4, 0x112, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        48,
    ),
    (
        std::net::Ipv6Addr::new(0x2001, 0x20, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        28,
    ),
    (
        std::net::Ipv6Addr::new(0x2001, 0x30, 0x0, 0x0, 0x0, 0x0, 0x0, 0x0).to_bits(),
        28,
    ),
];

/// Why [`AuthState::new`] refused to start cookie and bearer authentication.
#[derive(Debug)]
pub enum AuthInitError {
    AmbiguousKeys(AmbiguousKeysError),
    /// The stored session-revocation cutoffs could not be read.
    RevocationState(rusqlite::Error),
}

impl std::fmt::Display for AuthInitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AmbiguousKeys(e) => e.fmt(f),
            Self::RevocationState(e) => write!(f, "cannot load session revocation state: {e}"),
        }
    }
}

impl std::error::Error for AuthInitError {}

/// Shared authentication state for the server HTTP/TLS listeners.
pub struct AuthState {
    pub bearer: BearerKeys,
    pub sessions: SessionManager,
    pub rate_limiter: LoginRateLimiter,
    pub metrics_enabled: bool,
    pub trusted_proxy: bool,
    pub store: Arc<ServerStore>,
    pub secret_key: Secret,
}

impl AuthState {
    pub fn new(
        store: Arc<ServerStore>,
        secret_key: Secret,
        bearer: BearerKeys,
        global_session_epoch: f64,
        secure_cookie_policy: SecureCookiePolicy,
        metrics_enabled: bool,
    ) -> Result<Self, AuthInitError> {
        bearer.validate().map_err(AuthInitError::AmbiguousKeys)?;
        let sessions = SessionManager::new(&secret_key, global_session_epoch, secure_cookie_policy);
        // Keep the revocation table available for upgrades from 3.x, where logout and
        // account removal persist this epoch separately from password changes.
        // Fail closed: a cutoff we could not read must stop startup, never default to 0
        // and let a revoked cookie back in (CWE-613).
        store
            .with_connection(|conn| -> rusqlite::Result<()> {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS session_revocations ( \
                        user_id INTEGER PRIMARY KEY, \
                        revoked_before REAL NOT NULL \
                    )",
                )?;
                let mut stmt = conn.prepare(
                    "SELECT id, password_changed_at FROM users WHERE password_changed_at IS NOT NULL",
                )?;
                let rows =
                    stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?)))?;
                for row in rows {
                    let (uid, ts) = row?;
                    sessions.set_user_pwd_epoch(uid, ts);
                }
                let mut stmt = conn.prepare(
                    "SELECT user_id, revoked_before FROM session_revocations WHERE user_id > 0",
                )?;
                let rows =
                    stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?)))?;
                for row in rows {
                    let (uid, ts) = row?;
                    sessions.set_user_pwd_epoch(uid, ts);
                }
                Ok(())
            })
            .map_err(AuthInitError::RevocationState)?;
        Ok(Self {
            bearer,
            sessions,
            rate_limiter: LoginRateLimiter::default(),
            metrics_enabled,
            trusted_proxy: false,
            store,
            secret_key,
        })
    }

    pub fn with_trusted_proxy(mut self, trusted_proxy: bool) -> Self {
        self.trusted_proxy = trusted_proxy;
        self
    }

    /// The signed-in user of the session cookie, checked against the stored cutoffs. The
    /// `users reset-password` command runs in its own process, so the cutoffs loaded at
    /// startup do not know about its reset (CWE-613).
    pub fn authenticate_session(
        &self,
        headers: &HeaderMap,
        base_path: &str,
    ) -> rusqlite::Result<Option<Principal>> {
        use rusqlite::OptionalExtension;
        let Some(principal) = self.sessions.authenticate_cookie(headers, base_path) else {
            return Ok(None);
        };
        let cutoff = self.store.with_connection(|conn| {
            conn.prepare_cached(
                "SELECT MAX(COALESCE(u.password_changed_at, 0), COALESCE(r.revoked_before, 0)) \
                 FROM users u LEFT JOIN session_revocations r ON r.user_id = u.id \
                 WHERE u.id = ?1",
            )?
            .query_row([principal.uid], |row| row.get::<_, f64>(0))
            .optional()
        })?;
        if let Some(cutoff) = cutoff {
            self.sessions.set_user_pwd_epoch(principal.uid, cutoff);
        }
        Ok(self.sessions.authenticate_cookie(headers, base_path))
    }

    /// Ensure a first-run `_setup_token` exists and is logged when no users exist yet
    /// (`app/main.py:3876-3882`).
    pub fn arm_setup_token_if_needed(&self) -> Option<String> {
        use rusqlite::OptionalExtension;
        let result = self.store.with_connection_mut(|conn| -> rusqlite::Result<_> {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if tx.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get::<_,bool>(0))? {
                return Ok(None);
            }
            let existing = tx.query_row("SELECT value FROM config WHERE key = '_setup_token'", [], |r| r.get::<_,String>(0))
                .optional()?
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            let token = existing.unwrap_or_else(generate_setup_token);
            tx.execute(
                "INSERT INTO config (key, value, updated_at) VALUES ('_setup_token', ?1, datetime('now')) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = datetime('now')",
                [&token],
            )?;
            tx.commit()?;
            Ok(Some(token))
        });
        let Ok(token) = result else {
            eprintln!("First-run setup token unavailable");
            return None;
        };
        if let Some(token) = token.as_deref() {
            announce_setup_token(token);
        }
        token
    }
}

pub fn resolve_locale(headers: &HeaderMap) -> &'static str {
    // Match Python's LocaleMiddleware and `demo.rs`: the last field and last
    // `cp-lang` cookie win, exact picker code only (unknown values fall through
    // to Accept-Language rather than fuzzy-matching to "en").
    let last = |name| {
        let value = headers.get_all(name).into_iter().next_back()?;
        Some(match value.to_str() {
            Ok(text) => Cow::Borrowed(text),
            Err(_) => Cow::Owned(value.as_bytes().iter().copied().map(char::from).collect()),
        })
    };
    let cookies = last(header::COOKIE);
    let cookie = cookies.as_deref().and_then(|cookies| {
        cookies.split(';').rev().find_map(|part| {
            let part = part.trim();
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            (name == cashpilot_i18n::COOKIE).then(|| value.trim())
        })
    });
    cashpilot_i18n::resolve(None, cookie, last(header::ACCEPT_LANGUAGE).as_deref())
}

/// Share the catalog and the same locale precedence between guards and handlers.
/// Build the translation index only on the first use of a language.
pub fn request_messages(headers: &HeaderMap) -> &'static cashpilot_i18n::Catalog<'static> {
    use cashpilot_i18n::{Catalog, LANGUAGES};
    use serde_json::Value;
    static TEXT: [OnceLock<Value>; LANGUAGES.len()] = [const { OnceLock::new() }; LANGUAGES.len()];
    static INDEX: [OnceLock<Catalog<'static>>; LANGUAGES.len()] =
        [const { OnceLock::new() }; LANGUAGES.len()];
    let locale = resolve_locale(headers);
    let index = LANGUAGES
        .iter()
        .position(|(code, _)| *code == locale)
        .expect("resolved picker locale");
    let table = |i: usize| {
        TEXT[i].get_or_init(|| {
            let raw =
                cashpilot_bundled_assets::locale_json(LANGUAGES[i].0).expect("bundled locale");
            serde_json::from_slice(raw).expect("valid bundled locale")
        })
    };
    INDEX[index].get_or_init(|| Catalog::web(locale, table(0), table(index)))
}

fn unauthorized_api(detail: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
        Json(json!({"detail": detail})),
    )
        .into_response()
}

fn forbidden_api(detail: &str) -> Response {
    (StatusCode::FORBIDDEN, Json(json!({"detail": detail}))).into_response()
}

fn not_found_api() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"detail": "Not Found"}))).into_response()
}

fn login_redirect(base_path: &str, path: &str, query: Option<&str>) -> Response {
    let mut target = format!("{base_path}/login");
    let has_query = query.is_some_and(|q| !q.is_empty());
    if (path != "/" || has_query) && !path.starts_with("/login") && !path.starts_with("/logout") {
        let mut back = path.to_owned();
        if let Some(q) = query
            && !q.is_empty()
        {
            back.push('?');
            back.push_str(q);
        }
        let encoded: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("next", &back)
            .finish();
        target.push('?');
        target.push_str(&encoded);
    }
    let mut resp = StatusCode::SEE_OTHER.into_response();
    if let Ok(val) = HeaderValue::from_str(&target) {
        resp.headers_mut().insert(header::LOCATION, val);
    }
    resp
}

/// Both the UI and the fleet TLS listener challenge unauthenticated workers
/// with the same localized detail and Bearer header.
pub async fn require_worker_auth(
    State(auth): State<Arc<AuthState>>,
    mut request: Request,
    next: Next,
) -> Response {
    request.extensions_mut().remove::<WorkerPrincipal>();
    let worker = match authenticate_worker_headers(
        request.headers(),
        &auth.store,
        auth.bearer.fleet.as_ref(),
    ) {
        Ok(Some(worker)) => worker,
        // The server has no shared key to compare with, so the worker is not told that its key
        // is wrong: it discards its own key after enough 401 answers.
        Ok(None) if auth.bearer.fleet.is_none() => {
            let detail = request_messages(request.headers())
                .t("api.fleet_key_not_configured_set", &json!({}));
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"detail": detail})),
            )
                .into_response();
        }
        Ok(None) => {
            return unauthorized_api(
                &request_messages(request.headers()).t("api.invalid_api_key", &json!({})),
            );
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    request.extensions_mut().insert(worker);
    next.run(request).await
}

/// Axum middleware enforcing CSRF, Bearer/Session authentication, and route-level
/// authorization for all 182 server routes BEFORE dispatch.
pub async fn enforce_server_auth(
    State(auth): State<Arc<AuthState>>,
    mut request: Request,
    next: Next,
) -> Response {
    // Strip any pre-injected Principal/WorkerPrincipal so no caller can forge extensions.
    request.extensions_mut().remove::<Principal>();
    request.extensions_mut().remove::<WorkerPrincipal>();

    let base_path = request
        .extensions()
        .get::<RequestBasePath>()
        .map(|b| b.0.clone())
        .unwrap_or_default();

    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let query = request.uri().query().map(str::to_owned);

    // 1. CSRF check on unsafe cookie-carrying requests (including mixed requests).
    if should_refuse_csrf(&method, request.headers(), &base_path) {
        let messages = request_messages(request.headers());
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "detail": messages.t("api.cross_site_request_refused", &json!({})),
                "hint": messages.t("api.behind_reverse_proxy_pass_original", &json!({})),
            })),
        )
            .into_response();
    }

    let class = classify_server_route(&method, &path);

    // 2. Metrics route has its own enable switch and optional token gate.
    if class == AccessClass::Metrics {
        if !auth.metrics_enabled {
            return not_found_api();
        }
        if !auth.bearer.authorize_metrics(request.headers()) {
            // 3.x app/metrics.py:345-346: plain-text "Unauthorized" naming the Bearer scheme.
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
                "Unauthorized",
            )
                .into_response();
        }
        return next.run(request).await;
    }

    // 3. Worker ingestion routes authenticate against per-worker keys, fleet key, or enrollment tokens.
    if class == AccessClass::WorkerAuth {
        return require_worker_auth(State(auth), request, next).await;
    }

    // 4. Resolve the Bearer key, else the session cookie (3.x app/auth.py:160-190).
    let principal = match auth.bearer.authenticate_headers(request.headers()) {
        BearerOutcome::Matched(p) => Some(p),
        // Static files ignore who is signed in, so they need no database read.
        BearerOutcome::Absent if class == AccessClass::Public && path.starts_with("/static/") => {
            None
        }
        BearerOutcome::Absent => match auth.authenticate_session(request.headers(), &base_path) {
            Ok(principal) => principal,
            // Public routes stay up, signed out. All others refuse until the cutoff is readable.
            Err(_) if class == AccessClass::Public => None,
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
    };

    // 5. Enforce route access class.
    let headers = request.headers();
    let tr = move |key: &str| request_messages(headers).t(key, &json!({}));
    let decision = match class {
        AccessClass::Public => {
            if let Some(p) = principal {
                request.extensions_mut().insert(p);
            }
            return next.run(request).await;
        }
        AccessClass::Page => {
            let Some(p) = principal else {
                if path == "/" {
                    let Ok(has_users) = auth.store.with_connection(|conn| {
                        conn.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| {
                            r.get::<_, bool>(0)
                        })
                    }) else {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    };
                    if !has_users {
                        let mut resp = StatusCode::SEE_OTHER.into_response();
                        if let Ok(val) = HeaderValue::from_str(&format!("{base_path}/onboarding")) {
                            resp.headers_mut().insert(header::LOCATION, val);
                        }
                        return resp;
                    }
                }
                return login_redirect(&base_path, &path, query.as_deref());
            };
            // 3.x pages accept every authenticated principal. Owner-only
            // views enforce their own role check, including for fleet keys.
            Ok(p)
        }
        AccessClass::Reader => match principal {
            None => Err(unauthorized_api(&tr("api.not_authenticated"))),
            Some(p) if p.role == Role::Fleet => {
                Err(forbidden_api(&tr("api.fleet_key_only_enrolls_workers")))
            }
            Some(p) => Ok(p),
        },
        AccessClass::Auth => api_guard(principal, tr, |_| None),
        AccessClass::Writer => api_guard(principal, tr, |p| {
            (!matches!(p.role, Role::Owner | Role::Writer))
                .then(|| tr("api.insufficient_permissions"))
        }),
        AccessClass::Owner => api_guard(principal, tr, |p| {
            (p.role != Role::Owner).then(|| tr("api.owner_access_required"))
        }),
        AccessClass::OwnerSession => api_guard(principal, tr, |p| {
            if p.role != Role::Owner {
                Some(tr("api.owner_access_required"))
            } else {
                (p.method != AuthMethod::Session).then(|| tr("api.sign_dashboard_owner_see_device"))
            }
        }),
        AccessClass::Metrics | AccessClass::WorkerAuth => unreachable!(),
    };

    match decision {
        Ok(p) => {
            request.extensions_mut().insert(p);
            next.run(request).await
        }
        Err(denial) if validates_before_guard(&method, &path) => {
            // FastAPI validates the typed parameters before the handler's own guard
            // runs, so malformed input earns its 422 even from a caller the guard
            // refuses. The handler validates, sees `GuardDeferred` and stops before
            // any side effect. Preserve validation errors and body parse failures
            // only. Other responses become the guard's refusal.
            request.extensions_mut().insert(GuardDeferred);
            let response = next.run(request).await;
            if response.status() == StatusCode::UNPROCESSABLE_ENTITY
                || response.extensions().get::<BodyParseReject>().is_some()
            {
                response
            } else {
                denial
            }
        }
        Err(denial) => denial,
    }
}

/// Marker the middleware inserts on a [`validates_before_guard`] route when the
/// guard refused the caller. The handler must validate its input, then return
/// at once without any side effect when this marker is present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuardDeferred;

/// Internal marker for FastAPI-compatible body parse failures. It is carried in
/// the response extensions so authorized callers never receive an implementation header.
#[derive(Clone, Copy, Debug)]
pub struct BodyParseReject;

/// 3.x `deps._require_auth_api` (app/deps.py:161-180) plus a role test.
fn api_guard(
    principal: Option<Principal>,
    tr: impl Fn(&str) -> String,
    refuse: impl FnOnce(&Principal) -> Option<String>,
) -> Result<Principal, Response> {
    let Some(p) = principal else {
        return Err(unauthorized_api(&tr("api.not_authenticated")));
    };
    if p.role == Role::Reader {
        return Err(forbidden_api(&tr("api.read_only_token")));
    }
    if p.role == Role::Fleet {
        return Err(forbidden_api(&tr("api.fleet_key_only_enrolls_workers")));
    }
    match refuse(&p) {
        Some(detail) => Err(forbidden_api(&detail)),
        None => Ok(p),
    }
}

#[cfg(test)]
mod local_proxy_tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers_with_xff(values: &[&str]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for v in values {
            map.append("x-forwarded-for", HeaderValue::from_str(v).unwrap());
        }
        map
    }

    #[test]
    fn client_ip_trusts_local_proxy_peers_and_matches_uvicorn_xff() {
        let v4: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        let v6: SocketAddr = "[::1]:50000".parse().unwrap();
        let mapped: SocketAddr = "[::ffff:127.0.0.1]:50000".parse().unwrap();
        let remote: SocketAddr = "192.168.1.5:50000".parse().unwrap();

        // Local proxy peers (127.0.0.1, ::1, ::ffff:127.0.0.1) extract visitor from X-Forwarded-For.
        for peer in [v4, v6, mapped] {
            assert_eq!(
                client_ip(&headers_with_xff(&["203.0.113.5"]), Some(peer), false).as_deref(),
                Some("203.0.113.5"),
                "peer {peer}"
            );
            assert_eq!(
                client_ip(
                    &headers_with_xff(&["198.51.100.1, 203.0.113.5, 127.0.0.1"]),
                    Some(peer),
                    false
                )
                .as_deref(),
                Some("203.0.113.5"),
                "chain via {peer}"
            );
            assert_eq!(
                client_ip(
                    &headers_with_xff(&["198.51.100.1", "203.0.113.5"]),
                    Some(peer),
                    false
                )
                .as_deref(),
                Some("203.0.113.5"),
                "two headers via {peer}"
            );
        }

        // All-trusted chain falls back to first entry; host:port and [v6]:port strip port.
        assert_eq!(
            client_ip(&headers_with_xff(&["::1, 127.0.0.1"]), Some(v4), false).as_deref(),
            Some("::1")
        );
        assert_eq!(
            client_ip(&headers_with_xff(&["203.0.113.5:4321"]), Some(v4), false).as_deref(),
            Some("203.0.113.5")
        );
        assert_eq!(
            client_ip(&headers_with_xff(&["[2001:db8::1]:4321"]), Some(v6), false).as_deref(),
            Some("2001:db8::1")
        );

        // Empty, whitespace, or trailing-comma headers fall back to direct peer as in uvicorn.
        for bad in ["", "   ", "203.0.113.5, "] {
            assert_eq!(
                client_ip(&headers_with_xff(&[bad]), Some(v4), false).as_deref(),
                Some("127.0.0.1"),
                "bad xff `{bad}` must fall back to direct peer"
            );
        }

        // Remote peer keeps its own IP regardless of X-Forwarded-For when trusted_proxy is off.
        for spoof in ["127.0.0.1", "::1", "203.0.113.5"] {
            assert_eq!(
                client_ip(&headers_with_xff(&[spoof]), Some(remote), false).as_deref(),
                Some("192.168.1.5"),
                "remote peer spoofing `{spoof}` must keep its own IP"
            );
        }
    }

    /// The header lines each proxy sends for a visitor at 203.0.113.5 whose own request
    /// already named 192.168.1.9 (or nothing).
    #[test]
    fn client_ip_uses_the_entry_the_trusted_proxy_added() {
        let proxy: SocketAddr = "172.18.0.2:50000".parse().unwrap();
        for (proxy_and_setting, lines, want) in [
            // Caddy `reverse_proxy` and Traefik: a value from an untrusted client is replaced.
            ("caddy, traefik", &["203.0.113.5"][..], "203.0.113.5"),
            ("nginx $remote_addr", &["203.0.113.5"], "203.0.113.5"),
            // nginx `$proxy_add_x_forwarded_for`, Caddy and Traefik with trusted sources.
            ("nginx append", &["192.168.1.9, 203.0.113.5"], "203.0.113.5"),
            (
                "nginx append, two lines in",
                &["192.168.1.9, 10.0.0.1, 203.0.113.5"],
                "203.0.113.5",
            ),
            // HAProxy `option forwardfor`: its own line after the one it received.
            ("own line", &["192.168.1.9", "203.0.113.5"], "203.0.113.5"),
            (
                "own line after two",
                &["192.168.1.9", "10.0.0.1", "203.0.113.5"],
                "203.0.113.5",
            ),
            // Visitors at home, over IPv4 and IPv6.
            ("home visitor", &["192.168.1.20"], "192.168.1.20"),
            ("ipv6", &["2001:db8::5"], "2001:db8::5"),
            // Proxies that add the port, and an IPv6 zone.
            ("port", &["192.168.1.9, 203.0.113.5:51234"], "203.0.113.5"),
            ("brackets", &["[2001:db8::5]"], "2001:db8::5"),
            (
                "brackets and port",
                &["192.168.1.9", "[2001:db8::5]:51234"],
                "2001:db8::5",
            ),
            ("zone", &["fe80::1%eth0"], "fe80::1"),
            // Not an address: kept as it is, never an earlier entry or the proxy.
            ("not an address", &["192.168.1.9, unknown"], "unknown"),
            ("hidden name", &["192.168.1.9", "_proxy1"], "_proxy1"),
            ("bad port", &["192.168.1.9:port"], "192.168.1.9:port"),
            ("blank entry", &["192.168.1.9, "], "unknown"),
            ("blank line", &["192.168.1.9", ""], "unknown"),
            // The proxy sends no header.
            ("no header", &[], "172.18.0.2"),
        ] {
            assert_eq!(
                client_ip(&headers_with_xff(lines), Some(proxy), true).as_deref(),
                Some(want),
                "{proxy_and_setting}: {lines:?}"
            );
        }
    }

    #[test]
    fn client_ip_decodes_latin1_xff_and_strips_invalid_bracketed_v6_port() {
        let v4: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        let v6: SocketAddr = "[::1]:50000".parse().unwrap();
        let proxy: SocketAddr = "172.18.0.2:50000".parse().unwrap();

        let mut bad_single = HeaderMap::new();
        bad_single.insert(
            "x-forwarded-for",
            HeaderValue::from_bytes(b"\xff, 8.8.8.8").unwrap(),
        );
        assert_eq!(
            client_ip(&bad_single, Some(v4), false).as_deref(),
            Some("8.8.8.8"),
            "latin-1 XFF from 127.0.0.1"
        );
        assert_eq!(
            client_ip(&bad_single, Some(v6), false).as_deref(),
            Some("8.8.8.8"),
            "latin-1 XFF from ::1"
        );
        assert_eq!(
            client_ip(&bad_single, Some(proxy), true).as_deref(),
            Some("8.8.8.8"),
            "latin-1 XFF with trusted_proxy=true"
        );

        // Two header lines where the first carries a non-ASCII byte and the second is a local proxy.
        let mut two_lines = HeaderMap::new();
        two_lines.append(
            "x-forwarded-for",
            HeaderValue::from_bytes(b"\xff, 8.8.8.8").unwrap(),
        );
        two_lines.append("x-forwarded-for", HeaderValue::from_static("127.0.0.1"));
        assert_eq!(
            client_ip(&two_lines, Some(v4), false).as_deref(),
            Some("8.8.8.8"),
            "two XFF lines with bad byte in first line"
        );

        // Bracketed IPv6 with non-numeric port still yields the host; IPv4 stays whole.
        assert_eq!(
            client_ip(&headers_with_xff(&["[2001:db8::1]:abc"]), Some(v4), false).as_deref(),
            Some("2001:db8::1")
        );
        assert_eq!(
            client_ip(&headers_with_xff(&["1.2.3.4:notaport"]), Some(v4), false).as_deref(),
            Some("1.2.3.4:notaport")
        );
    }
}
