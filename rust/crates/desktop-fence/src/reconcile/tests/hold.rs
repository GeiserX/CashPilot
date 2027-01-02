//! The fence should be on and could not be applied: no earner runs without proven rules.

use super::*;

const HONEY: &str = "cashpilot-honeygain";
const TUNNEL: &str = "cashpilot-pawns-tunnel";
const HOST: &str = "cashpilot-storj";
const APPLIED: &str = r#"{"ok":true,"backend":"nft","error":"","changed":false,"present":true}"#;

fn earner_of(slug: &str, name: &str, network: &str) -> Container {
    Container {
        id: slug.into(),
        name: name.into(),
        labels: [
            (LABEL_MANAGED.into(), "true".into()),
            (LABEL_RUNTIME.into(), DESKTOP_RUNTIME.into()),
            (LABEL_SERVICE.into(), slug.into()),
        ]
        .into(),
        state: "running".into(),
        started_at: "first run".into(),
        restart_policy: "unless-stopped".into(),
        network_mode: network.into(),
        networks: vec![network.into()],
        ..Default::default()
    }
}

/// The node, which is down, an ordinary earner, a tunnel and a container on the host's network.
fn earners() -> (Reconciler<FakeDocker>, Arc<Io>) {
    let (f, io) = fixture("exited");
    f.mark_stopped("cashpilot-node", true).unwrap();
    io.docker.add(earner_of("honeygain", HONEY, FENCE_NETWORK));
    let mut tunnel = earner_of("pawns", TUNNEL, FENCE_NETWORK);
    tunnel.labels.insert(LABEL_ROLE.into(), ROLE_TUNNEL.into());
    io.docker.add(tunnel);
    io.docker.add(earner_of("storj", HOST, "host"));
    (f, io)
}

fn state(io: &Io, name: &str) -> String {
    io.docker.container(name).unwrap().state
}

/// Every container that runs begins a new run.
fn new_runs(io: &Io) {
    for c in io.docker.containers.lock().unwrap().iter_mut() {
        if c.restart_policy == "unless-stopped" && c.state == "running" {
            c.started_at = "second run".into();
        }
    }
}

fn answers(io: &Io, answer: Result<&str, HelperError>) {
    *io.answer.lock().unwrap() = Some(answer.map(str::to_owned));
}

fn no_download() -> Result<&'static str, HelperError> {
    let why = "pull: no such host".into();
    Err(HelperError { ran: false, why })
}

fn held(f: &Reconciler<FakeDocker>) -> Vec<String> {
    f.gated.held.read().unwrap().into_iter().collect()
}

#[tokio::test]
async fn no_helper_stops_the_earner_until_the_rules_hold() {
    let (f, io) = earners();
    answers(&io, Ok(APPLIED));
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "applied");

    new_runs(&io);
    answers(&io, no_download());
    f.reconcile_once().await;
    assert_eq!(state(&io, HONEY), "exited");
    // A tunnel has its own rules, and the other one is not on this network.
    assert_eq!(state(&io, TUNNEL), "running");
    assert_eq!(state(&io, HOST), "running");
    assert_eq!(held(&f), [HONEY]);
    let s = f.snapshot();
    assert_eq!(s.state, "failed");
    assert!(s.error.contains("no such host"), "{}", s.error);
    let told = ts("go.runtime.fence.held", &[("names", HONEY)]);
    assert!(s.error.ends_with(&told), "{}", s.error);

    // The next try fails too. It stays down, and the user still reads why.
    f.reconcile_once().await;
    assert_eq!(state(&io, HONEY), "exited");
    assert!(f.snapshot().error.ends_with(&told));
    assert_eq!(io.docker.starts(), 0);

    answers(&io, Ok(APPLIED));
    f.reconcile_once().await;
    assert_eq!(state(&io, HONEY), "running");
    assert_eq!(io.docker.starts(), 1);
    let s = f.snapshot();
    assert_eq!((&*s.state, &*s.error), ("applied", ""));
    assert!(held(&f).is_empty());
}

