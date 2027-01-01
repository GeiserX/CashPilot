//! Declarative route-level authorization policy matching Python 3.x `app/deps.py`
//! and all 182 server routes (plus 4.0 `GET /api/version`).
use axum::http::Method;

/// Required access level for a server route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessClass {
    /// No authentication required (health, version, static assets, login/register/logout/onboarding).
    Public,
    /// Browser HTML page: unauthenticated requests redirect 303 to `/login`.
    Page,
    /// Prometheus `/metrics`: gated by `metrics_enabled` and optional `CASHPILOT_METRICS_TOKEN`.
    Metrics,
    /// Worker/fleet ingestion routes: authenticated by per-worker key, fleet key, or enrollment token.
    WorkerAuth,
    /// Explicit read-only opt-in (exact 9 Python `_require_reader` routes).
    /// Allows Reader, Viewer, Writer, Owner. Denies Fleet and anonymous.
    Reader,
    /// Default authenticated API route (`_require_auth_api`).
    /// Allows Viewer, Writer, Owner. Denies Reader (`403 Read-only token`), Fleet, and anonymous.
    Auth,
    /// Writer-level API route (`_require_writer`).
    /// Allows Writer and Owner. Denies Viewer, Reader, Fleet, and anonymous.
    Writer,
    /// Owner-only API route (`_require_owner`).
    /// Allows Owner (session or admin Bearer key). Denies Writer, Viewer, Reader, Fleet, and anonymous.
    Owner,
    /// Interactive owner session only (`app/main.py:17084-17094`).
    /// Allows Owner via session cookie only; denies Bearer keys (even admin) and non-owners.
    OwnerSession,
}

/// Routes whose 3.x handler calls its guard inside the function body, after
/// FastAPI has validated the typed path, query and body parameters. On these an
/// anonymous or under-privileged caller with malformed input gets FastAPI's 422,
/// not the guard's 401/403 (3.x app/routers/users.py:39,71, app/main.py:8425,
/// 12438, 12578, 13811, 14417, 17647, 17710, 17755, 17769, 18016, 18095, 18237,
/// app/routers/activity.py:73,109,142,166, app/routers/layers.py:59,
/// app/routers/secure_vm.py:88, app/routers/ip_checks.py:103,
/// app/routers/obligations.py:100, app/routers/claims.py:284,503,544). Routes
/// that guard through `Depends` are not listed: there the guard runs first.
pub fn validates_before_guard(method: &Method, path: &str) -> bool {
    let trimmed = if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    };
    let segs: Vec<&str> = trimmed.trim_start_matches('/').split('/').collect();
    matches!(
        (method, segs.as_slice()),
        (&Method::PATCH | &Method::DELETE, ["api", "users", _])
            | (&Method::GET, ["api", "audit"])
            | (&Method::GET, ["api", "earnings", "net"])
            | (&Method::POST, ["api", "fleet", "enrollment-tokens"])
            | (
                &Method::GET | &Method::DELETE,
                ["api", "fleet", "enrollment-tokens", _]
            )
            | (&Method::DELETE, ["api", "deployments", _])
            | (&Method::POST, ["api", "activity", "settings" | "delete"])
            | (&Method::GET, ["api", "activity", "summary" | "container"])
            | (&Method::GET, ["api", "services", _, "preflight"])
            | (&Method::GET, ["api", "usage"])
            | (&Method::GET, ["api", "identities", "reuse", _])
            | (&Method::POST, ["api", "identities", _, "reveal"])
            | (&Method::DELETE, ["api", "identities", _])
            | (&Method::GET, ["api", "workers", _, "secure-vm", "commands"])
            | (&Method::POST, ["api", "workers", _, "runtime-choice"])
            | (&Method::GET, ["api", "fleet", "egress-groups"])
            | (&Method::POST, ["api", "ip-scores", "refresh"])
            | (&Method::POST, ["api", "obligations", _, _])
            | (&Method::POST, ["api", "claims", _, "mark"])
            | (&Method::PUT, ["api", "claims", _, "auto"])
            | (&Method::GET, ["api", "claims", _, "log"])
            | (&Method::GET, ["api", "services", _, "logs"])
            | (
                &Method::POST,
                ["api", "services", _, "start" | "stop" | "restart"]
            )
            | (&Method::POST, ["api", "stop" | "restart", _])
            | (&Method::DELETE, ["api", "services", _])
            | (&Method::DELETE, ["api", "remove", _])
            | (&Method::POST, ["api", "workers", _, "command"])
            | (&Method::GET, ["api", "compose"])
            | (&Method::GET, ["api", "compose", _])
    )
}

