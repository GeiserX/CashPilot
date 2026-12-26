//! Copying a saved key, emptying the clipboard after it, and the links the window opens.
//! The keys here are made at run time, never written as a literal.

use cashpilot_desktop_app::{
    AppEvent, CLEAR_AFTER, ClipboardFailed, Copied, DesktopApp, Engines, FakeCatalogProvider,
    FakeContainerRuntime, FakeFirewall, FakeKeychain, FakeLanFence, FakePairingEnroller,
    FakeSchedulerProvider, FakeServiceRegistrar, FakeUpstreamProvider, KEY_MASK, Keychain,
    KeychainError, LastCopy, NotCopied, RecordingEventSink, SecretClipboard, SecretCopier,
    SecretName, SettingsState, StartupOptions, address_without_login, check_link, fleet_snippets,
    server_link, shown_address,
};
use cashpilot_desktop_runtime::client_id::ClientIdentity;
use cashpilot_desktop_runtime::config::{
    DesktopConfig, PAIRING_FILE, Pairing, PairingCredential, load_config, save_config,
};
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_FLEET_KEY, ACCOUNT_PAIRING, FALLBACK_FLEET_KEY, KEYRING_SERVICE, Secret,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use tempfile::TempDir;

struct Desk {
    app: Arc<DesktopApp>,
    events: Arc<RecordingEventSink>,
    keychain: Arc<FakeKeychain>,
    dir: TempDir,
}

fn desk_with(prepare: impl FnOnce(&std::path::Path, &FakeKeychain)) -> Desk {
    desk_on(FakeKeychain::default(), prepare)
}

fn desk_on(keychain: FakeKeychain, prepare: impl FnOnce(&std::path::Path, &FakeKeychain)) -> Desk {
    let dir = TempDir::new().unwrap();
    let keychain = Arc::new(keychain);
    prepare(dir.path(), &keychain);
    let events = Arc::new(RecordingEventSink::new());
    let engines = Engines {
        runtime: Arc::new(FakeContainerRuntime::default()),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain: keychain.clone(),
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    };
    let app = Arc::new(DesktopApp::new(engines, events.clone()));
    app.startup(StartupOptions::new(dir.path())).unwrap();
    Desk {
        app,
        events,
        keychain,
        dir,
    }
}

fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn row(state: &SettingsState, key: &str) -> (String, Option<bool>) {
    let row = state.environment.iter().find(|r| r.key == key).unwrap();
    (row.value.clone(), row.saved)
}

/// A clipboard that another program can write to.
#[derive(Default)]
struct Clip {
    content: Mutex<Option<String>>,
    ours: AtomicBool,
    behind: AtomicBool,
    refuses: AtomicBool,
    unmarked: AtomicBool,
    stuck: AtomicU32,
    last: Mutex<LastCopy<()>>,
    /// The threads that emptied it or tried to.
    emptied_on: Mutex<Vec<std::thread::ThreadId>>,
    /// Runs once, before a call that empties looks at the clipboard: other work goes first.
    before_empty: Hook,
    /// Runs once, after the key was read and before the clipboard looks at the window again.
    before_write: Hook,
    /// Runs once, after a copy was written and before the clipboard is free again.
    after_write: Hook,
    /// Runs once, after the clipboard refused to be emptied for the last time.
    after_refusal: Hook,
}

type Hook = Mutex<Option<Box<dyn FnOnce() + Send>>>;

fn set(hook: &Hook, run: impl FnOnce() + Send + 'static) {
    *hook.lock().unwrap() = Some(Box::new(run));
}

fn run(hook: &Hook) {
    let once = hook.lock().unwrap().take();
    if let Some(once) = once {
        once();
    }
}

impl Clip {
    fn content(&self) -> Option<String> {
        self.content.lock().unwrap().clone()
    }
    fn another_program_copies(&self, text: &str) {
        *self.content.lock().unwrap() = Some(text.to_owned());
        self.ours.store(false, Ordering::SeqCst);
    }
}

