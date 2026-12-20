use crate::{
    navigation::{Decision, Page, Role},
    render,
};
use axum::{
    Json, Router,
    extract::Request,
    http::{Method, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::any,
};
use cashpilot_i18n::{COOKIE, resolve_available};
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
            any(move |request: Request| async move { handle(page, request) }),
        )
    })
}

/// Protected page routes (`/`, `/setup`, `/catalog`, `/settings`, `/import`,
/// `/payouts`, `/activity`, `/fleet`), excluding `/onboarding` which the live
/// server owns in `auth_routes`.
pub fn routes_protected() -> Router {
    Page::ALL
        .into_iter()
        .filter(|&page| page != Page::Onboarding)
        .fold(Router::new(), |router, page| {
            router.route(
                page.path(),
                any(move |request: Request| async move { handle(page, request) }),
            )
        })
}

// The fixture supplies a trusted mount, never a client-supplied proxy header.
fn base_path(raw: &str) -> &str {
    let path = raw.trim().trim_end_matches('/');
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

fn handle(page: Page, request: Request) -> Response {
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
    let cookie = request
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter_map(|(key, value)| (key == COOKIE).then_some(value))
        .next_back();
    let language = request
        .headers()
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|h| h.to_str().ok());
    let locale = |saved| resolve_available(saved, cookie, language, render::installed);
    // The original role checks precede _page's preference read.
    let error = |status: StatusCode, key: &str| {
        let detail = render::messages(locale(None)).t(key, &Value::Null);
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
        Decision::Render(page) => {
            let prefs = if page == Page::Onboarding {
                &Value::Null
            } else {
                &fixture["preferences"]
            };
            let saved = prefs["language"].as_str();
            let lang = locale(saved);
            let catalog = render::messages(lang);
            let theme = render::theme(prefs["theme"].as_str());
            let data = panel(
                page,
                role,
                fixture,
                request.uri().query().unwrap_or_default(),
            );
            let Ok(html) = render::document(page, role, base, theme, &catalog, &data) else {
                return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
                    .into_response();
            };
            let mut response = Html(html).into_response();
            if saved == Some(lang) && cookie != saved {
                let headers = response.headers_mut();
                if !base.is_empty() {
                    headers.append(
                        header::SET_COOKIE,
                        "cp-lang=\"\"; Max-Age=0; Path=/; SameSite=lax"
                            .parse()
                            .unwrap(),
                    );
                }
                let path = if base.is_empty() { "/" } else { base };
                let value = format!("{COOKIE}={lang}; Max-Age=31536000; Path={path}; SameSite=lax");
                headers.append(header::SET_COOKIE, value.parse().unwrap());
            }
            response
        }
    }
}