/// Classify a `(method, path)` pair into its Python 3.x [`AccessClass`].
///
/// Any unknown `/api/*` route fails closed to [`AccessClass::Owner`].
pub fn classify_server_route(method: &Method, path: &str) -> AccessClass {
    let trimmed = if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    };

    // Public endpoints & static/i18n assets
    if matches!(trimmed, "/api/health" | "/api/version") {
        // 3.x puts no auth on these (`app/main.py:14342`), so every method reaches the
        // handler's own GET-only guard and a HEAD gets its 405, as in 3.x.
        return AccessClass::Public;
    }
    if (*method == Method::GET || *method == Method::HEAD)
        && (trimmed == "/static"
            || trimmed.starts_with("/static/")
            || trimmed == "/i18n"
            || trimmed.starts_with("/i18n/")
            || trimmed == "/docs"
            || trimmed == "/openapi.json")
    {
        return AccessClass::Public;
    }
    if matches!(
        (method, trimmed),
        (&Method::GET | &Method::POST, "/login" | "/register")
            | (&Method::POST, "/logout")
            | (&Method::GET, "/onboarding")
    ) {
        return AccessClass::Public;
    }

    // Metrics
    // Axum runs the GET handler for HEAD too, so HEAD needs the same scrape token.
    if (*method == Method::GET || *method == Method::HEAD) && trimmed == "/metrics" {
        return AccessClass::Metrics;
    }

    // HTML pages (redirect unauthenticated browsers to /login)
    if *method == Method::GET
        && matches!(
            trimmed,
            "/" | "/setup"
                | "/catalog"
                | "/settings"
                | "/import"
                | "/payouts"
                | "/activity"
                | "/fleet"
                | "/api/docs"
        )
    {
        return AccessClass::Page;
    }

    // Worker / fleet ingestion routes
    if *method == Method::POST
        && matches!(
            trimmed,
            "/api/workers/heartbeat" | "/api/workers/earnings-import" | "/api/workers/retire"
        )
    {
        return AccessClass::WorkerAuth;
    }

    let segs: Vec<&str> = trimmed.trim_start_matches('/').split('/').collect();
    if segs.first().copied() != Some("api") {
        // Non-API paths default to Page (redirects to /login if unauthenticated).
        return AccessClass::Page;
    }

    // Exact 9 `_require_reader` routes (app/deps.py:195-208)
    if *method == Method::GET {
        match segs.as_slice() {
            ["api", "earnings", "summary"]
            | ["api", "earnings", "breakdown"]
            | ["api", "services", "deployed"]
            | ["api", "health", "scores"]
            | ["api", "fleet", "summary"]
            | ["api", "claims"]
            | ["api", "claims", _, "log"]
            | ["api", "obligations"]
            | ["api", "layers"] => return AccessClass::Reader,
            _ => {}
        }
    }

    // These handlers implement the owner-session check themselves so they can
    // return the localized 3.x detail for an admin Bearer key. `Owner` keeps
    // writers and viewers on the middleware's "Owner access required" detail.
    if matches!(
        (method, segs.as_slice()),
        (&Method::POST, ["api", "restore"]) | (&Method::POST, ["api", "identities", _, "change"])
    ) {
        return AccessClass::Owner;
    }

    // OwnerSession routes: /api/identities* and /api/restore*
    match segs.as_slice() {
        ["api", "identities", ..] | ["api", "restore", ..] => return AccessClass::OwnerSession,
        _ => {}
    }

    // Writer routes (`_require_writer`)
    match (method, segs.as_slice()) {
        (&Method::POST, ["api", "collect"])
        | (&Method::POST, ["api", "claims", _, "claim" | "mark"])
        | (&Method::POST, ["api", "obligations", _, _])
        | (&Method::POST, ["api", "earnings", "payouts"])
        | (&Method::DELETE, ["api", "earnings", "payouts", _])
        | (&Method::POST, ["api", "earnings", "payouts", _, "confirm" | "reject"])
        | (&Method::DELETE, ["api", "deployments", _])
        | (&Method::DELETE, ["api", "remove", _])
        | (&Method::POST, ["api", "restart" | "stop", _])
        | (&Method::GET, ["api", "services", _, "logs"])
        | (&Method::POST, ["api", "services", _, "start" | "stop" | "restart"])
        | (&Method::DELETE, ["api", "services", _])
        | (&Method::GET | &Method::POST, ["api", "star-prompt"])
        | (_, ["api", "workers", _, "desktops", ..]) => return AccessClass::Writer,
        _ => {}
    }

    // Auth routes (`_require_auth_api`: denies reader and fleet, allows viewer/writer/owner)
    match (method, segs.as_slice()) {
        (&Method::GET, ["api", "mode"])
        | (&Method::POST, ["api", "workers", _, "command"])
        | (&Method::GET | &Method::POST, ["api", "preferences"])
        | (&Method::GET, ["api", "status"])
        | (&Method::GET, ["api", "collector-alerts"])
        | (&Method::GET | &Method::POST, ["api", "compose"])
        | (&Method::GET, ["api", "compose", _])
        | (&Method::GET, ["api", "credentials", "health"])
        | (&Method::GET, ["api", "custom-services"])
        | (&Method::GET, ["api", "disclosure", "coverage"])
        | (&Method::GET, ["api", "earnings"])
        | (
            &Method::GET,
            [
                "api",
                "earnings",
                "daily" | "flatlines" | "history" | "net" | "payouts",
            ],
        )
        | (&Method::GET, ["api", "exchange-rates"])
        | (
            &Method::GET,
            [
                "api",
                "fleet",
                "economics" | "egress-groups" | "isolation-guide",
            ],
        )
        | (&Method::GET, ["api", "ip-scores"])
        | (&Method::GET, ["api", "services"])
        | (&Method::GET, ["api", "services", "available"])
        | (&Method::GET, ["api", "services", _])
        | (
            &Method::GET,
            [
                "api",
                "services",
                _,
                "deploy-risk" | "disclosure" | "payout-progress" | "preflight" | "producer-state",
            ],
        )
        | (&Method::GET, ["api", "update-status"])
        | (&Method::GET, ["api", "usage"])
        | (&Method::POST, ["api", "users", "me", "password"])
        | (&Method::GET, ["api", "workers"])
        | (&Method::GET, ["api", "workers", _]) => return AccessClass::Auth,
        _ => {}
    }

    // Everything else under /api/* (deploy, config, proxies, users, enrollment tokens,
    // earnings/accounts, income.csv, payout-registry, activity, audit, image-updates,
    // supporter-key, settings/*, workers/{id}/*, claims/{slug}/{auto,check,resume}, etc.)
    // requires Owner (fail closed).
    AccessClass::Owner
}
