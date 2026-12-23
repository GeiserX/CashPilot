//! Tracked detached task spawning so mutating handlers finish after browser disconnects
//! and graceful shutdown waits for them within a bounded timeout.
use std::{
    future::Future,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, task::JoinHandle};

struct Tracker {
    active: AtomicUsize,
    idle: Notify,
}

impl Tracker {
    fn new() -> Self {
        Self {
            active: AtomicUsize::new(0),
            idle: Notify::new(),
        }
    }
}

fn global_tracker() -> &'static Arc<Tracker> {
    static TRACKER: OnceLock<Arc<Tracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Arc::new(Tracker::new()))
}

tokio::task_local! {
    static SCOPED: Arc<Tracker>;
}

/// An isolated detached-task scope for concurrent tests; production code uses
/// the process-wide tracker directly.
#[derive(Clone)]
pub struct Scope(Arc<Tracker>);

impl Default for Scope {
    fn default() -> Self {
        Self::new()
    }
}

impl Scope {
    pub fn new() -> Self {
        Self(Arc::new(Tracker::new()))
    }

    pub async fn run<F: Future>(&self, fut: F) -> F::Output {
        SCOPED.scope(self.0.clone(), fut).await
    }

    pub async fn drain(&self, timeout: Duration) -> bool {
        drain_tracker(&self.0, timeout).await
    }
}

struct ActiveGuard(Arc<Tracker>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let prev = self.0.active.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 {
            self.0.idle.notify_waiters();
        }
    }
}

/// Spawn a detached task that continues if the HTTP client disconnects and is
/// awaited during graceful shutdown via [`drain`].
pub fn spawn<F>(fut: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let scoped = SCOPED.try_with(Arc::clone).ok();
    let tracker = scoped
        .clone()
        .unwrap_or_else(|| Arc::clone(global_tracker()));
    tracker.active.fetch_add(1, Ordering::AcqRel);
    tokio::spawn(async move {
        let _guard = ActiveGuard(tracker);
        if let Some(scope) = scoped {
            SCOPED.scope(scope, fut).await
        } else {
            fut.await
        }
    })
}

async fn drain_tracker(t: &Tracker, timeout: Duration) -> bool {
    let wait = async {
        loop {
            let notified = t.idle.notified();
            if t.active.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    };
    if tokio::time::timeout(timeout, wait).await.is_err() {
        let remaining = t.active.load(Ordering::Acquire);
        eprintln!(
            "shutdown: timed out waiting for {remaining} detached task(s) after {}s",
            timeout.as_secs()
        );
        return false;
    }
    true
}

/// Wait up to `timeout` for all currently running detached tasks to finish.
/// Logs an error if the bound is hit and returns `false`.
pub async fn drain(timeout: Duration) -> bool {
    drain_tracker(global_tracker(), timeout).await
}
