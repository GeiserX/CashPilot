use std::collections::BTreeSet;

use axum::{
    Extension, Router,
    body::Body,
    extract::MatchedPath,
    http::{Request, StatusCode},
    middleware::{self, Next},
    response::Response,
};
use cashpilot_application_replay::routes;
use cashpilot_server_application::Observations;
use serde_json::{Value, json};
use tower::ServiceExt;

const INVENTORY: &str = include_str!("../../../compat/http/routes.jsonl");

// Observe Axum's decision before the adapter runs. The status alone cannot
// distinguish a missing file or a disabled feature from an unregistered path.
async fn record_match(request: Request<Body>, next: Next) -> Response {
    let path = request.extensions().get::<MatchedPath>().cloned();
    let mut response = next.run(request).await;
    if let Some(path) = path {
        response.extensions_mut().insert(path);
    }
    response
}

fn sample(template: &str) -> String {
    template
        .split('/')
        .map(|part| match part {
            "{slug}" => "demo",
            "{command}" => "stop",
            "{rule}" => "sample",
            "{locale}.js" => "en.js",
            "{path:path}" => "styles/sample.css",
            "{instance}" | "{user_id}" | "{identity_id}" | "{proxy_id}" | "{payout_id}"
            | "{worker_id}" | "{token_id}" => "1",
            literal => {
                assert!(!literal.contains('{'), "missing sample for {template}");
                literal
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn expected_path(template: &str) -> &str {
    match template {
        "/static/{path:path}" => "/static/{*path}",
        "/i18n/{locale}.js" => "/i18n/{*path}",
        path => path,
    }
}

async fn dispatch(app: &Router, method: &str, path: &str) -> (StatusCode, Option<MatchedPath>) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .unwrap();
    let mut response = app.clone().oneshot(request).await.unwrap();
    (response.status(), response.extensions_mut().remove())
}

async fn check_inventory(
    app: Router,
    surface: &str,
    count: usize,
    accepts: impl Fn(&str, StatusCode) -> bool,
) {
    let app = app.route_layer(middleware::from_fn(record_match));
    let mut seen = BTreeSet::new();
    let mut gaps = Vec::new();
    for line in INVENTORY.lines() {
        let record: Value = serde_json::from_str(line).unwrap();
        let object = record.as_object().unwrap();
        assert_eq!(object.len(), 1, "{line}");
        let key = object.keys().next().unwrap();
        let (group, operation) = key.split_once(' ').unwrap();
        if group != surface {
            continue;
        }
        assert!(seen.insert(operation.to_owned()), "duplicate {key}");
        let (method, template) = operation.split_once(' ').unwrap();
        let path = sample(template);
        let (status, matched) = dispatch(&app, method, &path).await;
        let actual = matched.as_ref().map(MatchedPath::as_str);
        if actual != Some(expected_path(template))
            || status == StatusCode::METHOD_NOT_ALLOWED
            || !accepts(template, status)
        {
            gaps.push(format!(
                "{key} at {path} matched {actual:?} and returned {status}"
            ));
        }
    }
    assert!(gaps.is_empty(), "dispatch gaps\n{}", gaps.join("\n"));
    assert_eq!(seen.len(), count, "{surface} operation count");
}

#[tokio::test]
async fn pinned_server_operations_dispatch() {
    let observations = Observations(json!({
        "metrics": {"enabled": true},
        "assets": {"assets": {"styles/sample.css": "body{}"}, "catalogs": {"en": {}}}
    }));
    let app = routes().unwrap().layer(Extension(observations));
    check_inventory(app, "server", 177, |path, status| match path {
        "/metrics" => status == StatusCode::UNAUTHORIZED,
        "/static/{path:path}" | "/i18n/{locale}.js" => status == StatusCode::OK,
        _ => !status.is_server_error(),
    })
    .await;
}

#[tokio::test]
async fn pinned_worker_operations_dispatch_separately() {
    let app =
        cashpilot_worker_api::routes().layer(Extension(cashpilot_worker_api::Fixture(json!({
            "health": {
                "worker": "sample",
                "heartbeat": {"state": "unconfigured"},
                "docker": {"state": "reachable"}
            }
        }))));
    check_inventory(app, "worker", 45, |path, status| {
        let public = matches!(
            path,
            "/openapi.json" | "/docs" | "/docs/oauth2-redirect" | "/redoc" | "/api/health"
        );
        status
            == if public {
                StatusCode::OK
            } else {
                StatusCode::UNAUTHORIZED
            }
    })
    .await;
}

#[tokio::test]
async fn routing_errors_and_handler_refusals_are_distinct() {
    let app = routes()
        .unwrap()
        .route_layer(middleware::from_fn(record_match));
    let (status, matched) = dispatch(&app, "GET", "/api/containers").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(matched.is_none(), "worker inventory leaked into the server");

    let (status, matched) = dispatch(&app, "GET", "/metrics").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(matched.unwrap().as_str(), "/metrics");

    let (status, matched) = dispatch(&app, "POST", "/api/health").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(matched.unwrap().as_str(), "/api/health");
}
