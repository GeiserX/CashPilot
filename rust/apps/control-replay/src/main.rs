//! Replay a batch against fresh, in-process control routers. No listener.
#![forbid(unsafe_code)]

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Method, Request, header},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{error::Error, io};
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Group {
    ServiceControl,
    Claims,
    WorkerDirectory,
    Import,
    Deployment,
    Assets,
    Collection,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    group: Group,
    method: String,
    path: String,
    role: Option<String>,
    // Preserve even malformed JSON, whitespace and byte limits.
    #[serde(default)]
    body: String,
    fixture: Option<Value>,
    byte_range: Option<String>,
}

fn router(group: Group, role: Option<String>, fixture: Value) -> Router {
    macro_rules! select {
        ($api:ident) => {{
            let app = $api::routes().layer(Extension($api::Fixture(fixture)));
            match role {
                Some(role) => app.layer(Extension($api::Caller { uid: 1, role })),
                None => app,
            }
        }};
    }
    match group {
        Group::ServiceControl => select!(cashpilot_service_control_api),
        Group::Claims => select!(cashpilot_claims_api),
        Group::WorkerDirectory => select!(cashpilot_worker_directory_api),
        Group::Import => select!(cashpilot_import_api),
        Group::Deployment => select!(cashpilot_deployment_api),
        Group::Assets => select!(cashpilot_assets_api),
        Group::Collection => select!(cashpilot_collection_api),
    }
}

async fn replay(case: Case) -> Result<Value, Box<dyn Error>> {
    let method = Method::from_bytes(case.method.as_bytes())?;
    if !matches!(
        method,
        Method::GET | Method::HEAD | Method::POST | Method::PUT | Method::DELETE
    ) {
        return Err("unexpected replay method".into());
    }
    if !(case.path.starts_with("/api/")
        || (matches!(case.group, Group::Assets)
            && (case.path.starts_with("/static/")
                || case.path.starts_with("/i18n/")
                || matches!(case.path.as_str(), "/docs" | "/openapi.json"))))
    {
        return Err("expected a local control path".into());
    }
    let mut request = Request::builder()
        .method(method)
        .uri(case.path)
        .header(header::ACCEPT_LANGUAGE, "en")
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(span) = case.byte_range {
        request = request.header(header::RANGE, span);
    }
    let request = request.body(Body::from(case.body))?;
    let app = router(
        case.group,
        case.role,
        case.fixture.unwrap_or_else(|| json!({})),
    );
    let (parts, body) = app.oneshot(request).await?.into_parts();
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .map(|value| value.to_str())
        .transpose()?;
    let bytes = to_bytes(body, 8 * 1024 * 1024).await?;
    Ok(json!([
        parts.status.as_u16(),
        content_type,
        std::str::from_utf8(&bytes)?
    ]))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let cases: Vec<Case> = serde_json::from_reader(io::stdin().lock())?;
    let mut replies = Vec::with_capacity(cases.len());
    for case in cases {
        replies.push(replay(case).await?);
    }
    serde_json::to_writer(io::stdout().lock(), &replies)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(group: Group, path: &str) -> Case {
        Case {
            group,
            method: "GET".into(),
            path: path.into(),
            role: Some("owner".into()),
            body: String::new(),
            fixture: None,
            byte_range: None,
        }
    }

    #[tokio::test]
    async fn caller_and_routes_are_isolated() {
        for (role, expected) in [(Some("owner"), 200), (None, 401), (Some("writer"), 403)] {
            let mut request = case(Group::Import, "/api/import/drafts");
            request.role = role.map(str::to_owned);
            assert_eq!(replay(request).await.unwrap()[0], expected);
        }
        let other = case(Group::Claims, "/api/import/drafts");
        assert_eq!(replay(other).await.unwrap()[0], 404);
    }

    #[tokio::test]
    async fn body_reaches_the_selected_handler() {
        let mut request = case(Group::Claims, "/api/claims/fixture-missing/mark");
        request.method = "POST".into();
        request.body = r#"{"result":"invalid"}"#.into();
        let response = replay(request).await.unwrap();
        assert_eq!(response[0], 400);
        assert_eq!(response[1], "application/json");
    }

    #[tokio::test]
    async fn rejects_absolute_targets() {
        assert!(
            replay(case(
                Group::Import,
                "http://fixture.invalid/api/import/drafts"
            ))
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn public_range_uses_only_the_supplied_asset() {
        let mut request = case(Group::Assets, "/static/demo.txt");
        request.role = None;
        request.byte_range = Some("bytes=2-4".into());
        request.fixture = Some(json!({"assets":{"demo.txt":"abcdef"}}));
        let response = replay(request).await.unwrap();
        assert_eq!(response[0], 206);
        assert_eq!(response[2], "cde");
    }
}
