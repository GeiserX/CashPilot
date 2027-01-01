mod hold;

use super::*;
use crate::docker::{
    fake::{Container, FakeDocker},
    *,
};
use crate::failed_starts::{FailedStart, FailedStartRetrier, RetryHost, failed_starts};
use cashpilot_desktop_app::{
    HeldSlug, OpenDeploys, RouteError, Settled, SlugLocker, traits::FakeLanFence,
};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

#[derive(Default)]
struct Io {
    docker: FakeDocker,
    /// Docker says a stop worked, and the container runs on.
    stop_does_nothing: AtomicBool,
    /// The state the node takes when the attached containers are read.
    attached_starts: Mutex<Option<&'static str>>,
    off: AtomicBool,
    podman: AtomicBool,
    conflict: AtomicBool,
    idle: AtomicBool,
    absent: AtomicBool,
    /// What happens while the network is created.
    race: Mutex<&'static str>,
    /// Docker refuses to move a container to another network.
    connect_fails: AtomicBool,
    replaced: AtomicBool,
    fail: AtomicBool,
    /// What the helper answers instead of its usual result.
    answer: Mutex<Option<Result<String, HelperError>>>,
    remembered: AtomicBool,
    foreign: AtomicBool,
    trace: Mutex<Vec<String>>,
    /// The networks that containers were taken off, in order.
    left: Mutex<Vec<String>>,
    /// The status that a round changes, and what it named as filtered while Docker worked.
    status: Mutex<Option<Arc<Mutex<FenceStatus>>>>,
    named: Mutex<Vec<(&'static str, String)>>,
}
impl Io {
    fn note(&self, msg: &str) {
        self.trace.lock().unwrap().push(msg.into());
    }
    fn look(&self, during: &'static str) {
        if let Some(status) = &*self.status.lock().unwrap() {
            let id = status.lock().unwrap().network_id.clone();
            self.named.lock().unwrap().push((during, id));
        }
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
        if self.absent.load(SeqCst) {
            return ready(Ok(None));
        }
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
            in_use: !self.idle.load(SeqCst),
        })))
    }
    fn create_network(&self, config: NetworkCreate) -> BoxFuture<'_, Result<Network, String>> {
        self.note("create");
        let mut made = Network {
            id: "created".into(),
            config,
            subnets: vec!["172.22.0.0/16".into()],
            in_use: false,
        };
        match *self.race.lock().unwrap() {
            "answer without our label" => made.config.labels.clear(),
            "answer without an ID" => made.id.clear(),
            "" => {}
            race => {
                self.absent.store(race == "refused", SeqCst);
                self.conflict.store(race == "taken by another", SeqCst);
                return ready(Err("409 Conflict".into()));
            }
        }
        ready(Ok(made))
    }
    fn attached<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Vec<Summary>, String>> {
        if let Some(state) = *self.attached_starts.lock().unwrap() {
            self.docker.set_state("node", state);
        }
        ready(Ok(if self.foreign.load(SeqCst) {
            vec![Summary {
                id: "foreign".into(),
                ..Default::default()
            }]
        } else {
            vec![]
        }))
    }
    fn disconnect_force<'a>(
        &'a self,
        network: &'a str,
        _: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        // Two calls in a row take a container off one name.
        if self
            .trace
            .lock()
            .unwrap()
            .last()
            .is_none_or(|t| t != "detach")
        {
            self.note("detach");
        }
        self.left.lock().unwrap().push(network.into());
        ready(Ok(()))
    }
    fn connect<'a>(&'a self, network: &'a str, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        self.note("attach");
        if self.connect_fails.load(SeqCst) {
            return ready(Err("busy".into()));
        }
        for c in self.docker.containers.lock().unwrap().iter_mut() {
            if c.id == id {
                c.network_ids.insert(FENCE_NETWORK.into(), network.into());
            }
        }
        ready(Ok(()))
    }
    fn stop<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        self.note(id);
        if !self.stop_does_nothing.load(SeqCst) {
            self.docker.set_state(id, "exited");
        }
        ready(Ok(()))
    }
    fn helper(&self, s: HelperSpec) -> BoxFuture<'_, Result<String, HelperError>> {
        self.look("helper");
        self.note(if s.env.contains(&"FENCE_FILTER=1".to_string()) {
            "apply"
        } else {
            "reduce"
        });
        if let Some(answer) = self.answer.lock().unwrap().clone() {
            return ready(answer);
        }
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
    fn gated_services(&self) -> Vec<String> {
        vec!["node".into()]
    }
    fn tunnel_entries(&self) -> BoxFuture<'_, Vec<String>> {
        self.look("before");
        ready(vec![])
    }
}