impl SecretClipboard for Clip {
    fn window_in_front(&self) -> bool {
        !self.behind.load(Ordering::SeqCst)
    }
    fn put(&self, text: &str) -> Result<(Copied, u64), NotCopied> {
        run(&self.before_write);
        if !self.window_in_front() {
            return Err(NotCopied::NotInFront);
        }
        if self.refuses.load(Ordering::SeqCst) {
            return Err(NotCopied::Failed);
        }
        self.last.lock().unwrap().put(|| {
            *self.content.lock().unwrap() = Some(text.to_owned());
            self.ours.store(true, Ordering::SeqCst);
            run(&self.after_write);
            let copied = if self.unmarked.load(Ordering::SeqCst) {
                Copied::CopiedNotMarked
            } else {
                Copied::Copied
            };
            Ok((copied, ()))
        })
    }
    fn empty(&self, copy: Option<u64>) -> Result<(), ClipboardFailed> {
        let thread = std::thread::current().id();
        self.emptied_on.lock().unwrap().push(thread);
        run(&self.before_empty);
        let emptied = self.last.lock().unwrap().empty(copy, |()| {
            if self.stuck.load(Ordering::SeqCst) > 0 {
                self.stuck.fetch_sub(1, Ordering::SeqCst);
                return Err(ClipboardFailed);
            }
            if self.ours.swap(false, Ordering::SeqCst) {
                *self.content.lock().unwrap() = None;
            }
            Ok(())
        });
        if emptied.is_err() && self.stuck.load(Ordering::SeqCst) == 0 {
            run(&self.after_refusal);
        }
        emptied
    }
    fn last_copy(&self) -> u64 {
        self.last.lock().unwrap().number()
    }
}

fn copier(desk: &Desk) -> (Arc<SecretCopier>, Arc<Clip>) {
    let clip = Arc::new(Clip::default());
    let copier = SecretCopier::new(desk.app.clone(), clip.clone());
    (Arc::new(copier), clip)
}

fn fleet_key(desk: &Desk) -> String {
    let key = desk
        .keychain
        .get(KEYRING_SERVICE, ACCOUNT_FLEET_KEY)
        .unwrap();
    key.expose().to_owned()
}

#[test]
fn each_name_copies_its_own_text() {
    let desk = desk_with(|_, _| {});
    let (copier, clip) = copier(&desk);
    let key = fleet_key(&desk);
    assert!(key.len() > 20);
    let ui_url = row(&desk.app.get_settings_state().unwrap(), "fleetUiUrl").0;
    let (worker, mobile) = fleet_snippets(&ui_url, &key, "cashpilot");
    for (name, text) in [
        ("fleet-key", key.clone()),
        ("fleet-worker-snippet", worker.clone()),
        ("fleet-mobile-snippet", mobile),
    ] {
        let wanted: SecretName = serde_json::from_value(name.into()).unwrap();
        assert_eq!(copier.copy(wanted).unwrap().0, Copied::Copied);
        assert_eq!(clip.content().unwrap(), text, "{name}");
    }
    assert!(worker.contains(&format!("CASHPILOT_API_KEY={key}\n")));
    // The window's lines are the same ones with the mask in place of the key.
    assert_eq!(
        fleet_snippets(&ui_url, KEY_MASK, "cashpilot").0,
        worker.replace(&key, KEY_MASK)
    );
    for name in ["pairing-key", "FleetKey", "fleet_key", "", "../fleet-key"] {
        assert!(
            serde_json::from_value::<SecretName>(name.into()).is_err(),
            "{name}"
        );
    }
    assert_eq!(serde_json::to_value(Copied::Copied).unwrap(), "copied");
    assert_eq!(
        serde_json::to_value(Copied::CopiedNotMarked).unwrap(),
        "copied-not-marked"
    );
}

#[test]
fn a_copy_that_did_not_happen_says_why() {
    let desk = desk_with(|_, _| {});
    let (copier, clip) = copier(&desk);
    clip.behind.store(true, Ordering::SeqCst);
    let behind = copier.copy(SecretName::FleetKey).unwrap_err();
    assert!(behind.contains("not in front"), "{behind}");
    assert_eq!(clip.content(), None);
    clip.behind.store(false, Ordering::SeqCst);
    // The user goes to another program while the key is read: the same answer.
    let late = Arc::clone(&clip);
    set(&clip.before_write, move || {
        late.behind.store(true, Ordering::SeqCst)
    });
    assert_eq!(copier.copy(SecretName::FleetKey).unwrap_err(), behind);
    assert_eq!((clip.content(), clip.last_copy()), (None, 0));
    clip.behind.store(false, Ordering::SeqCst);
    clip.refuses.store(true, Ordering::SeqCst);
    let refused = copier.copy(SecretName::FleetKey).unwrap_err();
    assert!(refused.contains("did not take"), "{refused}");
    // No mark: copied, and the answer says it.
    clip.refuses.store(false, Ordering::SeqCst);
    clip.unmarked.store(true, Ordering::SeqCst);
    assert_eq!(
        copier.copy(SecretName::FleetKey).unwrap().0,
        Copied::CopiedNotMarked
    );

    // Startup could make no key: nothing is copied, and Settings does not say "not saved".
    let locked = desk_with(|dir, _| std::fs::create_dir(dir.join(FALLBACK_FLEET_KEY)).unwrap());
    let (copier, clip) = self::copier(&locked);
    assert_eq!(
        row(&locked.app.get_settings_state().unwrap(), "fleetApiKey"),
        (String::new(), None)
    );
    let none = copier.copy(SecretName::FleetWorkerSnippet).unwrap_err();
    assert!(none.contains("could not be read"), "{none}");
    assert_eq!(clip.content(), None);
}

