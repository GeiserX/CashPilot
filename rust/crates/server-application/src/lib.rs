//! In-process composition of CashPilot's synthetic server APIs.
#![forbid(unsafe_code)]

use axum::{
    Router,
    extract::Request,
    middleware::{self, Next},
};
use serde_json::{Value, json};

/// Trusted identity supplied by the host on this request only.
#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

/// Synthetic fixture objects keyed by the replay app's kebab-case group names.
#[derive(Clone, Debug, Default)]
pub struct Observations(pub Value);

impl Observations {
    /// Scope a flat replay fixture to one group. Only a matching route can read it.
    pub fn for_group(key: impl Into<String>, fixture: Value) -> Self {
        let mut all = serde_json::Map::new();
        all.insert(key.into(), fixture);
        Self(Value::Object(all))
    }
}

/// Build one application per synthetic dataset. Clones share group state.
pub fn routes() -> Router {
    assemble(cashpilot_catalog_api::routes())
}

/// Replay the same routes with a host-selected services tree and its locale overlays.
pub fn routes_with_catalog(services: &std::path::Path) -> std::io::Result<Router> {
    if !services.is_dir() || !services.join("../app/i18n/en.json").is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "expected a services directory with adjacent English messages",
        ));
    }
    Ok(assemble(cashpilot_catalog_api::routes_with_catalog(
        services,
    )?))
}

fn assemble(catalog: Router) -> Router {
    // Adapt only the matched group's distinct extension types. Axum retains
    // ownership of path matching, method dispatch and each router's state.
    macro_rules! group {
        ($api:ident, $key:literal) => {
            group!($api, $key, $api::routes())
        };
        // `$field` fills identity fields that only this group's `Caller` has.
        ($api:ident, $key:literal, $router:expr $(, $field:ident: $value:expr)*) => {
            $router.route_layer(middleware::from_fn(
                |mut request: Request, next: Next| async move {
                    let extensions = request.extensions_mut();
                    // Never fall back to an independently injected group identity.
                    extensions.remove::<$api::Caller>();
                    if let Some(Caller { uid, role }) = extensions.remove::<Caller>() {
                        extensions.insert($api::Caller { uid, role $(, $field: $value)* });
                    }
                    let fixture = extensions
                        .remove::<Observations>()
                        .and_then(|mut all| all.0.as_object_mut()?.remove($key))
                        .unwrap_or_else(|| json!({}));
                    extensions.insert($api::Fixture(fixture));
                    next.run(request).await
                },
            ))
        };
    }

    let app = Router::new();

    #[cfg(feature = "control")]
    let control = group!(cashpilot_service_control_api, "service-control");
    #[cfg(feature = "control")]
    let app = app
        .merge(control.clone())
        .merge(group!(cashpilot_claims_api, "claims"))
        .merge(group!(cashpilot_worker_directory_api, "worker-directory"))
        .merge(group!(cashpilot_import_api, "import"))
        .merge(group!(cashpilot_deployment_api, "deployment"))
        .merge(group!(cashpilot_assets_api, "assets"))
        .merge(group!(cashpilot_collection_api, "collection"));

    #[cfg(feature = "settings")]
    let app = app
        .merge(group!(cashpilot_user_directory_api, "user-directory"))
        .merge(group!(cashpilot_service_settings_api, "service-settings"))
        // Keep the standalone worker router's 404 from becoming app-wide.
        .merge(group!(cashpilot_worker_health_api, "worker-health").reset_fallback())
        .merge(group!(cashpilot_restore_api, "restore"))
        .merge(group!(cashpilot_api_docs_api, "api-docs"));

    #[cfg(feature = "metadata")]
    let app = app
        .merge(group!(cashpilot_compose_api, "compose"))
        .merge(group!(cashpilot_enrollment_api, "enrollment"))
        .merge(group!(cashpilot_identity_metadata_api, "identity-metadata"))
        .merge(group!(cashpilot_proxy_directory_api, "proxy-directory"))
        .merge(group!(cashpilot_score_history_api, "score-history").reset_fallback())
        // The Python replay identity has no name, and only the stored audit row reads it.
        .merge(group!(
            cashpilot_supporter_api,
            "supporter",
            cashpilot_supporter_api::routes(),
            username: String::new()
        ));

    #[cfg(feature = "policies")]
    let app = app
        .merge(group!(cashpilot_account_policy_api, "account-policy"))
        .merge(group!(cashpilot_protected_policy_api, "protected-policy"))
        .merge(group!(cashpilot_storage_status_api, "storage-status"));

    #[cfg(feature = "presentation")]
    let app = app
        .merge(group!(cashpilot_access_pages_api, "access-pages"))
        .merge(group!(cashpilot_metrics_api, "metrics"))
        .merge(group!(cashpilot_pages_api, "pages"));

    let app = app
        .merge(group!(cashpilot_catalog_api, "catalog", catalog))
        .merge(group!(cashpilot_readings_api, "readings"))
        .merge(group!(cashpilot_activity_api, "activity"))
        .merge(group!(cashpilot_updates_api, "updates"))
        .merge(group!(cashpilot_payout_registry_api, "payout-registry"))
        .merge(group!(cashpilot_fleet_summary_api, "fleet-summary"));

    // Starlette tries the next route when a literal path lacks the method, but
    // axum stops at the literal. Send DELETE at the catalog literals to the
    // control router, where it matches /api/services/{slug} as in Python.
    #[cfg(feature = "control")]
    let app = ["/api/services/available", "/api/services/deployed"]
        .into_iter()
        .fold(app, |app, path| {
            app.route(path, axum::routing::delete_service(control.clone()))
        });

    app
}
