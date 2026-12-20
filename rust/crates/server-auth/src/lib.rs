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
    net::{IpAddr, SocketAddr},
    sync::Arc,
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
pub use policy::{AccessClass, classify_server_route};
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

/// Resolve the real client IP matching `app/deps.py:client_ip`.
///
/// Behind a trusted reverse proxy (`CASHPILOT_TRUSTED_PROXY=1`), uses the right-most
/// `X-Forwarded-For` entry appended by the proxy. Otherwise ignores `X-Forwarded-For`
/// and uses the direct TCP peer (`ConnectInfo<SocketAddr>`).
pub fn client_ip(
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    trusted_proxy: bool,
) -> Option<String> {
    if trusted_proxy
        && let Some(raw) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
        && let Some(last) = raw.split(',').map(str::trim).rfind(|s| !s.is_empty())
    {
        return Some(last.to_owned());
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

    /// Ensure a first-run `_setup_token` exists and is logged when no users exist yet
    /// (`app/main.py:3876-3882`).
    pub fn arm_setup_token_if_needed(&self) -> Option<String> {
        let token = self.store.with_connection_mut(|conn| {
            if conn.execute_batch("BEGIN IMMEDIATE").is_err() {
                return None;
            }
            let has_users = conn
                .query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap_or(1)
                != 0;
            if has_users {
                let _ = conn.execute_batch("ROLLBACK");
                return None;
            }
            let existing = conn
                .query_row(
                    "SELECT value FROM config WHERE key = '_setup_token'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            let token = existing.unwrap_or_else(generate_setup_token);
            let saved = conn
                .execute(
                    "INSERT INTO config (key, value, updated_at) VALUES ('_setup_token', ?1, datetime('now')) \
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = datetime('now')",
                    [&token],
                )
                .is_ok()
                && conn.execute_batch("COMMIT").is_ok();
            if saved {
                Some(token)
            } else {
                // Never leave the shared connection inside a transaction: the next
                // BEGIN IMMEDIATE would fail even after the cause clears.
                if !conn.is_autocommit() {
                    let _ = conn.execute_batch("ROLLBACK");
                }
                None
            }
        });
        if let Some(token) = token.as_deref() {
            announce_setup_token(token);
        }
        token
    }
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
    if path != "/" && !path.starts_with("/login") && !path.starts_with("/logout") {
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
        return forbidden_api("Cross-site request refused");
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
        let Some(worker) =
            authenticate_worker_headers(request.headers(), &auth.store, auth.bearer.fleet.as_ref())
        else {
            return unauthorized_api("Invalid API key");
        };
        request.extensions_mut().insert(worker);
        return next.run(request).await;
    }

    // 4. Resolve Bearer (strict: explicit invalid/ambiguous Authorization fails with 401
    //    even alongside a valid session cookie) or fall back to session cookie.
    let principal = match auth.bearer.authenticate_headers(request.headers()) {
        BearerOutcome::Matched(p) => Some(p),
        BearerOutcome::Invalid => {
            if class == AccessClass::Public {
                None
            } else {
                return unauthorized_api("Not authenticated");
            }
        }
        BearerOutcome::Absent => auth
            .sessions
            .authenticate_cookie(request.headers(), &base_path),
    };

    // 5. Enforce route access class.
    match class {
        AccessClass::Public => {
            if let Some(p) = principal {
                request.extensions_mut().insert(p);
            }
            next.run(request).await
        }
        AccessClass::Page => {
            let Some(p) = principal else {
                return login_redirect(&base_path, &path, query.as_deref());
            };
            if p.role == Role::Fleet {
                return forbidden_api("Fleet key only enrolls workers");
            }
            request.extensions_mut().insert(p);
            next.run(request).await
        }
        AccessClass::Reader => {
            let Some(p) = principal else {
                return unauthorized_api("Not authenticated");
            };
            if p.role == Role::Fleet {
                return forbidden_api("Fleet key only enrolls workers");
            }
            request.extensions_mut().insert(p);
            next.run(request).await
        }
        AccessClass::Auth => {
            let Some(p) = principal else {
                return unauthorized_api("Not authenticated");
            };
            if p.role == Role::Reader {
                return forbidden_api("Read-only token");
            }
            if p.role == Role::Fleet {
                return forbidden_api("Fleet key only enrolls workers");
            }
            request.extensions_mut().insert(p);
            next.run(request).await
        }
        AccessClass::Writer => {
            let Some(p) = principal else {
                return unauthorized_api("Not authenticated");
            };
            if p.role == Role::Reader {
                return forbidden_api("Read-only token");
            }
            if p.role == Role::Fleet {
                return forbidden_api("Fleet key only enrolls workers");
            }
            if !matches!(p.role, Role::Owner | Role::Writer) {
                return forbidden_api("Insufficient permissions");
            }
            request.extensions_mut().insert(p);
            next.run(request).await
        }
        AccessClass::Owner => {
            let Some(p) = principal else {
                return unauthorized_api("Not authenticated");
            };
            if p.role == Role::Reader {
                return forbidden_api("Read-only token");
            }
            if p.role == Role::Fleet {
                return forbidden_api("Fleet key only enrolls workers");
            }
            if p.role != Role::Owner {
                return forbidden_api("Owner access required");
            }
            request.extensions_mut().insert(p);
            next.run(request).await
        }
        AccessClass::OwnerSession => {
            let Some(p) = principal else {
                return unauthorized_api("Not authenticated");
            };
            if p.role == Role::Reader {
                return forbidden_api("Read-only token");
            }
            if p.role == Role::Fleet {
                return forbidden_api("Fleet key only enrolls workers");
            }
            if p.role != Role::Owner || p.method != AuthMethod::Session {
                return forbidden_api("Owner session required");
            }
            request.extensions_mut().insert(p);
            next.run(request).await
        }
        AccessClass::Metrics | AccessClass::WorkerAuth => unreachable!(),
    }
}