#[tokio::test(start_paused = true)]
async fn the_clipboard_is_emptied_two_minutes_after_the_last_copy() {
    assert_eq!(
        CLEAR_AFTER,
        Duration::from_secs(120),
        "the texts say 2 minutes"
    );
    let desk = desk_with(|_, _| {});
    let (copier, clip) = copier(&desk);
    let start = |number: u64| {
        let copier = copier.clone();
        tokio::spawn(async move { copier.empty_later(number).await })
    };
    let wait = |secs: u64| tokio::time::sleep(Duration::from_secs(secs));

    let first = start(copier.copy(SecretName::FleetKey).unwrap().1);
    wait(119).await;
    assert!(clip.content().is_some(), "emptied too early");
    // A second copy gets its own two minutes.
    let second = start(copier.copy(SecretName::FleetKey).unwrap().1);
    first.await.unwrap();
    assert!(
        clip.content().is_some(),
        "the first copy emptied the second"
    );
    wait(117).await;
    assert!(clip.content().is_some());
    second.await.unwrap();
    assert_eq!(clip.content(), None);

    // What another program copied stays, after two minutes and at exit.
    let third = start(copier.copy(SecretName::FleetKey).unwrap().1);
    clip.another_program_copies("shopping list");
    third.await.unwrap();
    copier.empty_now();
    assert_eq!(clip.content().as_deref(), Some("shopping list"));

    // At exit the key goes at once.
    copier.copy(SecretName::FleetKey).unwrap();
    copier.empty_now();
    assert_eq!(clip.content(), None);
    assert!(
        desk.events.events().is_empty(),
        "{:?}",
        desk.events.events()
    );
}

/// The timer of copy A is over and its work waits for the clipboard. Copy B is finished
/// first. A must then leave B alone.
#[test]
fn an_old_timer_leaves_a_copy_that_was_finished_while_it_waited() {
    let desk = desk_with(|_, _| {});
    let (copier, clip) = copier(&desk);
    let (waits, a_waits) = mpsc::channel();
    let (finished, b_is_finished) = mpsc::channel();
    let first = copier.copy(SecretName::FleetKey).unwrap().1;
    set(&clip.before_empty, move || {
        waits.send(()).unwrap();
        b_is_finished.recv().unwrap();
    });
    let timer = std::thread::spawn({
        let copier = copier.clone();
        move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap()
                .block_on(copier.empty_later(first))
        }
    });
    a_waits.recv().unwrap();
    let (_, second) = copier.copy(SecretName::FleetWorkerSnippet).unwrap();
    finished.send(()).unwrap();
    timer.join().unwrap();
    assert_eq!(second, first + 1);
    let left = clip
        .content()
        .expect("the old timer emptied the newer copy");
    assert!(left.contains("CASHPILOT_WORKER_NAME"));
}

/// The program ends in the moment between the write and the answer to the copy.
#[test]
fn an_exit_during_a_copy_empties_that_copy() {
    let desk = desk_with(|_, _| {});
    let (copier, clip) = copier(&desk);
    let (started, exit) = mpsc::channel();
    let ending = copier.clone();
    set(&clip.after_write, move || {
        let thread = std::thread::spawn(move || ending.empty_now());
        started.send(thread).unwrap();
    });
    copier.copy(SecretName::FleetKey).unwrap();
    exit.recv().unwrap().join().unwrap();
    assert_eq!(clip.content(), None);
}

