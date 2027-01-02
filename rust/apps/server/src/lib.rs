//! CashPilot 4.0 production server library exposing the authenticated UI (8080)
//! and Fleet TLS 1.3 (8443) routers and listeners.
#![forbid(unsafe_code)]

pub mod action_routes;
pub mod activity;
pub mod activity_layers_routes;
pub mod auth_routes;
pub mod base_path;
pub mod captcha;
pub mod collector_routes;
pub mod compose;
mod credential_routes;
pub mod custom_services_routes;
#[cfg(feature = "demo")]
pub mod demo;
pub mod deployed;
pub mod deployment_forget;
pub mod desktops;
pub mod detached;
pub mod eligibility;
pub mod fleet_admin_routes;
pub mod fleet_bridge;
pub mod fleet_insights_routes;
pub mod fleet_links;
pub mod identities_routes;
pub mod identity_reconcile;
mod import_routes;
mod ip_checks;
mod ip_quality_queue;
pub mod listener;
pub mod live_routes;
pub mod metadata_routes;
pub mod metrics_bridge;
pub mod net_earnings_routes;
mod network_routes;
pub mod outside;
pub mod placement;
pub mod proxy_caps;
pub mod proxy_routes;
pub mod pycompat;
pub mod restore_uploads;
mod reward_routes;
pub mod router;
pub mod s6a_support;
pub mod status_routes;
pub mod store_bridge;
mod stored_json;
pub mod ui_routes;
pub mod usage;
pub mod users_cli;
pub mod users_routes;
pub mod worker_proxy;
mod worker_routes;
mod worker_url;

/// Configure the disposable health/version/(optional demo) router used by `--disposable`.
pub async fn configure(
    proxies: Vec<ipnet::IpNet>,
    metrics: bool,
) -> impl FnOnce(axum::Router) -> axum::Router {
    #[cfg(feature = "demo")]
    let demo = demo::routes().await;
    let version = cashpilot_health::version_routes(cashpilot_contracts::VersionInfo::server(
        crate::store_bridge::release().current.as_str(),
        vec!["protocol_v1".into()],
    ));
    move |routes: axum::Router| {
        let routes = routes.merge(version);
        #[cfg(feature = "demo")]
        let routes = routes.merge(demo);
        base_path::apply(routes, proxies, metrics)
    }
}
