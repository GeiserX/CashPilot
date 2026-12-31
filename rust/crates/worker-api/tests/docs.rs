use std::collections::BTreeSet;

use axum::{
    Extension,
    body::Body,
    http::{HeaderMap, Request, StatusCode, header},
};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const PAGES: [&str; 4] = ["/docs", "/docs/oauth2-redirect", "/redoc", "/openapi.json"];

async fn send(method: &str, path: &str, fixture: Value) -> (StatusCode, HeaderMap, String) {
    // No marker on the default public routes. A marker cannot re-enable a disabled route.
    let app = if fixture.get("docs").is_some() {
        routes().layer(Extension(Authorized))
    } else {
        routes()
    }
    .layer(Extension(Fixture(fixture)));
    let request = Request::builder()
        .uri(path)
        .method(method)
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    (
        parts.status,
        parts.headers,
        String::from_utf8(bytes.to_vec()).unwrap(),
    )
}

async fn schema(settings: Value) -> Value {
    let (status, _, body) = send("GET", "/openapi.json", json!({"docs": settings})).await;
    assert_eq!(status, StatusCode::OK);
    serde_json::from_str(&body).unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn public_head_preserves_get_headers_without_a_body() {
    for path in PAGES {
        let (status, headers, body) = send("GET", path, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let mime = if path == "/openapi.json" {
            "application/json"
        } else {
            "text/html; charset=utf-8"
        };
        assert_eq!(headers[header::CONTENT_TYPE], mime);
        assert_eq!(headers[header::CONTENT_LENGTH], body.len().to_string());
        assert!(!headers.contains_key(header::CACHE_CONTROL));
        assert!(!headers.contains_key(header::LOCATION));
        let head = send("HEAD", path, json!({})).await;
        assert_eq!(head, (status, headers, String::new()), "{path}");
    }
}

/// `/docs` and `/redoc` used to load a script, a style, fonts and an icon from
/// other sites. They now show the schema as plain HTML.
#[tokio::test(flavor = "current_thread")]
async fn reference_pages_show_the_schema_and_load_nothing() {
    let document = schema(json!({})).await;
    for path in ["/docs", "/redoc"] {
        let (_, headers, body) = send("GET", &format!("{path}?ignored=true"), json!({})).await;
        assert_eq!(
            headers[header::CONTENT_SECURITY_POLICY],
            "default-src 'none'; style-src 'unsafe-inline'"
        );
        for load in ["src=", "<link", "<script", "@import", "url("] {
            assert!(!body.contains(load), "{path} has {load}");
        }
        for (route, item) in document["paths"].as_object().unwrap() {
            for method in item.as_object().unwrap().keys() {
                let row = format!("<b>{}</b> <code>{route}</code>", method.to_uppercase());
                assert!(body.contains(&row), "{path} misses {row}");
            }
        }
        for model in document["components"]["schemas"]
            .as_object()
            .unwrap()
            .keys()
        {
            assert!(body.contains(&format!("<summary><code>{model}</code>")));
        }
        for detail in [
            "<li><code>slug</code> path, string, required</li>",
            "<li><code>lines</code> query, integer, default 50</li>",
            "<li><code>body</code> JSON, CheckedDeploySpec, required</li>",
        ] {
            assert!(body.contains(detail), "{path} misses {detail}");
        }
    }
    let (_, _, body) = send("GET", "/docs/oauth2-redirect", json!({})).await;
    assert_eq!(
        format!("{:x}", Sha256::digest(body.as_bytes())),
        "f45d60bb9f054b1712b3f9e60547eb9e1d523afd6472a4137b89eb503b37f058"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn disabled_routes_follow_fastapi_setup_dependencies() {
    for (settings, disabled) in [
        (json!({"openapi_url":null}), &PAGES[..]),
        (json!({"docs_url":""}), &PAGES[..2]),
        (json!({"swagger_ui_oauth2_redirect_url":null}), &PAGES[1..2]),
        (json!({"redoc_url":null}), &PAGES[2..3]),
    ] {
        for path in PAGES {
            let fixture = json!({"docs":settings});
            let (status, headers, body) = send("GET", path, fixture.clone()).await;
            if disabled.contains(&path) {
                assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
                assert_eq!(headers[header::CONTENT_TYPE], "application/json");
                assert_eq!(body, r#"{"detail":"Not Found"}"#);
                assert_eq!(headers[header::CONTENT_LENGTH], "22");
            } else {
                assert_eq!(status, StatusCode::OK, "{path}");
            }
            assert_eq!(
                send("HEAD", path, fixture).await,
                (status, headers, String::new())
            );
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn mounted_urls_and_version_are_request_local() {
    let settings = json!({"root_path":"/worker/ñ///","version":"  1.2.3  "});
    for path in ["/docs", "/redoc"] {
        let (_, headers, body) = send("GET", path, json!({"docs":settings})).await;
        assert!(body.contains("/worker/ñ/openapi.json"));
        assert_eq!(headers[header::CONTENT_LENGTH], body.len().to_string());
    }
    let mounted = schema(settings).await;
    assert_eq!(mounted["servers"], json!([{"url":"/worker/ñ"}]));
    assert_eq!(mounted["info"]["version"], "1.2.3");
    for root in [
        json!({"root_path":"///","version":"  "}),
        json!({"root_path":"/x","root_path_in_servers":false}),
        json!({}),
    ] {
        let default = schema(root).await;
        assert!(default.get("servers").is_none());
        assert_eq!(
            default["info"],
            json!({"title":"CashPilotClub Worker","version":"dev"})
        );
        assert_eq!(default["openapi"], "3.1.0");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn schema_contains_every_decorated_worker_operation_and_no_framework_routes() {
    let document = schema(json!({})).await;
    let mut ids = BTreeSet::new();
    let mut actual = BTreeSet::new();
    for (path, item) in document["paths"].as_object().unwrap() {
        for (method, operation) in item.as_object().unwrap() {
            assert!(ids.insert(operation["operationId"].as_str().unwrap()));
            actual.insert(format!("worker {} {path}", method.to_ascii_uppercase()));
            assert_eq!(
                operation["responses"]["200"]["description"],
                "Successful Response"
            );
            assert_eq!(
                operation["responses"].get("422").is_some(),
                operation.get("parameters").is_some() || operation.get("requestBody").is_some()
            );
        }
    }
    let mut expected = BTreeSet::new();
    for line in include_str!("../../../compat/http/routes.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        for (key, record) in row.as_object().unwrap() {
            if key.starts_with("worker ") && record["module"] == "worker_api" {
                expected.insert(key.clone());
            }
        }
    }
    assert_eq!(actual.len(), 37);
    assert_eq!(actual, expected);
}

#[tokio::test(flavor = "current_thread")]
async fn schema_distinguishes_parameter_locations_and_body_modes() {
    let doc = schema(json!({})).await;
    let paths = &doc["paths"];
    let logs = &paths["/api/containers/{slug}/logs"]["get"];
    assert_eq!(
        logs["operationId"],
        "api_container_logs_api_containers__slug__logs_get"
    );
    let params = logs["parameters"].as_array().unwrap();
    assert_eq!(
        params[0],
        json!({"name":"slug","in":"path","required":true,"schema":{"title":"Slug","type":"string"}})
    );
    assert_eq!(params[1]["schema"]["default"], 50);
    assert_eq!(params[2]["in"], "query");
    assert_eq!(params[2]["schema"]["default"], 1);
    assert_eq!(params[4]["schema"]["type"], "number");
    let deployed = &paths["/api/containers/{slug}/deploy-checked"];
    assert_eq!(deployed["post"]["requestBody"]["required"], true);
    assert_eq!(
        deployed["post"]["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/CheckedDeploySpec"
    );
    assert!(deployed["get"].get("requestBody").is_none());
    let start = &paths["/api/proxied/{slug}/{proxy_id}/start"]["post"]["requestBody"];
    assert!(start.get("required").is_none());
    assert_eq!(
        start["content"]["application/json"]["schema"]["anyOf"][1],
        json!({"type":"null"})
    );
    assert!(
        paths["/api/containers/{slug}/restore"]["post"]
            .get("requestBody")
            .is_none()
    );
    assert_eq!(
        paths["/"]["get"]["responses"]["200"]["content"]["text/html"]["schema"]["type"],
        "string"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn models_include_inheritance_constraints_and_validation_types() {
    let doc = schema(json!({})).await;
    let models = &doc["components"]["schemas"];
    assert_eq!(models.as_object().unwrap().len(), 13);
    let checked = &models["CheckedDeploySpec"];
    assert_eq!(checked["required"], json!(["image"]));
    assert_eq!(checked["properties"]["settle_seconds"]["maximum"], 600.0);
    assert_eq!(checked["properties"]["replace_existing"]["default"], false);
    assert!(
        models["DeploySpec"]["properties"]
            .get("replace_existing")
            .is_none()
    );
    assert_eq!(
        models["VerifyRequest"]["properties"]["passphrase"],
        models["BackupRequest"]["properties"]["passphrase"]
    );
    for key in ["auth_key", "password", "username", "wg_config"] {
        let kinds = &models["ProxySpec"]["properties"][key]["anyOf"];
        assert_eq!(kinds[0]["writeOnly"], true);
        assert_eq!(kinds[0]["format"], "password");
        assert_eq!(kinds[1]["type"], "null");
    }
    let backup = &models["BackupRequest"]["properties"];
    assert_eq!(
        backup["recipient_public_key"]["title"],
        "Recipient Public Key"
    );
    assert_eq!(
        backup["passphrase"]["anyOf"],
        json!([{"type":"string"},{"type":"null"}])
    );
    assert_eq!(
        models["ValidationError"]["required"],
        json!(["loc", "msg", "type"])
    );
    assert_eq!(
        models["HTTPValidationError"]["properties"]["detail"]["items"]["$ref"],
        "#/components/schemas/ValidationError"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn all_worker_models_publish_declared_and_inherited_fields() {
    let doc = schema(json!({})).await;
    let models = doc["components"]["schemas"].as_object().unwrap();
    let mut contract = serde_json::Map::new();
    for line in include_str!("../../../compat/http/models.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        contract.extend(row.as_object().unwrap().clone());
    }
    for (name, model) in models {
        if matches!(name.as_str(), "HTTPValidationError" | "ValidationError") {
            continue;
        }
        let declaration = &contract[name.as_str()];
        let mut expected: BTreeSet<_> = declaration["fields"].as_object().unwrap().keys().collect();
        let base = declaration["extends"][0].as_str().unwrap();
        if base != "BaseModel" {
            expected.extend(contract[base]["fields"].as_object().unwrap().keys());
        }
        let actual: BTreeSet<_> = model["properties"].as_object().unwrap().keys().collect();
        assert_eq!(actual, expected, "{name}");
    }
}
