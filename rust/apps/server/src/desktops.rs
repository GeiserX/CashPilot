//! Browser desktops on the fleet's workers: the routes for the page, the way to each worker,
//! and the rules for who may keep a viewer open.

mod answers;
mod limits;
mod logins;
mod viewers;
mod ways;

pub use viewers::close_viewers;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::Response;
use cashpilot_desktop_instances::{
    DesktopInstance, ExtensionState, InstanceId, InstanceStatus, Provider, SecurityScorecard,
};
use cashpilot_desktop_instances_api::{
    self as instances, CreateDesktop, DesktopFleet, DesktopRuntime, Profile, REFUSAL, RuntimeError,
    SetExtensions, UpdateDesktop,
};
use cashpilot_desktop_stream_api::{self as display, Viewers};
use cashpilot_pages_api::browsers as pages;
use cashpilot_server_auth::AuthState;
use cashpilot_store_server::ServerStore;
use reqwest::Method;
use serde_json::{Value, json};

use crate::worker_proxy::{
    ApiError, ApiErrorKind, proxy_to_worker, reason as reason_text, tr, try_worker, try_workers,
    worker_failure_text,
};
use answers::Answer;
pub use limits::Writes;
use limits::{Change, Reserved, Rules};

/// A worker answers these at once: pulls and starts go on in the background there. A stop or a
/// delete waits for Chrome to end.
const ANSWER_WAIT: Duration = Duration::from_secs(60);
/// For the other workers, before a rule is checked.
const LOOK_WAIT: Duration = Duration::from_secs(5);
/// For the page of the browsers, which is sent only when every worker answered or this has passed.
const PAGE_WAIT: Duration = Duration::from_secs(3);
/// How often a worker is asked for its list when other changes come in between.
const LOOKS: u32 = 3;

tokio::task_local! {
    /// The language of whoever sent the request.
    static LOCALE: String;
}

fn locale() -> String {
    LOCALE
        .try_with(Clone::clone)
        .unwrap_or_else(|_| "en".into())
}

fn say(key: &str, params: Value) -> String {
    tr(&locale(), key, params)
}

async fn in_their_language(request: Request, next: Next) -> Response {
    let locale = crate::live_routes::resolve_locale(request.headers());
    LOCALE.scope(locale.into(), next.run(request)).await
}

/// What the pages show. They draw the list for every role, also for one that the routes refuse.
/// They write the same copy of the lists as [`routes`], so both get the same `writes`.
pub fn pages(store: Arc<ServerStore>, viewers: Viewers, writes: Arc<Writes>) -> pages::Source {
    pages::Source(Arc::new(Fleet {
        store,
        viewers,
        writes,
        rules: provider,
    }))
}

/// Every browser route of the dashboard. Both crates check the role again for themselves.
pub fn routes(
    store: Arc<ServerStore>,
    auth: Arc<AuthState>,
    viewers: Viewers,
    writes: Arc<Writes>,
) -> Router {
    let ways = ways::Ways {
        store: store.clone(),
        beside_us: cashpilot_docker_peer::is_container_on_our_network,
    };
    let logins = logins::Logins {
        store: store.clone(),
        auth,
    };
    instances::server_routes(Arc::new(Fleet {
        store,
        viewers: viewers.clone(),
        writes,
        rules: provider,
    }))
    .merge(display::server_routes(
        viewers,
        Arc::new(ways),
        Arc::new(logins),
    ))
    .layer(middleware::from_fn(in_their_language))
}

fn provider(slug: &str) -> Option<Provider> {
    let catalog = crate::live_routes::load_catalog();
    let rule = cashpilot_browser_probe::Rule::from_service(catalog.get(slug)?.data())?;
    Some(rule.provider)
}

