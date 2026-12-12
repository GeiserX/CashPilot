//! In-process reference routes. Caller and Fixture are trusted host observations.
#![forbid(unsafe_code)]

mod render;
pub mod schema;

use axum::{
    Json, Router,
    extract::Request,
    http::{Method, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::any,
};
use cashpilot_i18n::{Catalog, resolve};
use schema::OpenApi;
use serde_json::{Value, json};
use std::sync::LazyLock;

const SCHEMA: &str = "/api/openapi.json";
const DOCS: &str = "/api/docs";
static MESSAGES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("messages.json")).expect("bundled API reference labels")
});

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Debug, Default)]
pub struct Fixture(pub Value);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Schema,
    Page,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Allow,
    Login,
    Unauthenticated,
    Forbidden(&'static str),
}

impl Route {
    pub fn access(self, role: Option<&str>) -> Access {
        match (self, role) {
            (_, Some("owner")) => Access::Allow,
            (Self::Page, None) => Access::Login,
            (Self::Schema, None) => Access::Unauthenticated,
            (Self::Schema, Some("reader")) => Access::Forbidden("api.read_only_token"),
            (Self::Schema, Some("fleet")) => {
                Access::Forbidden("api.fleet_key_only_enrolls_workers")
            }
            _ => Access::Forbidden("api.owner_access_required"),
        }
    }
}

pub fn routes() -> Router {
    Router::new()
        .route(
            SCHEMA,
            any(|req: Request| async move { handle(Route::Schema, req) }),
        )
        .route(
            DOCS,
            any(|req: Request| async move { handle(Route::Page, req) }),
        )
}

fn handle(route: Route, request: Request) -> Response {
    // Axum's get would implicitly serve HEAD, unlike the pinned routes.
    if request.method() != Method::GET {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({"detail": "Method Not Allowed"})),
        )
            .into_response();
    }
    let role = request
        .extensions()
        .get::<Caller>()
        .map(|c| c.role.as_str());
    let fixture = request
        .extensions()
        .get::<Fixture>()
        .map_or(&Value::Null, |f| &f.0);
    let language = request
        .headers()
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok());
    let messages = |saved| {
        let locale = resolve(saved, None, language);
        Catalog::web(locale, &MESSAGES["en"], &MESSAGES[locale])
    };
    let error = |status: StatusCode, key: &str| {
        let detail = messages(None).t(key, &Value::Null);
        (status, Json(json!({"detail":detail}))).into_response()
    };
    match route.access(role) {
        // page_api_docs calls _login_redirect() without a request.
        Access::Login => return Redirect::to("/login").into_response(),
        Access::Unauthenticated => return error(StatusCode::UNAUTHORIZED, "api.not_authenticated"),
        Access::Forbidden(key) => return error(StatusCode::FORBIDDEN, key),
        Access::Allow => {}
    }
    let unavailable = || {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail":"OpenAPI schema unavailable"})),
        )
            .into_response()
    };
    let Some(schema) = OpenApi::from_fixture(&fixture["schema"]) else {
        return unavailable();
    };
    let headers = [(header::CACHE_CONTROL, "no-store")];
    match route {
        Route::Schema => (headers, Json(schema)).into_response(),
        Route::Page => {
            let Ok(groups) = schema.groups() else {
                return unavailable();
            };
            let base = mount(fixture["base_path"].as_str().unwrap_or_default());
            let catalog = messages(fixture["preferences"]["language"].as_str());
            (headers, Html(render::page(&groups, base, &catalog))).into_response()
        }
    }
}

// Only a host-injected local mount can qualify page links.
fn mount(value: &str) -> &str {
    let path = value.trim().trim_end_matches('/');
    if path.len() <= 200
        && path.strip_prefix('/').is_some_and(|tail| {
            tail.split('/').all(|part| {
                !matches!(part, "" | "." | "..")
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
            })
        })
    {
        path
    } else {
        ""
    }
}
