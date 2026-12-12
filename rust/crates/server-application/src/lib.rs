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
        ($api:ident, $key:literal, $router:expr) => {
            $router.route_layer(middleware::from_fn(
                |mut request: Request, next: Next| async move {
                    let extensions = request.extensions_mut();
                    // Never fall back to an independently injected group identity.
                    extensions.remove::<$api::Caller>();
                    if let Some(Caller { uid, role }) = extensions.remove::<Caller>() {
                        extensions.insert($api::Caller { uid, role });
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

    Router::new()
        .merge(group!(cashpilot_catalog_api, "catalog", catalog))
        .merge(group!(cashpilot_readings_api, "readings"))
        .merge(group!(cashpilot_activity_api, "activity"))
        .merge(group!(cashpilot_updates_api, "updates"))
        .merge(group!(cashpilot_payout_registry_api, "payout-registry"))
        .merge(group!(cashpilot_fleet_summary_api, "fleet-summary"))
}
