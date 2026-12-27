//! What the connected app needs from the heartbeat loop and from a join or a leave.

use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{
    BoxFuture, DesktopApp, Engines, FakeFirewall, FakeKeychain, JoinRequest, NoopEventSink,
    SaveSettingsOutcome, StartupOptions, UpstreamProvider,
};
use cashpilot_desktop_firewall::file_lock;
use cashpilot_desktop_fleet::mode::{
    UpstreamHealthSnapshot, enrol_pairing, get_mode_state, join_cashpilot, start_as_lead,
    switch_to_lead,
};
use cashpilot_desktop_fleet::{
    DesktopUpstreamManager, FakeUpstreamTransport, HeartbeatPayload, HeartbeatResponse,
    PairingStore, TransportError, UpstreamTransport,
};
use cashpilot_desktop_runtime::config::{
    CONFIG_FILE, CONFIG_LOCK_FILE, Pairing, PairingCredential,
};
use cashpilot_desktop_runtime::keychain::FALLBACK_PAIRING_ALT;
use cashpilot_store_desktop::Store;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const SERVER: &str = "http://192.168.1.10:8080";
const HOUR: Option<Duration> = Some(Duration::from_secs(3600));

struct Joined {
    dir: TempDir,
    keychain: Arc<FakeKeychain>,
    transport: Arc<FakeUpstreamTransport>,
    mgr: Arc<DesktopUpstreamManager>,
    exits_changed: Arc<AtomicUsize>,
}

/// A computer that is joined to [`SERVER`], and its heartbeats.
fn joined() -> Joined {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let key = PairingCredential {
        revision: String::new(),
        worker: "wk".to_owned(),
        enrolment: "enr".to_owned(),
    };
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, key)
        .unwrap();
    let transport = Arc::new(FakeUpstreamTransport::default());
    let exits_changed = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&exits_changed);
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc.clone(), transport.clone())
        .with_exits_changed_fn(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }));
    Joined {
        dir,
        keychain: kc,
        transport,
        mgr: Arc::new(mgr),
        exits_changed,
    }
}

impl Joined {
    /// One heartbeat, answered with this list. Then what is known, and how often the fence was
    /// told until now.
    async fn answered(&self, exits: Option<Value>) -> (Vec<String>, bool, usize) {
        self.transport.set_default(Ok(HeartbeatResponse {
            status: "ok".to_owned(),
            worker_id: 1,
            fleet_exits: exits,
            ..HeartbeatResponse::default()
        }));
        self.mgr.send_once(SERVER, CancellationToken::new()).await;
        let st = self.mgr.snapshot();
        let told = self.exits_changed.load(Ordering::SeqCst);
        (st.fleet_exits, st.fleet_exits_known, told)
    }

