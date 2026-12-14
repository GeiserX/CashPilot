//! Serial, cancellable heartbeats over a bounded in-memory channel.
#![forbid(unsafe_code)]

mod payload;

use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};

use cashpilot_fleet::{
    desktop::FleetEarnings,
    worker::{Activity, ActivitySetting, Heartbeat},
};
use cashpilot_health::{Docker, Heartbeat as HealthHeartbeat, HeartbeatError, Worker};
use tokio::{
    sync::{mpsc, oneshot},
    time::{self, Instant, MissedTickBehavior},
};

pub use payload::{Disk, Inventory, Observation, Proxied, Sample, Unit, Window};

const MINUTE: Duration = Duration::from_secs(60);

pub enum Profile {
    Worker {
        name: String,
        client_id: String,
        version: Option<String>,
    },
    Desktop {
        host: String,
        build_tag: String,
        interval_minutes: i32,
    },
    Unconfigured {
        name: String,
    },
    /// The caller already made the decision to withhold reports.
    Refused {
        name: String,
    },
}

/// A caller-supplied UTC origin advanced only by Tokio's monotonic clock.
#[derive(Clone, Copy)]
pub struct Clock {
    pub origin: Instant,
    pub utc_at_origin: Duration,
}

impl Clock {
    fn stamp(self, at: Instant) -> String {
        let seconds = self
            .utc_at_origin
            .saturating_add(at.duration_since(self.origin))
            .as_secs()
            % 86400;
        format!(
            "{:02}:{:02}:{:02} UTC",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    }
}

#[derive(Debug)]
pub struct PreparationFailed;

#[derive(Debug)]
pub enum DeliveryFailed {
    Connection,
    Unauthorized,
    Forbidden,
}

impl From<DeliveryFailed> for HeartbeatError {
    fn from(failure: DeliveryFailed) -> Self {
        match failure {
            DeliveryFailed::Connection => Self::Connection,
            DeliveryFailed::Unauthorized => Self::Unauthorized,
            DeliveryFailed::Forbidden => Self::Forbidden,
        }
    }
}

#[derive(Debug, Default)]
pub struct Reply {
    pub activity: Option<ActivitySetting>,
    pub earnings: Option<FleetEarnings>,
}

/// Dropping the reply sender is a failed delivery. No late reply can reach another attempt.
pub struct Attempt {
    pub report: Heartbeat,
    pub respond: oneshot::Sender<Result<Reply, DeliveryFailed>>,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub last_attempt: Option<Instant>,
    pub last_success: Option<Instant>,
    pub consecutive_failures: u64,
    pub error: Option<HeartbeatError>,
    pub earnings: Option<Arc<FleetEarnings>>,
}

#[derive(Default)]
struct State {
    status: Status,
    activity: Activity,
    sequence: u64,
    window: Option<Window>,
}

struct Shared {
    profile: Profile,
    clock: Clock,
    started: Instant,
    state: Mutex<State>,
}

#[derive(Clone)]
pub struct Handle(Arc<Shared>);

impl Handle {
    pub fn status(&self) -> Status {
        self.0.state.lock().unwrap().status.clone()
    }

    /// Accept a finished synthetic window only while the worker switch is on.
    /// A newer window supersedes an unacknowledged one, even during delivery.
    pub fn queue(&self, window: Window) -> bool {
        let mut state = self.0.state.lock().unwrap();
        if !state.activity.enabled {
            return false;
        }
        state.sequence = state.sequence.wrapping_add(1);
        let sequence = state.sequence;
        state.activity.queue(sequence);
        state.window = Some(window);
        true
    }

    pub fn activity(&self) -> (bool, Option<u64>) {
        let state = self.0.state.lock().unwrap();
        (state.activity.enabled, state.activity.pending)
    }