impl Reconciler<FakeDocker> {
    async fn reconcile_once(&self) {
        self.check(FENCE_WAIT).await.unwrap();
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
    let io = Arc::new(Io {
        docker: docker.clone(),
        ..Default::default()
    });
    let slugs = SlugLocker::new();
    (
        Reconciler::new(
            GatedStarts::new(docker, slugs.clone(), |s| s == "node"),
            io.clone(),
            Arc::new(FenceLock::new(slugs)),
        ),
        io,
    )
}

/// Make the container one of `slug`: its label and its name.
fn belongs_to(c: &mut Container, slug: &str) {
    c.labels.insert(LABEL_SERVICE.into(), slug.into());
    c.name = container_name(slug);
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
    assert_eq!(*io.trace.lock().unwrap(), ["node", "lookup", "reduce"]);
}

impl GuardJobs for Io {
    fn not_checked(&self, why: &str) {
        self.note(why);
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
        async move { run_fence(&*f, jobs, &Notify::new(), c).await }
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
    assert_eq!(*io.trace.lock().unwrap(), ["retry"].repeat(10));
}

/// A changed setting is checked at once, and the user hears when that was not possible.
#[tokio::test(start_paused = true)]
async fn a_changed_setting_is_checked_at_once() {
    let (mut f, io) = fixture("exited");
    let dir = tempfile::tempdir().unwrap();
    let new = || Arc::new(FenceLock::new(SlugLocker::in_folder(dir.path())));
    f.fence = new();
    let (theirs, due, cancel) = (new(), Arc::new(Notify::new()), CancellationToken::new());
    let task = tokio::spawn({
        let (jobs, due, cancel) = (io.clone(), due.clone(), cancel.clone());
        async move { run_fence(&f, jobs, &due, cancel).await }
    });
    let checks = || {
        let trace = io.trace.lock().unwrap();
        trace.iter().filter(|t| *t == "apply").count()
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(checks(), 1);
    due.notify_one();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(checks(), 2);
    let held = theirs.lock(FENCE_WAIT, &CancellationToken::new()).await;
    due.notify_one();
    tokio::time::sleep(FENCE_WAIT + Duration::from_secs(1)).await;
    let trace = io.trace.lock().unwrap().clone();
    let told = trace.iter().filter(|t| t.contains("nothing was changed"));
    assert_eq!(told.count(), 1, "{trace:?}");
    drop(held);
    cancel.cancel();
    task.await.unwrap();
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
        fn not_checked(&self, _: &str) {}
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
        async move { run_fence(&FakeLanFence::default(), jobs, &Notify::new(), cancel).await }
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
    assert!(f.network_for_deploy(false).await.unwrap().is_some());
    io.fail.store(true, SeqCst);
    assert!(f.network_for_deploy(false).await.is_err());
    io.off.store(true, SeqCst);
    assert_eq!(f.network_for_deploy(false).await.unwrap(), None);
    assert_eq!(*io.trace.lock().unwrap(), ["lookup", "apply", "apply"]);
}

/// No check ran yet. The deploy asks Docker itself, and what stops the fence is said once, with
/// the advice that helps this service.
#[tokio::test]
async fn a_deploy_asks_docker_and_says_what_stops_the_fence() {
    for gated in [false, true] {
        let (f, io) = fixture("exited");
        assert_eq!(f.snapshot().mode, "");
        let net = f.network_for_deploy(gated).await.unwrap();
        assert_eq!(net.unwrap().id(), format!("{FENCE_NETWORK}-id"));
        assert_eq!(f.snapshot().mode, FENCE_MODE_ON);
        io.fail.store(true, SeqCst);
        let said = f.network_for_deploy(gated).await.unwrap_err();
        assert_eq!(said.matches("could not be applied").count(), 1, "{said}");
        assert!(said.contains("(nft)"), "{said}");
        assert!(said.contains("was not touched"), "{said}");
        let advice = said.contains("Set LAN isolation to off");
        assert_eq!(advice, !gated, "{said}");
    }
}

/// A check that does not end holds a deploy up for two minutes, and never lets it through.
#[tokio::test(start_paused = true)]
async fn a_deploy_does_not_pass_a_check_that_does_not_end() {
    let (f, io) = fixture("exited");
    let _check = f.alone(FENCE_WAIT).await.unwrap();
    let began = Instant::now();
    let said = f.network_for_deploy(false).await.unwrap_err();
    assert!(said.contains("still running"), "{said}");
    assert_eq!(began.elapsed().as_secs(), FENCE_WAIT.as_secs());
    assert!(io.trace.lock().unwrap().is_empty());
}

#[tokio::test]
async fn go_conflict_and_podman_stop_gated_without_touching_the_network() {
    let (f, io) = fixture("running");
    io.conflict.store(true, SeqCst);
    f.reconcile_once().await;
    let status = f.snapshot();
    assert_eq!(status.state, "failed");
    assert!(status.error.starts_with("fence conflict:"));
    io.docker.set_state("node", "running");
    io.podman.store(true, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "unsupported");
    assert_eq!(*io.trace.lock().unwrap(), ["node", "node"]);
}

/// A network of that name without our label belongs to someone else. Whether containers use it
/// or not, nothing is removed, created, attached or detached, and the message says what to do.
#[tokio::test]
async fn a_network_that_is_not_ours_is_never_touched() {
    for idle in [false, true] {
        for way in ["check", "deploy", "enable"] {
            let (f, io) = fixture("exited");
            io.conflict.store(true, SeqCst);
            io.idle.store(idle, SeqCst);
            match way {
                "check" => f.reconcile_once().await,
                "deploy" => assert!(f.network_for_deploy(false).await.is_err()),
                _ => assert!(f.enable(CancellationToken::new()).await.is_err()),
            }
            let status = f.snapshot();
            let case = format!("idle {idle}, {way}: {}", status.error);
            assert!(io.trace.lock().unwrap().is_empty(), "{case}");
            assert_eq!(status.state, "failed", "{case}");
            assert!(status.error.starts_with(ERR_FENCE_CONFLICT), "{case}");
            assert!(status.error.contains("left as it is"), "{case}");
            assert_eq!(status.error.contains("containers use it"), !idle, "{case}");
        }
        // Switching isolation off leaves it alone too.
        let (f, io) = fixture("exited");
        io.conflict.store(true, SeqCst);
        io.idle.store(idle, SeqCst);
        io.off.store(true, SeqCst);
        f.reconcile_once().await;
        assert_eq!(f.snapshot().state, "n/a");
        assert!(io.trace.lock().unwrap().is_empty());
    }
    let (f, io) = fixture("created");
    io.docker.containers.lock().unwrap().clear();
    io.absent.store(true, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "applied");
    assert_eq!(*io.trace.lock().unwrap(), ["create", "lookup", "apply"]);
}

#[tokio::test]
async fn go_stale_endpoint_only_restarts_a_missing_network_failure() {
    for (error, state) in [("network old not found", "running"), ("", "exited")] {
        let (f, io) = fixture("exited");
        {
            let mut nodes = f.gated.docker.containers.lock().unwrap();
            belongs_to(&mut nodes[0], "other");
            nodes[0].state_error = error.into();
        }
        io.replaced.store(true, SeqCst);
        f.reconcile_once().await;
        assert_eq!(
            *io.trace.lock().unwrap(),
            ["lookup", "apply", "detach", "attach"]
        );
        assert_eq!(
            f.gated.docker.container("cashpilot-other").unwrap().state,
            state
        );
    }
}

/// One that has another name now can be the previous container of its copy. It is attached again
/// too, and not started, with a note or without.
#[tokio::test]
async fn nothing_that_has_another_name_now_starts_after_the_attach() {
    for name in ["0123456789ab_cashpilot-other-replaced", "kept-by-me"] {
        for noted in [false, true] {
            let (f, io) = fixture("exited");
            {
                let mut nodes = f.gated.docker.containers.lock().unwrap();
                nodes[0].labels.insert(LABEL_SERVICE.into(), "other".into());
                nodes[0].name = name.into();
                nodes[0].state_error = "network old not found".into();
            }
            if noted {
                let note = cashpilot_desktop_app::OpenDeploy {
                    service: "other".into(),
                    old: "node".into(),
                    attempt: "a".into(),
                    done: true,
                    ..Default::default()
                };
                f.gated.settling.write("cashpilot-other", &note).unwrap();
            }
            io.replaced.store(true, SeqCst);
            f.reconcile_once().await;
            assert!(io.trace.lock().unwrap().iter().any(|t| t == "attach"));
            let now = f.gated.docker.container(name).unwrap();
            assert_eq!(now.state, "exited", "{name}, noted {noted}");
        }
    }
}

/// One whose last deploy is not over is attached again, and not started.
#[tokio::test]
async fn nothing_starts_after_the_attach_while_its_last_deploy_is_not_over() {
    for left in ["note", "container"] {
        let (f, io) = fixture("exited");
        {
            let mut nodes = f.gated.docker.containers.lock().unwrap();
            belongs_to(&mut nodes[0], "other");
            nodes[0].state_error = "network old not found".into();
            if left == "container" {
                let mut old = nodes[0].clone();
                old.id = "old".into();
                old.name = "cashpilot-other-replaced".into();
                old.state_error = String::new();
                nodes.push(old);
            }
        }
        if left == "note" {
            let note = cashpilot_desktop_app::OpenDeploy {
                service: "other".into(),
                old: "old".into(),
                attempt: "a".into(),
                ..Default::default()
            };
            f.gated.settling.write("cashpilot-other", &note).unwrap();
        }
        io.replaced.store(true, SeqCst);
        f.reconcile_once().await;
        assert!(io.trace.lock().unwrap().iter().any(|t| t == "attach"));
        let now = f.gated.docker.container("cashpilot-other").unwrap();
        assert_eq!(now.state, "exited", "{left}");
    }
}

/// A stopped gated earner whose endpoint has no network ID could start on another network of
/// the same name, or not at all. It is attached again by ID, and any other earner is not.
#[tokio::test]
async fn a_stopped_gated_earner_without_a_network_id_is_attached_again() {
    for (slug, state, repaired) in [
        ("node", "exited", true),
        ("node", "restarting", false),
        ("other", "exited", false),
    ] {
        let (f, io) = fixture(state);
        {
            let mut nodes = f.gated.docker.containers.lock().unwrap();
            belongs_to(&mut nodes[0], slug);
            nodes[0]
                .network_ids
                .insert(FENCE_NETWORK.into(), String::new());
        }
        // The user stopped it, so the pass repairs it and does not start it.
        let name = container_name(slug);
        f.gated.stopped.mark(&name, true).unwrap();
        f.reconcile_once().await;
        let trace = io.trace.lock().unwrap().clone();
        let attached = trace.iter().any(|t| t == "attach");
        assert_eq!(attached, repaired, "{slug} {state}: {trace:?}");
        let node = f.gated.docker.container(&name).unwrap();
        if repaired {
            assert_eq!(node.network_ids[FENCE_NETWORK], "cashpilot-isolated-id");
            assert_eq!(node.state, state);
            f.reconcile_once().await;
            let trace = io.trace.lock().unwrap();
            assert_eq!(trace.iter().filter(|t| *t == "attach").count(), 1, "once");
        }
    }
}

/// The status names the filtered network only while the filter holds it, and never in the
/// JSON that a page reads.
#[tokio::test]
async fn the_status_names_the_network_only_while_it_is_filtered() {
    let (f, io) = fixture("exited");
    f.reconcile_once().await;
    let app = AppStatus::from(f.snapshot());
    assert_eq!(app.network_id, "cashpilot-isolated-id");
    for json in [
        serde_json::to_string(&app).unwrap(),
        serde_json::to_string(&f.snapshot()).unwrap(),
    ] {
        assert!(!json.contains("cashpilot-isolated-id"), "{json}");
    }
    io.fail.store(true, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().network_id, "");
    io.fail.store(false, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().network_id, "cashpilot-isolated-id");
    io.off.store(true, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "reduced");
    assert_eq!(f.snapshot().network_id, "");
    // A round that ends before it comes to the filter.
    io.off.store(false, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().network_id, "cashpilot-isolated-id");
    io.conflict.store(true, SeqCst);
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "failed");
    assert_eq!(f.snapshot().network_id, "");
}

/// The answer to a start is from memory. It names the network only from the end of a good round
/// to the moment when the next one begins to change the filter, or finds another network.
#[tokio::test]
async fn the_filtered_network_is_named_only_while_nothing_changes_it() {
    const ID: &str = "cashpilot-isolated-id";
    let (f, io) = fixture("exited");
    *io.status.lock().unwrap() = Some(Arc::clone(&f.gated.status));
    let holds = |id: &str| f.still_filters(&FilteredNetwork::applied(id));
    assert!(!holds(ID) && !holds(""), "before the first round");
    f.reconcile_once().await;
    assert!(holds(ID) && !holds(""));
    f.reconcile_once().await;
    assert!(holds(ID) && !holds(""));
    io.replaced.store(true, SeqCst);
    f.reconcile_once().await;
    assert!(holds("replacement") && !holds(ID));
    let none = String::new;
    assert_eq!(
        *io.named.lock().unwrap(),
        [
            ("before", none()),
            ("helper", none()),
            ("before", ID.to_owned()),
            ("helper", none()),
            ("before", none()),
            ("helper", none()),
        ]
    );
    io.fail.store(true, SeqCst);
    f.reconcile_once().await;
    assert!(!holds("replacement") && !holds(""), "the round failed");
}

/// A stopped container leaves the network that Docker shows for it, by its own ID, and then the
/// name, which the new network has: that takes away an entry of a network that is gone.
#[tokio::test]
async fn a_repair_leaves_the_network_that_the_container_really_has() {
    for (shown, left) in [
        ("another", vec!["another", "cashpilot-isolated-id"]),
        ("", vec!["cashpilot-isolated-id"]),
    ] {
        let (f, io) = fixture("exited");
        f.gated.docker.containers.lock().unwrap()[0]
            .network_ids
            .insert(FENCE_NETWORK.into(), shown.into());
        f.reconcile_once().await;
        assert_eq!(*io.left.lock().unwrap(), left, "{shown:?}");
        let node = f.gated.docker.container("cashpilot-node").unwrap();
        assert_eq!(node.network_ids[FENCE_NETWORK], "cashpilot-isolated-id");
    }
}

/// Docker goes on with a paused container where it was, past the app's own start check. So it
/// is stopped before the filter goes, and whenever the filter could not be applied.
#[tokio::test]
async fn a_paused_gated_earner_is_stopped_before_the_filter_goes() {
    for state in ["paused", "restarting", "running"] {
        let (f, io) = fixture(state);
        io.off.store(true, SeqCst);
        f.reconcile_once().await;
        assert_eq!(f.snapshot().state, "reduced", "{state}");
        assert_eq!(
            *io.trace.lock().unwrap(),
            ["node", "lookup", "reduce"],
            "{state}"
        );
    }
    let (f, io) = fixture("paused");
    f.reconcile_once().await;
    assert_eq!(f.snapshot().inside, Some(vec!["node".into()]));
    assert_eq!(*io.trace.lock().unwrap(), ["lookup", "apply"]);
    io.fail.store(true, SeqCst);
    f.reconcile_once().await;
    assert_eq!(
        *io.trace.lock().unwrap(),
        ["lookup", "apply", "apply", "node"]
    );
}

/// A container that only its label marks as gated, and that names no service, is stopped like
/// any other. Otherwise it would keep the filter from ever going.
#[tokio::test]
async fn a_gated_container_without_a_service_is_stopped() {
    let (f, io) = fixture("running");
    {
        let mut all = io.docker.containers.lock().unwrap();
        all[0].labels.remove(LABEL_SERVICE);
        all[0]
            .labels
            .insert(LABEL_FENCE_GATED.into(), "true".into());
    }
    io.off.store(true, SeqCst);
    f.reconcile_once().await;
    assert_eq!(*io.trace.lock().unwrap(), ["node", "lookup", "reduce"]);
    assert_eq!(f.snapshot().state, "reduced");
}

/// The filter stays while a gated earner may still run: a stop that did nothing, a container
/// that came back after the stop, and a deploy that is making one.
#[tokio::test]
async fn the_filter_stays_until_no_gated_earner_can_run() {
    let kept = |f: &Reconciler<FakeDocker>, io: &Io, case: &str| {
        let status = f.snapshot();
        assert_eq!(status.state, "failed", "{case}");
        assert!(status.error.contains("node"), "{case}: {}", status.error);
        assert!(
            !io.trace.lock().unwrap().contains(&"reduce".into()),
            "{case}"
        );
    };
    let (f, io) = fixture("running");
    io.off.store(true, SeqCst);
    io.stop_does_nothing.store(true, SeqCst);
    f.reconcile_once().await;
    kept(&f, &io, "a stop that did nothing");

    // The attached containers are read after the stop pass and right before the change.
    let (f, io) = fixture("exited");
    io.off.store(true, SeqCst);
    *io.attached_starts.lock().unwrap() = Some("paused");
    f.reconcile_once().await;
    kept(&f, &io, "it came back after the stop pass");

    // A deploy holds its service from before it asks for the network until its start.
    for made in [true, false] {
        let (f, io) = fixture("created");
        io.off.store(true, SeqCst);
        if !made {
            io.docker.containers.lock().unwrap().clear();
        }
        let deploy = f.gated.slugs.try_lock("node").unwrap();
        f.reconcile_once().await;
        kept(&f, &io, "a deploy under way");
        drop(deploy);
        f.reconcile_once().await;
        assert_eq!(f.snapshot().state, "reduced");
        assert!(
            f.gated.slugs.try_lock("node").is_ok(),
            "the hold is given back"
        );
    }
}

/// Repairing a stale network endpoint starts no gated earner: a second network would let it
/// out, and the owner may have stopped it. The start after the filter decides that.
#[tokio::test]
async fn a_stale_endpoint_repair_never_starts_a_gated_earner() {
    // Gated by the catalog, and by the label alone.
    for slug in ["node", "other"] {
        for (second_network, user_stop) in [(true, false), (false, true), (false, false)] {
            let case = format!("{slug}, second network {second_network}, stopped {user_stop}");
            let (f, io) = fixture("exited");
            {
                let mut nodes = f.gated.docker.containers.lock().unwrap();
                nodes[0].state_error = "network old not found".into();
                belongs_to(&mut nodes[0], slug);
                if slug == "other" {
                    nodes[0]
                        .labels
                        .insert(LABEL_FENCE_GATED.into(), "true".into());
                }
                if second_network {
                    nodes[0].networks.push("home".into());
                }
            }
            if user_stop {
                f.gated.stopped.mark(&container_name(slug), true).unwrap();
            }
            io.replaced.store(true, SeqCst);
            let state = || io.docker.container(&container_name(slug)).unwrap().state;
            // The deploy of another earner applies the filter too, and starts nothing.
            f.network_for_deploy(false).await.unwrap();
            assert_eq!(state(), "exited", "{case}");
            assert_eq!(
                *io.trace.lock().unwrap(),
                ["lookup", "apply", "detach", "attach"],
                "{case}"
            );
            f.reconcile_once().await;
            let runs = !second_network && !user_stop;
            assert_eq!(state(), if runs { "running" } else { "exited" }, "{case}");
        }
    }
}

/// A deploy or a switch-on that cannot apply the filter stops what the filter no longer holds,
/// and does not leave it to the next check.
#[tokio::test]
async fn a_failed_apply_outside_a_reconcile_stops_gated_earners() {
    for state in ["running", "paused"] {
        for deploy in [true, false] {
            let (f, io) = fixture(state);
            io.fail.store(true, SeqCst);
            if deploy {
                assert!(f.network_for_deploy(false).await.is_err());
            } else {
                assert!(f.enable(CancellationToken::new()).await.is_err());
            }
            assert_eq!(*io.trace.lock().unwrap(), ["lookup", "apply", "node"]);
        }
    }
}

/// The app's own jobs on the fake Docker, as the app does them: the hold stops what runs from
/// this IP, and only when that is not allowed; the retry starts what Docker could not start.
struct Jobs {
    docker: FakeDocker,
    settling: Arc<OpenDeploys>,
    retrier: FailedStartRetrier,
}
impl Jobs {
    fn new(f: &Reconciler<FakeDocker>) -> Arc<Self> {
        Arc::new(Self {
            docker: f.gated.docker.clone(),
            settling: f.gated.settling.clone(),
            retrier: FailedStartRetrier::new(f.gated.slugs.clone()),
        })
    }
}
impl DirectStart for Jobs {
    fn direct_start_allowed(&self, slug: &str, l: Option<i64>) -> Result<(), RouteError> {
        self.docker.direct_start_allowed(slug, l)
    }
}
impl RetryHost for Jobs {
    fn failed_starts(&self) -> BoxFuture<'_, Option<Result<Vec<FailedStart>, String>>> {
        Box::pin(async { Some(failed_starts(&self.docker).await.map_err(|e| e.to_string())) })
    }
    fn on_docker(&self, _: &str) -> bool {
        true
    }
    fn settled<'a>(
        &'a self,
        held: &'a HeldSlug,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Settled<'a>, String>> {
        Box::pin(settled(&self.docker, &self.settling, held, id))
    }
    fn start<'a>(
        &'a self,
        settled: Settled<'a>,
        _: &'a FailedStart,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async {
            self.docker
                .start(settled, None)
                .await
                .map_err(|e| e.to_string())
        })
    }
    fn record_event(&self, _: &str, _: &str, _: &str) {}
}
impl Jobs {
    /// The start of the app does this before the loop.
    fn hold(&self) {
        if self.docker.no_direct.lock().unwrap().is_some() {
            for c in self.docker.containers.lock().unwrap().iter_mut() {
                if is_live(&c.state) {
                    c.state = "exited".into();
                }
            }
        }
    }
}
impl GuardJobs for Jobs {
    fn not_checked(&self, _: &str) {}
    fn start_failed_starts(&self, _: CancellationToken) -> BoxFuture<'_, ()> {
        Box::pin(async {
            self.retrier
                .start_failed_starts(self, &CancellationToken::new())
                .await;
        })
    }
}