    async fn sent(&self, at_least: usize) -> bool {
        let end = Instant::now() + Duration::from_secs(10);
        while self.transport.sent_payloads().len() < at_least {
            if Instant::now() > end {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        true
    }
}

fn set_config(dir: &Path, values: Value) {
    let path = dir.join(CONFIG_FILE);
    let mut cfg = config(dir);
    for (key, value) in values.as_object().unwrap() {
        cfg[key] = value.clone();
    }
    std::fs::write(path, cfg.to_string()).unwrap();
}

fn config(dir: &Path) -> Value {
    let raw = std::fs::read_to_string(dir.join(CONFIG_FILE));
    raw.map_or(json!({}), |raw| serde_json::from_str(&raw).unwrap())
}

/// Go `TestAReplyWithoutFleetExitsKeepsAHeldList`, and that the fence hears of each change once.
#[tokio::test]
async fn the_list_of_the_other_computers_follows_the_answers_of_the_server() {
    let list = |ips: &[&str]| ips.iter().map(|ip| (*ip).to_owned()).collect::<Vec<_>>();
    let on = joined();
    // Null before any list: the server could not read it, so nothing is known.
    let got = on.answered(Some(Value::Null)).await;
    assert_eq!(got, (list(&[]), false, 0));
    // No such field: a server from before the list. There are no others, and that is known.
    assert_eq!(on.answered(None).await, (list(&[]), true, 1));
    let both = list(&["1.1.1.1", "9.9.9.9"]);
    let got = on.answered(Some(json!(["9.9.9.9", "1.1.1.1"]))).await;
    assert_eq!(got, (both.clone(), true, 2));
    // The same ones in another order are no change.
    let got = on.answered(Some(json!(["1.1.1.1", "9.9.9.9"]))).await;
    assert_eq!(got, (both.clone(), true, 2));
    // A list that is held stays, without the field and with null.
    assert_eq!(on.answered(None).await, (both.clone(), true, 2));
    assert_eq!(on.answered(Some(Value::Null)).await, (both, true, 2));
    // The server says that there are none.
    assert_eq!(on.answered(Some(json!([]))).await, (list(&[]), true, 3));
    on.mgr.stop_upstream().await;
    assert!(!on.mgr.snapshot().fleet_exits_known);
}

/// A save ends the loop, also while a heartbeat waits for the settings that the save keeps. The
/// user then does not read that the saved key cannot be read. A key that is gone is still told.
#[tokio::test]
async fn a_heartbeat_that_a_save_ended_tells_nothing_about_the_key() {
    let on = joined();
    let told = || on.mgr.snapshot().health.last_failure.code;
    let path = on.dir.path().join(CONFIG_LOCK_FILE);
    let save = std::fs::File::create(&path).unwrap();
    save.lock().unwrap();
    let ends = CancellationToken::new();
    tokio::join!(on.mgr.send_once(SERVER, ends.clone()), async {
        while file_lock::contested::count(&path) == 0 {
            tokio::task::yield_now().await;
        }
        ends.cancel();
    });
    assert_eq!(told(), "");
    save.unlock().unwrap();
    std::fs::remove_file(on.dir.path().join(FALLBACK_PAIRING_ALT)).unwrap();
    on.mgr.send_once(SERVER, CancellationToken::new()).await;
    assert_eq!(told(), "keychain");
}

/// A save starts the heartbeats again. The list stays for the same pairing, so a server that no
/// longer sends the field cannot lift the blocks of the fence. Another pairing starts without it.
#[tokio::test]
async fn a_save_keeps_the_list_of_the_same_pairing_only() {
    let on = joined();
    let held = vec!["1.1.1.1".to_owned()];
    let save = async |left| {
        let saved = SaveSettingsOutcome {
            pairing_left: left,
            ..SaveSettingsOutcome::default()
        };
        let cancel = CancellationToken::new();
        on.mgr.on_settings_saved(&saved, cancel).await.unwrap();
    };
    let list = || {
        let st = on.mgr.snapshot();
        (st.fleet_exits, st.fleet_exits_known)
    };
    let another_pairing = || {
        let store = PairingStore::new(on.dir.path(), on.keychain.as_ref());
        let now = store.read_pairing().unwrap().unwrap().revision;
        let key = PairingCredential {
            revision: String::new(),
            worker: "wk-2".to_owned(),
            enrolment: "enr-2".to_owned(),
        };
        store.publish_pairing(&now, SERVER, false, key).unwrap();
    };
    on.mgr.start_upstream(HOUR).await;
    assert!(on.sent(1).await);

    on.answered(Some(json!(["1.1.1.1"]))).await;
    // The next answers are without the field.
    on.answered(None).await;
    save(false).await;
    assert_eq!(list(), (held.clone(), true), "right after the save");
    let (exits, known, _) = on.answered(None).await;
    assert_eq!((exits, known), (held.clone(), true), "after an answer");

    another_pairing();
    save(false).await;
    assert!(!list().0.contains(&held[0]), "another pairing");

    // The same when another process made it, and nothing started again here.
    on.answered(Some(json!(["1.1.1.1"]))).await;
    another_pairing();
    let (exits, known, _) = on.answered(None).await;
    assert_eq!((exits, known), (Vec::new(), true));

    on.answered(Some(json!(["1.1.1.1"]))).await;
    save(true).await;
    assert_eq!(list(), (Vec::new(), false), "it left");
}

/// The loop ends with the app, without a call to stop it.
#[tokio::test]
async fn the_loop_ends_with_the_app() {
    let on = joined();
    let app = CancellationToken::new();
    on.mgr.set_parent(app.clone());
    on.mgr.start_upstream(Some(Duration::from_millis(10))).await;
    assert!(on.sent(2).await, "control: the loop sends");
    app.cancel();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let sent = on.transport.sent_payloads().len();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(on.transport.sent_payloads().len(), sent);
}

/// Go restarts the loop after every save, so what was saved counts now, not in an hour.
#[tokio::test]
async fn a_save_starts_the_loop_again() {
    let on = joined();
    on.mgr.start_upstream(HOUR).await;
    assert!(on.sent(1).await);
    // The answer to the first one lists the commands, and no command address follows it.
    let saved = SaveSettingsOutcome::default();
    let cancel = CancellationToken::new();
    let before = on.transport.sent_payloads().len();
    on.mgr
        .on_settings_saved(&saved, cancel.clone())
        .await
        .unwrap();
    assert!(on.sent(before + 1).await, "nothing went out after the save");

    let left = SaveSettingsOutcome {
        pairing_left: true,
        ..SaveSettingsOutcome::default()
    };
    on.mgr.on_settings_saved(&left, cancel).await.unwrap();
    let st = on.mgr.snapshot();
    assert_eq!(
        (st.link_url.as_str(), st.health.status_url.as_str()),
        ("", "")
    );
}

/// Nothing here takes the commands of a server yet, so no heartbeat may say so, not even after
/// the server listed that it sends some.
#[tokio::test]
async fn no_heartbeat_offers_a_command_address() {
    let on = joined();
    for _ in 0..3 {
        let _ = on.mgr.send_turn(SERVER, CancellationToken::new()).await;
    }
    assert!(on.mgr.snapshot().takes_commands, "control: it was listed");
    let sent = on.transport.sent_payloads();
    assert_eq!(
        sent.len(),
        3,
        "without an address there is nothing to send at once"
    );
    for (_, payload) in sent {
        assert_eq!(payload.url, "");
        assert_eq!(payload.system_info.features, Vec::<String>::new());
    }
}

struct Alone {
    dir: TempDir,
    store: Store,
    keychain: FakeKeychain,
    firewall: FakeFirewall,
    transport: FakeUpstreamTransport,
}

fn alone() -> Alone {
    let dir = TempDir::new().unwrap();
    Alone {
        store: Store::open(dir.path().join("data")).unwrap(),
        dir,
        keychain: FakeKeychain::new(true),
        firewall: FakeFirewall::default(),
        transport: FakeUpstreamTransport::default(),
    }
}

fn is_send<F: Future + Send>(f: F) -> F {
    f
}

impl Alone {
    async fn join(&self) -> Result<cashpilot_desktop_app::JoinResult, String> {
        let req = JoinRequest::new(SERVER, "enr");
        // The lock of the store cannot be held while the server answers.
        is_send(join_cashpilot(
            self.dir.path(),
            Some(self.store.connection()),
            &self.keychain,
            &self.transport,
            &req,
            "my-pc",
            "cid",
            "",
            CancellationToken::new(),
        ))
        .await
    }

    async fn leave(&self) -> Result<cashpilot_desktop_fleet::mode::LeaveResult, String> {
        switch_to_lead(
            self.dir.path(),
            &self.keychain,
            &self.firewall,
            "/app/cp",
            "my-pc",
            CancellationToken::new(),
        )
        .await
    }
}

/// The settings note which server got the earnings from before the join. A join clears it, so
/// that the days since then go out too. A leave does not, and neither does a join that failed.
#[tokio::test]
async fn a_join_clears_the_note_about_the_history_and_a_leave_keeps_it() {
    let on = alone();
    let note = |server: &str| json!({ "upstreamHistoryPushedTo": server });
    let noted = || config(on.dir.path())["upstreamHistoryPushedTo"].clone();
    set_config(on.dir.path(), note(SERVER));
    let key = || PairingCredential {
        revision: String::new(),
        worker: "wk".to_owned(),
        enrolment: "enr".to_owned(),
    };
    let store = PairingStore::new(on.dir.path(), &on.keychain);
    store.set_fail_pairing_writes(Some("disk full".to_owned()));
    store.publish_pairing("", SERVER, false, key()).unwrap_err();
    assert_eq!(noted(), SERVER, "a join that failed");
    store.set_fail_pairing_writes(None);
    assert!(on.join().await.unwrap().ok);
    assert_eq!(noted().as_str().unwrap_or_default(), "", "join");
    set_config(on.dir.path(), note(SERVER));
    on.leave().await.unwrap();
    assert_eq!(noted(), SERVER, "leave");
}

/// Go mode.go:256-268. A server address without a revision comes from 1.x, which had no server
/// commands.
#[tokio::test]
async fn a_pairing_of_1x_starts_without_server_commands_unless_the_user_chose() {
    for (saved, chosen, off) in [
        ("", false, false),
        (SERVER, false, true),
        (SERVER, true, false),
    ] {
        let on = alone();
        set_config(
            on.dir.path(),
            json!({ "upstreamUrl": saved, "serverCommandsChosen": chosen }),
        );
        let req = JoinRequest::new(SERVER, "enr");
        let got = enrol_pairing(
            on.dir.path(),
            Vec::new(),
            &on.keychain,
            &on.transport,
            &req,
            &Pairing::default(),
            None,
            "my-pc",
            "cid",
            "",
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(got.ok);
        let now = config(on.dir.path());
        let is = now["serverCommandsOff"].as_bool().unwrap_or_default();
        assert_eq!(is, off, "address {saved:?}, chosen {chosen}");
        let is = now["serverCommandsChosen"].as_bool().unwrap_or_default();
        assert_eq!(is, chosen);
    }
}

/// What the user reads comes from the texts of the app, in their language.
#[tokio::test]
async fn the_answers_are_texts_of_the_app() {
    let on = alone();
    assert_eq!(
        on.leave().await.unwrap_err(),
        say("go.app.mode.alreadyLead", &[])
    );
    assert!(on.join().await.unwrap().ok);
    assert_eq!(
        on.join().await.unwrap_err(),
        say("go.app.mode.alreadyJoined", &[])
    );

    let store = PairingStore::new(on.dir.path(), &on.keychain);
    let now = store.read_pairing().unwrap().unwrap();
    let refused = store.update_pairing(&now.revision, |p| {
        p.suspended = true;
        Ok(())
    });
    refused.unwrap();
    let health = UpstreamHealthSnapshot::default();
    let state = is_send(get_mode_state(
        on.dir.path(),
        on.store.connection(),
        &on.keychain,
        &on.firewall,
        "/app/cp",
        "my-pc",
        &health,
        CancellationToken::new(),
    ));
    let pairing = state.await.unwrap().pairing.unwrap();
    assert_eq!(pairing.last_error, say("go.app.pairing.refused", &[]));

    set_config(on.dir.path(), json!({ "firstRunComplete": true }));
    let again = start_as_lead(
        on.dir.path(),
        &on.keychain,
        &on.firewall,
        "/app/cp",
        "my-pc",
        CancellationToken::new(),
    );
    assert_eq!(
        again.await.unwrap_err(),
        say("go.app.mode.firstRunOver", &[])
    );
}

/// The app ends between the two writes of a join. The hub is off then already, so that computer
/// never answers as a hub and as a member at a time. A pairing of 1.x that is carried over keeps
/// its hub, as in Go (`mode.go:248`).
#[tokio::test]
async fn a_join_turns_the_hub_off_in_the_write_that_names_the_server() {
    for (mode, server, hub_after) in [("lead", "", false), ("follower", SERVER, true)] {
        let dir = TempDir::new().unwrap();
        let before = json!({"mode": mode, "upstreamUrl": server, "fleetServerEnabled": true});
        set_config(dir.path(), before);
        let kc = FakeKeychain::new(true);
        let store = PairingStore::new(dir.path(), &kc);
        let key = || PairingCredential {
            revision: String::new(),
            worker: "wk".to_owned(),
            enrolment: "enr".to_owned(),
        };
        // It fails cleanly: the hub is on again.
        store.set_fail_pairing_writes(Some("disk full".to_owned()));
        store.publish_pairing("", SERVER, false, key()).unwrap_err();
        assert_eq!(config(dir.path())["fleetServerEnabled"], true, "{mode}");
        store.set_fail_pairing_writes(None);
        store.set_stop_after_marker(true);
        store.publish_pairing("", SERVER, false, key()).unwrap_err();
        let now = config(dir.path());
        assert_eq!(now["mode"], "follower");
        assert_eq!(now["fleetServerEnabled"], hub_after, "{mode}");
    }
}

/// The app ends between the two writes of a join, and the key of that join is lost. The next
/// start takes the join back, and the hub is as it was, also when a second join came in between.
#[test]
fn a_join_that_is_taken_back_leaves_the_hub_as_it_was() {
    for (hub_before, joins) in [(true, 1), (true, 2), (false, 1), (false, 2)] {
        let case = format!("hub {hub_before}, {joins} joins");
        let dir = TempDir::new().unwrap();
        let kc = Arc::new(FakeKeychain::new(true));
        let start = || {
            let engines = Engines {
                keychain: kc.clone(),
                ..Engines::product()
            };
            let app = DesktopApp::new(engines, Arc::new(NoopEventSink));
            app.startup(StartupOptions::new(dir.path())).unwrap();
            app
        };
        start().shutdown().unwrap();
        set_config(
            dir.path(),
            json!({"mode": "lead", "firstRunComplete": true, "fleetServerEnabled": hub_before}),
        );
        let store = PairingStore::new(dir.path(), kc.as_ref());
        store.set_stop_after_marker(true);
        for _ in 0..joins {
            let key = PairingCredential {
                revision: String::new(),
                worker: "wk".to_owned(),
                enrolment: "enr".to_owned(),
            };
            store.publish_pairing("", SERVER, false, key).unwrap_err();
        }
        let now = config(dir.path());
        assert_eq!(now["fleetServerEnabled"], false, "{case}");
        assert_eq!(now.get("fleetServerOffBy").is_some(), hub_before, "{case}");
        std::fs::remove_file(dir.path().join(FALLBACK_PAIRING_ALT)).unwrap();

        let app = start();
        let now = config(dir.path());
        assert_eq!(now["mode"], "lead", "{case}");
        assert_eq!(now["fleetServerEnabled"], hub_before, "{case}");
        assert_eq!(now.get("fleetServerOffBy"), None, "{case}");
        app.shutdown().unwrap();
    }
}

/// Fails with a fault at the first heartbeat, and answers after it.
#[derive(Default)]
struct Faulty(FakeUpstreamTransport, AtomicUsize);

impl UpstreamTransport for Faulty {
    fn send_heartbeat<'a>(
        &'a self,
        server: &'a str,
        token: &'a str,
        payload: &'a HeartbeatPayload,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        let first = self.1.fetch_add(1, Ordering::SeqCst) == 0;
        assert!(!first, "a fault of the test");
        self.0.send_heartbeat(server, token, payload, cancel)
    }
}

/// A fault ends the loop. The next look at the settings starts it again, and leaves one that
/// runs alone.
#[tokio::test]
async fn a_loop_that_a_fault_ended_starts_again() {
    let dir = TempDir::new().unwrap();
    let kc = Arc::new(FakeKeychain::new(true));
    let key = PairingCredential {
        revision: String::new(),
        worker: "wk".to_owned(),
        enrolment: "enr".to_owned(),
    };
    PairingStore::new(dir.path(), kc.as_ref())
        .publish_pairing("", SERVER, false, key)
        .unwrap();
    let transport = Arc::new(Faulty::default());
    let mgr = DesktopUpstreamManager::new(dir.path(), "my-pc", kc, transport.clone());
    let mgr = Arc::new(mgr);
    mgr.start_upstream(HOUR).await;
    let end = Instant::now() + Duration::from_secs(20);
    while !mgr.sync_config_once(HOUR).await {
        assert!(Instant::now() < end, "it stays ended");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    while transport.0.sent_payloads().is_empty() {
        assert!(Instant::now() < end, "it sends nothing");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!mgr.sync_config_once(HOUR).await, "it runs already");
}

/// Each heartbeat is work of the app: once the app closes, none begins.
#[tokio::test]
async fn an_app_that_closes_sends_no_heartbeat() {
    let dir = TempDir::new().unwrap();
    let engines = Engines {
        keychain: Arc::new(FakeKeychain::default()),
        ..Engines::product()
    };
    let app = DesktopApp::new(engines, Arc::new(NoopEventSink));
    app.startup(StartupOptions::new(dir.path())).unwrap();
    let mut on = joined();
    let mgr = Arc::into_inner(on.mgr).unwrap();
    on.mgr = Arc::new(mgr.with_running(app.running().clone()));
    on.mgr.send_once(SERVER, CancellationToken::new()).await;
    assert_eq!(on.transport.sent_payloads().len(), 1);
    app.shutdown().unwrap();
    on.mgr.send_once(SERVER, CancellationToken::new()).await;
    assert_eq!(on.transport.sent_payloads().len(), 1);
}