    /// Fresh snapshot. Pass Duration::ZERO to Health::report when consuming it immediately.
    pub fn health(&self, docker: Docker) -> Worker {
        let (name, heartbeat) = match &self.0.profile {
            Profile::Unconfigured { name } => (name, HealthHeartbeat::Unconfigured),
            Profile::Refused { name } => (name, HealthHeartbeat::Refused),
            Profile::Worker { name, .. } | Profile::Desktop { host: name, .. } => {
                let status = self.status();
                let age = status.last_success.unwrap_or(self.0.started).elapsed();
                (
                    name,
                    HealthHeartbeat::Configured {
                        consecutive_failures: status.consecutive_failures,
                        last_success_age_ms: age.as_millis().try_into().unwrap_or(u64::MAX),
                        last_heartbeat: status
                            .last_success
                            .map(|at| self.0.clock.stamp(at))
                            .unwrap_or_else(|| "never".into()),
                        error: status.error,
                    },
                )
            }
        };
        Worker {
            worker: name.clone(),
            heartbeat,
            docker,
        }
    }

    fn finish(&self, sent: Option<u64>, result: Result<Reply, HeartbeatError>) {
        let mut state = self.0.state.lock().unwrap();
        let now = Instant::now();
        state.status.last_attempt = Some(now);
        match result {
            Err(error) => {
                state.status.consecutive_failures =
                    state.status.consecutive_failures.saturating_add(1);
                state.status.error = Some(error);
            }
            Ok(reply) => {
                state.status.last_success = Some(now);
                state.status.consecutive_failures = 0;
                state.status.error = None;
                match self.0.profile {
                    Profile::Worker { .. } => {
                        state.activity.acknowledge(sent, reply.activity);
                        if state.activity.pending.is_none() {
                            state.window = None;
                        }
                    }
                    Profile::Desktop { .. } => {
                        if let Some(earnings) = reply.earnings {
                            state.status.earnings = Some(Arc::new(earnings));
                        }
                    }
                    _ => unreachable!(),
                }
            }
        }
    }
}

pub struct Reporter {
    handle: Handle,
    transport: mpsc::Sender<Attempt>,
}

impl Drop for Reporter {
    fn drop(&mut self) {
        // This also runs if a host drops the future instead of signalling it.
        let mut state = self
            .handle
            .0
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.status.earnings = None;
        state.activity = Activity::default();
        state.window = None;
    }
}

impl Reporter {
    pub fn new(profile: Profile, clock: Clock, transport: mpsc::Sender<Attempt>) -> (Self, Handle) {
        let handle = Handle(Arc::new(Shared {
            profile,
            clock,
            started: Instant::now(),
            state: Mutex::default(),
        }));
        (
            Self {
                handle: handle.clone(),
                transport,
            },
            handle,
        )
    }

    /// Runs in the caller's task. Cancellation drops any in-flight future before returning.
    pub async fn run<F, Fut>(self, mut observe: F, cancel: impl Future<Output = ()>)
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<Observation, PreparationFailed>>,
    {
        let cycles = async {
            match self.handle.0.profile {
                Profile::Unconfigured { .. } | Profile::Refused { .. } => (),
                Profile::Worker { .. } => loop {
                    self.attempt(observe().await, Duration::from_secs(15)).await;
                    time::sleep(MINUTE).await;
                },
                Profile::Desktop {
                    interval_minutes, ..
                } => {
                    self.attempt(observe().await, Duration::from_secs(30)).await;
                    let period = MINUTE * interval_minutes.max(1) as u32;
                    let mut ticker = time::interval_at(Instant::now() + period, period);
                    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    loop {
                        ticker.tick().await;
                        self.attempt(observe().await, Duration::from_secs(30)).await;
                    }
                }
            }
        };
        tokio::select! {
            biased;
            _ = cancel => (),
            _ = cycles => (),
        }
    }

    async fn attempt(&self, observation: Result<Observation, PreparationFailed>, budget: Duration) {
        let (sent, window) = {
            let state = self.handle.0.state.lock().unwrap();
            (state.activity.pending, state.window.clone())
        };
        let report =
            observation.and_then(|obs| obs.report(&self.handle.0.profile, window.as_ref()));
        let Ok(report) = report else {
            self.handle.finish(None, Err(HeartbeatError::Preparation));
            return;
        };
        let exchange = async {
            let (respond, answer) = oneshot::channel();
            self.transport
                .send(Attempt { report, respond })
                .await
                .map_err(|_| DeliveryFailed::Connection)?;
            answer.await.map_err(|_| DeliveryFailed::Connection)?
        };
        let result = time::timeout(budget, exchange)
            .await
            .unwrap_or(Err(DeliveryFailed::Connection))
            .map_err(HeartbeatError::from);
        self.handle.finish(sent, result);
    }
}
