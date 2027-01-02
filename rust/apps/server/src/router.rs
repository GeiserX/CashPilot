//! Production server router assembly: mounts real `ServerStore`-backed routes
//! behind real auth, sessions, CSRF, and base-path handling, with a 3.x-compatible
//! 404 fallback for unknown paths, and builds the authenticated 8443 TLS
//! fleet router (`routes_v4 -> receive_v4`).
use std::{
    collections::BTreeMap,
    num::NonZeroU32,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    http::{HeaderValue, StatusCode, header},
    middleware,
    response::IntoResponse,
};
use cashpilot_config::secrets::Secret;
use cashpilot_contracts::VersionInfo;
use cashpilot_health::{Server as HealthServer, version_routes};
use cashpilot_payouts::Cashout;
use cashpilot_server_auth::{AuthState, BearerKeys, SecureCookiePolicy, enforce_server_auth};
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use ipnet::IpNet;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::{
    action_routes, activity_layers_routes, auth_routes, base_path, collector_routes, compose,
    custom_services_routes, deployed, fleet_admin_routes, fleet_bridge, fleet_insights_routes,
    identities_routes, live_routes, metadata_routes, net_earnings_routes, proxy_routes,
    status_routes, store_bridge, ui_routes, users_routes,
};

/// Configuration for building the authenticated production server routers.
pub struct ServerRouterConfig {
    pub store: Arc<ServerStore>,
    pub secret_key: Secret,
    pub bearer: BearerKeys,
    pub session_epoch: f64,
    pub secure_cookie: SecureCookiePolicy,
    pub base_path_proxies: Vec<IpNet>,
    pub metrics_enabled: bool,
    pub fleet_tls_enabled: bool,
    pub collect_interval_minutes: u32,
    pub trusted_proxy: bool,
    pub scheduler: Option<cashpilot_scheduler_runtime::Handle>,
    /// Shared live exchange rates refreshed by `Job::ExchangeRates` for `/metrics`,
    /// Dashboard (`/api/earnings/*`), Payouts (`/api/earnings/payouts`,
    /// `/api/services/{slug}/payout-progress`) and `/api/exchange-rates`.
    /// `None` starts with a USD-only quote cache and no daily export HTTP provider.
    pub rates: Option<LiveRates>,
    /// Optional frozen UTC clock for deterministic tests and parity gates.
    /// `None` uses the real system clock (`Utc::now()`).
    pub fixed_now: Option<DateTime<Utc>>,
}

/// The two real HTTP/TLS routers served by `cashpilot-server`.
pub struct ServerRouters {
    pub image_updates: Arc<crate::action_routes::ImageUpdateJob>,
    pub image_tick: cashpilot_server_jobs::ImageTick,
    pub restore_sweep: cashpilot_server_jobs::RestoreSweepHook,
    /// Mounted on the 8080 UI listener (real routes + 404 fallback).
    pub ui: Router,
    /// Mounted on the 8443 `FleetListener` TLS 1.3 listener (`routes_v4 -> receive_v4`
    /// + `earnings-import`, behind real per-worker / fleet key authentication).
    pub fleet: Router,
    pub auth: Arc<AuthState>,
}

fn open_db_connection(store: &ServerStore) -> Result<Connection, String> {
    let conn = match store.db_path() {
        Some(path) => Connection::open(path).map_err(|e| format!("open db: {e}"))?,
        None => return Err("ServerStore has no file-backed database path".to_owned()),
    };
    conn.pragma_update(None, "foreign_keys", true)
        .map_err(|e| format!("enable foreign_keys: {e}"))?;
    let _ = conn.busy_timeout(Duration::from_secs(5));
    Ok(conn)
}

fn utc_now() -> DateTime<Utc> {
    Utc::now()
}

