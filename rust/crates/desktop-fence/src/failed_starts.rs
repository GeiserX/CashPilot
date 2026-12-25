//! Port of Go `internal/runtime/failed_starts.go` and
//! `internal/services/failed_starts.go` (R39, the StartFailedStarts half): Docker
//! tries a restarting container once when its daemon starts; an earner whose start
//! failed there is started again by the app, one try per container every
//! [`START_RETRY`].

use crate::docker::{
    DirectStart, Docker, DockerError, Inspect, LABEL_SERVICE, first_name, instance_of,
    is_desktop_container, is_proxied,
};
use crate::setaside::{lock_within, set_aside_base};
use cashpilot_desktop_app::{BoxFuture, HeldSlug, Settled, SlugLocker};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Go services/failed_starts.go:17.
pub const START_RETRY: Duration = Duration::from_secs(5 * 60);
/// Go fence_gated_start.go:373-381, the bound of a change the app makes on its own.
pub const HELD_CHANGE_BOUND: Duration = Duration::from_secs(12 * 60);

/// Go `runtime.FailedStart`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedStart {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub instance: i64,
    pub error: String,
}

/// Go `failedStart` (runtime/failed_starts.go:85-108).
pub fn failed_start(c: &Inspect) -> Option<FailedStart> {
    let (Some(state), Some(policy), Some(labels)) = (&c.state, &c.restart_policy, &c.labels) else {
        return None;
    };
    if state != "exited" {
        return None;
    }
    let reason = c.state_error.trim();
    if reason.is_empty() || (policy != "unless-stopped" && policy != "always") {
        return None;
    }
    let slug = labels.get(LABEL_SERVICE).cloned().unwrap_or_default();
    if !is_desktop_container(labels) || slug.is_empty() || is_proxied(labels) {
        return None;
    }
    Some(FailedStart {
        id: c.id.clone(),
        name: c.name.strip_prefix('/').unwrap_or(&c.name).to_owned(),
        slug,
        instance: instance_of(labels),
        error: reason.to_owned(),
    })
}

/// Go `(*DockerProvider).FailedStarts` (runtime/failed_starts.go:43-82). Whether one may be
/// started again is asked right before that (see [`Settled`]).
pub async fn failed_starts<D: Docker + ?Sized>(
    docker: &D,
) -> Result<Vec<FailedStart>, DockerError> {
    let list = docker.list_desktop(true).await?;
    let mut failed = Vec::new();
    for c in list {
        let slug = c.labels.get(LABEL_SERVICE).map_or("", String::as_str);
        if c.state != "exited"
            || !is_desktop_container(&c.labels)
            || slug.is_empty()
            || is_proxied(&c.labels)
        {
            continue;
        }
        if set_aside_base(&first_name(&c.names), &c.labels).is_some() {
            continue;
        }
        match docker.inspect(&c.id).await {
            Err(DockerError::NotFound(_)) => continue,
            Err(e) => return Err(e),
            Ok(got) => {
                if let Some(f) = failed_start(&got) {
                    failed.push(f);
                }
            }
        }
    }
    Ok(failed)
}

/// The Manager calls a retry makes (Go services.Manager): the runtime the service is on
/// now, the start and the event log. Its route is part of [`DirectStart`].
pub trait RetryHost: DirectStart {
    /// `FailedStarts` of the Docker provider; `None` when no provider lists them.
    fn failed_starts(&self) -> BoxFuture<'_, Option<Result<Vec<FailedStart>, String>>>;
    /// Go `m.providerForSlug(slug) == provider`: still deployed on Docker.
    fn on_docker(&self, slug: &str) -> bool;
    /// The proof that the container `id` may be started, made from a new list
    /// ([`crate::docker::settled`]). An error: why it may not.
    fn settled<'a>(
        &'a self,
        held: &'a HeldSlug,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Settled<'a>, String>>;
    /// Go `m.start` / `m.startCopy` (instance > 1), with their own refusals. It starts the
    /// container of `settled`, never another one that has its name by now.
    fn start<'a>(
        &'a self,
        settled: Settled<'a>,
        failed: &'a FailedStart,
    ) -> BoxFuture<'a, Result<(), String>>;
    fn record_event(&self, slug: &str, event: &str, detail: &str);
}