/// The first check of the app, or one that was pulled by a digest that the registry does not have.
#[tokio::test]
async fn rules_that_were_never_applied_here_are_not_proven() {
    let (f, io) = earners();
    let why = "manifest unknown".into();
    answers(&io, Err(HelperError { ran: false, why }));
    f.reconcile_once().await;
    assert_eq!(state(&io, HONEY), "exited");
    assert!(f.snapshot().error.contains("manifest unknown"));
}

#[tokio::test]
async fn proven_rules_keep_the_earner_running_without_a_download() {
    let (f, io) = earners();
    answers(&io, Ok(APPLIED));
    f.reconcile_once().await;
    answers(&io, no_download());
    for _ in 0..3 {
        f.reconcile_once().await;
        assert_eq!(f.snapshot().state, "failed");
        assert_eq!(state(&io, HONEY), "running");
        assert!(held(&f).is_empty());
        assert!(!f.wants_hold().await);
    }
    // A new run shows nothing. The tunnel still has its old one.
    let begin = |run: &str, name: &str| {
        let mut all = io.docker.containers.lock().unwrap();
        let c = all.iter_mut().find(|c| c.name == name).unwrap();
        c.started_at = run.into();
    };
    begin("second run", HONEY);
    f.reconcile_once().await;
    assert_eq!(state(&io, HONEY), "running");
    for name in [TUNNEL, HOST] {
        begin("second run", name);
    }
    f.reconcile_once().await;
    assert_eq!(state(&io, HONEY), "exited");
}

/// The rules are proven for one network, and the earner is on another one of the same name.
#[tokio::test]
async fn rules_of_another_network_prove_nothing() {
    let (f, io) = earners();
    answers(&io, Ok(APPLIED));
    f.reconcile_once().await;
    for c in io.docker.containers.lock().unwrap().iter_mut() {
        c.network_ids.insert(FENCE_NETWORK.into(), "another".into());
    }
    answers(&io, no_download());
    f.reconcile_once().await;
    assert_eq!(state(&io, HONEY), "exited");
}

/// The helper ran and nobody knows what it left: it died halfway, printed no result, or wrote a
/// part. Only when it says itself that it changed nothing, the older proof still counts.
#[tokio::test]
async fn a_helper_that_ran_and_failed_proves_nothing() {
    let died = HelperError {
        ran: true,
        why: "exited with status 137".into(),
    };
    let wrote = r#"{"ok":false,"backend":"legacy","error":"x","changed":true,"present":true}"#;
    let gone = r#"{"ok":false,"backend":"nft","error":"x","changed":false,"present":false}"#;
    let kept = r#"{"ok":false,"backend":"nft","error":"x","changed":false,"present":true}"#;
    for (answer, want) in [
        (Err(died), "exited"),
        (Ok(""), "exited"),
        (Ok("Killed"), "exited"),
        (Ok(wrote), "exited"),
        (Ok(gone), "exited"),
        (Ok(kept), "running"),
    ] {
        let (f, io) = earners();
        answers(&io, Ok(APPLIED));
        f.reconcile_once().await;
        answers(&io, answer.clone());
        f.reconcile_once().await;
        assert_eq!(f.snapshot().state, "failed", "{answer:?}");
        assert_eq!(state(&io, HONEY), want, "{answer:?}");
        // A download that fails after it does not bring the proof back.
        answers(&io, no_download());
        f.reconcile_once().await;
        assert_eq!(state(&io, HONEY), want, "{answer:?}");
    }
}

/// Only what the app stopped for the fence comes back.
#[tokio::test]
async fn an_earner_that_the_user_stopped_stays_down() {
    let (f, io) = earners();
    let mut other = earner_of("repocket", "cashpilot-repocket", FENCE_NETWORK);
    other.state = "exited".into();
    io.docker.add(other);
    answers(&io, no_download());
    f.reconcile_once().await;
    assert_eq!(held(&f), [HONEY]);
    f.mark_stopped(HONEY, true).unwrap();
    answers(&io, Ok(APPLIED));
    f.reconcile_once().await;
    assert_eq!(io.docker.starts(), 0);
    assert_eq!(state(&io, HONEY), "exited");
    assert!(held(&f).is_empty());
    // The user starts and stops it later. The old note does not count any more.
    f.mark_stopped(HONEY, false).unwrap();
    f.reconcile_once().await;
    assert_eq!(io.docker.starts(), 0);
}