/// The three ways the loop starts an earner: the start behind the filter, the repair of a lost
/// network, and the retry of a start that Docker could not make.
const WAYS: [&str; 3] = ["gated", "repair", "retry"];

fn left_down(way: &str, state: &str) -> (Reconciler<FakeDocker>, Arc<Io>) {
    let (f, io) = fixture(state);
    if way != "gated" {
        let mut all = io.docker.containers.lock().unwrap();
        belongs_to(&mut all[0], "other");
        all[0].state_error = "network old not found".into();
        if way == "retry" {
            all[0].state_error = "port taken".into();
            all[0].restart_policy = "always".into();
        }
    }
    io.replaced.store(way == "repair", SeqCst);
    (f, io)
}

const NOT_DIRECT: [&str; 3] = [
    "only proxies are allowed",
    "it runs through a proxy",
    "its route could not be read",
];

/// After a reboot the stop round finds the service down and the filter is applied after it.
/// The service stays down however long the loop runs, and Docker is never asked to start it.
#[tokio::test(start_paused = true)]
async fn nothing_starts_from_this_ip_after_a_reboot_when_that_is_not_allowed() {
    for way in WAYS {
        for (state, why) in [
            ("exited", Some(NOT_DIRECT[0])),
            ("exited", Some(NOT_DIRECT[1])),
            ("exited", Some(NOT_DIRECT[2])),
            // Docker started this one itself: the first round stops it.
            ("running", Some(NOT_DIRECT[0])),
            ("exited", None),
        ] {
            let case = format!("{way}, {state}, {why:?}");
            let (f, io) = left_down(way, state);
            *io.docker.no_direct.lock().unwrap() = why.map(Into::into);
            let jobs = Jobs::new(&f);
            jobs.hold();
            let cancel = CancellationToken::new();
            let task = tokio::spawn({
                let (jobs, cancel) = (jobs.clone(), cancel.clone());
                async move { run_fence(&f, jobs, &Notify::new(), cancel).await }
            });
            tokio::time::sleep(Duration::from_secs(11 * 60)).await;
            cancel.cancel();
            task.await.unwrap();
            let name = container_name(if way == "gated" { "node" } else { "other" });
            let runs = io.docker.container(&name).unwrap().state == "running";
            assert_eq!(runs, why.is_none(), "{case}");
            assert_eq!(io.docker.starts(), usize::from(why.is_none()), "{case}");
            assert!(io.trace.lock().unwrap().contains(&"apply".into()), "{case}");
        }
    }
}

