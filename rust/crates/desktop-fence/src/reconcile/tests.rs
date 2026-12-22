use super::*;
use crate::docker::{
    fake::{Container, FakeDocker},
    *,
};
use cashpilot_desktop_app::{SlugLocker, traits::FakeLanFence};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

#[derive(Default)]
struct Io {
    off: AtomicBool,
    podman: AtomicBool,
    conflict: AtomicBool,
    replaced: AtomicBool,
    fail: AtomicBool,
    remembered: AtomicBool,
    foreign: AtomicBool,
    trace: Mutex<Vec<String>>,
}
impl Io {
    fn note(&self, msg: &str) {
        self.trace.lock().unwrap().push(msg.into());
    }
}
fn ready<'a, T: Send + 'a>(v: T) -> BoxFuture<'a, T> {
    Box::pin(async move { v })
}
impl FenceIo for Io {
    fn setting(&self) -> String {
        if self.off.load(SeqCst) { "off" } else { "auto" }.into()
    }
    fn remembered(&self) -> bool {
        self.remembered.load(SeqCst)
    }
    fn remember(&self, on: bool) {
        self.remembered.store(on, SeqCst)
    }
    fn podman(&self) -> BoxFuture<'_, bool> {
        ready(self.podman.load(SeqCst))
    }
    fn network(&self) -> BoxFuture<'_, Result<Option<Network>, String>> {
        let mut config = fence_network_options();
        if self.conflict.load(SeqCst) {
            config.labels.clear()
        }
        ready(Ok(Some(Network {
            id: if self.replaced.load(SeqCst) {
                "replacement".into()
            } else {
                format!("{FENCE_NETWORK}-id")
            },
            config,
            subnets: vec!["172.22.0.0/16".into()],
            in_use: true,
        })))
    }
    fn remove_network<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), String>> {
        panic!()
    }
    fn create_network(&self, _: NetworkCreate) -> BoxFuture<'_, Result<Network, String>> {
        panic!()
    }
    fn attached<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Vec<Summary>, String>> {
        ready(Ok(if self.foreign.load(SeqCst) {
            vec![Summary {
                id: "foreign".into(),
                ..Default::default()
            }]
        } else {
            vec![]
        }))
    }
    fn disconnect_force<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<(), String>> {
        self.note("detach");
        ready(Ok(()))
    }
    fn connect<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<(), String>> {
        self.note("attach");
        ready(Ok(()))
    }
    fn stop<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        self.note(id);
        ready(Ok(()))
    }
    fn helper(&self, s: HelperSpec) -> BoxFuture<'_, Result<String, String>> {
        self.note(if s.env.contains(&"FENCE_FILTER=1".to_string()) {
            "apply"
        } else {
            "reduce"
        });
        ready(Ok(format!(
            r#"{{"ok":{},"backend":"nft","error":""}}"#,
            !self.fail.load(SeqCst)
        )))
    }
    fn lookup_egress(&self) -> BoxFuture<'_, String> {
        self.note("lookup");
        ready("203.0.113.7".into())
    }
    fn other_exits(&self) -> (Vec<String>, bool) {
        (vec![], true)
    }
    fn tunnel_entries(&self) -> BoxFuture<'_, Vec<String>> {
        ready(vec![])
    }
}

fn fixture(state: &str) -> (Reconciler<FakeDocker>, Arc<Io>) {
    let docker = FakeDocker::default();
    docker.add(Container {
        id: "node".into(),
        name: "cashpilot-node".into(),
        labels: [
            (LABEL_MANAGED.into(), "true".into()),
            (LABEL_RUNTIME.into(), DESKTOP_RUNTIME.into()),
            (LABEL_SERVICE.into(), "node".into()),
        ]
        .into(),
        state: state.into(),
        restart_policy: "no".into(),
        network_mode: FENCE_NETWORK.into(),
        networks: vec![FENCE_NETWORK.into()],
        ..Default::default()
    });
    let io = Arc::new(Io::default());
    (
        Reconciler::new(
            GatedStarts::new(docker, SlugLocker::new(), |s| s == "node"),
            io.clone(),
        ),
        io,
    )
}

#[tokio::test(start_paused = true)]
async fn go_reconcile_applies_before_start_and_stops_on_failure() {
    let (f, io) = fixture("exited");
    assert_eq!(f.known_egress_ip(), None);
    io.fail.store(true, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "failed");
    assert_eq!(f.snapshot().waiting, Some(vec!["node".into()]));
    io.fail.store(false, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "applied");
    assert_eq!(
        f.gated.docker.container("cashpilot-node").unwrap().state,
        "running"
    );
    io.fail.store(true, SeqCst);
    f.reconcile_once().await;
    assert_eq!(
        *io.trace.lock().unwrap(),
        ["lookup", "apply", "apply", "apply", "node"]
    );
    assert_eq!(f.known_egress_ip().as_deref(), Some("203.0.113.7"));
    tokio::time::advance(Duration::from_secs(7201)).await;
    assert_eq!(f.known_egress_ip(), None);
}