/// Port of 3.x `GET /api/exchange-rates` (`app/main.py:14476-14480`, `app/exchange_rates.py:333-342`).
async fn api_exchange_rates(rates: LiveRates, fixed_now: Option<DateTime<Utc>>) -> Json<Value> {
    let cache = rates.cache_snapshot();
    let now = fixed_now.map_or_else(
        || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64())
        },
        |t| t.timestamp() as f64 + f64::from(t.timestamp_subsec_nanos()) * 1e-9,
    );
    let fiat: BTreeMap<&str, f64> = cache
        .fiat
        .iter()
        .filter(|(_, q)| q.is_finite())
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    let crypto_usd: BTreeMap<&str, f64> = cache
        .crypto_usd
        .iter()
        .filter(|(_, q)| q.is_finite())
        .map(|(k, v)| (k.as_str(), *v))
        .collect();
    let last_updated = if cache.last_fetch == 0.0 {
        json!(0)
    } else {
        json!(cache.last_fetch)
    };
    Json(json!({
        "fiat": fiat,
        "crypto_usd": crypto_usd,
        "last_updated": last_updated,
        "stale": cache.rates_stale(now),
        "crypto_stale": cache.crypto_rates_stale(now),
        "fiat_stale": cache.fiat_rates_stale(now),
    }))
}

async fn not_found() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "detail": "Not Found" })),
    )
}

/// Pages and API answers are never stored by a cache, unless the route set its own
/// `Cache-Control`. Static files, script bundles, health and version stay as they are.
async fn set_cache_headers(
    request: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    let path = request.uri().path();
    let public = path.starts_with("/static/")
        || path.starts_with("/i18n/")
        || matches!(path, "/api/health" | "/api/version");
    let mut response = next.run(request).await;
    if !public {
        response
            .headers_mut()
            .entry(header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("no-store"));
    }
    response
}

/// Mirror 3.x `app/main.py:_validation_error_handler` (lines 4237-4247): strip `input` and `ctx`
/// from 422 validation answers under prefixes that carry secrets, and replace the env key in
/// `loc` under `/api/deploy/` with `<environment key>`.
async fn sanitize_secret_prefix_422(
    req: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    let path = req.uri().path().to_owned();
    let is_secret_prefix = path.starts_with("/api/proxies")
        || path.starts_with("/api/deploy/")
        || path.starts_with("/api/workers/")
        || path.starts_with("/api/services/");
    let resp = next.run(req).await;
    if !is_secret_prefix || resp.status() != StatusCode::UNPROCESSABLE_ENTITY {
        return resp;
    }
    let fixed_422 = |extensions| {
        let mut out = (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "detail": [{
                    "type": "value_error",
                    "loc": ["body"],
                    "msg": "Invalid request",
                }]
            })),
        )
            .into_response();
        *out.extensions_mut() = extensions;
        out
    };
    let (parts, body) = resp.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return fixed_422(parts.extensions);
    };
    let Ok(mut val) = serde_json::from_slice::<Value>(&bytes) else {
        return fixed_422(parts.extensions);
    };
    if let Some(items) = val.get_mut("detail").and_then(Value::as_array_mut) {
        let is_deploy = path.starts_with("/api/deploy/");
        for item in items {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("input");
                obj.remove("ctx");
                if is_deploy
                    && let Some(loc) = obj.get_mut("loc").and_then(Value::as_array_mut)
                    && loc.len() > 2
                    && loc[0] == "body"
                    && loc[1] == "env"
                {
                    loc[2] = json!("<environment key>");
                }
            }
        }
    }
    let mut out = (StatusCode::UNPROCESSABLE_ENTITY, Json(val)).into_response();
    *out.extensions_mut() = parts.extensions;
    out
}