/// The hold stopped a gated earner and could not tell the guard, and the app starts anew: the
/// stop record is empty, and the first pass of the hold does nothing. The note alone keeps it
/// down, in every round and also when another deploy applies the filter. Only the container with
/// that ID is meant, and when the notes cannot be read, none starts and the status says why.
#[tokio::test(start_paused = true)]
async fn a_noted_stop_keeps_a_gated_earner_down_without_a_pass_of_the_hold() {
    for (note, unread, starts) in [
        ("node", false, 0),
        ("", true, 0),
        ("another", false, 1),
        ("", false, 1),
    ] {
        let case = format!("{note:?}, unread {unread}");
        let (f, io) = fixture("exited");
        let f = Arc::new(f);
        if !note.is_empty() {
            io.docker.open_stops.lock().unwrap().insert(note.into());
        }
        if unread {
            io.docker.fail_call("open stops", "access denied");
        }
        let jobs = Jobs::new(&f);
        let cancel = CancellationToken::new();
        let task = tokio::spawn({
            let (f, jobs, cancel) = (f.clone(), jobs.clone(), cancel.clone());
            async move { run_fence(&*f, jobs, &Notify::new(), cancel).await }
        });
        tokio::time::sleep(Duration::from_secs(11 * 60)).await;
        f.reconcile(CancellationToken::new()).await.unwrap();
        assert_eq!(io.docker.starts(), starts, "{case}");
        let status = f.snapshot();
        assert_eq!(status.state, "applied", "{case}");
        assert_eq!(status.error.contains("access denied"), unread, "{case}");
        assert!(f.gated.stopped.read().unwrap().is_empty(), "{case}");

        // The note is settled, and nothing else says that it was stopped.
        io.docker.open_stops.lock().unwrap().clear();
        io.docker.fail.lock().unwrap().clear();
        tokio::time::sleep(FENCE_RECHECK).await;
        assert_eq!(io.docker.starts(), 1, "{case}");
        assert_eq!(f.snapshot().error, "", "{case}");
        cancel.cancel();
        task.await.unwrap();
    }
}

