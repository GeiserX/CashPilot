//! Earners that are on the fence network while its filter could not be applied. They are stopped
//! until the rules hold, and then started again.

use super::*;
use crate::docker::listed;
use crate::gated::bounded;
use cashpilot_desktop_app::{ContainerError, Settled, StartedBy};
use futures_util::future::join_all;

/// The last time the filter was applied. One of `runs` that still goes on proves that the kernel
/// is the same one. A time would prove nothing: the clock of the engine can be changed.
pub(super) struct Applied {
    /// The network that the filter is for.
    network: String,
    /// Before the filter was applied: a container, and when its run began.
    runs: BTreeMap<String, String>,
}

/// The earners that run without proven rules, by service.
type ByService = BTreeMap<String, Vec<Summary>>;

fn service(c: &Summary) -> String {
    c.labels.get(LABEL_SERVICE).cloned().unwrap_or_default()
}

impl<D: Docker> Reconciler<D> {
    fn applied(&self) -> std::sync::MutexGuard<'_, Option<Applied>> {
        self.applied.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// When the run of the container `id` began. `None`: it does not run, or nobody knows.
    async fn run_of(&self, id: &str) -> Option<String> {
        let c = bounded(self.gated.docker.inspect(id)).await.ok()?;
        let up = matches!(c.state.as_deref(), Some("running" | "paused"));
        (up && !c.started_at.is_empty()).then_some(c.started_at)
    }

    /// Run the helper, and keep what it says about the rules that are in place.
    pub(super) async fn helped(
        &self,
        spec: HelperSpec,
        network: &str,
        filtered: bool,
    ) -> Result<FenceResult, String> {
        let mut runs = BTreeMap::new();
        if filtered {
            let all = self.list().await.unwrap_or_default();
            for c in all.into_iter().filter(|c| is_live(&c.state)) {
                let run = self.run_of(&c.id).await;
                runs.extend(run.map(|run| (c.id, run)));
            }
        }
        // Nothing is proven while it works, also when nobody waits for its end.
        let before = self.applied().take();
        let printed = match self.io.helper(spec).await {
            Ok(printed) => printed,
            Err(e) => {
                if !e.ran {
                    *self.applied() = before;
                }
                return Err(e.why);
            }
        };
        let result = parse_fence_result(&printed)?;
        if result.ok && filtered {
            let network = network.to_owned();
            *self.applied() = Some(Applied { network, runs });
        } else if !result.ok && !result.changed && result.present {
            *self.applied() = before;
        }
        Ok(result)
    }

    /// The network whose rules are proven to be in place.
    async fn proven(&self) -> Option<String> {
        let (network, runs) = {
            let applied = self.applied();
            let applied = applied.as_ref()?;
            (applied.network.clone(), applied.runs.clone())
        };
        for (id, began) in runs {
            if self.run_of(&id).await.is_some_and(|now| now == began) {
                return Some(network);
            }
        }
        None
    }

    /// A fence-gated one is not here: it is stopped without a look at the proof. A tunnel has
    /// rules of its own, and the earners behind it have no network.
    fn unproven(&self, c: &Summary, proven: Option<&str>) -> bool {
        let e = earner(c);
        let on = e.networks.get(FENCE_NETWORK);
        is_live(&c.state)
            && !e.tunnel
            && !self.gated(c)
            && on.is_some_and(|id| id.is_empty() || Some(id.as_str()) != proven)
    }

    async fn all_unproven(&self) -> Result<(ByService, Option<String>), String> {
        let mut all = self.list().await?;
        all.retain(|c| self.unproven(c, None));
        let proven = match all.is_empty() {
            true => None,
            false => self.proven().await,
        };
        let mut by = ByService::new();
        for c in all {
            if self.unproven(&c, proven.as_deref()) {
                by.entry(service(&c)).or_default().push(c);
            }
        }
        Ok((by, proven))
    }

    /// Whether an earner runs without proven rules after a check that failed: the user or Docker
    /// started it since, or it could not be stopped.
    pub(super) async fn wants_hold(&self) -> bool {
        let s = self.gated.status();
        s.mode == FENCE_MODE_ON
            && s.state == "failed"
            && self
                .all_unproven()
                .await
                .is_ok_and(|(by, _)| !by.is_empty())
    }

    /// The filter could not be applied. Stop what runs without proven rules, and tell what waits
    /// for them.
    pub(super) async fn hold(&self) {
        let failed = match self.all_unproven().await {
            Err(e) => vec![e],
            Ok((by, proven)) => {
                let proven = proven.as_deref();
                // One can take minutes to stop, and the others must not run on for that time.
                let stops = by
                    .iter()
                    .map(|(slug, all)| self.hold_service(slug, all, proven));
                join_all(stops).await.concat()
            }
        };
        if !failed.is_empty() {
            self.append(Err(ts(
                "go.runtime.fence.holdFailed",
                &[("names", &failed.join(", "))],
            )));
        }
        match self.held_now().await {
            Ok(held) if held.is_empty() => {}
            Ok(held) => self.append(Err(ts(
                "go.runtime.fence.held",
                &[("names", &held.join(", "))],
            ))),
            Err(e) => self.append(Err(e)),
        }
    }

