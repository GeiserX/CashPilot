//! Browser desktops on the fleet's workers: the routes for the page, the way to each worker,
//! and the rules for who may keep a viewer open.

mod limits;
mod viewers;

pub use viewers::close_viewers;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::http::StatusCode;
use cashpilot_desktop_instances::{
    DesktopInstance, ExtensionState, InstanceId, InstanceStatus, SecurityScorecard,
};
use cashpilot_desktop_instances_api::{
    self as instances, CreateDesktop, DesktopFleet, DesktopRuntime, Profile, RuntimeError,
    SetExtensions, UpdateDesktop,
};
use cashpilot_desktop_stream_api::Viewers;
use cashpilot_store_server::ServerStore;
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::worker_proxy::{ApiError, proxy_to_worker, try_worker, try_workers};
use limits::{Change, Reserved, Rule, Rules, Writes};

/// A worker answers these at once: pulls and starts go on in the background there. A stop or a
/// delete waits for Chrome to end.
const ANSWER_WAIT: Duration = Duration::from_secs(60);
/// For the other workers, before a rule is checked.
const LOOK_WAIT: Duration = Duration::from_secs(5);
const LOCALE: &str = "en";

/// Every browser route of the dashboard. Both crates check the role again for themselves.
pub fn routes(store: Arc<ServerStore>, viewers: Viewers) -> Router {
    instances::server_routes(Arc::new(Fleet {
        store,
        viewers,
        writes: Arc::default(),
        rules: rule,
    }))
}

/// The provider's rule, from the catalog.
fn rule(slug: &str) -> Option<Rule> {
    let catalog = crate::live_routes::load_catalog();
    let service = catalog.services().iter().find(|one| one.slug() == slug)?;
    let block = service.data().get("browser_extension")?;
    let says = |field: &str| block.get(field).and_then(Value::as_bool) == Some(true);
    let name = service.data().get("name").and_then(Value::as_str);
    Some(Rule {
        slug: slug.to_owned(),
        name: name.unwrap_or(slug).to_owned(),
        one_per_household: says("one_per_household"),
        no_proxy: says("no_proxy"),
    })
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
            Ok(None) => Err(RuntimeError::NotFound("That worker".into())),
            Err(err) => Err(problem(err)),
        }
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

fn problem(err: ApiError) -> RuntimeError {
    let text = err
        .detail
        .as_str()
        .or_else(|| err.detail.get("message").and_then(Value::as_str))
        .unwrap_or("The worker refused this")
        .to_owned();
    match err.status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            RuntimeError::InvalidInput(text)
        }
        // The worker's sentence is whole, and this error adds the end of it again.
        StatusCode::NOT_FOUND => {
            let what = text.strip_suffix(" was not found").unwrap_or(&text);
            RuntimeError::NotFound(what.to_owned())
        }
        StatusCode::CONFLICT => RuntimeError::Conflict(text),
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT => {
            RuntimeError::Unavailable(text)
        }
        _ => RuntimeError::Internal(text),
    }
}

impl Remote {
    async fn call<T: DeserializeOwned>(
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
            LOCALE,
            self.wait,
        )
        .await
        .map_err(problem)?;
        serde_json::from_value(answer).map_err(|_| {
            RuntimeError::Unavailable(
                "The worker's answer about its browsers is not readable".into(),
            )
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
        self.with_warnings(desktop)
    }

    /// Asks the worker for its browsers and keeps the answer.
    async fn refresh(
        &self,
        failed: Option<&Reserved>,
    ) -> Result<Vec<DesktopInstance>, RuntimeError> {
        let (asked, asked_at) = (self.writes.now(), now());
        let all: Vec<DesktopInstance> = match self.call(Method::GET, "", None).await {
            Err(RuntimeError::NotFound(_)) => {
                return Err(RuntimeError::Conflict(
                    "This worker is older than 4.1 and cannot run browsers. Update it first".into(),
                ));
            }
            answer => answer?,
        };
        limits::store_all(
            &self.store,
            &self.writes,
            self.worker_id,
            &all,
            asked,
            asked_at,
            failed,
        )?;
        Ok(all)
    }

    /// Brings the copy of every worker's browsers up to date. A worker that does not answer
    /// counts with what it said last.
    async fn refresh_fleet(&self) -> Result<(), RuntimeError> {
        let workers = try_workers(&self.store).map_err(limits::database)?;
        let mut asks = tokio::task::JoinSet::new();
        for worker in workers {
            if worker.id != self.worker_id && worker.status == "online" {
                let other = Self {
                    worker_id: worker.id,
                    wait: LOOK_WAIT,
                    ..self.clone()
                };
                asks.spawn(async move { other.refresh(None).await.map(drop) });
            }
        }
        while asks.join_next().await.is_some() {}
        Ok(())
    }

    /// Checks the providers' rules, then sends the change to the worker.
    async fn guarded(
        &self,
        change: Change<'_>,
        method: Method,
        path: &str,
        body: impl FnOnce(&InstanceId) -> Option<Value>,
    ) -> Result<DesktopInstance, RuntimeError> {
        self.refresh(None).await?;
        self.refresh_fleet().await?;
        let reserved = limits::reserve(
            &self.store,
            &self.writes,
            self.rules,
            self.worker_id,
            &change,
            now(),
            ANSWER_WAIT,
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
                self.with_warnings(desktop)
            }
            // No answer: the worker may still do it, so the change goes on counting.
            Err(err @ RuntimeError::Unavailable(_)) => Err(err),
            // It answered, but some of the change may be in place. Ask what is.
            Err(err) => {
                let _ = self.refresh(Some(&reserved)).await;
                Err(err)
            }
        }
    }

    fn with_warnings(&self, desktop: DesktopInstance) -> Result<DesktopInstance, RuntimeError> {
        // B1 adds the field. See the report.
        let _ = limits::warnings(&self.store, self.rules, self.worker_id, &desktop)?;
        Ok(desktop)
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
                    route: proxy_id
                        .map_or(cashpilot_desktop_instances::Route::Fenced, |proxy_id| {
                            cashpilot_desktop_instances::Route::Proxy { proxy_id }
                        }),
                    extensions: serde_json::from_str::<Vec<ExtensionState>>(&extensions)
                        .unwrap_or_default(),
                    security: None,
                    chrome_version: None,
                    update_available: false,
                })
            })
            .collect())
    }
}

#[async_trait]
impl DesktopRuntime for Remote {
    async fn list(&self) -> Result<Vec<DesktopInstance>, RuntimeError> {
        let all = match self.refresh(None).await {
            Err(RuntimeError::Unavailable(why)) => {
                let known = self.remembered(&why)?;
                if known.is_empty() {
                    return Err(RuntimeError::Unavailable(why));
                }
                known
            }
            all => all?,
        };
        all.into_iter().map(|one| self.with_warnings(one)).collect()
    }

    async fn get(&self, id: &InstanceId) -> Result<DesktopInstance, RuntimeError> {
        let desktop = self.call(Method::GET, &format!("/{id}"), None).await?;
        self.with_warnings(desktop)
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
            LOCALE,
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
                        "The worker still has this browser".into(),
                    ));
                }
                Err(err) => return Err(err),
            },
            Err(err) => return Err(problem(err)),
        }
        limits::forget(&self.store, &self.writes, self.worker_id, id)
    }
}