#[tokio::test(start_paused = true)]
async fn an_exit_leaves_the_clipboard_alone_after_it_was_emptied() {
    let desk = desk_with(|_, _| {});
    let (copier, clip) = copier(&desk);
    let copy = copier.copy(SecretName::FleetKey).unwrap().1;
    copier.empty_later(copy).await;
    assert_eq!(clip.content(), None);
    // Another program holds the clipboard now. A try would fail, and use this one up.
    clip.stuck.store(1, Ordering::SeqCst);
    copier.empty_now();
    assert_eq!(clip.stuck.load(Ordering::SeqCst), 1);
    // A new copy is emptied at the exit again.
    clip.stuck.store(0, Ordering::SeqCst);
    copier.copy(SecretName::FleetKey).unwrap();
    copier.empty_now();
    assert_eq!(clip.content(), None);
}

#[tokio::test(start_paused = true)]
async fn a_clipboard_that_cannot_be_emptied_is_reported() {
    let desk = desk_with(|_, _| {});
    let (copier, clip) = copier(&desk);
    // Busy for a moment: tried again, nothing to report.
    clip.stuck.store(2, Ordering::SeqCst);
    copier
        .empty_later(copier.copy(SecretName::FleetKey).unwrap().1)
        .await;
    assert_eq!(clip.content(), None);
    assert!(desk.events.events().is_empty());
    // The clipboard can make its caller wait, so no try ran on this async thread.
    let threads = clip.emptied_on.lock().unwrap().clone();
    assert_eq!(threads.len(), 3);
    assert!(!threads.contains(&std::thread::current().id()));
    // A copy that comes after the last try has its own time: no warning about the old one.
    clip.stuck.store(5, Ordering::SeqCst);
    let newer = copier.clone();
    set(&clip.after_refusal, move || {
        newer.copy(SecretName::FleetKey).unwrap();
    });
    copier
        .empty_later(copier.copy(SecretName::FleetKey).unwrap().1)
        .await;
    assert_eq!(clip.last_copy(), 3, "the newer copy was made");
    assert!(desk.events.events().is_empty());
    clip.stuck.store(100, Ordering::SeqCst);
    let number = copier.copy(SecretName::FleetKey).unwrap().1;
    let start = tokio::time::Instant::now();
    copier.empty_later(number).await;
    // Five tries, one second apart, and the warning comes with the last one.
    assert_eq!(start.elapsed().as_secs(), CLEAR_AFTER.as_secs() + 4);
    let events = desk.events.events();
    assert!(
        matches!(events.as_slice(), [AppEvent::Error { scope, error }]
            if scope == "clipboard" && error.contains("may still be there")
                && !error.contains(&fleet_key(&desk))),
        "{events:?}"
    );
}

const OLD_ADDRESS: &str = "https://attic:example@hub.example.test:8443/base";
const SHOWN_ADDRESS: &str = "https://hub.example.test:8443/base";

/// A follower whose stored address has a user name and password from an older version. The
/// folder has an identity, so this version opens it.
fn old_follower(dir: &std::path::Path, keychain: &FakeKeychain) {
    ClientIdentity::load_or_init(dir, None).unwrap();
    let revision = "rev-old".to_owned();
    let pairing = Pairing {
        revision: revision.clone(),
        server_url: OLD_ADDRESS.to_owned(),
        ..Pairing::default()
    };
    std::fs::write(
        dir.join(PAIRING_FILE),
        serde_json::to_vec(&pairing).unwrap(),
    )
    .unwrap();
    let config = DesktopConfig {
        mode: "follower".to_owned(),
        upstream_url: OLD_ADDRESS.to_owned(),
        pairing_revision: revision.clone(),
        first_run_complete: true,
        ..DesktopConfig::default()
    };
    save_config(dir, &config).unwrap();
    let credential = PairingCredential {
        worker: format!("wk-{revision}"),
        enrolment: format!("en-{revision}"),
        revision,
    };
    let stored = Secret::new(serde_json::to_string(&credential).unwrap());
    keychain
        .set(KEYRING_SERVICE, ACCOUNT_PAIRING, &stored)
        .unwrap();
}

fn stored_address(desk: &Desk) -> (String, String) {
    let pairing = std::fs::read_to_string(desk.dir.path().join(PAIRING_FILE)).unwrap();
    (
        load_config(desk.dir.path()).unwrap().0.upstream_url,
        serde_json::from_str::<Pairing>(&pairing)
            .unwrap()
            .server_url,
    )
}