fn too_old() -> RuntimeError {
    RuntimeError::Conflict(say("api.browser_worker_too_old", json!({})).into())
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

// ---------------------------------------------------------------------------
// The browsers of a worker
// ---------------------------------------------------------------------------

struct Fleet {
    store: Arc<ServerStore>,
    viewers: Viewers,
    writes: Arc<Writes>,
    rules: Rules,
}

#[async_trait]
impl DesktopFleet for Fleet {
    async fn worker(&self, worker_id: i64) -> Result<Arc<dyn DesktopRuntime>, RuntimeError> {
        match try_worker(&self.store, worker_id) {
            Ok(Some(_)) => Ok(Arc::new(Remote {
                store: self.store.clone(),
                viewers: self.viewers.clone(),
                writes: self.writes.clone(),
                rules: self.rules,
                worker_id,
                wait: ANSWER_WAIT,
            })),
            Ok(None) => Err(RuntimeError::NotFound(
                say("api.worker_not_found", json!({})).into(),
            )),
            Err(err) => Err(problem(err)),
        }
    }
}

impl Fleet {
    /// A page does not wait as long as an action does.
    fn look(&self, worker_id: i64) -> Remote {
        Remote {
            store: self.store.clone(),
            viewers: self.viewers.clone(),
            writes: self.writes.clone(),
            rules: self.rules,
            worker_id,
            wait: PAGE_WAIT,
        }
    }
}

fn refusal(err: RuntimeError) -> pages::Refusal {
    let text = err.words().text.clone();
    let status = axum::response::IntoResponse::into_response(err).status();
    pages::Refusal { status, text }
}

#[async_trait]
impl pages::Browsers for Fleet {
    async fn all(&self, locale: &str) -> Result<Vec<pages::WorkerBrowsers>, pages::Refusal> {
        let workers = LOCALE
            .scope(locale.into(), async {
                try_workers(&self.store).map_err(limits::database)
            })
            .await
            .map_err(refusal)?;
        let mut asks = tokio::task::JoinSet::new();
        for (place, worker) in workers.into_iter().enumerate() {
            let remote = self.look(worker.id);
            asks.spawn(LOCALE.scope(locale.into(), async move {
                let answer = match remote.look().await {
                    Ok(Some(all)) => pages::Answer::Browsers(all),
                    Ok(None) => pages::Answer::TooOld,
                    Err(_) => pages::Answer::Silent,
                };
                let found = pages::WorkerBrowsers {
                    worker_id: worker.id,
                    worker_name: worker.name,
                    answer,
                };
                (place, found)
            }));
        }
        let mut found = asks.join_all().await;
        found.sort_by_key(|(place, _)| *place);
        Ok(found.into_iter().map(|(_, one)| one).collect())
    }

    async fn one(
        &self,
        worker_id: i64,
        id: &InstanceId,
        locale: &str,
    ) -> Result<DesktopInstance, pages::Refusal> {
        LOCALE
            .scope(locale.into(), async {
                DesktopFleet::worker(self, worker_id).await?;
                let worker = self.look(worker_id);
                match worker.get(id).await {
                    // A worker from before 4.1 has no such route, which is not "no such browser".
                    Err(RuntimeError::NotFound(why)) => {
                        worker.look().await?.ok_or_else(too_old)?;
                        Err(RuntimeError::NotFound(why))
                    }
                    answer => answer,
                }
            })
            .await
            .map_err(refusal)
    }

    fn provider(&self, slug: &str) -> Option<Provider> {
        (self.rules)(slug)
    }
}

#[derive(Clone)]
struct Remote {
    store: Arc<ServerStore>,
    viewers: Viewers,
    writes: Arc<Writes>,
    rules: Rules,
    worker_id: i64,
    wait: Duration,
}

/// The worker's reason, in the language of the page. A newer worker can have one that this
/// server does not know.
fn in_words(reason: &Value) -> String {
    let reason = reason.as_object().and_then(safe_refusal);
    let text = reason.and_then(|reason| reason_text(&locale(), &reason));
    text.unwrap_or_else(|| say("api.browser_unknown_reason", json!({})))
}

/// What a worker may say in a refusal. Its text stays on the worker: only a reason goes on.
pub(crate) fn safe_refusal(detail: &serde_json::Map<String, Value>) -> Option<Value> {
    let code = detail.get("code")?.as_str()?;
    let params = detail.get("params")?.as_object()?;
    let short = |value: &Value| value.is_number() || value.as_str().is_some_and(|s| s.len() < 2000);
    (code.len() < 100 && params.len() < 10 && params.values().all(short))
        .then(|| json!({ "error": REFUSAL, "code": code, "params": params }))
}

fn problem(err: ApiError) -> RuntimeError {
    let text = if err.detail["error"] == REFUSAL {
        in_words(&err.detail)
    } else if err.kind == Some(ApiErrorKind::AnswerTooLarge) {
        say("api.browser_answer_unreadable", json!({}))
    } else if err.outcome_unknown {
        say("api.browser_worker_silent", json!({}))
    } else if err.worker_text
        || err.kind == Some(ApiErrorKind::WorkerFailed)
        || err.detail == worker_failure_text(err.status.as_u16())
    {
        // Something else than our route answered there.
        say("api.browser_unknown_reason", json!({}))
    } else if err.status == StatusCode::INTERNAL_SERVER_ERROR {
        say("api.browser_database", json!({}))
    } else {
        match err.detail.as_str() {
            Some(text) => text.to_owned(),
            None => say("api.browser_unknown_reason", json!({})),
        }
    };
    let words = text.into();
    match err.status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            RuntimeError::InvalidInput(words)
        }
        StatusCode::NOT_FOUND => RuntimeError::NotFound(words),
        StatusCode::CONFLICT => RuntimeError::Conflict(words),
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT => {
            RuntimeError::Unavailable(words)
        }
        _ => RuntimeError::Internal(words),
    }
}