/// Docker is not there at the start and comes later. The failed check does not stay: the next
/// one, [`FENCE_RECHECK`] later at most, replaces its state and its error.
#[tokio::test(start_paused = true)]
async fn a_failed_check_is_replaced_once_docker_answers() {
    let (f, io) = fixture("running");
    let f = Arc::new(f);
    let gone = "No such file or directory (os error 2)";
    io.docker.fail_call("GET /containers/json", gone);
    let jobs = Jobs::new(&f);
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let (f, jobs, cancel) = (f.clone(), jobs.clone(), cancel.clone());
        async move { run_fence(&*f, jobs, &Notify::new(), cancel).await }
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let status = f.snapshot();
    assert_eq!((&*status.state, &*status.error), ("failed", gone));

    io.docker.fail.lock().unwrap().clear();
    tokio::time::sleep(FENCE_RECHECK).await;
    let status = f.snapshot();
    assert_eq!((&*status.state, &*status.error), ("applied", ""));
    cancel.cancel();
    task.await.unwrap();
}

/// The decision is asked at the start itself: one that changes after the pass began counts.
#[tokio::test]
async fn the_direct_route_is_checked_right_before_each_start() {
    for way in ["gated", "repair"] {
        for why in NOT_DIRECT {
            let (f, io) = left_down(way, "exited");
            // The repair inspects the container last, the gated start lists it again.
            let (last, nth) = if way == "repair" {
                ("GET /containers/node/json", 1)
            } else {
                ("GET /containers/json", 6)
            };
            let d = io.docker.clone();
            io.docker.before_call(last, move || {
                let calls = d.calls.lock().unwrap();
                if calls.iter().filter(|c| *c == last).count() >= nth {
                    *d.no_direct.lock().unwrap() = Some(why.into());
                }
                Box::pin(async {})
            });
            f.reconcile_once().await;
            assert_eq!(io.docker.starts(), 0, "{way}: {why}");
            if way == "gated" {
                let error = f.snapshot().error;
                assert!(error.contains(why), "the user sees why: {error}");
            }
        }
    }
}