/// The app closed in between: the note is in a file.
#[tokio::test]
async fn the_next_start_of_the_app_brings_the_earner_back() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("fence_held");
    let (f, io) = earners();
    f.gated.held.set_file(file.clone());
    answers(&io, no_download());
    f.reconcile_once().await;
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        format!("{HONEY}\n")
    );

    let gated = GatedStarts::new(io.docker.clone(), SlugLocker::new(), |s| s == "node");
    gated.stopped.mark("cashpilot-node", true).unwrap();
    gated.held.set_file(file.clone());
    let fence = Arc::new(FenceLock::new(gated.slugs.clone()));
    let next = Reconciler::new(gated, io.clone(), fence);
    answers(&io, Ok(APPLIED));
    next.reconcile_once().await;
    assert_eq!(state(&io, HONEY), "running");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "");
}

/// Without a fence the user wants the earner to run as it is.
#[tokio::test]
async fn isolation_off_brings_the_earner_back() {
    let (f, io) = earners();
    answers(&io, no_download());
    f.reconcile_once().await;
    assert_eq!(state(&io, HONEY), "exited");
    io.off.store(true, SeqCst);
    // The rules could not be taken away, so it is as before.
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "failed");
    assert_eq!(state(&io, HONEY), "exited");
    answers(&io, Ok(APPLIED));
    f.reconcile_once().await;
    assert_eq!(f.snapshot().state, "reduced");
    assert_eq!(state(&io, HONEY), "running");
}

/// What starts after the failed check does not run on until the next one.
#[tokio::test]
async fn the_guard_stops_what_was_started_since() {
    let (f, io) = earners();
    answers(&io, no_download());
    let guard = async || f.guard_fence_gated(CancellationToken::new()).await.unwrap();
    guard().await;
    assert_eq!(state(&io, HONEY), "running", "nobody tried the fence yet");
    f.reconcile_once().await;
    let calls = io.trace.lock().unwrap().len();
    guard().await;
    assert_eq!(io.trace.lock().unwrap().len(), calls, "nothing runs");
    io.docker.set_state("honeygain", "running");
    guard().await;
    assert_eq!(state(&io, HONEY), "exited");
    assert_eq!(held(&f), [HONEY]);
}

/// It cannot be stopped, or a deploy has it now. The user reads that it runs on, and the guard
/// comes back to it.
#[tokio::test]
async fn an_earner_that_was_not_stopped_is_named() {
    let (f, io) = earners();
    answers(&io, no_download());
    let hold = f.gated.slugs.try_lock("honeygain").unwrap();
    f.reconcile_once().await;
    assert_eq!(state(&io, HONEY), "running");
    let error = f.snapshot().error;
    assert!(error.contains("without the LAN fence"), "{error}");
    assert!(error.contains(HONEY), "{error}");
    assert!(held(&f).is_empty());
    drop(hold);
    assert!(f.wants_hold().await);
}

/// A start that Docker refuses is told, and tried again.
#[tokio::test]
async fn an_earner_that_does_not_come_back_is_named() {
    let (f, io) = earners();
    answers(&io, no_download());
    f.reconcile_once().await;
    answers(&io, Ok(APPLIED));
    let start = format!("POST /containers/{HONEY}/start");
    io.docker.fail_call(&start, "port taken");
    f.reconcile_once().await;
    let s = f.snapshot();
    assert_eq!(s.state, "applied");
    assert!(s.error.contains("port taken"), "{}", s.error);
    assert_eq!(held(&f), [HONEY]);
    io.docker.fail.lock().unwrap().clear();
    f.reconcile_once().await;
    assert_eq!(state(&io, HONEY), "running");
}