#[tokio::test]
async fn go_off_keeps_table_for_busy_or_foreign_nodes() {
    let (f, io) = fixture("restarting");
    io.off.store(true, SeqCst);
    let held = f.gated.slugs.try_lock("node").unwrap();
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "failed");
    assert!(io.trace.lock().unwrap().is_empty());
    drop(held);
    io.foreign.store(true, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "failed");
    io.foreign.store(false, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "reduced");
    assert_eq!(
        *io.trace.lock().unwrap(),
        ["node", "node", "lookup", "reduce"]
    );
}

impl GuardJobs for Io {
    fn hold_direct(&self, _: CancellationToken) -> BoxFuture<'_, ()> {
        self.note("hold");
        ready(())
    }
    fn start_failed_starts(&self, cancel: CancellationToken) -> BoxFuture<'_, ()> {
        self.note("retry");
        Box::pin(cancel.cancelled_owned())
    }
}
#[tokio::test(start_paused = true)]
async fn go_five_minute_recheck_and_independent_guards() {
    let fence = Arc::new(FakeLanFence::default());
    let io = Arc::new(Io::default());
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let f = fence.clone();
        let jobs = io.clone();
        let c = cancel.clone();
        async move { run_fence(&*f, jobs, c).await }
    });
    tokio::task::yield_now().await;
    assert_eq!(fence.calls(), ["reconcile"]);
    for _ in 0..10 {
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::task::yield_now().await;
    }
    cancel.cancel();
    task.await.unwrap();
    assert_eq!(
        fence.calls().iter().filter(|c| *c == "reconcile").count(),
        2
    );
    assert_eq!(
        fence
            .calls()
            .iter()
            .filter(|c| *c == "guard_fence_gated")
            .count(),
        10
    );
    assert_eq!(*io.trace.lock().unwrap(), ["hold", "retry"].repeat(10));
}

/// A retry that is starting an earner when the app quits is finished, not cut off.
#[tokio::test(start_paused = true)]
async fn a_running_retry_ends_before_the_fence_loop_does() {
    #[derive(Default)]
    struct SlowRetry {
        begun: AtomicBool,
        ended: AtomicBool,
    }
    impl GuardJobs for SlowRetry {
        fn hold_direct(&self, _: CancellationToken) -> BoxFuture<'_, ()> {
            ready(())
        }
        fn start_failed_starts(&self, cancel: CancellationToken) -> BoxFuture<'_, ()> {
            Box::pin(async move {
                self.begun.store(true, SeqCst);
                cancel.cancelled().await;
                tokio::time::sleep(Duration::from_secs(2)).await;
                self.ended.store(true, SeqCst);
            })
        }
    }
    let jobs = Arc::new(SlowRetry::default());
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let (jobs, cancel) = (jobs.clone(), cancel.clone());
        async move { run_fence(&FakeLanFence::default(), jobs, cancel).await }
    });
    tokio::time::sleep(FENCE_GUARD + Duration::from_secs(1)).await;
    assert!(jobs.begun.load(SeqCst));
    cancel.cancel();
    task.await.unwrap();
    assert!(jobs.ended.load(SeqCst));
}

#[tokio::test]
async fn go_tunnel_needs_an_applied_network_before_and_after_start() {
    let (f, io) = fixture("exited");
    assert_eq!(f.network_for_deploy(false).await.unwrap(), FENCE_NETWORK);
    io.fail.store(true, SeqCst);
    assert!(f.network_for_deploy(false).await.is_err());
    io.off.store(true, SeqCst);
    assert_eq!(f.network_for_deploy(false).await.unwrap(), "");
    assert_eq!(*io.trace.lock().unwrap(), ["lookup", "apply", "apply"]);
}

#[tokio::test]
async fn go_conflict_and_podman_stop_gated_without_touching_the_network() {
    let (f, io) = fixture("running");
    io.conflict.store(true, SeqCst);
    f.reconcile_once().await;
    let status = f.snapshot();
    assert_eq!(status.state, "failed");
    assert!(status.error.starts_with("fence conflict:"));
    io.podman.store(true, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "unsupported");
    assert_eq!(*io.trace.lock().unwrap(), ["node", "node"]);
}

#[tokio::test]
async fn go_stale_endpoint_only_restarts_a_missing_network_failure() {
    for (error, state) in [("network old not found", "running"), ("", "exited")] {
        let (f, io) = fixture("exited");
        {
            let mut nodes = f.gated.docker.containers.lock().unwrap();
            nodes[0].labels.insert(LABEL_SERVICE.into(), "other".into());
            nodes[0].state_error = error.into();
        }
        io.replaced.store(true, SeqCst);
        f.reconcile_once().await;
        assert_eq!(
            *io.trace.lock().unwrap(),
            ["lookup", "apply", "detach", "attach"]
        );
        assert_eq!(
            f.gated.docker.container("cashpilot-node").unwrap().state,
            state
        );
    }
}