/// Go `failedStartState` plus `StartFailedStarts` (services/failed_starts.go:27-131).
pub struct FailedStartRetrier {
    running: tokio::sync::Mutex<()>,
    tried_at: Mutex<HashMap<String, Instant>>,
    pub slugs: SlugLocker,
    pub lock_bound: Duration,
}

impl FailedStartRetrier {
    pub fn new(slugs: SlugLocker) -> Self {
        Self {
            running: tokio::sync::Mutex::new(()),
            tried_at: Mutex::new(HashMap::new()),
            slugs,
            lock_bound: HELD_CHANGE_BOUND,
        }
    }

    /// Go `StartFailedStarts`: the names it started again. A pass that finds another
    /// running returns at once. Never fails. With `cancel` it ends between two services.
    pub async fn start_failed_starts(
        &self,
        host: &dyn RetryHost,
        cancel: &CancellationToken,
    ) -> Vec<String> {
        let Ok(_pass) = self.running.try_lock() else {
            return Vec::new();
        };
        let failed = match host.failed_starts().await {
            None => Vec::new(),
            Some(Ok(f)) => f,
            // The daemon is gone; forget nothing.
            Some(Err(_)) => return Vec::new(),
        };
        let now = Instant::now();
        let due: Vec<FailedStart> = {
            let mut tried = self.tried_at.lock().unwrap_or_else(PoisonError::into_inner);
            let seen: std::collections::HashSet<&str> =
                failed.iter().map(|f| f.id.as_str()).collect();
            tried.retain(|id, _| seen.contains(id.as_str()));
            failed
                .iter()
                .filter(|f| {
                    tried
                        .get(&f.id)
                        .is_none_or(|last| now.duration_since(*last) >= START_RETRY)
                })
                .cloned()
                .collect()
        };
        let mut started = Vec::new();
        for f in due {
            let Ok((held, guard)) = lock_within(
                &self.slugs,
                &f.slug,
                Instant::now() + self.lock_bound,
                cancel,
            )
            .await
            else {
                if cancel.is_cancelled() {
                    break;
                }
                continue;
            };
            let r = self.retry_failed_start(host, &held, &f).await;
            drop(guard);
            if r.is_err() {
                continue;
            }
            host.record_event(
                &f.slug,
                "start_retried",
                &format!("{}: Docker could not start it ({})", f.name, f.error),
            );
            started.push(f.name);
        }
        started
    }

    /// Go `retryFailedStart` (services/failed_starts.go:143-172).
    async fn retry_failed_start(
        &self,
        host: &dyn RetryHost,
        held: &HeldSlug,
        f: &FailedStart,
    ) -> Result<(), String> {
        held.verify(&f.slug).map_err(|e| e.to_string())?;
        if !host.on_docker(&f.slug) {
            return Err(ERR_NO_LONGER_FAILED.into());
        }
        let now = match host.failed_starts().await {
            None => return Err(ERR_NO_LONGER_FAILED.into()),
            Some(r) => r?,
        };
        if !now.iter().any(|g| g.id == f.id) {
            return Err(ERR_NO_LONGER_FAILED.into());
        }
        let settled = host.settled(held, &f.id).await?;
        host.direct_start_allowed(&f.slug, None)
            .map_err(|e| e.to_string())?;
        self.tried_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(f.id.clone(), Instant::now());
        host.start(settled, f).await
    }
}