/// Without the label nobody knows whose route counts, so the repair starts nothing.
#[tokio::test]
async fn the_repair_does_not_start_a_container_that_names_no_service() {
    for named in [true, false] {
        let (f, io) = left_down("repair", "exited");
        if !named {
            let mut all = io.docker.containers.lock().unwrap();
            all[0].labels.remove(LABEL_SERVICE);
        }
        f.reconcile_once().await;
        assert_eq!(io.docker.starts(), usize::from(named), "named: {named}");
    }
}

/// A tunnel is how a service leaves through its proxy, so the repair starts it.
#[tokio::test]
async fn the_repair_still_starts_a_tunnel_of_a_routed_service() {
    let (f, io) = left_down("repair", "exited");
    {
        let tunnel = &mut io.docker.containers.lock().unwrap()[0];
        let labels = [(LABEL_ROLE, ROLE_TUNNEL), (LABEL_PROXY, "7")];
        let labels = labels.map(|(k, v)| (k.to_owned(), v.to_owned()));
        tunnel.labels.extend(labels);
        tunnel.name = "cashpilot-tunnel-other-p7".into();
    }
    *io.docker.no_direct.lock().unwrap() = Some(NOT_DIRECT[1].into());
    f.reconcile_once().await;
    assert_eq!(io.docker.starts(), 1);
}

