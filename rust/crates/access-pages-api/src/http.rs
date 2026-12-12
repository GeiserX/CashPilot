use crate::{Decision, Operation, Outcome, Role, render};
use axum::{
    Json, Router,
    extract::Request,
    http::{Method, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::any,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Debug, Default)]
pub struct Fixture(pub Value);

pub fn routes() -> Router {
    Router::new()
        .route(
            "/login",
            any(|request: Request| async {
                handle(request, Some(Operation::ShowLogin), Operation::Login)
            }),
        )
        .route(
            "/register",
            any(|request: Request| async {
                handle(request, Some(Operation::ShowRegister), Operation::Register)
            }),
        )
        .route(
            "/logout",
            any(|request: Request| async { handle(request, None, Operation::Logout) }),
        )
}

// Same local mount syntax as pages-api. A redirect always ends in a fixed path.
fn mount(raw: &str) -> &str {
    let base = raw.trim().trim_end_matches('/');
    if base.len() <= 200
        && base.strip_prefix('/').is_some_and(|tail| {
            tail.split('/').all(|segment| {
                !matches!(segment, "" | "." | "..")
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
            })
        })
    {
        base
    } else {
        ""
    }
}

fn detail(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"detail":message}))).into_response()
}

fn handle(request: Request, get: Option<Operation>, post: Operation) -> Response {
    let operation = match (request.method(), get) {
        (&Method::GET, Some(op)) => op,
        (&Method::POST, _) => post,
        _ => {
            let allow = if get.is_some() { "GET, POST" } else { "POST" };
            return (
                [(header::ALLOW, allow)],
                detail(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed"),
            )
                .into_response();
        }
    };
    let language = request
        .headers()
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|value| value.to_str().ok());
    let messages = || render::messages(language);
    let Some(caller) = request.extensions().get::<Caller>() else {
        return detail(
            StatusCode::UNAUTHORIZED,
            &messages().t("api.not_authenticated", &Value::Null),
        );
    };
    let fixture = request
        .extensions()
        .get::<Fixture>()
        .map_or(&Value::Null, |f| &f.0);
    let role = Role::from(caller.role.as_str());
    let base = mount(fixture["base_path"].as_str().unwrap_or_default());
    let has_users = fixture["has_any_users"].as_bool();
    let private_network = fixture["private_network"].as_bool().unwrap_or(false);
    // Require explicit setup state before presenting a completed registration.
    let outcome = fixture
        .get("identity_outcome")
        .filter(|value| {
            value.is_string() && (operation != Operation::Register || has_users.is_some())
        })
        .and_then(|value| Outcome::deserialize(value).ok());

    let decision = operation.decide(role, has_users.unwrap_or(true), private_network, outcome);
    match decision {
        Decision::Redirect(path) => Redirect::to(&format!("{base}{path}")).into_response(),
        Decision::Show(page) => {
            Html(render::document(page, base, &messages(), None)).into_response()
        }
        Decision::Error(page, status, key) => (
            StatusCode::from_u16(status).unwrap(),
            Html(render::document(page, base, &messages(), Some(key))),
        )
            .into_response(),
        Decision::Detail(status, key) => detail(
            StatusCode::from_u16(status).unwrap(),
            &messages().t(key, &Value::Null),
        ),
        Decision::RateLimited => detail(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many login attempts. Try again in a few minutes.",
        ),
        Decision::Unavailable => detail(StatusCode::SERVICE_UNAVAILABLE, "Service Unavailable"),
    }
}