#[tokio::test]
async fn an_old_address_is_shown_without_its_password_and_stays_stored() {
    let desk = desk_with(old_follower);
    let state = desk.app.get_settings_state().unwrap();
    assert_eq!(row(&state, "upstreamUrl"), (SHOWN_ADDRESS.to_owned(), None));
    assert_eq!(state.config.upstream_url, SHOWN_ADDRESS);
    assert_eq!(row(&state, "upstreamKey"), (String::new(), Some(true)));
    let all = serde_json::to_string(&desk.app.get_app_state().await.unwrap()).unwrap();
    assert!(all.contains("hub.example.test") && !all.contains("attic:"));

    // Another setting is saved, also with the shown address beside it: the stored one stays.
    let old = (OLD_ADDRESS.to_owned(), OLD_ADDRESS.to_owned());
    for changed in [
        values(&[("hostnamePrefix", "one")]),
        values(&[("hostnamePrefix", "two"), ("upstreamUrl", SHOWN_ADDRESS)]),
    ] {
        desk.app.save_settings(&changed).await.unwrap();
        assert_eq!(stored_address(&desk), old, "{changed:?}");
    }
    assert_eq!(
        desk.app
            .get_settings_state()
            .unwrap()
            .config
            .hostname_prefix,
        "two"
    );

    // A new address with a password is refused, and the error does not repeat it.
    let refused = desk
        .app
        .save_settings(&values(&[(
            "upstreamUrl",
            "https://me:typed-word@new.example.test",
        )]))
        .await
        .unwrap_err();
    assert!(refused.contains("user name or password"), "{refused}");
    assert!(!refused.contains("typed-word"), "{refused}");
    assert_eq!(stored_address(&desk), old);

    // The user changes the row: the new address replaces the stored one with all its parts.
    let new = "https://new.example.test";
    desk.app
        .save_settings(&values(&[("upstreamUrl", new)]))
        .await
        .unwrap();
    assert_eq!(stored_address(&desk), (new.to_owned(), new.to_owned()));
}

#[test]
fn a_pairing_key_that_cannot_be_read_is_not_called_missing() {
    // A system without a keychain service: no answer may not look like "no key".
    let desk = desk_on(FakeKeychain::new(false), old_follower);
    let silent = KeychainError::Unavailable("no answer".into());
    desk.keychain.set_get_error(Some(silent));
    let state = desk.app.get_settings_state().unwrap();
    assert_eq!(row(&state, "upstreamKey"), (String::new(), None));

    let desk = desk_with(old_follower);
    let locked = KeychainError::LockedOrDenied("locked".into());
    desk.keychain.set_get_error(Some(locked));
    let state = desk.app.get_settings_state().unwrap();
    assert_eq!(row(&state, "upstreamKey"), (String::new(), None));
    let sent = serde_json::to_value(&state).unwrap();
    let rows = sent["environment"].as_array().unwrap();
    let sent_row = |key: &str| rows.iter().find(|r| r["key"] == key).unwrap();
    assert!(sent_row("upstreamKey").get("saved").is_none());
    assert!(sent_row("hostnamePrefix").get("saved").is_none());
    assert_eq!(sent_row("repocketFirebaseKey")["saved"], false);
}

#[tokio::test]
async fn a_collector_key_is_saved_and_removed() {
    let desk = desk_with(|_, _| {});
    for (key, clear) in [
        ("earnfmSupabaseAnonKey", "clearEarnfmSupabaseAnonKey"),
        ("repocketFirebaseKey", "clearRepocketFirebaseKey"),
    ] {
        let saved = desk
            .app
            .save_settings(&values(&[(key, "example-one")]))
            .await
            .unwrap();
        assert_eq!(row(&saved, key), (String::new(), Some(true)));
        // An empty text alone keeps the key.
        let kept = desk.app.save_settings(&values(&[(key, "")])).await.unwrap();
        assert_eq!(row(&kept, key).1, Some(true));
        let gone = desk
            .app
            .save_settings(&values(&[(clear, "true")]))
            .await
            .unwrap();
        assert_eq!(row(&gone, key), (String::new(), Some(false)));
    }
}

