//! The browsers page, the viewer page and the part of a service's page that picks a browser.
//! The server draws the list for everybody who signed in: the browser routes of the API refuse a
//! viewer, and a viewer may still see the state.
use crate::{
    http::{Caller, Fixture},
    layout::{Layout, request_language},
    navigation::Role,
    render,
};
use async_trait::async_trait;
use axum::{
    Extension, Json, Router,
    extract::{Path, Request},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use cashpilot_desktop_instances::{DesktopInstance, InstanceId, Provider};
use cashpilot_desktops_ui::{self as ui, WorkerDesktops};
use leptos::prelude::{IntoView, Owner, RenderHtml};
use minijinja::context;
use serde_json::{Value, json};
use std::sync::Arc;

/// What one worker said about its browsers.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Browsers(Vec<DesktopInstance>),
    /// No answer, and the server remembers no browser there.
    Silent,
    /// From before 4.1.
    TooOld,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkerBrowsers {
    pub worker_id: i64,
    pub worker_name: String,
    pub answer: Answer,
}

/// Why one browser cannot be shown, in the language of the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: StatusCode,
    pub text: String,
}

/// The host's way to the browsers. It answers soon, also when a worker does not.
#[async_trait]
pub trait Browsers: Send + Sync {
    async fn all(&self, locale: &str) -> Result<Vec<WorkerBrowsers>, Refusal>;
    async fn one(
        &self,
        worker_id: i64,
        id: &InstanceId,
        locale: &str,
    ) -> Result<DesktopInstance, Refusal>;
    /// `None` for a service that is not a browser extension in the catalog.
    fn provider(&self, slug: &str) -> Option<Provider>;
}

/// The host adds it as an extension. Without one the pages answer 404.
#[derive(Clone)]
pub struct Source(pub Arc<dyn Browsers>);

pub(crate) fn routes() -> Router {
    Router::new()
        .route("/browsers", get(list))
        .route("/browsers/target/{slug}", get(target))
        .route("/browsers/{worker_id}/{id}", get(viewer))
}

/// Who asks, and in which language.
struct Visit {
    request: Request,
    role: String,
}

impl Visit {
    /// Only for people who signed in. The other pages are empty until their scripts ask the API,
    /// which refuses a key. These carry the browsers themselves.
    fn new(request: Request) -> Result<Self, Response> {
        let Some(caller) = request.extensions().get::<Caller>().cloned() else {
            let status = StatusCode::UNAUTHORIZED;
            return Err(refuse(&request, status, "api.not_authenticated"));
        };
        let role = Role::from(caller.role.as_str());
        // An API key has no account, so its number is 0.
        if caller.uid <= 0 || !matches!(role, Role::Owner | Role::Writer | Role::Viewer) {
            return Err(refuse(
                &request,
                StatusCode::FORBIDDEN,
                "api.browser_sign_in",
            ));
        }
        Ok(Self {
            role: caller.role,
            request,
        })
    }

    fn can_manage(&self) -> bool {
        matches!(Role::from(self.role.as_str()), Role::Owner | Role::Writer)
    }

    fn layout(&self) -> Layout<'_> {
        let fixture = self.request.extensions().get::<Fixture>();
        let fixture = fixture.map_or(&Value::Null, |f| &f.0);
        Layout::new(self.request.headers(), fixture, &self.role)
    }
}

fn refuse(request: &Request, status: StatusCode, key: &str) -> Response {
    let locale = request_language(request.headers(), None).0;
    let detail = render::messages(locale).t(key, &Value::Null);
    (status, Json(json!({"detail": detail}))).into_response()
}

fn html<V: IntoView>(draw: impl FnOnce() -> V) -> String {
    Owner::new().with(|| draw().into_view().to_html())
}

/// What the crate draws, and the names of the workers from before 4.1.
fn split(all: Vec<WorkerBrowsers>) -> (Vec<WorkerDesktops>, Vec<String>) {
    let mut old = Vec::new();
    let workers = all
        .into_iter()
        .filter_map(|worker| {
            let desktops = match worker.answer {
                Answer::Browsers(desktops) => Some(desktops),
                Answer::Silent => None,
                Answer::TooOld => {
                    old.push(worker.worker_name);
                    return None;
                }
            };
            Some(WorkerDesktops {
                worker_id: worker.worker_id,
                worker_name: worker.worker_name,
                desktops,
            })
        })
        .collect();
    (workers, old)
}

