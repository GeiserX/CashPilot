use crate::{
    layout::{Layout, base_path, request_language},
    navigation::{Decision, Page, Role},
    render,
};
use axum::{
    Json, Router,
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::any,
};
use serde_json::{Value, json};
use std::borrow::Cow;

/// A trusted host observation, never derived from request credentials.
#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Debug, Default)]
pub struct Fixture(pub Value);

pub fn routes() -> Router {
    Page::ALL.into_iter().fold(Router::new(), |router, page| {
        router.route(
            page.path(),
            any(move |request: Request| async move { handle(page, request, View::Snapshot) }),
        )
    })
}

/// Protected page routes (`/`, `/setup`, `/catalog`, `/settings`, `/import`,
/// `/payouts`, `/activity`, `/fleet`, `/browsers`), excluding `/onboarding` which
/// the live server owns in `auth_routes`.
pub fn routes_protected() -> Router {
    Page::ALL
        .into_iter()
        .filter(|&page| page != Page::Onboarding)
        .fold(crate::browsers::routes(), |router, page| {
            router.route(
                page.path(),
                any(move |request: Request| async move { handle(page, request, View::Live) }),
            )
        })
}

// Only filters and the selected provider slugs can come from the URL.
// The service list and permissions always come from the host.
fn panel<'a>(page: Page, role: Role, fixture: &'a Value, query: &str) -> Cow<'a, Value> {
    let data = &fixture["screen"];
    match page {
        Page::Dashboard => Cow::Borrowed(&fixture["dashboard"]),
        Page::Settings if data.is_null() => Cow::Borrowed(&fixture["preferences"]),
        Page::Setup | Page::Catalog => {
            let mut model = match data {
                Value::Array(_) => json!({"services":data}),
                Value::Object(_) => data.clone(),
                _ => json!({}),
            };
            model["can_setup"] = json!(role == Role::Owner && model["can_setup"] != false);
            let mut selected = Vec::new();
            let mut picked = false;
            for (key, value) in form_urlencoded::parse(query.as_bytes()) {
                match key.as_ref() {
                    "q" | "category" => model[key.as_ref()] = Value::String(value.into_owned()),
                    "service" => selected.push(Value::String(value.into_owned())),
                    // The setup form sends this even when every box is unchecked.
                    "picked" => picked = true,
                    _ => {}
                }
            }
            if picked || !selected.is_empty() {
                model["service"] = Value::Array(selected);
            }
            Cow::Owned(model)
        }
        _ => Cow::Borrowed(data),
    }
}

enum View {
    Live,
    Snapshot,
}

fn handle(page: Page, request: Request, view: View) -> Response {
    // FastAPI exposes only GET here. Axum's get() would also accept HEAD.
    if request.method() != Method::GET {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({"detail":"Method Not Allowed"})),
        )
            .into_response();
    }

    let fixture = request
        .extensions()
        .get::<Fixture>()
        .map_or(&Value::Null, |f| &f.0);
    let base = base_path(fixture["base_path"].as_str().unwrap_or_default());
    // The original role checks precede _page's preference read.
    let error = |status: StatusCode, key: &str| {
        let detail =
            render::messages(request_language(request.headers(), None).0).t(key, &Value::Null);
        (status, Json(json!({"detail": detail}))).into_response()
    };
    let Some(caller) = request.extensions().get::<Caller>() else {
        return error(StatusCode::UNAUTHORIZED, "api.not_authenticated");
    };
    let role = Role::from(caller.role.as_str());
    let has_users = fixture["has_any_users"].as_bool().unwrap_or(true);
    match page.decide(role, has_users) {
        Decision::OwnerRequired => error(StatusCode::FORBIDDEN, "api.owner_access_required"),
        Decision::Login => Redirect::to(&format!("{base}/login")).into_response(),
        Decision::SettingsImport => (
            [(header::CACHE_CONTROL, "no-store")],
            Redirect::temporary(&format!("{base}/settings#set-import")),
        )
            .into_response(),
        Decision::Render(Page::Onboarding) => {
            render::first_run(base, request_language(request.headers(), None).0)
        }
        Decision::Render(page) => {
            let layout = Layout::new(request.headers(), fixture, &caller.role);
            if matches!(view, View::Live) {
                return render::interactive(page, &layout);
            }
            let data = panel(
                page,
                role,
                fixture,
                request.uri().query().unwrap_or_default(),
            );
            render::document(page, &layout, &data)
        }
    }
}