/// The same table runs against the screens (scripts/bridge_check.mjs).
#[test]
fn open_link_opens_only_what_it_knows() {
    let table: BTreeMap<String, Vec<String>> =
        serde_json::from_str(include_str!("../../../../tests/desktop_links.json")).unwrap();
    assert!(table["opens"].len() > 8 && table["unknown"].len() > 8 && table["refused"].len() > 20);
    for url in &table["opens"] {
        assert_eq!(check_link("en", url, &[]), Ok(()), "{url}");
    }
    let refused = check_link("en", "", &[]).unwrap_err();
    assert!(refused.contains("not available, so it was not opened"));
    for url in &table["unknown"] {
        assert_eq!(check_link("en", url, &[]).as_ref(), Err(&refused), "{url}");
        // A link that another part of Rust sent to the screens opens, letter by letter.
        assert_eq!(
            check_link("en", url, std::slice::from_ref(url)),
            Ok(()),
            "{url}"
        );
        assert!(check_link("en", &format!("{url}x"), std::slice::from_ref(url)).is_err());
    }
    for url in &table["refused"] {
        let known = std::slice::from_ref(url);
        assert_eq!(
            check_link("en", url, known).as_ref(),
            Err(&refused),
            "{url:?}"
        );
    }
}

#[test]
fn only_a_plain_server_address_opens() {
    for (saved, opened) in [
        ("http://192.168.1.10:8080", "http://192.168.1.10:8080/"),
        (
            " https://hub.example.test/base ",
            "https://hub.example.test/base",
        ),
    ] {
        assert_eq!(server_link("en", saved).as_deref(), Ok(opened));
    }
    assert!(
        server_link("en", " ")
            .unwrap_err()
            .contains("No server address")
    );
    for bad in [
        "file:///etc/hosts",
        "javascript:alert(1)",
        "ms-settings:windowsupdate",
        "hub.example.test",
        "http://",
        "https://attic@hub.example.test",
        "https://attic:example@hub.example.test",
    ] {
        let error = server_link("en", bad).unwrap_err();
        assert!(
            error.contains("was not opened") && !error.contains("attic"),
            "{bad}: {error}"
        );
    }
    let desk = desk_with(old_follower);
    assert!(desk.app.my_server_link().is_err());
}

/// The settings file can hold anything, and the window waits for the answer.
#[test]
fn a_long_coded_address_is_read_in_one_pass() {
    let (done, is_done) = mpsc::channel();
    std::thread::spawn(move || {
        let coded = "25".repeat(300_000);
        let shown = ["40home", "/home"].map(|end| {
            let saved = format!("https://hub.example.test/%{coded}{end}");
            (shown_address(&saved) == saved, shown_address(&saved).len())
        });
        done.send(shown)
    });
    let shown = is_done.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!(shown[0], (false, "https://hub.example.test".len()));
    assert!(shown[1].0);
}

#[test]
fn a_shown_address_never_has_a_password() {
    for (saved, shown) in [
        (OLD_ADDRESS, SHOWN_ADDRESS),
        (
            "https://attic@hub.example.test/",
            "https://hub.example.test",
        ),
        ("http://Hub.example.test:80/", "http://Hub.example.test:80/"),
        ("", ""),
        ("hub.example.test", "hub.example.test"),
        ("attic:example@hub.example.test", ""),
        ("https://attic:example@", ""),
        // The parser refuses these, and the login is still in them.
        ("https://attic:example%40hub.example.test", ""),
        ("https://attic:example%2540hub.example.test", ""),
        ("https://attic:example%252540hub.example.test", ""),
        ("https://attic:example%25252540hub.example.test", ""),
        ("https://attic%3aexample%40hub.example.test", ""),
        ("https://attic%3Aexample%2540hub.example.test", ""),
        ("attic:example%40hub.example.test", ""),
        ("https://attic:example", ""),
        ("attic:example", ""),
        ("other://attic%40hub.example.test", ""),
        // It takes the name for the server.
        ("https://attic:12/34@hub.example.test", "https://attic"),
        ("https://attic:12/34%40hub.example.test", "https://attic"),
        ("https://attic:12/34%2540hub.example.test", "https://attic"),
        // These work, so what is shown is never empty.
        (
            "https://hub.example.test:8443/u%40home/",
            "https://hub.example.test",
        ),
        ("hub.example.test:8080", "hub.example.test:8080"),
        (
            "https://hub.example.test/a%20b",
            "https://hub.example.test/a%20b",
        ),
        // Coded text without an @ is left alone.
        (
            "https://hub.example.test/a%252b%2525/40",
            "https://hub.example.test/a%252b%2525/40",
        ),
    ] {
        assert_eq!(shown_address(saved), shown, "{saved}");
    }
    // The connection needs the whole address, without the login only.
    let login = "attic:example";
    assert_eq!(
        address_without_login(&format!("https://{login}@hub.example.test/u%40home")),
        "https://hub.example.test/u%40home"
    );
}