/// Go services/failed_starts.go:137.
pub const ERR_NO_LONGER_FAILED: &str = "no longer a failed start";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::fake::{Container, FakeDocker};
    use crate::docker::settled;
    use crate::docker::{DESKTOP_RUNTIME, LABEL_INSTANCE, LABEL_MANAGED, LABEL_RUNTIME};
    use cashpilot_desktop_app::{OpenDeploys, RouteError};

    fn earner(slug: &str, name: &str, state: &str, error: &str, policy: &str) -> Container {
        Container {
            id: format!("id-{name}"),
            name: name.into(),
            labels: [
                (LABEL_MANAGED, "true"),
                (LABEL_RUNTIME, DESKTOP_RUNTIME),
                (LABEL_SERVICE, slug),
            ]
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
            state: state.into(),
            state_error: error.into(),
            restart_policy: policy.into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn only_dockers_own_sign_is_listed() {
        let d = FakeDocker::default();
        d.add(earner(
            "pawns",
            "cashpilot-pawns",
            "exited",
            " sandbox: stale files \n",
            "unless-stopped",
        ));
        d.add(earner(
            "grass",
            "cashpilot-grass",
            "exited",
            "",
            "unless-stopped",
        ));
        d.add(earner(
            "mysterium",
            "cashpilot-mysterium",
            "exited",
            "port taken",
            "no",
        ));
        d.add(earner(
            "traff",
            "cashpilot-traff",
            "running",
            "port taken",
            "always",
        ));
        d.add(earner(
            "aside",
            "cashpilot-aside-replaced",
            "exited",
            "x",
            "always",
        ));
        // A service whose own name ends like that is no previous container.
        d.add(earner(
            "foo-replaced",
            "cashpilot-foo-replaced",
            "exited",
            "port taken",
            "always",
        ));
        let mut copy = earner(
            "pawns",
            "cashpilot-pawns-2",
            "exited",
            "port taken",
            "always",
        );
        copy.labels.insert(LABEL_INSTANCE.into(), "2".into());
        d.add(copy);
        let mut prox = earner("pawns", "cashpilot-pawns-p1", "exited", "x", "always");
        prox.labels.insert("cashpilot.proxy".into(), "1".into());
        d.add(prox);
        let mut got = failed_starts(&d).await.unwrap();
        let own = got.iter().position(|f| f.slug == "foo-replaced").unwrap();
        got.remove(own);
        assert_eq!(
            got,
            [
                FailedStart {
                    id: "id-cashpilot-pawns".into(),
                    name: "cashpilot-pawns".into(),
                    slug: "pawns".into(),
                    instance: 1,
                    error: "sandbox: stale files".into()
                },
                FailedStart {
                    id: "id-cashpilot-pawns-2".into(),
                    name: "cashpilot-pawns-2".into(),
                    slug: "pawns".into(),
                    instance: 2,
                    error: "port taken".into()
                },
            ]
        );
        d.fail_call("GET /containers/id-cashpilot-pawns/json", "daemon gone");
        assert_eq!(
            failed_starts(&d).await.unwrap_err().to_string(),
            "daemon gone",
            "an incomplete pass is no answer"
        );
    }

    struct Host {
        docker: FakeDocker,
        notes: OpenDeploys,
        routed: bool,
        events: Mutex<Vec<(String, String, String)>>,
        /// The IDs that it was asked to start.
        starts: Mutex<Vec<String>>,
    }

    impl DirectStart for Host {
        fn direct_start_allowed(&self, slug: &str, l: Option<i64>) -> Result<(), RouteError> {
            if self.routed {
                return Err(RouteError {
                    code: "route_locked",
                    message: "it runs through a proxy".into(),
                });
            }
            self.docker.direct_start_allowed(slug, l)
        }
    }

    impl RetryHost for Host {
        fn failed_starts(&self) -> BoxFuture<'_, Option<Result<Vec<FailedStart>, String>>> {
            Box::pin(
                async move { Some(failed_starts(&self.docker).await.map_err(|e| e.to_string())) },
            )
        }
        fn on_docker(&self, _slug: &str) -> bool {
            true
        }
        fn settled<'a>(
            &'a self,
            held: &'a HeldSlug,
            id: &'a str,
        ) -> BoxFuture<'a, Result<Settled<'a>, String>> {
            Box::pin(settled(&self.docker, &self.notes, held, id))
        }
        fn start<'a>(
            &'a self,
            settled: Settled<'a>,
            _failed: &'a FailedStart,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                let id = settled.spend().map_err(|e| e.to_string())?;
                self.starts.lock().unwrap().push(id);
                Ok(())
            })
        }
        fn record_event(&self, slug: &str, event: &str, detail: &str) {
            self.events
                .lock()
                .unwrap()
                .push((slug.into(), event.into(), detail.into()));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_try_per_container_every_start_retry() {
        let d = FakeDocker::default();
        d.add(earner(
            "pawns",
            "cashpilot-pawns",
            "exited",
            "port taken",
            "unless-stopped",
        ));
        let host = Host {
            docker: d.clone(),
            notes: OpenDeploys::default(),
            routed: false,
            events: Mutex::default(),
            starts: Mutex::default(),
        };
        let r = FailedStartRetrier::new(SlugLocker::default());
        assert_eq!(
            r.start_failed_starts(&host, &CancellationToken::new())
                .await,
            ["cashpilot-pawns"]
        );
        assert_eq!(
            *host.events.lock().unwrap(),
            [(
                "pawns".to_owned(),
                "start_retried".to_owned(),
                "cashpilot-pawns: Docker could not start it (port taken)".to_owned()
            )]
        );
        assert!(
            r.start_failed_starts(&host, &CancellationToken::new())
                .await
                .is_empty(),
            "not again within START_RETRY"
        );
        tokio::time::advance(START_RETRY).await;
        assert_eq!(
            r.start_failed_starts(&host, &CancellationToken::new())
                .await,
            ["cashpilot-pawns"]
        );
        // A routed service runs as its proxy's copy: never started here.
        let routed = Host {
            routed: true,
            ..host
        };
        let r = FailedStartRetrier::new(SlugLocker::default());
        assert!(
            r.start_failed_starts(&routed, &CancellationToken::new())
                .await
                .is_empty()
        );
        assert_eq!(routed.starts.lock().unwrap().len(), 2);
    }

    /// One whose last deploy is not over is left to whoever settles that, and it is tried as soon
    /// as it is over.
    #[tokio::test]
    async fn no_retry_while_the_last_deploy_is_not_over() {
        let name = "cashpilot-pawns";
        for by_note in [true, false] {
            let d = FakeDocker::default();
            d.add(earner("pawns", name, "exited", "port taken", "always"));
            let host = Host {
                docker: d.clone(),
                notes: OpenDeploys::default(),
                routed: false,
                events: Mutex::default(),
                starts: Mutex::default(),
            };
            if by_note {
                let note = cashpilot_desktop_app::OpenDeploy {
                    service: "pawns".into(),
                    old: "id-old".into(),
                    ..Default::default()
                };
                host.notes.write(name, &note).unwrap();
            } else {
                let aside = format!("{name}-replaced");
                d.add(earner("pawns", &aside, "exited", "", "no"));
            }
            let r = FailedStartRetrier::new(SlugLocker::default());
            assert!(
                r.start_failed_starts(&host, &CancellationToken::new())
                    .await
                    .is_empty()
            );
            assert!(host.starts.lock().unwrap().is_empty(), "note {by_note}");
            host.notes.over(name, false).unwrap();
            d.containers.lock().unwrap().truncate(1);
            assert_eq!(
                r.start_failed_starts(&host, &CancellationToken::new())
                    .await,
                [name]
            );
        }
    }

    /// One that has another name now can be the previous container of its copy, so it is not tried.
    /// As soon as it has its own name again, it is.
    #[tokio::test]
    async fn no_retry_of_one_that_has_another_name_now() {
        let name = "cashpilot-pawns";
        for renamed in ["0123456789ab_cashpilot-pawns-replaced", "kept-by-me"] {
            for noted in [false, true] {
                let d = FakeDocker::default();
                d.add(earner("pawns", renamed, "exited", "port taken", "always"));
                let host = Host {
                    docker: d.clone(),
                    notes: OpenDeploys::default(),
                    routed: false,
                    events: Mutex::default(),
                    starts: Mutex::default(),
                };
                if noted {
                    let note = cashpilot_desktop_app::OpenDeploy {
                        service: "pawns".into(),
                        old: format!("id-{renamed}"),
                        attempt: "a".into(),
                        done: true,
                        ..Default::default()
                    };
                    host.notes.write(name, &note).unwrap();
                }
                let r = FailedStartRetrier::new(SlugLocker::default());
                assert!(
                    r.start_failed_starts(&host, &CancellationToken::new())
                        .await
                        .is_empty()
                );
                assert!(host.starts.lock().unwrap().is_empty(), "{renamed} {noted}");
                host.notes.over(name, false).unwrap();
                d.containers.lock().unwrap()[0].name = name.into();
                assert_eq!(
                    r.start_failed_starts(&host, &CancellationToken::new())
                        .await,
                    [name]
                );
            }
        }
    }

    /// The name goes to another container after the pass read it, and that one failed to start
    /// too. The one that was checked has another name now, and the other one was not checked, so
    /// this pass starts neither.
    #[tokio::test]
    async fn a_retry_starts_nothing_when_the_name_went_to_another_one() {
        let d = FakeDocker::default();
        let name = "cashpilot-pawns";
        d.add(earner("pawns", name, "exited", "port taken", "always"));
        let all = d.containers.clone();
        let calls = d.calls.clone();
        d.before_call("GET /containers/id-cashpilot-pawns/json", move || {
            let mut all = all.lock().unwrap();
            if calls.lock().unwrap().len() > 2 && all.len() == 1 {
                all[0].name = "moved".into();
                let mut holder = earner("pawns", name, "exited", "port taken", "always");
                holder.id = "id-holder".into();
                all.insert(0, holder);
            }
            Box::pin(async {})
        });
        let host = Host {
            docker: d.clone(),
            notes: OpenDeploys::default(),
            routed: false,
            events: Mutex::default(),
            starts: Mutex::default(),
        };
        let r = FailedStartRetrier::new(SlugLocker::default());
        r.start_failed_starts(&host, &CancellationToken::new())
            .await;
        assert_eq!(d.names(), [name, "moved"]);
        assert!(host.starts.lock().unwrap().is_empty());
    }

    /// The decision counts at the start itself, not when the pass began.
    #[tokio::test]
    async fn no_retry_from_this_ip_when_that_is_not_allowed() {
        for late in [false, true] {
            let d = FakeDocker::default();
            d.add(earner(
                "pawns",
                "cashpilot-pawns",
                "exited",
                "port taken",
                "always",
            ));
            let refuse = {
                let d = d.clone();
                move || *d.no_direct.lock().unwrap() = Some("only proxies".into())
            };
            if late {
                // The service is read again under its lock: the last call before the start.
                d.before_call("GET /containers/id-cashpilot-pawns/json", {
                    let d = d.clone();
                    move || {
                        if d.calls.lock().unwrap().len() > 2 {
                            refuse();
                        }
                        Box::pin(async {})
                    }
                });
            } else {
                refuse();
            }
            let host = Host {
                docker: d.clone(),
                notes: OpenDeploys::default(),
                routed: false,
                events: Mutex::default(),
                starts: Mutex::default(),
            };
            let r = FailedStartRetrier::new(SlugLocker::default());
            assert!(
                r.start_failed_starts(&host, &CancellationToken::new())
                    .await
                    .is_empty(),
                "late {late}"
            );
            assert!(host.starts.lock().unwrap().is_empty(), "late {late}");
            assert!(host.events.lock().unwrap().is_empty(), "late {late}");
            // A refusal is no try: it is started as soon as it may be.
            d.before_call("GET /containers/id-cashpilot-pawns/json", || {
                Box::pin(async {})
            });
            *d.no_direct.lock().unwrap() = None;
            assert_eq!(
                r.start_failed_starts(&host, &CancellationToken::new())
                    .await,
                ["cashpilot-pawns"]
            );
        }
    }
}
