//! Tracked detached task spawning so mutating handlers finish after browser disconnects
//! and graceful shutdown waits for them within a bounded timeout.
use std::{
    future::Future,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, task::JoinHandle};

struct Tracker {
    active: AtomicUsize,
    idle: Notify,
}

fn tracker() -> &'static Tracker {
    static TRACKER: OnceLock<Tracker> = OnceLock::new();
    TRACKER.get_or_init(|| Tracker {
        active: AtomicUsize::new(0),
        idle: Notify::new(),
    })
}

struct ActiveGuard;

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let prev = tracker().active.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 {
            tracker().idle.notify_waiters();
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
    tracker().active.fetch_add(1, Ordering::AcqRel);
    tokio::spawn(async move {
        let _guard = ActiveGuard;
        fut.await
    })
}

/// Wait up to `timeout` for all currently running detached tasks to finish.
/// Logs an error if the bound is hit and returns `false`.
pub async fn drain(timeout: Duration) -> bool {
    let t = tracker();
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
