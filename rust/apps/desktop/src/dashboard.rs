use std::sync::{Arc, LazyLock, Mutex};

use cashpilot_dashboard::Dashboard;
use tauri::async_runtime::{self, Receiver, Sender, channel};

const WORKER_FAILED: &str = "demo-dashboard-worker-failed";
type Snapshot = Result<Arc<Dashboard>, &'static str>;

#[derive(Default)]
struct Cache {
    latest: Option<Arc<Dashboard>>,
    waiters: Vec<Sender<Snapshot>>,
}

enum Request {
    Cached(Arc<Dashboard>),
    Pending {
        receiver: Receiver<Snapshot>,
        start: bool,
    },
}

impl Cache {
    fn request(&mut self, refresh: bool) -> Request {
        if !refresh && let Some(snapshot) = &self.latest {
            return Request::Cached(Arc::clone(snapshot));
        }

        // The first subscriber starts the replay. Each gets exactly one reply.
        let start = self.waiters.is_empty();
        let (sender, receiver) = channel(1);
        self.waiters.push(sender);
        Request::Pending { receiver, start }
    }

    fn complete(&mut self, result: Result<Dashboard, &'static str>) {
        let result = result.map(Arc::new);
        if let Ok(snapshot) = &result {
            self.latest = Some(Arc::clone(snapshot));
        }
        for waiter in self.waiters.drain(..) {
            // A page reload may have dropped this receiver.
            let _ = waiter.try_send(result.clone());
        }
    }
}

// Keep the GUI cache independent of the lifetime of the disposable store.
// Finish closing it before releasing the waiting IPC calls, even on errors.
fn collect() -> Result<Dashboard, &'static str> {
    let mut core = cashpilot_desktop_core::Core::start()?;
    let snapshot = core.refresh();
    core.shutdown()?;
    snapshot
}

pub async fn load(refresh: bool) -> Result<Dashboard, &'static str> {
    static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

    let request = CACHE.lock().unwrap().request(refresh);
    match request {
        Request::Cached(snapshot) => Ok((*snapshot).clone()),
        Request::Pending {
            mut receiver,
            start,
        } => {
            if start {
                // Complete the replay even if the initiating IPC call disappears.
                async_runtime::spawn(async {
                    let result = async_runtime::spawn_blocking(collect)
                        .await
                        .unwrap_or(Err(WORKER_FAILED));
                    CACHE.lock().unwrap().complete(result);
                });
            }
            let snapshot = receiver.recv().await.ok_or(WORKER_FAILED)??;
            Ok((*snapshot).clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(request: Request, should_start: bool) -> Receiver<Snapshot> {
        let Request::Pending { receiver, start } = request else {
            panic!("expected a pending replay");
        };
        assert_eq!(start, should_start);
        receiver
    }

    fn cached(cache: &mut Cache) -> Arc<Dashboard> {
        let Request::Cached(snapshot) = cache.request(false) else {
            panic!("expected a cached read");
        };
        snapshot
    }

    #[test]
    fn cold_reads_and_refreshes_share_errors_and_allow_retry() {
        let mut cache = Cache::default();
        let mut read = pending(cache.request(false), true);
        let mut refresh = pending(cache.request(true), false);
        cache.complete(Err("cannot initialize desktop demo"));
        assert_eq!(
            read.try_recv().unwrap(),
            Err("cannot initialize desktop demo")
        );
        assert_eq!(
            refresh.try_recv().unwrap(),
            Err("cannot initialize desktop demo")
        );

        let mut retry = pending(cache.request(false), true);
        cache.complete(Ok(Dashboard::default()));
        assert_eq!(retry.try_recv().unwrap(), Ok(cached(&mut cache)));
    }

    #[test]
    fn refresh_replaces_only_on_success_and_survives_a_dropped_caller() {
        let mut cache = Cache::default();
        drop(pending(cache.request(false), true));
        cache.complete(Ok(Dashboard::default()));
        let initial = cached(&mut cache);

        let mut failed = pending(cache.request(true), true);
        cache.complete(Err(WORKER_FAILED));
        assert_eq!(failed.try_recv().unwrap(), Err(WORKER_FAILED));
        assert!(Arc::ptr_eq(&initial, &cached(&mut cache)));

        drop(pending(cache.request(true), true));
        let mut joined = pending(cache.request(true), false);
        assert!(Arc::ptr_eq(&initial, &cached(&mut cache)));
        cache.complete(Ok(Dashboard {
            summary: Some(Default::default()),
            services: vec![],
            daily: vec![],
        }));
        let replacement = joined.try_recv().unwrap().unwrap();
        assert!(replacement.summary.is_some());
        assert!(Arc::ptr_eq(&replacement, &cached(&mut cache)));
    }
}