    /// The names of the earners that wait for the rules.
    async fn held_now(&self) -> Result<Vec<String>, String> {
        let held = self.gated.held.read()?;
        if held.is_empty() {
            return Ok(vec![]);
        }
        let all = self.list().await?;
        let down = all.iter().filter(|c| !is_live(&c.state));
        let names: BTreeSet<String> = down.map(container_label).collect();
        Ok(held.intersection(&names).cloned().collect())
    }

    /// Stop the containers `all` of one service. The ones that were not stopped, and why.
    async fn hold_service(&self, slug: &str, all: &[Summary], proven: Option<&str>) -> Vec<String> {
        let names = |why: &str| {
            let name = |c| format!("{} ({why})", container_label(c));
            all.iter().map(name).collect::<Vec<_>>()
        };
        let (_held, _guard) = match self.gated.slugs.try_lock(slug) {
            Ok(hold) => hold,
            Err(e) => return names(&e.to_string()),
        };
        let now = match self.list().await {
            Ok(now) => now,
            Err(e) => return names(&e),
        };
        let ids: BTreeSet<&str> = all.iter().map(|c| c.id.as_str()).collect();
        let wanted = |c: &&Summary| {
            ids.contains(c.id.as_str()) && service(c) == slug && self.unproven(c, proven)
        };
        let stops = now.iter().filter(wanted).map(|c| async move {
            let name = container_label(c);
            // First the note: a stop without one would be taken for the user's, and the earner
            // would stay down. One that cannot be written is in memory.
            let noted = self.gated.held.mark(&name, true);
            let stopped = timeout(HELD_CHANGE_BOUND, self.io.stop(&c.id)).await;
            let stopped = stopped.unwrap_or_else(|_| Err(DEADLINE_EXCEEDED.to_owned()));
            let why = stopped.and(noted.map(drop)).err()?;
            Some(format!("{name} ({why})"))
        });
        join_all(stops).await.into_iter().flatten().collect()
    }

    /// Start again what [`Self::hold`] stopped, and nothing that the user stopped since. `net` is
    /// the network that the filter holds. `None`: the user does not want the fence any more.
    pub(super) async fn release(&self, net: Option<&str>) -> Result<(), String> {
        let held = self.gated.held.read()?;
        if held.is_empty() {
            return Ok(());
        }
        let items = self.list().await?;
        let mut failed = vec![];
        for name in held {
            let found = items.iter().find(|c| container_label(c) == name);
            let done = match found {
                Some(c) => self.release_one(c, net).await,
                // It can be on another engine, or a deploy has it aside for a moment.
                None => Ok(false),
            };
            let cleared = match done {
                Ok(true) => self.gated.held.mark(&name, false).map(drop),
                Ok(false) => Ok(()),
                Err(e) => Err(e),
            };
            if let Err(e) = cleared {
                failed.push(format!("{name} ({e})"));
            }
        }
        if failed.is_empty() {
            return Ok(());
        }
        Err(ts(
            "go.runtime.fence.releaseFailed",
            &[("names", &failed.join(", "))],
        ))
    }

    /// Whether the note about this container has done its work. If not, the next check goes on.
    async fn release_one(&self, c: &Summary, net: Option<&str>) -> Result<bool, String> {
        let slug = service(c);
        let (held, _guard) = match self.gated.slugs.try_lock(&slug) {
            Ok(hold) => hold,
            Err(ContainerError::Busy(_)) => return Ok(false),
            Err(e) => return Err(e.to_string()),
        };
        let docker = &self.gated.docker;
        let all = bounded(docker.list_desktop(false)).await;
        let all = all.map_err(|e| e.to_string())?;
        let Some(c) = all.iter().find(|x| x.id == c.id && service(x) == slug) else {
            return Ok(false);
        };
        let stops = self.gated.stops()?;
        // A fence-gated one is started by its own rules.
        if is_live(&c.state)
            || self.gated(c)
            || stops.names.contains(&container_label(c))
            || stops.ids.contains(&c.id)
        {
            return Ok(true);
        }
        if c.state != "exited" && c.state != "created" {
            return Ok(false);
        }
        if net.is_some_and(|id| stale_endpoint(&earner(c), id)) {
            return Err(not_behind_filter());
        }
        let settling = &self.gated.settling;
        let settled = Settled::of(&held, &c.id, listed(&all), settling, StartedBy::App)?;
        let direct = docker.direct_start_allowed(&slug, None);
        direct.map_err(|e| e.to_string())?;
        let started = bounded(docker.start(settled, None)).await;
        started.map(|()| true).map_err(|e| e.to_string())
    }
}
