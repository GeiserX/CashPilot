use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header, response::Parts},
};
use cashpilot_api_docs_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const SCHEMA: &str = "/api/openapi.json";
const DOCS: &str = "/api/docs";

fn fixture() -> Value {
    json!({
        "schema":{
            "openapi":"3.1.0", "info":{"title":"Example", "version":"1"},
            "paths":{
                "/welcome":{"get":{"summary":"Api Welcome"}},
                "/api/items/z":{"delete":{}, "head":{}, "put":{}, "patch":{},
                    "post":{
                        "description":"  Add  ``items``\ntoday (app/notes.py).\n\nMore (CashPilot-abc, tier 1) details. ",
                        "parameters":[{"name":"count","in":"query","required":true,"schema":{"type":"integer"}}],
                        "requestBody":{"content":{
                            "text/example":{"schema":{"anyOf":[{"$ref":"#/components/schemas/Item"},{"type":"null"}]}},
                            "application/json":{"schema":{"type":"string"}}
                        }}
                    },
                    "get":{"summary":"Api List", "responses":{"200":{"description":"OK"}}}
                },
                "/api/items/a":{"get":{}},
                "/api/health":{"get":{}}
            },
            "components":{"schemas":{"Item":{
                "required":["zeta"],
                "properties":{"zeta":{"type":"array","items":{"$ref":"#/components/schemas/Part"}},
                              "alpha":{"oneOf":[{"type":"integer"},{},{"type":"string"}]}}
            }}},
            "x-example":{"enabled":true}
        }
    })
}

async fn send(
    method: Method,
    path: &str,
    role: Option<&str>,
    fixture: Value,
    language: &str,
) -> (Parts, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::ACCEPT_LANGUAGE, language)
        .extension(Fixture(fixture))
        .body(Body::empty())
        .unwrap();
    if let Some(role) = role {
        request.extensions_mut().insert(Caller {
            uid: 7,
            role: role.into(),
        });
    }
    let (parts, body) = routes().oneshot(request).await.unwrap().into_parts();
    let body = to_bytes(body, 1_000_000).await.unwrap();
    (parts, String::from_utf8(body.to_vec()).unwrap())
}

async fn get(path: &str, role: Option<&str>, fixture: Value) -> (Parts, String) {
    send(Method::GET, path, role, fixture, "en").await
}

#[tokio::test]
async fn anonymous_requests_are_decided_before_reading_the_schema() {
    let (parts, text) = get(SCHEMA, None, Value::Null).await;
    assert_eq!(parts.status, StatusCode::UNAUTHORIZED);
    assert_eq!(text, r#"{"detail":"Not authenticated"}"#);
    for base in ["", "/demo/"] {
        let (parts, text) = get(DOCS, None, json!({"base_path":base})).await;
        assert_eq!(parts.status, StatusCode::SEE_OTHER);
        assert_eq!(parts.headers[header::LOCATION], "/login");
        assert!(text.is_empty());
    }
}

#[tokio::test]
async fn only_owner_passes_and_the_two_guards_have_different_details() {
    for role in ["viewer", "writer", "reader", "fleet", "admin", "unknown"] {
        for path in [SCHEMA, DOCS] {
            let (parts, body) = get(path, Some(role), fixture()).await;
            assert_eq!(parts.status, StatusCode::FORBIDDEN);
            let expected = match (path, role) {
                (SCHEMA, "reader") => "Read-only token",
                (SCHEMA, "fleet") => "The fleet key only enrolls workers",
                _ => "Owner access required",
            };
            assert_eq!(body, json!({"detail":expected}).to_string());
        }
    }
}

#[tokio::test]
async fn schema_keeps_metadata_but_excludes_the_two_hidden_routes() {
    let mut input = fixture();
    let expected = input["schema"].clone();
    input["schema"]["paths"][SCHEMA] = json!({"get":{}});
    input["schema"]["paths"][DOCS] = json!({"get":{}});
    input["preferences"] = json!({"language":"ja"});
    let (parts, text) = get(SCHEMA, Some("owner"), input).await;
    assert_eq!(parts.status, StatusCode::OK);
    assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(parts.headers[header::CONTENT_TYPE], "application/json");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), expected);
}