impl Remote {
    async fn call<T: Answer>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T, RuntimeError> {
        let answer = proxy_to_worker(
            &self.store,
            None,
            self.worker_id,
            method,
            &format!("/api/desktops{path}"),
            None,
            body,
            None,
            &locale(),
            self.wait,
        )
        .await
        .map_err(problem)?;
        let answer: Option<T> = serde_json::from_value(answer).ok();
        answer.and_then(T::checked).ok_or_else(|| {
            RuntimeError::Unavailable(say("api.browser_answer_unreadable", json!({})).into())
        })
    }

    /// A change that needs no permission from the rules, such as a stop.
    async fn one(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<DesktopInstance, RuntimeError> {
        let desktop = self.call(method, path, body).await?;
        limits::store_one(&self.store, &self.writes, self.worker_id, &desktop, None)?;
        self.for_the_page(desktop)
    }

    /// Asks the worker for its browsers and keeps the answer. `None`: a worker from before 4.1,
    /// which has none.
    ///
    /// Another change in between makes the answer too old to keep. Then it asks again, at most
    /// `looks` times in all. False: no answer could be kept.
    async fn refresh(
        &self,
        failed: Option<&Reserved>,
        looks: u32,
    ) -> Result<(Option<Vec<DesktopInstance>>, bool), RuntimeError> {
        let mut look = 1;
        loop {
            let (asked, asked_at) = (self.writes.now(), now());
            let all: Vec<DesktopInstance> = match self.call(Method::GET, "", None).await {
                Err(RuntimeError::NotFound(_)) => return Ok((None, true)),
                answer => answer?,
            };
            let kept = limits::store_all(
                &self.store,
                &self.writes,
                self.worker_id,
                &all,
                asked,
                asked_at,
                failed,
            )?;
            if kept || look >= looks {
                return Ok((Some(all), kept));
            }
            look += 1;
        }
    }

    /// Reads the browsers of every other worker, also of those that count as offline, and says
    /// which ones gave an answer that could be kept.
    async fn refresh_others(&self) -> Result<BTreeSet<i64>, RuntimeError> {
        let workers = try_workers(&self.store).map_err(limits::database)?;
        let mut asks = tokio::task::JoinSet::new();
        for worker in workers {
            if worker.id != self.worker_id {
                let other = Self {
                    worker_id: worker.id,
                    wait: LOOK_WAIT,
                    ..self.clone()
                };
                asks.spawn(async move {
                    let look = other.refresh(None, LOOKS).await;
                    (other.worker_id, look.is_ok_and(|(_, kept)| kept))
                });
            }
        }
        let mut answered = BTreeSet::new();
        while let Some(ask) = asks.join_next().await {
            if let Ok((worker_id, true)) = ask {
                answered.insert(worker_id);
            }
        }
        Ok(answered)
    }

    /// Checks the providers' rules, then sends the change to the worker.
    async fn guarded(
        &self,
        change: Change<'_>,
        method: Method,
        path: &str,
        body: impl FnOnce(&InstanceId) -> Option<Value>,
    ) -> Result<DesktopInstance, RuntimeError> {
        let (known, kept) = self.refresh(None, LOOKS).await?;
        if known.is_none() {
            return Err(too_old());
        }
        let adds: &[String] = match &change {
            Change::Create { extensions, .. } | Change::Extensions(_, extensions) => extensions,
            _ => &[],
        };
        let limited = |slug: &String| (self.rules)(slug).is_some_and(|p| p.one_per_household);
        let mut answered = BTreeSet::new();
        if adds.iter().any(limited) {
            answered = self.refresh_others().await?;
        }
        if kept {
            answered.insert(self.worker_id);
        }
        let reserved = limits::reserve(
            &self.store,
            &self.writes,
            self.rules,
            self.worker_id,
            &change,
            now(),
            ANSWER_WAIT,
            &answered,
        )?;
        let body = body(&reserved.id);
        match self.call(method, path, body.as_ref()).await {
            Ok(desktop) => {
                limits::store_one(
                    &self.store,
                    &self.writes,
                    self.worker_id,
                    &desktop,
                    Some(&reserved),
                )?;
                self.for_the_page(desktop)
            }
            // No answer: the worker may still do it, so the change goes on counting.
            Err(err @ RuntimeError::Unavailable(_)) => Err(err),
            // It answered, but some of the change may be in place. Ask what is.
            Err(err) => {
                let _ = self.refresh(Some(&reserved), LOOKS).await;
                Err(err)
            }
        }
    }

    /// The page shows what the server's catalog says about a provider, and not the worker's. And
    /// only the server knows who else is in the household.
    fn for_the_page(&self, mut desktop: DesktopInstance) -> Result<DesktopInstance, RuntimeError> {
        for extension in &mut desktop.extensions {
            extension.provider = (self.rules)(&extension.slug).unwrap_or_default();
        }
        desktop.warnings = limits::warnings(&self.store, self.rules, self.worker_id, &desktop)?;
        Ok(desktop)
    }

    /// `None`: a worker from before 4.1.
    async fn look(&self) -> Result<Option<Vec<DesktopInstance>>, RuntimeError> {
        let all = match self.refresh(None, 1).await.map(|(all, _)| all) {
            Err(RuntimeError::Unavailable(why)) => {
                let known = self.remembered(&why.text)?;
                if known.is_empty() {
                    return Err(RuntimeError::Unavailable(why));
                }
                known
            }
            all => match all? {
                Some(all) => all,
                None => return Ok(None),
            },
        };
        let all = all.into_iter().map(|one| self.for_the_page(one));
        Ok(Some(all.collect::<Result<_, _>>()?))
    }

    fn remembered(&self, why: &str) -> Result<Vec<DesktopInstance>, RuntimeError> {
        type Row = (String, String, Option<i64>, String);
        let rows = self
            .store
            .with_connection(|db| {
                db.prepare(
                    "SELECT instance_id, name, proxy_id, extensions FROM desktop_instances
                     WHERE worker_id = ?1 ORDER BY instance_id",
                )?
                .query_map([self.worker_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<Row>>>()
            })
            .map_err(limits::database)?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, name, proxy_id, extensions)| {
                Some(DesktopInstance {
                    id: InstanceId::new(id).ok()?,
                    name,
                    status: InstanceStatus::Error,
                    status_detail: Some(why.to_owned()),
                    status_reason: None,
                    route: proxy_id
                        .map_or(cashpilot_desktop_instances::Route::Fenced, |proxy_id| {
                            cashpilot_desktop_instances::Route::Proxy { proxy_id }
                        }),
                    extensions: serde_json::from_str::<Vec<ExtensionState>>(&extensions)
                        .unwrap_or_default(),
                    security: None,
                    chrome_version: None,
                    update_available: false,
                    warnings: Vec::new(),
                })
            })
            .collect())
    }
}