/// The workers that can get a browser.
fn hosts(workers: &[WorkerDesktops]) -> Vec<Value> {
    let answered = workers.iter().filter(|worker| worker.desktops.is_some());
    answered
        .map(|worker| json!({"id": worker.worker_id, "name": worker.worker_name}))
        .collect()
}

async fn list(source: Option<Extension<Source>>, request: Request) -> Response {
    let visit = match Visit::new(request) {
        Ok(visit) => visit,
        Err(refusal) => return refusal,
    };
    let Some(Extension(Source(source))) = source else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let layout = visit.layout();
    let (workers, old, problem) = match source.all(layout.locale).await {
        Ok(all) => {
            let (workers, old) = split(all);
            (workers, old, None)
        }
        Err(refusal) => (Vec::new(), Vec::new(), Some(refusal)),
    };
    let can_manage = visit.can_manage();
    // Without the list, "no browsers yet" would be a guess.
    let panel = match problem {
        Some(_) => String::new(),
        None => html(|| ui::screen(&workers, can_manage, render::messages(layout.locale))),
    };
    let status = problem.as_ref().map_or(StatusCode::OK, |p| p.status);
    let page = layout.document(
        "browsers.html",
        context!(
            css => minijinja::Value::from_safe_string(ui::CSS.into()),
            panel => minijinja::Value::from_safe_string(panel),
            problem => problem.map(|p| p.text),
            hosts => hosts(&workers),
            old,
            can_manage,
        ),
    );
    (status, page).into_response()
}

async fn viewer(
    source: Option<Extension<Source>>,
    Path((worker_id, id)): Path<(String, String)>,
    request: Request,
) -> Response {
    let visit = match Visit::new(request) {
        Ok(visit) => visit,
        Err(refusal) => return refusal,
    };
    let layout = visit.layout();
    let back = format!("{}/browsers", layout.base);
    // The screen is for people who may use the browser. The list shows the others its state.
    if !visit.can_manage() {
        return Redirect::to(&back).into_response();
    }
    let (Some(Extension(Source(source))), Ok(worker_id), Ok(id)) =
        (source, worker_id.parse::<i64>(), InstanceId::new(id))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (status, name, panel, problem) = match source.one(worker_id, &id, layout.locale).await {
        Ok(desktop) => {
            let messages = render::messages(layout.locale);
            let panel = html(|| ui::viewer(worker_id, &desktop, &back, messages));
            (StatusCode::OK, desktop.name, panel, None)
        }
        Err(refusal) => (
            refusal.status,
            id.to_string(),
            String::new(),
            Some(refusal.text),
        ),
    };
    let page = layout.document(
        "browser_view.html",
        context!(
            css => minijinja::Value::from_safe_string(ui::CSS.into()),
            panel => minijinja::Value::from_safe_string(panel),
            name,
            problem,
        ),
    );
    (status, page).into_response()
}

/// The choice of a browser for one service, for the service's window.
async fn target(
    source: Option<Extension<Source>>,
    Path(slug): Path<String>,
    request: Request,
) -> Response {
    let visit = match Visit::new(request) {
        Ok(visit) => visit,
        Err(refusal) => return refusal,
    };
    if !visit.can_manage() {
        return refuse(&visit.request, StatusCode::FORBIDDEN, "api.read_only_token");
    }
    let Some(Extension(Source(source))) = source else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(provider) = source.provider(&slug) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let layout = visit.layout();
    let workers = match source.all(layout.locale).await {
        Ok(all) => split(all).0,
        Err(refusal) => {
            return (refusal.status, Json(json!({"detail": refusal.text}))).into_response();
        }
    };
    let messages = render::messages(layout.locale);
    let can_pick = !hosts(&workers).is_empty();
    let panel = html(|| ui::target(&workers, &slug, &provider, can_pick, messages));
    layout.document(
        "_browser_target.html",
        context!(
            panel => minijinja::Value::from_safe_string(panel),
            slug,
            can_pick,
        ),
    )
}
