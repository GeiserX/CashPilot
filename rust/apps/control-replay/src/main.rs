//! Replay a batch against a fresh in-process application per case. No listener.
#![forbid(unsafe_code)]

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, header},
};
use cashpilot_server_application::{Caller, Observations, routes};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{error::Error, io};
use tower::ServiceExt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    group: String,
    method: String,
    path: String,
    role: Option<String>,
    // Preserve even malformed JSON, whitespace and byte limits.
    #[serde(default)]
    body: String,
    fixture: Option<Value>,
    byte_range: Option<String>,
}

async fn replay(case: Case) -> Result<Value, Box<dyn Error>> {
    if !matches!(
        case.group.as_str(),
        "service-control"
            | "claims"
            | "worker-directory"
            | "import"
            | "deployment"
            | "assets"
            | "collection"
    ) {
        return Err("unexpected control fixture group".into());
    }
    let method = Method::from_bytes(case.method.as_bytes())?;
    if !matches!(
        method,
        Method::GET | Method::HEAD | Method::POST | Method::PUT | Method::DELETE
    ) {
        return Err("unexpected replay method".into());
    }
    if !(case.path.starts_with("/api/")
        || case.path.starts_with("/static/")
        || case.path.starts_with("/i18n/")
        || matches!(case.path.as_str(), "/docs" | "/openapi.json"))
    {
        return Err("expected a local control path".into());
    }
    let observations =
        Observations::for_group(case.group, case.fixture.unwrap_or_else(|| json!({})));
    let mut request = Request::builder()
        .method(method)
        .uri(case.path)
        .extension(observations)
        .header(header::ACCEPT_LANGUAGE, "en")
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(role) = case.role {
        request = request.extension(Caller { uid: 1, role });
    }
    if let Some(span) = case.byte_range {
        request = request.header(header::RANGE, span);
    }
    let request = request.body(Body::from(case.body))?;
    // Every control probe starts with independent stores, including writes.
    let (parts, body) = routes().oneshot(request).await?.into_parts();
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
    // The comparison passes the verified services tree, so the deployment
    // simulation reads the same disclosures as the reference.
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [] => {}
        [flag, services] if flag == "--deployment-services" => {
            cashpilot_deployment_api::use_catalog(services)?;
        }
        _ => return Err("usage: cashpilot-control-replay [--deployment-services DIR]".into()),
    }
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

    fn case(group: &str, path: &str) -> Case {
        Case {
            group: group.into(),
            method: "GET".into(),
            path: path.into(),
            role: Some("owner".into()),
            body: String::new(),
            fixture: None,
            byte_range: None,
        }
    }

    #[tokio::test]
    async fn callers_are_local_and_labels_do_not_route_requests() {
        for (role, expected) in [(Some("owner"), 200), (None, 401), (Some("writer"), 403)] {
            let mut request = case("import", "/api/import/drafts");
            request.role = role.map(str::to_owned);
            assert_eq!(replay(request).await.unwrap()[0], expected);
        }
        let other = case("claims", "/api/import/drafts");
        assert_eq!(replay(other).await.unwrap()[0], 200);
        let mut request = case("claims", "/api/workers/7");
        request.fixture = Some(json!({"workers":[{"id":7,"name":"sample"}]}));
        let reply = replay(request).await.unwrap();
        assert_eq!(reply[0], 404);
        assert_eq!(
            serde_json::from_str::<Value>(reply[2].as_str().unwrap()).unwrap(),
            json!({"detail":"Worker not found"})
        );
    }

    #[tokio::test]
    async fn writes_do_not_cross_control_cases() {
        let mut create = case("import", "/api/custom-services");
        create.method = "POST".into();
        create.body = r#"{"name":"Sample Box","image":"example/box:1.2"}"#.into();
        assert_eq!(replay(create).await.unwrap()[0], 200);
        let read = replay(case("import", "/api/custom-services"))
            .await
            .unwrap();
        assert_eq!(read[0], 200);
        assert_eq!(read[2], "[]");
    }

    #[tokio::test]
    async fn body_reaches_the_selected_handler() {
        let mut request = case("claims", "/api/claims/fixture-missing/mark");
        request.method = "POST".into();
        request.body = r#"{"result":"invalid"}"#.into();
        let response = replay(request).await.unwrap();
        assert_eq!(response[0], 400);
        assert_eq!(response[1], "application/json");
    }

    #[tokio::test]
    async fn rejects_absolute_targets() {
        assert!(
            replay(case("import", "http://fixture.invalid/api/import/drafts"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn public_range_uses_only_the_supplied_asset() {
        let mut request = case("assets", "/static/demo.txt");
        request.role = None;
        request.byte_range = Some("bytes=2-4".into());
        request.fixture = Some(json!({"assets":{"demo.txt":"abcdef"}}));
        let response = replay(request).await.unwrap();
        assert_eq!(response[0], 206);
        assert_eq!(response[2], "cde");
    }
}