/// Someone else can create a network of that name between the look and the creation. Only a
/// network with our label and an ID is filtered and used.
#[tokio::test]
async fn a_network_made_by_another_during_the_creation_is_not_used() {
    for (race, says) in [
        ("answer without our label", ERR_FENCE_CONFLICT),
        ("taken by another", ERR_FENCE_CONFLICT),
        ("answer without an ID", "ID"),
        ("refused", "409 Conflict"),
    ] {
        let (f, io) = fixture("exited");
        io.absent.store(true, SeqCst);
        *io.race.lock().unwrap() = race;
        let error = f.network_for_deploy(false).await.unwrap_err();
        assert!(error.contains(says), "{race}: {error}");
        assert_eq!(*io.trace.lock().unwrap(), ["create"], "{race}");
        assert_eq!(io.docker.starts(), 0, "{race}");
    }
    // Another start of the app made it: it is ours.
    let (f, io) = fixture("exited");
    io.absent.store(true, SeqCst);
    *io.race.lock().unwrap() = "taken by us";
    assert!(f.network_for_deploy(false).await.unwrap().is_some());
    assert_eq!(*io.trace.lock().unwrap(), ["create", "lookup", "apply"]);
}

/// The filter holds one network, by its ID. A container on another network of that name, or
/// one whose network Docker does not say, is not behind it: it is stopped and not started.
#[tokio::test]
async fn only_the_filtered_network_counts_as_behind_the_filter() {
    for id in ["another", ""] {
        for state in ["running", "exited"] {
            let (f, io) = fixture(state);
            io.connect_fails.store(true, SeqCst);
            io.docker.containers.lock().unwrap()[0]
                .network_ids
                .insert(FENCE_NETWORK.into(), id.into());
            f.reconcile_once().await;
            let case = format!("ID {id:?}, {state}");
            assert_eq!(f.snapshot().state, "applied", "{case}");
            assert_eq!(io.docker.starts(), 0, "{case}");
            let node = io.docker.container("cashpilot-node").unwrap();
            assert_eq!(node.state, "exited", "{case}");
            assert!(f.snapshot().error.contains("cashpilot-node"), "{case}");
            assert!(
                !f.gated.guard().await,
                "{case}: not again before the recheck"
            );
        }
    }
}

/// The filter goes only when Docker confirms that it starts no gated copy by itself, also for
/// a copy that the earlier step did not reach.
#[tokio::test]
async fn the_filter_stays_while_docker_may_restart_a_gated_earner() {
    for case in ["refused", "ignored", "list failed", "unreadable"] {
        let (f, io) = fixture("running");
        io.off.store(true, SeqCst);
        io.docker.containers.lock().unwrap()[0].restart_policy = "always".into();
        let listed = "GET /containers/json";
        match case {
            "refused" => io
                .docker
                .fail_call("POST /containers/cashpilot-node/update", "busy"),
            "ignored" => {
                // Docker says the change worked, and the policy is there again.
                let d = io.docker.clone();
                io.docker.before_call(listed, move || {
                    d.containers.lock().unwrap()[0].restart_policy = "always".into();
                    Box::pin(async {})
                });
            }
            "list failed" => {
                // Only the list that the policy step reads fails.
                let d = io.docker.clone();
                io.docker.before_call(listed, move || {
                    let n = d
                        .calls
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|c| *c == listed)
                        .count();
                    if n == 2 {
                        d.fail_call(listed, "daemon busy");
                    } else {
                        d.fail.lock().unwrap().clear();
                    }
                    Box::pin(async {})
                });
            }
            _ => io
                .docker
                .fail_call("GET /containers/node/json", "daemon busy"),
        }
        f.reconcile_once().await;
        let status = f.snapshot();
        let trace = io.trace.lock().unwrap().clone();
        assert!(!trace.contains(&"reduce".into()), "{case}: {trace:?}");
        assert_eq!(status.state, "failed", "{case}");
        assert!(
            status.error.contains("cashpilot-node"),
            "{case}: {}",
            status.error
        );
        // It goes once Docker does what it is told.
        io.docker.fail.lock().unwrap().clear();
        io.docker.before_call(listed, || Box::pin(async {}));
        f.reconcile_once().await;
        assert_eq!(f.snapshot().state, "reduced", "{case}");
    }
}