/// Build `payout_api::Context` from the static `Catalog` so every real service resolves
/// (never 404s due to an empty context).
fn catalog_payout_services() -> BTreeMap<String, cashpilot_payout_api::Service> {
    static SERVICES: OnceLock<BTreeMap<String, cashpilot_payout_api::Service>> = OnceLock::new();
    SERVICES
        .get_or_init(|| {
            let cat = live_routes::load_catalog();
            let mut map = BTreeMap::new();
            for svc in cat.services() {
                let cashout_val = svc.data().get("cashout").and_then(Value::as_object);
                let mut cashout = Cashout::default();
                let mut notes: &'static str = "";
                if let Some(co) = cashout_val {
                    cashout.min_amount = co.get("min_amount").and_then(Value::as_f64);
                    cashout.min_after_first = co.get("min_after_first").and_then(Value::as_f64);
                    cashout.min_exclusive = co
                        .get("min_exclusive")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if let Some(cur) = co.get("currency").and_then(Value::as_str) {
                        cashout.currency = Box::leak(cur.to_owned().into_boxed_str());
                    }
                    if let Some(aliases) = co.get("currency_aliases").and_then(Value::as_array) {
                        let leaked: Vec<&'static str> = aliases
                            .iter()
                            .filter_map(Value::as_str)
                            .map(|s| &*Box::leak(s.to_owned().into_boxed_str()))
                            .collect();
                        cashout.currency_aliases = Box::leak(leaked.into_boxed_slice());
                    }
                    cashout.prefer_payout_currency = co
                        .get("prefer_payout_currency")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if let Some(n) = co.get("notes").and_then(Value::as_str) {
                        notes = Box::leak(n.to_owned().into_boxed_str());
                    }
                }
                let per_node_earnings = svc.data()["collector"]["per_node_earnings"] == true;
                map.insert(
                    svc.slug().to_owned(),
                    cashpilot_payout_api::Service {
                        cashout,
                        notes,
                        node_lifetime: None,
                        discontinued: svc.is_discontinued(),
                        per_node_earnings,
                    },
                );
            }
            map
        })
        .clone()
}