#[async_trait]
impl DesktopRuntime for Remote {
    async fn list(&self) -> Result<Vec<DesktopInstance>, RuntimeError> {
        self.look().await?.ok_or_else(too_old)
    }

    async fn get(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        let desktop = self.call(Method::GET, &format!("/{id}"), None).await?;
        self.for_the_page(desktop)
    }

    async fn create(&self, mut request: CreateDesktop) -> Result<DesktopInstance, RuntimeError> {
        let wanted = request.clone();
        let change = Change::Create {
            id: wanted.id.as_ref(),
            name: &wanted.name,
            extensions: &wanted.extensions,
            route: wanted.route,
        };
        self.guarded(change, Method::POST, "", |id| {
            request.id = Some(id.clone());
            Some(json!(request))
        })
        .await
    }

    async fn update(
        &self,
        id: &InstanceId,
        request: UpdateDesktop,
    ) -> Result<DesktopInstance, RuntimeError> {
        let (path, body) = (format!("/{id}"), json!(request));
        let Some(route) = request.route else {
            return self.one(Method::PATCH, &path, Some(&body)).await;
        };
        self.viewers.close_desktop(self.worker_id, id);
        self.guarded(Change::Route(id, route), Method::PATCH, &path, |_| {
            Some(body)
        })
        .await
    }

