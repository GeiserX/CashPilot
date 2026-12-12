//! Run synthetic GETs against isolated server routers without opening a listener.
#![forbid(unsafe_code)]

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use serde::Deserialize;
use serde_json::json;
use std::io;
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Group {
    Catalog,
    Readings,
    FleetSummary,
    Activity,
    PayoutRegistry,
    Updates,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    group: Group,
    path: String,
    role: Option<String>,
}

fn router(group: Group, role: Option<String>) -> Router {
    // The extension types belong to each crate. Never merge overlapping paths
    // or let a request fall through to a different group's implementation.
    macro_rules! select {
        ($api:ident) => {{
            let app = $api::routes().layer(Extension($api::Fixture(json!({}))));
            match role {
                Some(role) => app.layer(Extension($api::Caller { uid: 1, role })),
                None => app,
            }
        }};
    }
    match group {
        Group::Catalog => select!(cashpilot_catalog_api),
        Group::Readings => select!(cashpilot_readings_api),
        Group::FleetSummary => select!(cashpilot_fleet_summary_api),
        Group::Activity => select!(cashpilot_activity_api),
        Group::PayoutRegistry => select!(cashpilot_payout_registry_api),
        Group::Updates => select!(cashpilot_updates_api),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cases: Vec<Case> = serde_json::from_reader(io::stdin().lock())?;
    let mut replies = Vec::with_capacity(cases.len());
    for Case { group, path, role } in cases {
        if !path.starts_with("/api/") {
            return Err("expected a local /api/ path".into());
        }
        let request = Request::get(path)
            .header(header::ACCEPT_LANGUAGE, "en")
            .body(Body::empty())?;
        let response = router(group, role).oneshot(request).await?;
        let (parts, body) = response.into_parts();
        let content_type = parts
            .headers
            .get(header::CONTENT_TYPE)
            .map(|value| value.to_str())
            .transpose()?;
        let bytes = to_bytes(body, 8 * 1024 * 1024).await?;
        replies.push(json!([
            parts.status.as_u16(),
            content_type,
            std::str::from_utf8(&bytes)?
        ]));
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    async fn status(group: Group, path: &str, role: Option<&str>) -> StatusCode {
        let request = Request::get(path).body(Body::empty()).unwrap();
        router(group, role.map(str::to_owned))
            .oneshot(request)
            .await
            .unwrap()
            .status()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dispatch_never_falls_through_to_another_group() {
        for (group, path) in [
            (Group::Updates, "/api/earnings"),
            (Group::Readings, "/api/update-status"),
        ] {
            assert_eq!(
                status(group, path, Some("owner")).await,
                StatusCode::NOT_FOUND
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn caller_is_local_to_each_request() {
        for (role, expected) in [
            (Some("owner"), StatusCode::OK),
            (None, StatusCode::UNAUTHORIZED),
            (Some("viewer"), StatusCode::FORBIDDEN),
        ] {
            assert_eq!(status(Group::Activity, "/api/audit", role).await, expected);
        }
    }
}