/// Build `reading_health::Context` with real catalog display names and `collector.quiet_days`.
fn catalog_reading_health_context() -> cashpilot_reading_health::Context {
    let cat = live_routes::load_catalog();
    let mut names = BTreeMap::new();
    let mut quiet_days = BTreeMap::new();
    for svc in cat.services() {
        let slug = svc.slug().to_owned();
        if let Some(name) = svc.data().get("name").and_then(Value::as_str) {
            names.insert(slug.clone(), name.to_owned());
        }
        if let Some(qd) = svc
            .data()
            .get("collector")
            .and_then(|c| c.get("quiet_days"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
        {
            quiet_days.insert(slug, qd);
        }
    }
    cashpilot_reading_health::Context { names, quiet_days }
}

fn env_info_labels(headers: &axum::http::HeaderMap) -> cashpilot_updates_api::EnvLabels {
    let locale = live_routes::resolve_locale(headers);
    let msgs = deployed::messages_for(locale);
    cashpilot_updates_api::EnvLabels {
        admin_key: msgs.t("api.env.admin_key", &Value::Null),
        admin_key_desc: msgs.t("api.env.admin_key_desc", &Value::Null),
        readonly_key: msgs.t("api.env.readonly_key", &Value::Null),
        readonly_key_desc: msgs.t("api.env.readonly_key_desc", &Value::Null),
    }
}

/// Build the real authenticated UI router (8080) and Fleet TLS router (8443).
pub fn build_routers(cfg: ServerRouterConfig) -> Result<ServerRouters, String> {
    build_routers_with_setup_token(cfg, true)
}

/// Build routers with explicit control over first-run setup-token arming.
/// `serve` arms the token in its startup step, while direct disposable/test builds arm it here.
pub fn build_routers_with_setup_token(
    cfg: ServerRouterConfig,
    arm_setup_token: bool,
) -> Result<ServerRouters, String> {
    build_routers_with_live_state(cfg, arm_setup_token, None, None)
}

/// Build routers wired to the live `FleetHealthState` and `NetworkStatsState` from `ServerJobs`.
pub fn build_routers_with_live_state(
    cfg: ServerRouterConfig,
    arm_setup_token: bool,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
    network_stats: Option<cashpilot_server_jobs::NetworkStatsState>,
) -> Result<ServerRouters, String> {
    build_routers_with_jobs_health(cfg, arm_setup_token, fleet, network_stats, None)
}

/// Build routers wired to live `ServerJobs` state including `RuntimeHealth` (for
/// owner-page updates to the shared `background_locale`).
pub fn build_routers_with_jobs_health(
    cfg: ServerRouterConfig,
    arm_setup_token: bool,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
    network_stats: Option<cashpilot_server_jobs::NetworkStatsState>,
    health: Option<Arc<std::sync::Mutex<cashpilot_server_jobs::RuntimeHealth>>>,
) -> Result<ServerRouters, String> {
    build_routers_inner(
        cfg,
        arm_setup_token,
        Arc::new(crate::outside::Live::default()),
        crate::ip_checks::Settings::from_env(),
        fleet,
        network_stats,
        health,
    )
}

/// Override the upstream boundary for deterministic integration tests.
pub fn build_routers_with_clients(
    cfg: ServerRouterConfig,
    arm_setup_token: bool,
    client: Arc<dyn crate::outside::Client>,
    settings: crate::outside::Settings,
) -> Result<ServerRouters, String> {
    build_routers_inner(cfg, arm_setup_token, client, settings, None, None, None)
}

fn build_routers_inner(
    cfg: ServerRouterConfig,
    arm_setup_token: bool,
    client: Arc<dyn crate::outside::Client>,
    settings: crate::outside::Settings,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
    network_stats: Option<cashpilot_server_jobs::NetworkStatsState>,
    health: Option<Arc<std::sync::Mutex<cashpilot_server_jobs::RuntimeHealth>>>,
) -> Result<ServerRouters, String> {
    let auth = Arc::new(
        AuthState::new(
            cfg.store.clone(),
            cfg.secret_key.clone(),
            cfg.bearer,
            cfg.session_epoch,
            cfg.secure_cookie,
            cfg.metrics_enabled,
        )
        .map_err(|e| e.to_string())?
        .with_trusted_proxy(cfg.trusted_proxy),
    );

    // Arm and log the one-time first-run setup token when no users exist yet (`app/main.py:3876`).
    // The caller explicitly disables this when the serve startup step already armed it.
    if arm_setup_token {
        let _ = auth.arm_setup_token_if_needed();
    }

    let viewers = cashpilot_desktop_stream_api::Viewers::default();
    let prefs_conn = open_db_connection(&cfg.store)?;
    let payout_conn = open_db_connection(&cfg.store)?;
    let reading_health_conn = open_db_connection(&cfg.store)?;

    let interval = cfg.collect_interval_minutes.max(1);
    let fixed_now = cfg.fixed_now;
    let shared_rates = cfg.rates.unwrap_or_default();

    // Live ServerStore-backed earnings views (summary, breakdown, daily, history).
    let earnings_store = cfg.store.clone();
    let earnings_rates = shared_rates.clone();
    let earnings_router = cashpilot_earnings_api::demo_router_with_headers(
        move |headers| {
            let locale = crate::live_routes::resolve_locale(headers);
            store_bridge::load_earnings_snapshot_at_locale(
                &earnings_store,
                &earnings_rates,
                fixed_now.map_or_else(store_bridge::now_unix_secs, |t| t.timestamp()),
                locale,
            )
        },
        move || fixed_now.map_or_else(store_bridge::now_unix_secs, |t| t.timestamp()),
    );

    // Live ServerStore + scheduler-backed health probe (3.x `app/main.py:14358-14374` parity).
    let health_store = cfg.store.clone();
    let health_interval = NonZeroU32::new(interval).unwrap_or(NonZeroU32::MIN);
    let health_scheduler = cfg.scheduler.clone();
    let cached_health_age: Arc<std::sync::Mutex<Option<(Instant, Duration)>>> = Arc::new(
        std::sync::Mutex::new(Some((Instant::now(), Duration::ZERO))),
    );
    let health_router = cashpilot_health::routes(move || {
        let store = health_store.clone();
        let scheduler = health_scheduler.clone();
        let cached_health_age = cached_health_age.clone();
        async move {
            let (scheduler_running, age) = match scheduler {
                Some(handle) => match handle.snapshot().await {
                    Ok(snap) => {
                        let age = snap.health.age(snap.now);
                        if let Ok(mut cached) = cached_health_age.lock() {
                            *cached = Some((Instant::now(), age));
                        }
                        (true, age)
                    }
                    Err(_) => {
                        let age = cached_health_age
                            .lock()
                            .ok()
                            .and_then(|cached| cached.map(|(seen, age)| age + seen.elapsed()))
                            .unwrap_or(Duration::ZERO);
                        (false, age)
                    }
                },
                None => (false, Duration::ZERO),
            };
            let store_for_health = store.clone();
            let readable = tokio::task::spawn_blocking(move || {
                store_for_health.health_check_readable(Duration::from_millis(500))
            })
            .await
            .unwrap_or(false);
            Some((
                HealthServer {
                    scheduler_running,
                    collection_interval_minutes: health_interval,
                    collection_age_ms: 0,
                    database_readable: readable,
                },
                age,
            ))
        }
    });

    let mut features = vec!["protocol_v1".to_owned()];
    if cfg.fleet_tls_enabled {
        features.push("fleet_tls".to_owned());
    }
    let version = version_routes(VersionInfo::server(
        crate::store_bridge::release().current.as_str(),
        features,
    ));

    let payout_rates = shared_rates.clone();
    let payout_router = cashpilot_payout_api::router_with_connection_and_rates(
        payout_conn,
        catalog_payout_services(),
        move || payout_rates.snapshot(),
        move || fixed_now.unwrap_or_else(utc_now),
        BTreeMap::new(),
    );
    let reading_health_router = cashpilot_reading_health::router_with_connection(
        reading_health_conn,
        catalog_reading_health_context(),
        move || fixed_now.unwrap_or_else(utc_now),
    )
    .map_err(|e| format!("reading-health router: {e}"))?;

    let activity = crate::activity::Rounds::new(fixed_now);
    let identity_reconciler = crate::identity_reconcile::Reconciler::new();
    let ip_checks = Arc::new(crate::ip_checks::Checks::new(
        cfg.store.clone(),
        fixed_now,
        client.clone(),
        settings,
    ));
    let actions = crate::action_routes::ActionState::new(auth.clone(), fixed_now)
        .with_rates(shared_rates.clone())
        .with_scheduler(cfg.scheduler.clone());
    let proxies = actions.proxies.clone();
    let image_updates = actions.images.clone();
    let image_tick = crate::action_routes::images::scheduler(actions.clone());
    let restore_data_dir = cfg
        .store
        .db_path()
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_path_buf);
    let restore_uploads = Arc::new(crate::restore_uploads::RestoreUploads::new(
        restore_data_dir,
        fixed_now,
    ));
    let restore_sweep: cashpilot_server_jobs::RestoreSweepHook = {
        let uploads = Arc::clone(&restore_uploads);
        Arc::new(move || uploads.sweep())
    };
    let browser_writes = Arc::<crate::desktops::Writes>::default();
    let mut primary = Router::new()
        .merge(auth_routes::routes(auth.clone()))
        .merge(
            ui_routes::routes(cfg.store.clone(), cfg.trusted_proxy, health).layer(axum::Extension(
                crate::desktops::pages(cfg.store.clone(), viewers.clone(), browser_writes.clone()),
            )),
        )
        .merge(
            fleet_bridge::ui_worker_ingest_routes(auth.clone())
                .layer(axum::Extension(activity.clone()))
                .layer(axum::Extension(identity_reconciler.clone()))
                .layer(axum::Extension(ip_checks.clone())),
        )
        .merge(store_bridge::config_routes_with_state(
            cfg.store.clone(),
            Some(shared_rates.clone()),
            fleet.clone(),
        ))
        .merge(store_bridge::worker_directory_routes(
            cfg.store.clone(),
            fixed_now,
        ))
        .merge(live_routes::routes(
            cfg.store.clone(),
            shared_rates.clone(),
            fixed_now,
        ))
        .merge(collector_routes::routes(collector_routes::CollectorState {
            store: cfg.store.clone(),
            scheduler: cfg.scheduler.clone(),
            fleet: fleet.clone(),
            collect_interval_minutes: interval,
            fixed_now,
            image_updates: image_updates.clone(),
            rates: Some(shared_rates.clone()),
        }))
        .merge(action_routes::routes(actions.clone()))
        .merge(
            crate::worker_routes::routes(
                auth.clone(),
                proxies.clone(),
                fixed_now,
                Arc::clone(&restore_uploads),
            )
            .layer(axum::Extension(ip_checks.clone())),
        )
        .merge(compose::routes(cfg.store.clone()))
        .merge(cashpilot_earning_accounts_api::routes(
            cfg.store.clone(),
            &cfg.secret_key,
        ))
        .merge(cashpilot_star_prompt_api::routes(cfg.store.clone()))
        .merge(net_earnings_routes::routes(
            cfg.store.clone(),
            shared_rates.clone(),
            fixed_now,
        ))
        .merge(users_routes::routes(cfg.store.clone(), auth.clone()))
        .merge(fleet_admin_routes::routes(
            cfg.store.clone(),
            auth.clone(),
            fixed_now,
        ))
        .merge(metadata_routes::routes(actions.clone(), activity.clone()))
        .merge(crate::action_routes::images::routes(actions.clone()))
        .merge(cashpilot_supporter_api::routes_with_store(
            cfg.store.as_ref().clone(),
        ))
        .merge(cashpilot_updates_api::env_info_routes(
            |key| std::env::var(key).ok(),
            env_info_labels,
        ))
        .merge(custom_services_routes::routes(actions))
        .merge(crate::desktops::routes(
            cfg.store.clone(),
            auth.clone(),
            viewers.clone(),
            browser_writes,
        ))
        .merge(status_routes::routes(cfg.store.clone()))
        .merge(proxy_routes::routes_with_locks(
            cfg.store.clone(),
            fixed_now,
            proxies,
        ))
        .merge(fleet_insights_routes::routes_with_network_stats(
            cfg.store.clone(),
            shared_rates.clone(),
            network_stats,
            fixed_now,
        ))
        .merge(identities_routes::routes_with_uploads(
            cfg.store.clone(),
            auth.clone(),
            fixed_now,
            restore_uploads,
        ))
        .merge(activity_layers_routes::routes(cfg.store.clone(), fixed_now))
        .merge(crate::credential_routes::routes(auth.clone()))
        .merge(crate::import_routes::routes(cfg.store.clone()))
        .merge(crate::reward_routes::routes(
            cfg.store.clone(),
            fixed_now,
            client.clone(),
            shared_rates.clone(),
        ))
        .merge(crate::network_routes::routes_with_checks(ip_checks.clone()))
        .merge(earnings_router)
        .merge(payout_router.reset_fallback())
        .merge(reading_health_router)
        .merge(
            cashpilot_preferences_api::routes(prefs_conn).layer(axum::middleware::from_fn({
                let sched = cfg.scheduler.clone();
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    let sched = sched.clone();
                    async move {
                        let response = next.run(req).await;
                        if response
                            .extensions()
                            .get::<cashpilot_preferences_api::CollectionIntent>()
                            .is_some()
                        {
                            crate::action_routes::spawn_collection(&sched);
                        }
                        response
                    }
                }
            })),
        )
        .merge(health_router.reset_fallback())
        .merge(version)
        .route(
            "/api/exchange-rates",
            axum::routing::get({
                let fx_rates = shared_rates.clone();
                move || api_exchange_rates(fx_rates.clone(), fixed_now)
            }),
        )
        // Unknown routes return 3.x 404 after auth/CSRF/role enforcement.
        .fallback(not_found);
    if cfg.metrics_enabled {
        // 3.x app/metrics.py:296-352: the HTTP middleware and GET /metrics exist only when enabled.
        crate::metrics_bridge::init();
        let metrics_store = cfg.store.clone();
        let cache = crate::metrics_bridge::Cache::default();
        let metrics_rates = shared_rates;
        primary = primary.route(
            "/metrics",
            axum::routing::get(move || {
                crate::metrics_bridge::scrape(
                    metrics_store.clone(),
                    cache.clone(),
                    metrics_rates.clone(),
                )
            }),
        );
    }

    // Layer order (outermost runs first):
    // 1. base_path::apply (strips trusted proxy prefix & inserts RequestBasePath)
    // 2. enforce_server_auth (CSRF, Bearer/Session/Worker/Metrics auth, role guards)
    // 3. inject_verified_callers (bridges verified Principal -> crate Caller types)
    // set_cache_headers wraps 2 and 3, so refusals and redirects get the header too.
    let mut authenticated_ui = primary
        .layer(middleware::from_fn(move |request, next| {
            crate::desktops::close_viewers(viewers.clone(), request, next)
        }))
        .layer(middleware::from_fn(store_bridge::inject_verified_callers))
        .layer(middleware::from_fn(crate::worker_routes::validate))
        .layer(middleware::from_fn(sanitize_secret_prefix_422))
        .layer(middleware::from_fn_with_state(
            auth.clone(),
            enforce_server_auth,
        ))
        .layer(middleware::from_fn(set_cache_headers));
    if cfg.metrics_enabled {
        // Outside the auth layer, so route-level 401/403 answers are counted as in 3.x.
        authenticated_ui =
            authenticated_ui.layer(middleware::from_fn(crate::metrics_bridge::track));
    }
    let ui = base_path::apply_with_trust(
        authenticated_ui,
        cfg.base_path_proxies,
        cfg.metrics_enabled,
        cfg.trusted_proxy,
    );
    // Test hook: shutdown tests wait for this line, so the signal never races the accept.
    // It is read once at startup and adds no layer unless the variable is set, so it also
    // works under `cargo test --release`.
    let ui = if std::env::var_os("_TEST_LOG_REQUEST_START").is_some() {
        ui.layer(middleware::from_fn(
            |req: axum::extract::Request, next: middleware::Next| async move {
                eprintln!("test: request started {}", req.uri().path());
                next.run(req).await
            },
        ))
    } else {
        ui
    };

    let fleet = fleet_bridge::fleet_tls_router(auth.clone())
        .layer(axum::Extension(activity))
        .layer(axum::Extension(identity_reconciler))
        .layer(axum::Extension(ip_checks));

    Ok(ServerRouters {
        ui,
        fleet,
        auth,
        image_updates,
        image_tick,
        restore_sweep,
    })
}

#[cfg(test)]
mod cache_header_tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Method, Request},
        routing::get,
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn a_route_keeps_its_own_cache_control() {
        let app = Router::new()
            .route(
                "/own",
                get(|| async { ([(header::CACHE_CONTROL, "private, max-age=60")], "own") }),
            )
            .route("/none", get(|| async { "none" }).post(|| async { "form" }))
            .layer(middleware::from_fn(set_cache_headers));
        for (method, path, want) in [
            (Method::GET, "/own", Some("private, max-age=60")),
            (Method::GET, "/none", Some("no-store")),
            (Method::POST, "/none", Some("no-store")),
        ] {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let values: Vec<_> = response
                .headers()
                .get_all(header::CACHE_CONTROL)
                .iter()
                .collect();
            assert_eq!(values, Vec::from_iter(want), "{path}");
        }
    }
}