    async fn start(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.guarded(
            Change::Start(id),
            Method::POST,
            &format!("/{id}/start"),
            |_| None,
        )
        .await
    }

    async fn stop(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.viewers.close_desktop(self.worker_id, id);
        self.one(Method::POST, &format!("/{id}/stop"), None).await
    }

    async fn update_image(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        self.viewers.close_desktop(self.worker_id, id);
        self.one(Method::POST, &format!("/{id}/update-image"), None)
            .await
    }

    async fn set_extensions(
        &self,
        id: &InstanceId,
        slugs: Vec<String>,
    ) -> Result<DesktopInstance, RuntimeError> {
        self.viewers.close_desktop(self.worker_id, id);
        let change = Change::Extensions(id, &slugs);
        let path = format!("/{id}/extensions");
        self.guarded(change, Method::PUT, &path, |_| {
            Some(json!(SetExtensions {
                extensions: slugs.clone()
            }))
        })
        .await
    }

    async fn verify(&self, id: &InstanceId) -> Result<Option<SecurityScorecard>, RuntimeError> {
        self.call(Method::POST, &format!("/{id}/verify"), None)
            .await
    }

    async fn delete(&self, id: &InstanceId, profile: Profile) -> Result<(), RuntimeError> {
        self.viewers.close_desktop(self.worker_id, id);
        let query = [(
            "delete_profile".to_owned(),
            (profile == Profile::Delete).to_string(),
        )];
        let done = proxy_to_worker(
            &self.store,
            None,
            self.worker_id,
            Method::DELETE,
            &format!("/api/desktops/{id}"),
            Some(&query),
            None,
            None,
            &locale(),
            ANSWER_WAIT,
        )
        .await;
        match done {
            Ok(_) => {}
            // A worker's "done" has no body, and every other answer has one. Ask, instead of
            // taking any empty answer for a yes.
            Err(err) if err.is_malformed_worker_json() => match self.get(id).await {
                Err(RuntimeError::NotFound(_)) => {}
                Ok(_) => {
                    return Err(RuntimeError::Unavailable(
                        say("api.browser_still_there", json!({})).into(),
                    ));
                }
                Err(err) => return Err(err),
            },
            Err(err) => return Err(problem(err)),
        }
        limits::forget(&self.store, &self.writes, self.worker_id, id)
    }
}