#[tokio::test]
async fn reference_orders_groups_paths_and_verbs_and_resolves_nullable_fields() {
    let (parts, html) = get(DOCS, Some("owner"), fixture()).await;
    assert_eq!(parts.status, StatusCode::OK);
    assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        parts.headers[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    assert!(html.contains(r#"href="/api/openapi.json" download="cashpilot-openapi.json""#));
    assert!(html.contains(r#"href="/settings" class="sidebar-link active""#));
    assert!(html.contains(" 8 operations.</p>"));
    assert_eq!(html.matches("class=\"api-method ").count(), 8);
    assert_eq!(html.matches("<details").count(), 1);
    let mut remaining = html.as_str();
    for fragment in [
        "id=\"api-health\"",
        "id=\"api-items\"",
        ">/api/items/a<",
        ">GET<",
        ">/api/items/z<",
        ">List<",
        ">POST<",
        ">Add items today.<",
        ">More details.<",
        "query · integer",
        ">Item | null<",
        ">text/example<",
        ">zeta<",
        ">Part[]<",
        ">required<",
        ">alpha<",
        ">integer | string<",
        ">PUT<",
        ">PATCH<",
        ">DELETE<",
        "id=\"api-pages\"",
        ">Welcome<",
    ] {
        remaining = remaining
            .split_once(fragment)
            .unwrap_or_else(|| panic!("missing or misplaced {fragment}"))
            .1;
    }
    // The base layout owns scripts and links. Schema data cannot add either.
    let main = html
        .split_once("<main ")
        .unwrap()
        .1
        .split_once("</main>")
        .unwrap()
        .0;
    for omitted in [
        "<script",
        "<link",
        "<style",
        "<iframe",
        "<img",
        "app/notes.py",
        "CashPilot-abc",
        "application/json",
    ] {
        assert!(!main.contains(omitted));
    }
}

#[tokio::test]
async fn escape_content_and_attributes_and_keep_non_nullable_unions_opaque() {
    let mut input = fixture();
    input["schema"]["paths"] = json!({
        "/api/a\"<b>":{"post":{
            "summary":"<script> &",
            "parameters":[{"name":"<field>", "in":"<query>"}],
            "requestBody":{"content":{"text/example":{"schema":{"oneOf":[
                {"$ref":"#/components/schemas/Item"},{"type":"string"}
            ]}}}}
        }}
    });
    let (_, html) = get(DOCS, Some("owner"), input).await;
    for literal in ["<script>", "<field>", "<query>", "<b>", "zeta"] {
        assert!(!html.contains(literal));
    }
    assert!(html.contains(" 1 operation.</p>"));
    assert!(html.contains("&lt;script&gt; &amp;"));
    assert!(html.contains("Item | string"));
    assert!(!html.contains("id=\"api-a\""));
}

#[tokio::test]
async fn locale_and_mount_are_local_observations() {
    let mut input = fixture();
    input["base_path"] = json!("/demo/");
    let (_, html) = send(Method::GET, DOCS, Some("owner"), input.clone(), "ja").await;
    assert!(html.contains("8 件の操作。</p>"));
    assert!(html.contains(r#"href="/demo/api/openapi.json""#));
    input["preferences"] = json!({"language":"en"});
    let (_, html) = send(Method::GET, DOCS, Some("owner"), input, "ja").await;
    assert!(html.contains(" 8 operations.</p>"));
}

#[tokio::test]
async fn only_explicit_get_routes_exist_and_invalid_input_has_no_fallback_document() {
    for path in [SCHEMA, DOCS] {
        for method in [Method::HEAD, Method::POST] {
            let (parts, _) = send(method, path, Some("owner"), fixture(), "en").await;
            assert_eq!(parts.status, StatusCode::METHOD_NOT_ALLOWED);
            assert_eq!(parts.headers[header::ALLOW], "GET");
        }
        let (parts, _) = get(path, Some("owner"), Value::Null).await;
        assert_eq!(parts.status, StatusCode::INTERNAL_SERVER_ERROR);
    }
    for path in ["/docs", "/redoc", "/openapi.json"] {
        let (parts, _) = get(path, Some("owner"), fixture()).await;
        assert_eq!(parts.status, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn docs_use_saved_language_theme_and_mounted_assets() {
    let mut input = fixture();
    input["base_path"] = json!("/demo/");
    input["preferences"] = json!({"language":"es", "theme":"dark"});
    input["version"] = json!("v3.7.2");
    input["username"] = json!("alice");
    let (res, html) = send(Method::GET, DOCS, Some("owner"), input, "ja").await;
    assert_eq!(res.status, 200);
    assert!(html.contains(r#"<html lang="es" dir="ltr" data-theme="dark">"#));
    assert!(html.contains(r#"href="/demo/static/css/style.css?v=v3.7.2""#));
    assert!(html.contains(r#"src="/demo/i18n/es.js?v=v3.7.2""#));
    assert!(html.contains(r#"class="avatar-dropdown-name">alice</span>"#));
    assert!(
        res.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|h| h.to_str().unwrap().starts_with("cp-lang=es;"))
    );
}