/// The guard does not start a node that was stopped on purpose, and starts it again by itself
/// once the user wanted it to run, also one whose start was refused before.
#[tokio::test]
async fn a_node_stopped_on_purpose_waits_for_the_user() {
    let (f, _io) = fixture("exited");
    let running = || f.gated.docker.container("cashpilot-node").unwrap().state == "running";
    assert_eq!(f.mark_stopped("cashpilot-node", true), Ok(true));
    assert_eq!(f.mark_stopped("cashpilot-node", true), Ok(false));
    f.reconcile_once().await;
    assert!(!running());
    assert!(!f.gated.guard().await);

    let refused = || f.gated.refused.lock().unwrap().contains("cashpilot-node");
    f.gated
        .refused
        .lock()
        .unwrap()
        .insert("cashpilot-node".to_owned());
    assert_eq!(f.mark_stopped("cashpilot-node", true), Ok(false));
    assert!(refused(), "a stop does not lift it");
    assert_eq!(f.mark_stopped("cashpilot-node", false), Ok(true));
    assert!(!refused());
    f.reconcile_once().await;
    assert!(running());
}

/// The user's start could not be noted, and a stop was noted since: the later try leaves that one
/// alone. Without one it takes the old stop back.
#[cfg(unix)]
#[tokio::test]
async fn a_later_try_takes_back_only_a_stop_that_is_older() {
    use std::os::unix::fs::PermissionsExt;
    for stopped_since in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let may = |mode| {
            let to = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(dir.path(), to).unwrap();
        };
        let (f, _io) = fixture("exited");
        f.gated.stopped.set_file(dir.path().join("stopped"));
        f.mark_stopped("cashpilot-node", true).unwrap();
        may(0o500);
        f.mark_stopped("cashpilot-node", false).unwrap_err();
        may(0o700);
        if stopped_since {
            f.gated.stopped.mark("cashpilot-node", true).unwrap();
        }
        assert_eq!(f.clear_again("cashpilot-node"), Ok(!stopped_since));
        let stopped = f.gated.stopped.read().unwrap();
        assert_eq!(stopped.contains("cashpilot-node"), stopped_since);
    }
}

/// A stop is noted at the same moment as the later try. Whichever comes first, the stop stands.
#[tokio::test]
async fn a_stop_at_the_moment_of_a_later_try_stands() {
    let (f, _io) = fixture("exited");
    let name = "cashpilot-node";
    let both = std::sync::Barrier::new(2);
    std::thread::scope(|threads| {
        let stops = threads.spawn(|| {
            for _ in 0..20_000 {
                both.wait();
                f.gated.stopped.mark(name, true).unwrap();
                both.wait();
            }
        });
        let mut lost = 0;
        for _ in 0..20_000 {
            let to_clear = &f.gated.stopped.to_clear;
            to_clear.lock().unwrap().insert(name.to_owned());
            both.wait();
            f.clear_again(name).unwrap();
            both.wait();
            lost += usize::from(!f.gated.stopped.read().unwrap().contains(name));
        }
        stops.join().unwrap();
        assert_eq!(lost, 0);
    });
}

/// While another process checks the fence, this one changes nothing. It does not answer with what
/// it knew before either: a deploy would go by that.
#[tokio::test(start_paused = true)]
async fn a_check_of_another_process_is_waited_for_and_no_old_answer_given() {
    let (mut f, io) = fixture("exited");
    f.reconcile(CancellationToken::new()).await.unwrap();
    assert_eq!(f.snapshot().state, "applied");
    let dir = tempfile::tempdir().unwrap();
    let new = || Arc::new(FenceLock::new(SlugLocker::in_folder(dir.path())));
    f.fence = new();
    let theirs = new();
    let held = theirs
        .lock(FENCE_WAIT, &CancellationToken::new())
        .await
        .unwrap()
        .unwrap();
    io.trace.lock().unwrap().clear();
    let refused = f.reconcile(CancellationToken::new()).await;
    assert!(
        matches!(refused, Err(FirewallError::Failed(_))),
        "{refused:?}"
    );
    f.enable(CancellationToken::new()).await.unwrap_err();
    f.network_for_deploy(true).await.unwrap_err();
    assert!(io.trace.lock().unwrap().is_empty());
    drop(held);
    f.reconcile(CancellationToken::new()).await.unwrap();
}

/// A deploy has its service and then waits for the fence. So whoever has the fence never waits
/// for a service, or both would wait for ever.
#[tokio::test(start_paused = true)]
async fn a_check_never_waits_for_a_service() {
    for state in ["exited", "running"] {
        let (f, io) = fixture(state);
        let _deploys = f.gated.slugs.try_lock("node").unwrap();
        for (fails, off) in [(false, false), (true, false), (false, true)] {
            io.fail.store(fails, SeqCst);
            io.off.store(off, SeqCst);
            let done = timeout(Duration::from_secs(1), f.reconcile_once()).await;
            done.expect("it waits for the service");
        }
    }
}

/// The line about the fence follows the services between two checks. A check whose list is older
/// than that decides the mode, but does not bring back what is gone since, and no recount changes
/// anything in Docker.
#[tokio::test]
async fn a_recount_shows_what_runs_now_and_an_older_list_does_not_replace_it() {
    let (rec, io) = fixture("running");
    let recount = async || {
        let line = rec.recount(CancellationToken::new()).await.unwrap();
        (line.mode, line.inside)
    };
    let shown = |mode: &str, inside: &[&str]| {
        let inside = inside.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        (mode.to_owned(), inside)
    };
    // Nobody checked yet.
    assert_eq!(recount().await, shown("", &[]));

    let older = rec.earners().await.unwrap();
    io.docker.set_state("node", "exited");
    assert_eq!(recount().await, shown("", &[]));
    rec.show(Some(FENCE_MODE_ON), older);
    let now = rec.snapshot();
    assert_eq!((&*now.mode, now.inside), (FENCE_MODE_ON, None));

    io.docker.set_state("node", "running");
    assert_eq!(recount().await, shown("on", &["node"]));
    io.docker.set_state("node", "exited");
    assert_eq!(recount().await, shown("on", &[]));
    assert_eq!(*io.trace.lock().unwrap(), [""; 0]);
}
