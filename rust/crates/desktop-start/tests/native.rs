//! The services that run on this computer as a program, without Docker. The program of the
//! tests is a script, so Windows only runs the tests of the engine.
#![cfg(unix)]

mod support;

use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{BoxFuture, DesktopApp, JoinRequest, SHUTDOWN_WAIT};
use cashpilot_desktop_fleet::{FakeUpstreamTransport, HeartbeatContainer, HeartbeatPayload};
use cashpilot_desktop_native::firewall::fake::FakeFirewallHost;
use cashpilot_desktop_native::firewall::{
    EXIT_CANCELLED, ElevatedError, FirewallHost, FirewallState, HostFirewall, NativeFirewall,
    NoWindowsFirewall,
};
use cashpilot_desktop_native::native::{Downloader, Gate, go_os_arch};
use cashpilot_desktop_runtime::fault::set_hook;
use cashpilot_desktop_runtime::handover::native_node::may_start;
use cashpilot_desktop_runtime::service_lock::ServiceLocks;
use cashpilot_desktop_runtime::takeover::{FENCED_FROM_FILE, TAKEOVER_RUN_DIR, TakeoverState};
use cashpilot_desktop_services::lifecycle::{RemovalRequest, upsert_deployment};
use cashpilot_desktop_start::deploy::Choice;
use cashpilot_desktop_start::native::NativeParts;
use cashpilot_desktop_usage::get_usage;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::docker::{FakeDocker, LONG, uses};
use support::first_start::Computer;
use support::*;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

const ENGINE: &str = "ENGINE-1";
const SLUG: &str = "program";
const CONTAINER: &str = "cashpilot-program";
/// The version follows.
const SOURCE: &str = "https://example.com/program/";
const YML: &str = r#"
name: Program
slug: program
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/program:1
  traffic_stall:
    share: 0.05
    peer_min_mb_per_hour: 10
    hours: 12
  env:
    - key: API_KEY
      label: API Key
      required: false
      secret: true
"#;

/// It says who it is and stays, but never longer than two minutes. On macOS `/bin/sh` starts
/// another shell, and then it would not be the program that was started.
///
/// It writes down the variables of these tests alone, and a login only when it is [`key`]: the rest
/// belongs to who runs the tests.
fn program(version: &str) -> Vec<u8> {
    let shell = if cfg!(target_os = "macos") {
        "/bin/bash"
    } else {
        "/bin/sh"
    };
    // In two parts: the tests look for it in all files.
    let key = key();
    let (key, rest) = key.split_at(key.len() / 2);
    format!(
        "#!{shell}\n# {version}\n[ \"$API_KEY\" = {key}\"\"{rest} ] || API_KEY=\n\
         for v in NODE_NAME NODE_URL NODE_LABEL OWN_SETTING API_KEY; do\n\
         eval \"[ -z \\\"\\$$v\\\" ] || echo \\\"$v=\\$$v\\\"\"\ndone >\"$0.new\"\n\
         mv \"$0.new\" \"$0.env\"\necho \"up with $API_KEY\"\ni=0\n\
         while [ $i -lt 1200 ]; do sleep 0.1; i=$((i+1)); done\n"
    )
    .into_bytes()
}

#[derive(Default)]
struct Source(Mutex<usize>, AtomicBool);

impl Source {
    /// From now on no download ends by itself.
    fn hold(&self, on: bool) {
        self.1.store(on, Ordering::SeqCst);
    }

    async fn asked(&self, times: usize) {
        until("the download", || *self.0.lock().unwrap() == times).await;
    }
}

impl Downloader for Source {
    fn get<'a>(&'a self, url: &'a str, _: u64) -> BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
        let version = url.strip_prefix(SOURCE).unwrap();
        *self.0.lock().unwrap() += 1;
        let held = self.1.load(Ordering::SeqCst);
        Box::pin(async move {
            if held {
                std::future::pending::<()>().await;
            }
            Ok((200, program(version)))
        })
    }
}

type During = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// The second does its work once, while the user is asked, and the third while a rule is read.
struct Shared(Arc<FakeFirewallHost>, During, During);

impl FirewallHost for Shared {
    fn is_windows(&self) -> bool {
        self.0.is_windows()
    }
    fn read_rule(&self, name: &str) -> Result<FirewallState, String> {
        let during = self.2.lock().unwrap().take();
        if let Some(during) = during {
            during();
        }
        self.0.read_rule(name)
    }
    fn run_elevated(&self, script: &str) -> Result<(), ElevatedError> {
        let during = self.1.lock().unwrap().take();
        if let Some(during) = during {
            during();
        }
        self.0.run_elevated(script)
    }
}

/// A data folder. The program in it ends with the test.
struct Home {
    dir: tempfile::TempDir,
    docker: FakeDocker,
    source: Arc<Source>,
    windows: Option<Arc<FakeFirewallHost>>,
    during: During,
    during_a_read: During,
    /// The version in the catalog. `None`: the catalog does not have the service.
    version: Option<&'static str>,
    /// The arguments that the catalog has for the program.
    command: &'static str,
    /// The variables that the catalog declares for the program.
    env: serde_json::Value,
    round: Duration,
    each_round: fn(&Arc<DesktopApp>, &'static str),
    /// The usage and Activity are read all the time.
    measures: bool,
    /// The server that this computer reports to.
    server: Arc<FakeUpstreamTransport>,
    gate: Gate,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            docker: FakeDocker::new(ENGINE),
            source: Arc::default(),
            windows: None,
            during: During::default(),
            during_a_read: During::default(),
            version: Some("one"),
            command: "run",
            env: json!([]),
            round: Duration::from_secs(30),
            each_round: |_, _| {},
            measures: false,
            server: Arc::default(),
            gate: Gate::Without,
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn parts(&self) -> cashpilot_desktop_start::Parts {
        let mut parts = parts(self.docker.port, Arc::new(keychain()));
        let (os, arch) = go_os_arch();
        let version = self.version.unwrap_or_default();
        let mut binary = json!({
            "os": os, "arch": arch, "url": format!("{SOURCE}{version}"),
            "sha256": digest(&program(version)),
            "archive": "none", "bin": "program",
        });
        if self.windows.is_some() {
            binary["firewall_block"] = json!(["100.64.0.0/10"]);
        }
        if self.version.is_some() {
            only_program(&mut parts, SLUG, YML, binary, self.command, &self.env);
        }
        let firewall: Arc<dyn NativeFirewall> = match &self.windows {
            Some(windows) => Arc::new(HostFirewall(Shared(
                Arc::clone(windows),
                Arc::clone(&self.during),
                Arc::clone(&self.during_a_read),
            ))),
            None => Arc::new(HostFirewall(NoWindowsFirewall)),
        };
        parts.native = NativeParts {
            platform: (os.to_owned(), arch.to_owned()),
            firewall,
            downloader: Arc::clone(&self.source) as _,
            // `native_gate.rs` tests with it: `main` has to know its flag.
            gate: self.gate.clone(),
        };
        if self.measures {
            parts.usage_every = Duration::from_millis(50);
            parts.activity.next = |_| Duration::from_millis(50);
        }
        parts.fleet.upstream = Arc::clone(&self.server) as _;
        parts.fleet.sync = Duration::from_millis(50);
        parts.round = self.round;
        parts.each_round = self.each_round;
        parts
    }

    fn open(&self) -> Started {
        let first = Computer::default().first_start(self.path());
        assert_eq!(first.state, TakeoverState::Done, "{}", first.detail);
        let app = with_parts(self.parts());
        let opts = options(self.path(), false);
        app.desktop
            .start(opts, &Handle::current(), &a_turn())
            .unwrap();
        app
    }

    /// The app from its start to its end. What it left running in its own process ends with it,
    /// as it does with the real one.
    fn session<T>(&self, work: impl AsyncFnOnce(&Started) -> T) -> T {
        tokio::task::block_in_place(|| {
            let process = tokio::runtime::Runtime::new().unwrap();
            let done = process.block_on(async {
                let app = self.open();
                let done = work(&app).await;
                app.close().await;
                done
            });
            process.shutdown_timeout(Duration::from_secs(5));
            done
        })
    }

    /// The setting while no app is open.
    fn only_proxies(&self, on: bool) {
        let file = self.path().join("config.json");
        let config = std::fs::read(&file).unwrap();
        let mut config: serde_json::Value = serde_json::from_slice(&config).unwrap();
        config["proxiedOnly"] = json!(on);
        std::fs::write(file, config.to_string()).unwrap();
    }

    /// The runtime, the status and the process of the row.
    fn row(&self) -> Option<(String, String, String)> {
        let row = "SELECT runtime, status, container_id FROM deployments WHERE slug = ?1";
        let row = db(self.path()).query_row(row, [SLUG], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
        row.ok()
    }

    fn status(&self) -> String {
        self.row().map(|r| r.1).unwrap_or_default()
    }

    fn pid(&self) -> String {
        let (runtime, _, pid) = self.row().unwrap();
        assert_eq!(runtime, "native");
        pid
    }

    /// The list as it is on the disk.
    fn list(&self) -> String {
        std::fs::read_to_string(self.path().join("native/state.json")).unwrap()
    }

    /// The environment that the program got at its last start. The next call waits for another one.
    async fn environment(&self) -> Vec<String> {
        let file = self.path().join("native/program/program.env");
        until("the environment", || file.exists()).await;
        let env = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        env.lines().map(str::to_owned).collect()
    }

    /// The files of the data folder that have `text` in them.
    fn files_with(&self, text: &str) -> Vec<PathBuf> {
        let (mut folders, mut found) = (vec![self.path().to_owned()], Vec::new());
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                let kind = entry.file_type().unwrap();
                if kind.is_dir() {
                    folders.push(entry.path());
                } else if kind.is_file() {
                    let data = std::fs::read(entry.path()).unwrap_or_default();
                    let has = data.windows(text.len()).any(|part| part == text.as_bytes());
                    found.extend(has.then(|| entry.path()));
                }
            }
        }
        found
    }

    /// Write into the entry what a version wrote that kept all logins there.
    fn add_the_login(&self) {
        self.add_to_the_entry(&format!("API_KEY={}", key()));
        assert!(self.list().contains(&key()));
    }

    fn add_to_the_entry(&self, var: &str) {
        let mut list: serde_json::Value = serde_json::from_str(&self.list()).unwrap();
        let env = &mut list["entries"][SLUG]["env"];
        let mut vars = env.as_array().cloned().unwrap_or_default();
        vars.push(json!(var));
        *env = json!(vars);
        std::fs::write(self.path().join("native/state.json"), list.to_string()).unwrap();
    }

    /// Docker was not asked to make, start, stop or remove anything of the service.
    fn docker_left_alone(&self) -> bool {
        !self.docker.changes(0).iter().any(|c| c.contains(CONTAINER))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // Setup can end before Desktop creates its database. No program has started yet.
        if !self.path().join("data/cashpilot-desktop.db").is_file() {
            return;
        }
        if let Some((runtime, _, pid)) = self.row()
            && runtime == "native"
        {
            kill(&pid);
        }
    }
}

#[test]
fn an_unopened_home_needs_no_database_at_teardown() {
    let home = Home::new();
    assert!(!home.path().join("data").exists());
    drop(home);
}

fn digest(data: &[u8]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn signal(name: &str, pid: &str) -> bool {
    let done = std::process::Command::new("/bin/kill")
        .args([name, pid])
        .stderr(std::process::Stdio::null())
        .status();
    done.is_ok_and(|s| s.success())
}

/// End the program as a crash or the end of the computer does.
fn kill(pid: &str) {
    // A stopped one has none.
    if pid.parse::<u32>().is_ok_and(|p| p > 1) {
        signal("-KILL", pid);
    }
}

/// The same, until the system has forgotten the process.
async fn end(pid: &str) {
    kill(pid);
    until("the end of the program", || !alive(pid)).await;
}

fn alive(pid: &str) -> bool {
    signal("-0", pid)
}

fn key() -> String {
    format!("k-{}", "x9".repeat(12))
}

impl Started {
    async fn deploy(&self, choice: Choice) -> Result<(), String> {
        let login = BTreeMap::from([("API_KEY".to_owned(), key())]);
        let done = self.desktop.deploys.deploy(SLUG, &login, choice);
        done.await.map(drop)
    }

    /// Ask for a deploy, and go on once it waits for something.
    async fn deploying(&self, choice: Choice) -> tokio::task::JoinHandle<Result<(), String>> {
        let deploys = Arc::clone(&self.desktop.deploys);
        let login = BTreeMap::from([("API_KEY".to_owned(), key())]);
        let mut done =
            Box::pin(async move { deploys.deploy(SLUG, &login, choice).await.map(drop) });
        tokio::select! {
            biased;
            done = &mut done => panic!("it did not wait: {done:?}"),
            () = std::future::ready(()) => {}
        }
        tokio::spawn(done)
    }

    /// Wait until somebody reads that a change of the service, which is called `name` there, waits.
    async fn waits(&self, name: &str) {
        let waiting = say("go.runtime.lock.waiting", &[("name", name)]);
        until("the text", || self.events.said().contains(&waiting)).await;
    }

    async fn log(&self) -> String {
        self.desktop.get_logs(SLUG, 50).await.unwrap()
    }
}

/// Everything that the user does with a service, on a computer without Docker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_docker_a_service_runs_as_a_program() {
    let home = Home::new();
    home.docker.set_down(true);
    let app = home.open();
    let d = &app.desktop;
    let state = app.get_app_state().await.unwrap();
    let state = serde_json::to_value(state).unwrap();
    assert_eq!(state["runtime"]["nativeAvailable"], json!(true), "{state}");
    assert_eq!(state["runtime"]["nativeServices"], json!(["Program"]));

    let step = d.deploys.admin_step(SLUG).await.unwrap();
    assert!(!step.needed);
    d.deploys.preflight(SLUG).await.unwrap();
    app.deploy(Choice::default()).await.unwrap();
    let first = home.pid();
    assert!(alive(&first));
    assert_eq!(home.status(), "running");
    assert_eq!(*home.source.0.lock().unwrap(), 1);
    let mut log = String::new();
    for _ in 0..200 {
        log = app.log().await;
        if log.contains("up with") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(log.contains("up with"), "{log:?}");
    assert!(!log.contains(&key()), "the login is in the log");
    let rows = d.refresh_deployments().await.unwrap();
    assert_eq!(rows.len(), 1);

    d.stop_service(SLUG).await.unwrap();
    assert!(!alive(&first));
    assert_eq!(home.status(), "stopped");
    d.native.look_after().await;
    assert_eq!(home.status(), "stopped", "the user stopped it");

    d.start_service(SLUG).await.unwrap();
    let second = home.pid();
    assert!(alive(&second) && home.status() == "running");
    d.restart_service(SLUG).await.unwrap();
    let third = home.pid();
    assert!(!alive(&second) && alive(&third), "{second} {third}");

    let plan = d.plan_service_removal(SLUG).await.unwrap();
    assert!(plan.volumes.is_empty());
    let asked = RemovalRequest::default();
    d.remove_service_report(SLUG, &asked).await.unwrap();
    assert!(!alive(&third));
    assert_eq!(home.row(), None);
    let left = std::fs::read_dir(home.path().join("native"));
    let left = left.into_iter().flatten().flatten();
    let left: Vec<_> = left.filter(|e| e.path().is_dir()).collect();
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(app.events.errors(), [""; 0]);
    assert!(home.docker_left_alone());
    app.close().await;
}

/// The program gets the variables that the catalog declares for it, as Go fills them in. No other
/// login reaches it, the list, or another file, whatever the user does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_program_gets_only_what_the_catalog_declares() {
    let mut home = Home::new();
    home.env = json!([
        {"key": "NODE_NAME", "default": "node-{hostname}"},
        {"key": "NODE_URL", "default": "at ${NODE_NAME}"},
        {"key": "NODE_LABEL"},
    ]);
    home.docker.set_down(true);
    let app = home.open();
    let d = &app.desktop;
    let name = format!("node-{}", cashpilot_desktop_app::device_hostname());
    let label = format!("l-{}", "z".repeat(9));
    let declared = [
        format!("NODE_LABEL={label}"),
        format!("NODE_NAME={name}"),
        format!("NODE_URL=at {name}"),
    ];
    let clean = async |what: &str| {
        let got = home.environment().await;
        // No text of it here: it is also the environment of who runs the tests.
        assert!(declared.iter().all(|v| got.contains(v)), "{what}");
        assert!(!got.iter().any(|v| v.starts_with("API_KEY=")), "{what}");
        assert!(!got.iter().any(|v| v.contains(&key())), "{what}");
        let list: serde_json::Value = serde_json::from_str(&home.list()).unwrap();
        assert_eq!(list["entries"][SLUG]["env"], json!(declared), "{what}");
        assert_eq!(
            home.files_with(&key()),
            [""; 0].map(PathBuf::from),
            "{what}"
        );
    };
    // An empty field of the form is the default of the program.
    let empty = ("NODE_NAME", " ".to_owned());
    let login = [("API_KEY", key()), ("NODE_LABEL", label.clone()), empty];
    let login = login.map(|(k, v)| (k.to_owned(), v)).into();
    let deploy = || d.deploys.deploy(SLUG, &login, Choice::default());
    deploy().await.unwrap();
    clean("a deploy").await;
    deploy().await.unwrap();
    clean("a second deploy").await;

    home.add_the_login();
    d.stop_service(SLUG).await.unwrap();
    assert!(!home.list().contains(&key()), "a stop writes it");
    home.add_the_login();
    d.start_service(SLUG).await.unwrap();
    clean("a start").await;
    home.add_the_login();
    d.restart_service(SLUG).await.unwrap();
    clean("a restart").await;
    let state = serde_json::to_string(&app.get_app_state().await.unwrap()).unwrap();
    let told = format!("{state}{}{}", app.events.said(), app.log().await);
    assert!(!told.contains(&key()));
    app.close().await;
}

/// A program can write its own login into its log. When the saved logins cannot be read, nobody can
/// find them there, so there is no log, as with a container.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_log_is_shown_that_can_have_a_login() {
    let mut home = Home::new();
    home.env = json!([{"key": "API_KEY"}]);
    home.docker.set_down(true);
    let app = home.open();
    app.deploy(Choice::default()).await.unwrap();
    let file = || std::fs::read_to_string(home.path().join("native/program/log"));
    until("the log", || file().is_ok_and(|log| log.contains(&key()))).await;
    let log = app.log().await;
    assert!(log.contains("up with REDACTED"), "it has another text");
    let spoil = "UPDATE credentials SET value = 'spoiled'";
    assert!(db(home.path()).execute(spoil, []).unwrap() > 0);
    let why = app.desktop.get_logs(SLUG, 50).await.map(drop).unwrap_err();
    assert!(why.contains("read saved credentials for program"), "{why}");
    assert!(!why.contains(&key()));
    app.close().await;
}

/// The entry of a former run has all saved logins. The app takes them out and leaves the program
/// alone, and the next start does not have them either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_entry_loses_its_logins_while_the_program_runs() {
    let home = Home::new();
    home.docker.set_down(true);
    let first = home.session(async |app| {
        app.deploy(Choice::default()).await.unwrap();
        home.pid()
    });
    home.environment().await;
    home.add_the_login();
    let without = |list: &str| {
        let mut list: serde_json::Value = serde_json::from_str(list).unwrap();
        list["entries"][SLUG].as_object_mut().unwrap().remove("env");
        list
    };
    let before = without(&home.list());
    home.session(async |app| {
        app.desktop.native.look_after().await;
        until("a list without the login", || !home.list().contains(&key())).await;
        assert_eq!(without(&home.list()), before, "the entry changed");
        assert!(alive(&first) && home.pid() == first);
    });

    home.add_the_login();
    end(&first).await;
    home.session(async |app| {
        app.desktop.native.look_after().await;
        let got = home.environment().await;
        // The round of the app itself can have started it, and writes the row a moment later.
        until("the row of the new program", || home.pid() != first).await;
        assert!(
            !got.iter().any(|v| v.contains(&key())),
            "the program got it"
        );
        assert!(!home.list().contains(&key()));
    });
}

/// The program lives on while no window is open. When it is gone, as after a restart of the
/// computer, it starts again. One that the user stopped does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_program_that_shall_run_starts_again() {
    static ROUNDS: AtomicUsize = AtomicUsize::new(0);
    let mut home = Home::new();
    home.round = Duration::from_millis(50);
    home.each_round = |_, what| {
        if what == "programs" {
            ROUNDS.fetch_add(1, Ordering::SeqCst);
        }
    };
    let rounds = async || {
        let from = ROUNDS.load(Ordering::SeqCst);
        // The third one begins after the second one is over.
        until("three rounds", || ROUNDS.load(Ordering::SeqCst) >= from + 3).await;
    };
    home.docker.set_down(true);
    let first = home.session(async |app| {
        app.deploy(Choice::default()).await.unwrap();
        home.pid()
    });
    assert!(alive(&first), "it ended with the window");
    home.session(async |_| rounds().await);
    assert_eq!(home.pid(), first, "it runs, so it is not started again");

    end(&first).await;
    let second = home.session(async |app| {
        until("a new start", || {
            home.status() == "running" && home.pid() != first
        })
        .await;
        let second = home.pid();
        assert!(alive(&second));
        app.desktop.stop_service(SLUG).await.unwrap();
        rounds().await;
        second
    });
    home.session(async |_| rounds().await);
    assert_eq!(home.status(), "stopped");
    assert!(!alive(&second));
}

/// An app that ends lets go of its programs: the next one may look after them already.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_that_closed_starts_nothing_again() {
    let home = Home::new();
    home.docker.set_down(true);
    let app = home.open();
    app.deploy(Choice::default()).await.unwrap();
    app.close().await;
    let first = home.pid();
    assert!(alive(&first));
    end(&first).await;
    // Longer than an ended program waits for its next start.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let list = std::fs::read_to_string(home.path().join("native/state.json")).unwrap();
    assert!(list.contains(&format!("\"pid\": {first}")), "{list}");
}

/// Nothing starts by itself while an upgrade of the folder is not finished, while somebody
/// changes the service, or from this computer's own IP while only proxies may be used.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_program_does_not_start_at_a_bad_time() {
    let home = Home::new();
    home.docker.set_down(true);
    let first = home.session(async |app| {
        app.deploy(Choice::default()).await.unwrap();
        home.pid()
    });
    end(&first).await;

    home.only_proxies(true);
    home.session(async |app| {
        until("the look", || home.status() == "stopped").await;
        app.desktop.native.look_after().await;
    });
    assert_eq!(home.status(), "stopped", "only proxies may be used");
    // It was not even tried, so nobody reads about a start that failed.
    assert_eq!(recorded(home.path(), SLUG, "start_error"), [""; 0]);
    home.only_proxies(false);

    let held = ServiceLocks::new(home.path()).try_lock(SLUG).unwrap();
    let note = home.path().join(TAKEOVER_RUN_DIR).join(FENCED_FROM_FILE);
    home.session(async |app| {
        let d = &app.desktop;
        d.native.look_after().await;
        assert_eq!(home.status(), "stopped", "somebody changes it");
        std::fs::create_dir_all(note.parent().unwrap()).unwrap();
        std::fs::write(&note, "").unwrap();
        drop(held);
        d.native.look_after().await;
        // The app's own round can have the service at this moment. Then that one tells it.
        let why = may_start(home.path()).unwrap_err();
        until("the reason", || app.events.errors().contains(&why)).await;
        assert_eq!(home.status(), "stopped", "the upgrade is not finished");
        // The user reads the same, and nothing starts.
        let start = d.start_service(SLUG).await;
        assert_eq!(start.unwrap_err(), why);
        let deploy = app.deploy(Choice::default()).await;
        assert_eq!(deploy.unwrap_err(), why);
        assert_eq!(home.status(), "stopped");
        std::fs::remove_file(&note).unwrap();
        d.native.look_after().await;
        assert_eq!(home.status(), "running", "nothing is in the way now");
    });
}

/// A program that runs from this computer's own IP is stopped once only proxies may be used, and
/// the user cannot start it either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_program_stops_when_only_proxies_may_be_used() {
    let mut home = Home::new();
    home.round = Duration::from_millis(50);
    home.docker.set_down(true);
    let app = home.open();
    app.deploy(Choice::default()).await.unwrap();
    let first = home.pid();
    let only = [("proxiedOnly".to_owned(), "true".to_owned())];
    app.save_settings(&only.into()).await.unwrap();
    until("the stop", || home.status() == "stopped").await;
    assert!(!alive(&first));
    app.desktop.start_service(SLUG).await.unwrap_err();
    app.deploy(Choice::default()).await.unwrap_err();
    assert_eq!(home.status(), "stopped");
    app.close().await;
}

/// There are never two of one service on this computer: it stays where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_stays_where_it_runs() {
    let home = Home::new();
    home.docker.set_down(true);
    let app = home.open();
    app.deploy(Choice::default()).await.unwrap();
    home.docker.set_down(false);
    let first = home.pid();
    app.deploy(Choice::default()).await.unwrap();
    assert_ne!(home.pid(), first, "it was deployed again");
    assert!(!alive(&first));
    app.desktop.refresh_deployments().await.unwrap();
    app.desktop.refresh_deployments().await.unwrap();
    assert_eq!(home.status(), "running", "Docker does not have it");
    let mine = Choice {
        image: Some("example/mine:1".to_owned()),
        ..Choice::default()
    };
    let name = [("name", "Program")];
    let no = say("go.runtime.native.noContainer", &name);
    assert_eq!(app.deploy(mine).await.unwrap_err(), no);
    assert!(home.docker_left_alone());
    app.close().await;

    let home = Home::new();
    home.docker.add(CONTAINER, SLUG, "running", json!({}));
    let app = home.open();
    app.in_order().await;
    app.deploy(Choice::default()).await.unwrap();
    assert_eq!(home.row().unwrap().0, "docker");
    assert!(!home.docker_left_alone());
    app.desktop.stop_service(SLUG).await.unwrap();
    assert_eq!(home.docker.status(CONTAINER).unwrap(), "exited");
    home.docker.set_down(true);
    app.deploy(Choice::default()).await.unwrap_err();
    assert_eq!(*home.source.0.lock().unwrap(), 0, "a second one");
    app.close().await;

    // An image that the user chose runs in Docker from the start.
    let home = Home::new();
    let app = home.open();
    app.in_order().await;
    let mine = Choice {
        image: Some("example/mine:1".to_owned()),
        ..Choice::default()
    };
    app.deploy(mine).await.unwrap();
    assert_eq!(home.row().unwrap().0, "docker");
    app.close().await;
}

/// The traffic of a program cannot be measured. So the usage has no number for it, also no zero,
/// but it has the processor and the memory. Little traffic is never said of it, whatever an
/// earlier version noted, and Activity calls it a program.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_usage_has_what_can_be_measured_of_a_program() {
    const READ: &str = "cashpilot-earner";
    let mut home = Home::new();
    home.measures = true;
    home.docker.add(READ, "earner", "running", json!({}));
    home.docker.set_traffic(READ, 1_000, 2_000);
    let app = home.open();
    app.in_order().await;
    app.deploy(Choice::default()).await.unwrap();
    let hour = chrono::Utc::now().timestamp() / 3600 * 3600;
    for ago in 1..=20 {
        let at = hour - ago * 3600;
        // The second copy is one that was busy.
        let rows = format!(
            "INSERT INTO usage_hourly
               (container, hour, slug, beats, no_counters, tx_bytes, rx_bytes, net_seconds)
             VALUES ('{CONTAINER}', {at}, '{SLUG}', 12, 12, NULL, NULL, 0),
                    ('{CONTAINER}-2', {at}, '{SLUG}', 12, 0, 900000000, 900000000, 3600)"
        );
        db(home.path()).execute_batch(&rows).unwrap();
    }
    let activity = app.desktop.activity().unwrap();
    activity.set_activity_enabled(true).await.unwrap();
    let row = || {
        let shown = activity.get_activity(1).unwrap().containers;
        shown.into_iter().find(|c| c.container == CONTAINER)
    };
    until("the program in Activity", || row().is_some()).await;
    assert_eq!(row().unwrap().status, "native");
    assert_eq!(row().unwrap().est_max, None);

    home.docker.set_traffic(READ, 6_000, 9_000);
    let usage = |of: &str| get_usage(&app, 7, of).unwrap();
    until("the traffic of a container", || {
        usage(READ).tx_bytes.iter().flatten().sum::<i64>() > 0
    })
    .await;
    let of = usage(CONTAINER);
    assert_eq!(of.container, CONTAINER);
    assert!(of.rx_bytes.iter().chain(&of.tx_bytes).all(Option::is_none));
    assert!(of.rx_rate.iter().chain(&of.tx_rate).all(Option::is_none));
    let last = |of: &[Option<f64>]| of.iter().flatten().next_back().copied();
    assert!(last(&of.memory_mb).unwrap() > 0.0, "{of:?}");
    until("the processor of the program", || {
        last(&usage(CONTAINER).cpu_percent).is_some()
    })
    .await;
    let mut state = app.get_app_state().await.unwrap();
    app.desktop.fill_stalls(&mut state).unwrap();
    assert_eq!(state.stalls, [json!(null); 0]);
    app.close().await;
}

impl Home {
    /// The first report from now on that has the service `slug` with this `status`.
    async fn report(&self, app: &Started, slug: &str, status: &str) -> HeartbeatPayload {
        let before = self.server.sent_payloads().len();
        if before == 0 {
            let answer = json!({"status": "ok", "worker_id": 1, "worker_key": "issued"});
            let answer = serde_json::from_value(answer).unwrap();
            self.server.set_default(Ok(answer));
            let req = JoinRequest::new("http://192.168.1.10:8080", "word");
            let joined = app.desktop.fleet.join_cashpilot(&req).await.unwrap();
            assert!(joined.ok, "{joined:?}");
        } else {
            // A heartbeat follows each save.
            let minutes = (10 + before % 40).to_string();
            let save = BTreeMap::from([("collectIntervalMinutes".to_owned(), minutes)]);
            app.save_settings(&save).await.unwrap();
        }
        let found = || {
            let sent = self.server.sent_payloads().into_iter().skip(before);
            let has = |c: &HeartbeatContainer| c.slug == slug && c.status == status;
            sent.map(|(_, report)| report)
                .find(|r| r.system_info.containers_listed.is_some() && r.containers.iter().any(has))
        };
        until(&format!("{slug} is {status}"), || found().is_some()).await;
        found().unwrap()
    }

    /// What the health of `slug` was noted as, the last one first, after a new look. A look that
    /// the app makes itself at that moment stands in the way of this one, so it is made again. No
    /// new note after a while: there is nothing to note.
    async fn health(&self, app: &Started, slug: &str) -> Vec<String> {
        let before = self.noted_health(slug).len();
        let late = Instant::now() + Duration::from_secs(3);
        loop {
            let all = CancellationToken::new();
            app.desktop.earnings.collect_all(all).await;
            let noted = self.noted_health(slug);
            if noted.len() > before || Instant::now() >= late {
                return noted;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn noted_health(&self, slug: &str) -> Vec<String> {
        let db = db(self.path());
        let noted = "SELECT event FROM runtime_events
                     WHERE slug = ?1 AND event LIKE 'health%' ORDER BY id DESC";
        let mut noted = db.prepare(noted).unwrap();
        let noted = noted.query_map([slug], |r| r.get(0)).unwrap();
        noted.collect::<Result<_, _>>().unwrap()
    }
}

/// On a computer without Docker the server, the health and the usage have the programs, with what
/// they do now. What was not measured is not known, and never 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_program_is_reported_without_docker() {
    let mut home = Home::new();
    home.measures = true;
    home.docker.set_down(true);
    let app = home.open();
    app.deploy(Choice::default()).await.unwrap();

    let report = home.report(&app, SLUG, "running").await;
    assert_eq!(report.system_info.containers_listed, Some(true));
    let memory = report.containers[0].memory_mb;
    assert!(memory.unwrap() > 0.0);
    let expected = HeartbeatContainer {
        slug: SLUG.to_owned(),
        name: CONTAINER.to_owned(),
        status: "running".to_owned(),
        container_id: home.pid(),
        instance: 1,
        cpu_percent: report.containers[0].cpu_percent,
        memory_mb: memory,
        ..HeartbeatContainer::default()
    };
    assert_eq!(report.containers, [expected]);
    let sent = serde_json::to_value(&report.containers[0]).unwrap();
    for figure in ["net_rx_bytes", "net_tx_bytes"] {
        assert_eq!(sent.get(figure), Some(&json!(null)), "{figure}");
    }
    assert_eq!(home.health(&app, SLUG).await[0], "health_up");
    until("the usage", || {
        let all = get_usage(&app, 1, "").unwrap().containers;
        all.iter().any(|c| c.name == CONTAINER)
    })
    .await;

    let late = Instant::now() + LONG;
    while home.report(&app, SLUG, "running").await.containers[0]
        .cpu_percent
        .is_none()
    {
        assert!(Instant::now() < late, "the server never got the processor");
    }

    app.desktop.stop_service(SLUG).await.unwrap();
    let report = home.report(&app, SLUG, "stopped").await;
    assert_eq!(report.system_info.containers_listed, Some(true));
    let stopped = &report.containers[0];
    assert_eq!((stopped.cpu_percent, stopped.memory_mb), (None, None));
    assert_eq!(home.health(&app, SLUG).await[0], "health_down");

    // It ends, and it cannot start again.
    app.desktop.start_service(SLUG).await.unwrap();
    home.report(&app, SLUG, "running").await;
    let program = home.path().join("native").join(SLUG).join("program");
    std::fs::rename(&program, program.with_extension("away")).unwrap();
    kill(&home.pid());
    home.report(&app, SLUG, "stopped").await;
    app.close().await;
}

/// The table has what the program uses now. Another process of it is a new one there, and one that
/// does not run has no figures.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_table_has_what_a_program_uses() {
    let home = Home::new();
    let app = home.open();
    app.in_order().await;
    app.deploy(Choice::default()).await.unwrap();
    let figures = async || {
        let row = app.desktop.refresh_deployments().await.unwrap().remove(0);
        let state = app.get_app_state().await.unwrap().deployments.remove(0);
        assert_eq!(row, state);
        (row.cpu_percent, row.memory_mb)
    };
    let looks_apart = || tokio::time::sleep(Duration::from_millis(1100));

    let first = figures().await;
    assert_eq!(first.0, None, "the first look");
    assert!(first.1.unwrap() > 0.0);
    looks_apart().await;
    assert!(figures().await.0.is_some());

    app.desktop.restart_service(SLUG).await.unwrap();
    let again = figures().await;
    assert_eq!(again.0, None, "the processor of the process before");
    assert!(again.1.unwrap() > 0.0);
    looks_apart().await;
    assert!(figures().await.0.is_some());

    // While the list cannot be read, nobody knows what the program uses.
    let list = home.path().join("native/state.json");
    let good = std::fs::read(&list).unwrap();
    std::fs::write(&list, "broken").unwrap();
    let _ = app.desktop.refresh_deployments().await;
    let row = app.get_app_state().await.unwrap().deployments.remove(0);
    std::fs::write(&list, good).unwrap();
    assert_eq!(row.status, "running");
    assert_eq!((row.cpu_percent, row.memory_mb), (None, None));

    app.desktop.stop_service(SLUG).await.unwrap();
    assert_eq!(figures().await, (None, None));
    app.close().await;
}

/// A container and a program are in the same table. Each has its own figures, and when those of one
/// cannot be read, the other keeps its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_container_and_a_program_have_each_their_own_figures() {
    let home = Home::new();
    let container = "cashpilot-earner";
    home.docker.add(container, "earner", "running", json!({}));
    home.docker.set_stats(container, uses(25, 23));
    let app = home.open();
    app.in_order().await;
    app.deploy(Choice::default()).await.unwrap();
    let state = async || {
        let rows = app.get_app_state().await.unwrap().deployments;
        ["earner", SLUG].map(|slug| {
            let row = rows.iter().find(|r| r.slug == slug).unwrap();
            assert_eq!(row.status, "running", "{slug}");
            (row.cpu_percent, row.memory_mb)
        })
    };
    let of_container = (Some(25.0), Some(23.0));

    app.desktop.refresh_deployments().await.unwrap();
    let [earner, program] = state().await;
    assert_eq!(earner, of_container);
    assert_eq!(program.0, None, "the first look");
    assert!(program.1.is_some_and(|mb| mb > 0.0 && mb != 23.0));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    app.desktop.refresh_deployments().await.unwrap();
    let [earner, program] = state().await;
    assert_eq!(earner, of_container);
    assert!(program.0.is_some_and(|cpu| cpu != 25.0));

    let list = home.path().join("native/state.json");
    let good = std::fs::read(&list).unwrap();
    std::fs::write(&list, "broken").unwrap();
    let unread = app.desktop.refresh_deployments().await;
    let without_list = state().await;
    std::fs::write(&list, good).unwrap();
    unread.unwrap_err();
    assert_eq!(without_list, [of_container, (None, None)]);

    home.docker.set_stats(container, json!(null));
    app.desktop.refresh_deployments().await.unwrap();
    let [earner, program] = state().await;
    assert_eq!(earner, (None, None));
    assert!(program.1.is_some_and(|mb| mb > 0.0));
    app.close().await;
}

/// The row can be the one of a container although the list has a program of that name too. The
/// figures of the container stay, also when the list cannot be read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_program_takes_no_figures_from_a_container() {
    let home = Home::new();
    let app = home.open();
    app.in_order().await;
    app.deploy(Choice::default()).await.unwrap();
    let pid = home.pid();
    let row = |id: &str, runtime: &str| {
        upsert_deployment(&app, SLUG, id, "n", "i", "running", runtime, "", 1).unwrap();
    };
    row("c1", "docker");
    app.note_usage(SLUG, Some(1.5), Some(20.0));
    let figures = async || {
        let row = app.get_app_state().await.unwrap().deployments.remove(0);
        (row.cpu_percent, row.memory_mb)
    };
    app.desktop.native.refresh().unwrap();
    let beside = figures().await;
    let list = home.path().join("native/state.json");
    let good = std::fs::read(&list).unwrap();
    std::fs::write(&list, "broken").unwrap();
    let unread = app.desktop.native.refresh();
    let without = figures().await;
    std::fs::write(&list, good).unwrap();
    row(&pid, "native");
    app.desktop.stop_service(SLUG).await.unwrap();
    app.close().await;
    unread.unwrap_err();
    assert_eq!([beside, without], [(Some(1.5), Some(20.0)); 2]);
}

/// The list of the programs cannot be read. The rows still say what Docker says, the error is
/// told, and the program keeps its row: nobody knows that it is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_broken_list_of_the_programs_does_not_hold_up_docker() {
    const EARNER: &str = "cashpilot-earner";
    let home = Home::new();
    home.docker.add(EARNER, "earner", "running", json!({}));
    let app = home.open();
    app.in_order().await;
    app.deploy(Choice::default()).await.unwrap();
    app.desktop.refresh_deployments().await.unwrap();
    let list = home.path().join("native/state.json");
    let good = std::fs::read(&list).unwrap();
    std::fs::write(&list, "broken").unwrap();
    home.docker.set_status(EARNER, "exited");
    let told = app.desktop.refresh_deployments().await;
    let why = app.desktop.native.refresh().unwrap_err();
    let rows = app.get_app_state().await.unwrap().deployments;
    std::fs::write(&list, good).unwrap();
    app.desktop.refresh_deployments().await.unwrap();
    app.close().await;
    assert_eq!(told.unwrap_err(), why);
    let rows: BTreeMap<_, _> = rows.into_iter().map(|r| (r.slug, r.status)).collect();
    let now = [("earner", "exited"), (SLUG, "running")];
    assert_eq!(rows, now.map(|(k, v)| (k.to_owned(), v.to_owned())).into());
}

/// The list of the programs cannot be read. The containers are measured and judged all the same.
/// What the program does is not known: it is not counted, and its alert is not over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_containers_are_measured_while_the_programs_cannot_be_read() {
    let mut home = Home::new();
    home.measures = true;
    home.docker.add(BUSY, "earner", "running", json!({}));
    home.docker.set_traffic(BUSY, 1_000, 2_000);
    let app = home.open();
    app.in_order().await;
    app.deploy(Choice::default()).await.unwrap();
    // What a copy of the service sent in each of the last hours.
    let sends = |copy: &str, bytes: i64| {
        let hour = chrono::Utc::now().timestamp() / 3600 * 3600;
        let db = db(home.path());
        db.busy_timeout(LONG).unwrap();
        for at in (0..14).map(|ago| hour - ago * 3600) {
            let row = "INSERT OR REPLACE INTO usage_hourly
                         (container, hour, slug, beats, tx_bytes, rx_bytes, net_seconds)
                       VALUES (?1, ?2, ?3, 12, ?4, 7, 3600)";
            db.execute(row, (copy, at, SLUG, bytes)).unwrap();
        }
    };
    // It ran in Docker before, beside a copy that was busy.
    let second = format!("{CONTAINER}-2");
    sends(CONTAINER, 1_000);
    sends(&format!("{CONTAINER}-3"), 900_000_000);
    let of_the_program = format!("({CONTAINER})");
    app.bell_with(&of_the_program).await;

    let list = home.path().join("native/state.json");
    let good = std::fs::read(&list).unwrap();
    std::fs::write(&list, "broken").unwrap();
    let sent = || {
        let usage = get_usage(&app, 7, BUSY).unwrap();
        usage.tx_bytes.iter().flatten().sum::<i64>()
    };
    let counted = || {
        let beats = "SELECT sum(beats) FROM usage_hourly WHERE container = ?1";
        let beats = db(home.path()).query_row(beats, [CONTAINER], |r| r.get::<_, i64>(0));
        beats.unwrap()
    };
    home.docker.set_traffic(BUSY, 6_000, 9_000);
    until("the traffic of a container", || sent() == 7_000).await;
    let before = counted();
    home.docker.set_traffic(BUSY, 7_000, 10_000);
    until("more traffic of it", || sent() == 8_000).await;
    assert_eq!(counted(), before, "nobody saw the program");
    let labels = json!({"Labels": {"cashpilot.instance": "2"}});
    home.docker.add(&second, SLUG, "running", labels);
    sends(&second, 1_000);
    app.bell_with(&format!("({second})")).await;
    let bell = app.bell().await;
    assert!(bell.contains(&of_the_program), "nobody knows that: {bell}");

    std::fs::write(&list, good).unwrap();
    app.desktop.stop_service(SLUG).await.unwrap();
    app.close().await;
}

/// While Docker does not answer, a list of the programs alone would say that the containers are
/// gone. So the report has what the rows say, and the health and the usage wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_docker_that_is_down_takes_no_service_away() {
    let mut home = Home::new();
    home.measures = true;
    home.docker
        .add("cashpilot-earner", "earner", "running", json!({}));
    let app = home.open();
    app.in_order().await;
    app.deploy(Choice::default()).await.unwrap();
    app.desktop.refresh_deployments().await.unwrap();
    let names = |report: &HeartbeatPayload| {
        let mut all: Vec<_> = report.containers.iter().map(|c| c.slug.clone()).collect();
        all.sort();
        all
    };
    let report = home.report(&app, SLUG, "running").await;
    assert_eq!(report.system_info.containers_listed, Some(true));
    assert_eq!(names(&report), ["earner", SLUG]);
    assert_eq!(home.health(&app, SLUG).await[0], "health_up");
    let before = home.health(&app, "earner").await;
    assert_eq!(before[0], "health_up");

    home.docker.set_down(true);
    let report = home.report(&app, SLUG, "running").await;
    assert_eq!(names(&report), ["earner", SLUG]);
    let after = home.health(&app, "earner").await;
    assert!(!after.contains(&"health_down".to_owned()), "{after:?}");
    let report = home.report(&app, SLUG, "running").await;
    assert_eq!(report.system_info.containers_listed, Some(false));

    // One that is in both is there twice.
    home.docker.set_down(false);
    home.docker.add(CONTAINER, SLUG, "exited", json!({}));
    let report = home.report(&app, SLUG, "exited").await;
    assert_eq!(names(&report), ["earner", SLUG, SLUG]);
    app.close().await;
}

/// What has to end the download at once. The download never ends by itself.
async fn soon<T>(what: impl Future<Output = T>) -> T {
    let done = tokio::time::timeout(Duration::from_secs(60), what).await;
    done.expect("it waits for the download")
}

/// A stop or a removal by the user ends the first deploy during its download, and also one that
/// waits behind it. Nothing starts afterwards, and nobody reads of a fault.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_user_ends_the_first_download() {
    let home = Home::new();
    home.docker.set_down(true);
    let app = home.open();
    let d = &app.desktop;
    let stopped = say("go.runtime.start.stopped", &[]);
    home.source.hold(true);
    for (times, removes) in [(1, false), (2, true)] {
        let first = app.deploying(Choice::default()).await;
        home.source.asked(times).await;
        let deploys = [first, app.deploying(Choice::default()).await];
        if removes {
            let plan = d.plan_service_removal(SLUG).await.unwrap();
            assert!(plan.volumes.is_empty());
            let asked = RemovalRequest::default();
            soon(d.remove_service_report(SLUG, &asked)).await.unwrap();
            assert!(!home.path().join("native/program").exists());
        } else {
            soon(d.stop_service(SLUG)).await.unwrap();
        }
        for deploy in deploys {
            assert_eq!(soon(deploy).await.unwrap().unwrap_err(), stopped);
        }
        assert_eq!(
            *home.source.0.lock().unwrap(),
            times,
            "the second one began"
        );
        assert_eq!(home.row(), None);
        assert!(d.native.names().unwrap().is_empty());
    }
    assert_eq!(app.events.errors(), [""; 0]);
    assert_eq!(recorded(home.path(), SLUG, "deploy_error"), [""; 0]);
    assert_eq!(recorded(home.path(), SLUG, "stopped").len(), 1);
    assert_eq!(recorded(home.path(), SLUG, "removed").len(), 1);
    assert!(home.docker_left_alone());

    home.source.hold(false);
    app.deploy(Choice::default()).await.unwrap();
    assert_eq!(home.status(), "running", "a new deploy works");
    app.close().await;
}

/// The same for an update. The version from before is stopped, as the user wanted, and can start
/// again. When only the app closes, it runs on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_update_that_ends_in_its_download_keeps_the_old_version() {
    let mut home = Home::new();
    home.docker.set_down(true);
    let first = home.session(async |app| {
        app.deploy(Choice::default()).await.unwrap();
        home.pid()
    });
    home.version = Some("two");
    home.source.hold(true);
    let app = home.open();
    let installed = || std::fs::read(home.path().join("native/program/program")).unwrap();
    let deploy = app.deploying(Choice::default()).await;
    home.source.asked(2).await;
    soon(app.desktop.stop_service(SLUG)).await.unwrap();
    let why = soon(deploy).await.unwrap().unwrap_err();
    assert_eq!(why, say("go.runtime.start.stopped", &[]));
    assert!(!alive(&first) && home.status() == "stopped");
    app.desktop.native.look_after().await;
    assert_eq!(home.status(), "stopped");
    app.desktop.start_service(SLUG).await.unwrap();
    let second = home.pid();
    assert!(alive(&second) && home.status() == "running");
    assert_eq!(installed(), program("one"));

    let before = home.list();
    let deploy = app.deploying(Choice::default()).await;
    home.source.asked(3).await;
    let begun = std::time::Instant::now();
    app.close().await;
    assert!(begun.elapsed() < SHUTDOWN_WAIT, "the app waited for it");
    assert_eq!(soon(deploy).await.unwrap().unwrap_err(), closing());
    assert!(alive(&second) && home.list() == before);
    assert_eq!(installed(), program("one"));
    assert_eq!(app.events.errors(), [""; 0]);
    assert_eq!(recorded(home.path(), SLUG, "deploy_error"), [""; 0]);
}

/// A service that could run as a program is in Docker. The user stops it while a deploy of it waits,
/// and that deploy changes nothing in Docker any more. Nobody reads of a fault.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_ends_a_deploy_in_docker_too() {
    let home = Home::new();
    home.docker.add(CONTAINER, SLUG, "running", json!({}));
    let app = home.open();
    app.in_order().await;
    app.deploy(Choice::default()).await.unwrap();
    assert_eq!(home.row().unwrap().0, "docker");
    let from = home.docker.requests().len();
    let held = ServiceLocks::new(home.path()).try_lock(SLUG).unwrap();
    let deploy = app.deploying(Choice::default()).await;
    app.waits(SLUG).await;
    let desktop = app.desktop.clone();
    let stop = tokio::spawn(async move { desktop.stop_service(SLUG).await });
    app.waits("Program").await;
    drop(held);
    let why = soon(deploy).await.unwrap().unwrap_err();
    assert_eq!(why, say("go.runtime.start.stopped", &[]));
    soon(stop).await.unwrap().unwrap();
    assert_eq!(home.docker.status(CONTAINER).unwrap(), "exited");
    let made = |c: &String| c.contains("/create") || c.contains("/start");
    let changes = home.docker.changes(from);
    assert!(!changes.iter().any(made), "{changes:?}");
    assert_eq!(app.events.errors(), [""; 0]);
    app.close().await;

    // With an image that the user chose its first deploy is one in Docker, also while it waits.
    let home = Home::new();
    let app = home.open();
    app.in_order().await;
    let held = ServiceLocks::new(home.path()).try_lock(SLUG).unwrap();
    let mine = Choice {
        image: Some("example/mine:1".to_owned()),
        ..Choice::default()
    };
    let deploy = app.deploying(mine).await;
    app.waits(SLUG).await;
    let plan = app.desktop.plan_service_removal(SLUG).await;
    assert!(plan.is_err(), "it is taken for a program: {plan:?}");
    let desktop = app.desktop.clone();
    let stop = tokio::spawn(async move { desktop.stop_service(SLUG).await });
    app.waits("Program").await;
    drop(held);
    let why = soon(deploy).await.unwrap().unwrap_err();
    assert_eq!(why, say("go.runtime.start.stopped", &[]));
    // There is no container yet, and what that answers is not asked here.
    let _ = soon(stop).await.unwrap();
    assert!(home.docker_left_alone());
    assert_eq!(home.row(), None);
    app.close().await;
}

/// Without the catalog, or while the list cannot be read, nobody can say what of the entry is a
/// login. Then nothing is written and nothing starts, and the next try asks again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_starts_with_logins_that_nobody_could_take_out() {
    let mut home = Home::new();
    home.docker.set_down(true);
    let first = home.session(async |app| {
        app.deploy(Choice::default()).await.unwrap();
        home.pid()
    });
    end(&first).await;
    home.add_the_login();
    home.add_to_the_entry("OWN_SETTING=mine");
    let before = home.list();
    home.version = None;
    home.session(async |app| {
        app.desktop.native.look_after().await;
        let unknown = say("go.services.unknownService", &[("slug", SLUG)]);
        let why = app.desktop.start_service(SLUG).await.unwrap_err();
        assert_eq!(why, unknown);
        assert!(home.list() == before, "the entry changed");
        assert_ne!(home.status(), "running");
    });

    home.version = Some("one");
    // The app must not have cleaned it before the read that fails.
    home.each_round = |_, _| {};
    let app = home.open();
    until("a start", || home.status() == "running").await;
    let d = &app.desktop;
    d.stop_service(SLUG).await.unwrap();
    home.environment().await;
    home.add_the_login();
    let before = home.list();
    let failed = Arc::new(AtomicBool::new(false));
    let once = Arc::clone(&failed);
    set_hook(Some(Box::new(move |point| {
        match point == "look at the list" && !once.swap(true, Ordering::SeqCst) {
            true => Err(std::io::Error::other("the disk")),
            false => Ok(()),
        }
    })));
    let why = d.start_service(SLUG).await;
    set_hook(None);
    assert!(failed.load(Ordering::SeqCst));
    assert!(why.unwrap_err().contains("the disk"));
    assert!(home.list() == before, "the entry changed");
    d.start_service(SLUG).await.unwrap();
    let got = home.environment().await;
    assert_eq!(got, ["OWN_SETTING=mine"]);
    assert!(!home.list().contains(&key()));
    app.close().await;
}

/// Whether the last takeover ended cannot be read, and a moment later it can. Nothing starts by an
/// entry that nobody looked through because of that, and the next try starts it without the logins.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_starts_while_nobody_can_tell_that_it_may() {
    static ROUNDS: AtomicUsize = AtomicUsize::new(0);
    static FREE: AtomicBool = AtomicBool::new(false);
    let mut home = Home::new();
    home.docker.set_down(true);
    let first = home.session(async |app| {
        app.deploy(Choice::default()).await.unwrap();
        home.environment().await;
        home.pid()
    });
    end(&first).await;
    home.add_the_login();
    let before = home.list();
    // The rounds of the app itself do nothing here: the first one finds the service taken, and the
    // second one waits.
    home.round = Duration::from_millis(100);
    home.each_round = |_, what| {
        if what == "programs" && ROUNDS.fetch_add(1, Ordering::SeqCst) == 1 {
            // Another thread takes over the timers and the other tasks of this one. Without that
            // the test could wait for a timer that nobody looks at.
            tokio::task::block_in_place(|| {
                let late = Instant::now() + LONG;
                while !FREE.load(Ordering::SeqCst) && Instant::now() < late {
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
        }
    };
    let held = ServiceLocks::new(home.path()).try_lock(SLUG).unwrap();
    let app = home.open();
    // The round goes on when the test ends, also when it fails.
    struct GoOn;
    impl Drop for GoOn {
        fn drop(&mut self) {
            FREE.store(true, Ordering::SeqCst);
        }
    }
    let go_on = GoOn;
    until("the second round", || ROUNDS.load(Ordering::SeqCst) == 2).await;
    drop(held);
    let d = &app.desktop;
    // Only the first read fails.
    let fails = || {
        let mut failed = false;
        set_hook(Some(Box::new(move |point| {
            match point == "look at takeover.json" && !std::mem::replace(&mut failed, true) {
                true => Err(std::io::Error::other("the disk")),
                false => Ok(()),
            }
        })));
    };
    for _ in 0..2 {
        fails();
        d.native.look_after().await;
        set_hook(None);
        assert!(home.list() == before, "the entry changed");
        assert_eq!(home.status(), "stopped", "a round started it");
        let errors = app.events.errors();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("the disk"), "{errors:?}");
    }
    for what in ["start", "restart", "deploy"] {
        fails();
        let done = match what {
            "start" => d.start_service(SLUG).await,
            "restart" => d.restart_service(SLUG).await,
            _ => app.deploy(Choice::default()).await,
        };
        set_hook(None);
        assert!(done.expect_err(what).contains("the disk"), "{what}");
        assert!(home.list() == before, "{what}: the entry changed");
        assert_eq!(home.status(), "stopped", "{what}");
    }
    d.native.look_after().await;
    let pid = home.pid();
    assert!(alive(&pid) && home.status() == "running");
    assert_eq!(home.environment().await, [""; 0]);
    assert!(!home.list().contains(&key()));
    // What runs goes on.
    fails();
    d.native.look_after().await;
    set_hook(None);
    assert!(alive(&pid) && home.status() == "running");
    drop(go_on);
    app.close().await;
}

/// Who waits for another change of the service reads that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_that_waits_says_so() {
    let home = Home::new();
    home.docker.set_down(true);
    let app = home.open();
    app.deploy(Choice::default()).await.unwrap();
    let held = ServiceLocks::new(home.path()).try_lock(SLUG).unwrap();
    let desktop = app.desktop.clone();
    let stop = tokio::spawn(async move { desktop.stop_service(SLUG).await });
    app.waits("Program").await;
    assert_eq!(home.status(), "running");
    drop(held);
    stop.await.unwrap().unwrap();
    assert_eq!(home.status(), "stopped");
    app.close().await;
}

/// The list must have a program before it runs, and only this app can do that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_without_its_own_program_starts_none() {
    let mut home = Home::new();
    home.gate = Gate::Missing("it is gone".to_owned());
    home.docker.set_down(true);
    let app = home.open();
    let why = app.deploy(Choice::default()).await.unwrap_err();
    assert!(why.contains("it is gone"), "{why}");
    assert_eq!(home.row(), None);
    assert!(app.desktop.native.names().unwrap().is_empty(), "it ran");
    app.close().await;
}

/// The rule of the firewall comes only with a yes of the user, is for this program only, and goes
/// away with the service. After a no nothing runs, and the user reads why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_rule_of_the_firewall_needs_a_yes() {
    let mut home = Home::new();
    let windows = Arc::new(FakeFirewallHost::default());
    home.windows = Some(Arc::clone(&windows));
    home.docker.set_down(true);
    let app = home.open();
    let d = &app.desktop;
    let step = d.deploys.admin_step(SLUG).await.unwrap();
    assert!(step.needed, "{step:?}");

    app.deploy(Choice::default()).await.unwrap_err();
    assert!(windows.scripts.lock().unwrap().is_empty(), "nobody agreed");
    let agreed = || Choice {
        approval: Some(step.clone()),
        ..Choice::default()
    };
    *windows.elevate_error.lock().unwrap() = Some(ElevatedError {
        exit_code: Some(EXIT_CANCELLED),
        message: "no".to_owned(),
    });
    let why = app.deploy(agreed()).await.unwrap_err();
    assert!(why.contains("you chose No"), "{why}");
    assert!(app.events.errors().contains(&why), "nobody was told");
    assert_eq!(windows.scripts.lock().unwrap().len(), 1, "it was not asked");
    assert_eq!(home.row(), None);
    assert!(d.native.names().unwrap().is_empty(), "it ran");

    *windows.elevate_error.lock().unwrap() = None;
    app.deploy(agreed()).await.unwrap();
    assert_eq!(home.status(), "running");
    let rules = windows.rules.lock().unwrap().clone();
    assert_eq!(rules.len(), 1);
    let rule = rules.values().next().unwrap();
    assert!(
        Path::new(&rule.program).starts_with(home.path()),
        "{rule:?}"
    );
    // A deploy that ends here leaves the entry from before, without the logins that it had.
    home.add_the_login();
    let ours = std::mem::take(&mut *windows.rules.lock().unwrap());
    app.deploy(Choice::default()).await.unwrap_err();
    assert!(!home.list().contains(&key()), "a refused deploy keeps it");
    *windows.rules.lock().unwrap() = ours;
    d.restart_service(SLUG).await.unwrap();
    let asked = RemovalRequest::default();
    d.remove_service_report(SLUG, &asked).await.unwrap();
    assert!(windows.rules.lock().unwrap().is_empty());
    app.close().await;
}

/// A program that needs a rule of the firewall gets the service types of the catalog too, and nobody
/// is asked for the rule again. While the rule is missing, the program runs on as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_service_types_need_the_rule_of_the_firewall() {
    let mut home = Home::new();
    let windows = Arc::new(FakeFirewallHost::default());
    home.windows = Some(Arc::clone(&windows));
    home.docker.set_down(true);
    let app = home.open();
    let step = app.desktop.deploys.admin_step(SLUG).await.unwrap();
    let agreed = Choice {
        approval: Some(step),
        ..Choice::default()
    };
    app.deploy(agreed).await.unwrap();
    let first = home.pid();
    app.close().await;

    let rule = std::mem::take(&mut *windows.rules.lock().unwrap());
    assert_eq!(rule.len(), 1);
    home.command = "run --active-services=one,two";
    // Nobody cuts the log while no app is open.
    let log = home.path().join("native/program/log");
    let log_len = || std::fs::metadata(&log).map_or(0, |m| m.len());
    let file = std::fs::OpenOptions::new().append(true).open(&log);
    file.unwrap().set_len(4 << 20).unwrap();
    let app = home.open();
    // A look leaves out a service whose lock another one has, as the first round of the app.
    let look_until = async |what: &str, is: &dyn Fn() -> bool| {
        let late = Instant::now() + LONG;
        while !is() {
            assert!(Instant::now() < late, "no {what}");
            app.desktop.native.look_after().await;
        }
    };
    let told = || app.events.errors();
    look_until("word of the rule", &|| !told().is_empty()).await;
    assert!(told()[0].contains("Firewall"), "{:?}", told());
    look_until("shorter log", &|| log_len() < 4 << 20).await;
    assert!(home.list().contains("firewallBlock"));
    assert!(!home.list().contains("--active-services"));
    assert_eq!(
        (home.status(), home.pid()),
        ("running".to_owned(), first.clone())
    );

    *windows.rules.lock().unwrap() = rule;
    look_until("new process", &|| home.pid() != first).await;
    assert!(home.list().contains("--active-services=one,two"));
    assert_eq!(home.status(), "running");
    assert_eq!(windows.scripts.lock().unwrap().len(), 1, "it asked again");
    app.close().await;
}

/// Somebody deletes the rule of the firewall, and then the program ends. The app does not start it
/// without the rule, says so once, and starts it when the rule is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_program_whose_rule_was_deleted_waits_for_it() {
    let mut home = Home::new();
    let windows = Arc::new(FakeFirewallHost::default());
    home.windows = Some(Arc::clone(&windows));
    home.docker.set_down(true);
    let app = home.open();
    let step = app.desktop.deploys.admin_step(SLUG).await.unwrap();
    let agreed = Choice {
        approval: Some(step),
        ..Choice::default()
    };
    app.deploy(agreed).await.unwrap();
    let noted = || recorded(home.path(), SLUG, "start_error").len();
    let look_until = async |what: &str, is: &dyn Fn() -> bool| {
        let late = Instant::now() + LONG;
        while !is() {
            assert!(Instant::now() < late, "no {what}");
            app.desktop.native.look_after().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    // The second time is a new failure, although its reason is the same.
    for times in 1..=2 {
        let before = home.pid();
        let rule = std::mem::take(&mut *windows.rules.lock().unwrap());
        assert_eq!(rule.len(), 1);
        kill(&before);
        look_until("word of the rule", &|| noted() >= times).await;
        let reads = || windows.reads.lock().unwrap().len();
        let enough = reads() + 3;
        look_until("further try", &|| reads() >= enough).await;
        assert_eq!(noted(), times, "each round notes it again");
        assert!(!alive(&home.pid()), "it runs without the rule");
        *windows.rules.lock().unwrap() = rule;
        look_until("new process", &|| {
            home.pid() != before && home.status() == "running"
        })
        .await;
        look_until("supervisor", &|| alive(&home.pid())).await;
        app.desktop.native.look_after().await;
    }
    assert_eq!(windows.scripts.lock().unwrap().len(), 1, "it asked again");
    let told = app.events.errors();
    assert_eq!(told.len(), 1, "{told:?}");
    app.close().await;
}

/// The firewall of Windows answers slowly, and the thread of the deploy waits for it. A stop by the
/// user is in the list all the same before that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_is_saved_while_the_firewall_is_read() {
    let mut home = Home::new();
    home.windows = Some(Arc::new(FakeFirewallHost::default()));
    home.docker.set_down(true);
    let app = home.open();
    let d = &app.desktop;
    let agreed = Choice {
        approval: Some(d.deploys.admin_step(SLUG).await.unwrap()),
        ..Choice::default()
    };
    app.deploy(agreed).await.unwrap();
    let old = home.pid();
    let wish = || {
        let list: serde_json::Value = serde_json::from_str(&home.list()).unwrap();
        list["entries"][SLUG]["desired"].clone()
    };
    assert_eq!(wish(), "running");

    let (tell, reads) = std::sync::mpsc::channel();
    let (free, freed) = std::sync::mpsc::channel::<()>();
    *home.during_a_read.lock().unwrap() = Some(Box::new(move || {
        tell.send(()).unwrap();
        let _ = freed.recv_timeout(Duration::from_secs(60));
    }));
    let deploys = Arc::clone(&d.deploys);
    let login = BTreeMap::from([("API_KEY".to_owned(), key())]);
    let again = async move { deploys.deploy(SLUG, &login, Choice::default()).await };
    let again = tokio::spawn(again);
    until("the read of the rule", || reads.try_recv().is_ok()).await;
    let desktop = d.clone();
    let stop = tokio::spawn(async move { desktop.stop_service(SLUG).await });
    let late = Instant::now() + Duration::from_secs(5);
    while Instant::now() < late && wish() == "running" {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(wish(), "stopped", "while the rule was still read");
    assert!(alive(&old));
    free.send(()).unwrap();
    let why = again.await.unwrap().unwrap_err();
    assert_eq!(why, say("go.runtime.start.stopped", &[]));
    stop.await.unwrap().unwrap();
    assert_eq!(
        (wish(), home.status()),
        (json!("stopped"), "stopped".into())
    );
    assert!(!alive(&old));
    assert_eq!(app.events.errors(), [""; 0]);
    app.close().await;
}

/// The user says yes to the rule of the firewall, and has stopped the first deploy meanwhile. The
/// rule is there, so the service stays as a stopped one, and its removal takes the rule away.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_of_the_firewall_never_stays_without_its_service() {
    let mut home = Home::new();
    let windows = Arc::new(FakeFirewallHost::default());
    home.windows = Some(Arc::clone(&windows));
    home.docker.set_down(true);
    let app = home.open();
    let d = &app.desktop;
    let step = d.deploys.admin_step(SLUG).await.unwrap();
    let agreed = Choice {
        approval: Some(step),
        ..Choice::default()
    };
    let (tell, stopping) = std::sync::mpsc::channel();
    let (desktop, events, on) = (d.clone(), Arc::clone(&app.events), Handle::current());
    *home.during.lock().unwrap() = Some(Box::new(move || {
        let stop = on.spawn(async move { desktop.stop_service(SLUG).await });
        tell.send(stop).unwrap();
        let waiting = say("go.runtime.lock.waiting", &[("name", "Program")]);
        let late = Instant::now() + Duration::from_secs(60);
        while !events.said().contains(&waiting) {
            assert!(Instant::now() < late, "nobody stops it");
            std::thread::sleep(Duration::from_millis(5));
        }
    }));
    let why = app.deploy(agreed).await.unwrap_err();
    assert_eq!(why, say("go.runtime.start.stopped", &[]));
    let stop = stopping.try_recv().expect("the user was not asked");
    stop.await.unwrap().unwrap();
    assert_eq!(windows.rules.lock().unwrap().len(), 1);
    assert_eq!(home.status(), "stopped");
    d.native.look_after().await;
    assert_eq!(home.status(), "stopped");
    assert!(!home.path().join("native/program/program.env").exists());
    assert_eq!(app.events.errors(), [""; 0]);
    let asked = RemovalRequest::default();
    d.remove_service_report(SLUG, &asked).await.unwrap();
    assert!(windows.rules.lock().unwrap().is_empty(), "the rule stays");
    assert_eq!(home.row(), None);
    app.close().await;
}

const MYST: &str = "mysterium";
const VOLUME: &str = "mysterium-data";

fn mystnodes(home: &Home) -> Started {
    mystnodes_with(home, home.parts())
}

fn mystnodes_with(home: &Home, mut parts: cashpilot_desktop_start::Parts) -> Started {
    let (os, arch) = go_os_arch();
    let binary = json!({
        "os": os, "arch": arch, "url": format!("{SOURCE}one"),
        "sha256": digest(&program("one")), "archive": "none", "bin": "myst",
    });
    let yml = include_str!("../../../../services/bandwidth/mysterium.yml");
    only_program(&mut parts, MYST, yml, binary, "run", &json!([]));
    let first = Computer::default().first_start(home.path());
    assert_eq!(first.state, TakeoverState::Done, "{}", first.detail);
    let app = with_parts(parts);
    app.desktop
        .start(options(home.path(), false), &Handle::current(), &a_turn())
        .unwrap();
    app
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restored_mystnodes_volume_needs_consent_before_either_runtime_starts() {
    let home = Home::new();
    home.docker.add_volume(VOLUME);
    let app = mystnodes(&home);
    let deploys = &app.desktop.deploys;
    let step = deploys.admin_step(MYST).await.unwrap();
    assert!(step.needed && step.kind == "mystnodes-volume", "{step:?}");
    assert!(!step.volume_id.is_empty());
    assert!(home.docker.asked("/volumes/mysterium-data"));
    let denied = deploys
        .deploy(MYST, &BTreeMap::new(), Choice::default())
        .await;
    assert!(denied.is_err());
    app.close().await;
    let app = mystnodes(&home);
    app.in_order().await;
    assert_eq!(app.desktop.deploys.admin_step(MYST).await.unwrap(), step);
    assert!(home.docker.created("cashpilot-mysterium").is_none());
    assert_eq!(*home.source.0.lock().unwrap(), 0);
    assert!(home.docker.id("cashpilot-mysterium").is_none());
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mystnodes_cannot_choose_a_new_identity_if_the_volume_check_fails() {
    let home = Home::new();
    let app = mystnodes(&home);
    home.docker.refuse("/volumes/mysterium-data");
    assert!(app.desktop.deploys.admin_step(MYST).await.is_err());
    home.docker.refuse_nothing();
    home.docker.refuse("/_ping");
    assert!(app.desktop.deploys.admin_step(MYST).await.is_err());
    assert_eq!(*home.source.0.lock().unwrap(), 0);
    assert!(home.docker.id("cashpilot-mysterium").is_none());
    app.close().await;
}

/// The native identity lock belongs under HOME. Give each test its own home
/// without changing the environment of the other tests in this process.
fn in_private_home() -> bool {
    let test = std::thread::current();
    let name = test.name().unwrap();
    if std::env::var("CASHPILOT_MYST_TEST").as_deref() == Ok(name) {
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env("HOME", home.path())
        .env("CASHPILOT_MYST_TEST", name)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success() && out.contains("1 passed"),
        "{out}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mystnodes_installs_without_an_identity_question_when_docker_is_not_installed() {
    if !in_private_home() {
        return;
    }
    use cashpilot_docker_engine::{DockerEngine, ResolveEnv};
    let home = Home::new();
    let mut parts = home.parts();
    parts.engine = DockerEngine::found_in(ResolveEnv {
        default_socket: home.path().join("missing.sock"),
        ..ResolveEnv::default()
    });
    let app = mystnodes_with(&home, parts);
    assert_eq!(app.runtime_status().await.reason, "not-installed");
    let deploys = &app.desktop.deploys;
    assert!(!deploys.admin_step(MYST).await.unwrap().needed);
    let saved = deploys
        .deploy(MYST, &BTreeMap::new(), Choice::default())
        .await
        .unwrap();
    app.desktop.stop_service(MYST).await.unwrap();
    assert_eq!(saved.runtime, "native");
    assert_eq!(saved.status, "running");
    assert_eq!(*home.source.0.lock().unwrap(), 1);
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreachable_docker_requires_consent_before_installing_native_mystnodes() {
    if !in_private_home() {
        return;
    }
    let home = Home::new();
    home.docker.set_down(true);
    let app = mystnodes(&home);
    let deploys = &app.desktop.deploys;
    let step = deploys.admin_step(MYST).await.unwrap();
    assert!(step.needed && step.kind == "mystnodes-offline", "{step:?}");
    assert!(
        deploys
            .deploy(MYST, &BTreeMap::new(), Choice::default())
            .await
            .is_err()
    );
    assert_eq!(*home.source.0.lock().unwrap(), 0);
    let choice = Choice {
        approval: Some(step),
        ..Choice::default()
    };
    home.docker.set_down(false);
    home.docker.add_volume(VOLUME);
    assert!(
        deploys
            .deploy(MYST, &BTreeMap::new(), choice.clone())
            .await
            .is_err()
    );
    assert!(home.docker.created(NODE).is_none());
    assert_eq!(*home.source.0.lock().unwrap(), 0);
    home.docker.set_down(true);
    let saved = deploys
        .deploy(MYST, &BTreeMap::new(), choice)
        .await
        .unwrap();
    app.desktop.stop_service(MYST).await.unwrap();
    assert_eq!(saved.runtime, "native");
    assert_eq!(saved.status, "running");
    assert_eq!(*home.source.0.lock().unwrap(), 1);
    assert!(home.docker.created(NODE).is_none());
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopped_mystnodes_container_must_be_removed_without_deleting_its_volume() {
    let home = Home::new();
    home.docker.add_volume(VOLUME);
    let app = mystnodes(&home);
    app.in_order().await;
    home.docker.add(NODE, MYST, "exited", json!({}));
    let why = app.desktop.deploys.admin_step(MYST).await.unwrap_err();
    assert_eq!(why, say("go.runtime.mystnodes.container", &[]));
    assert_eq!(home.docker.status(NODE).as_deref(), Some("exited"));
    assert_eq!(home.docker.volumes(), [VOLUME]);
    assert_eq!(*home.source.0.lock().unwrap(), 0);
    app.close().await;
}

const NODE: &str = "cashpilot-mysterium";

/// A synthetic keystore, with no usable key or real node.
fn node_archive(id: &str, selected: &str) -> Vec<u8> {
    node_archive_with(id, selected, &[])
}

/// The same with more files, each of them no text.
fn node_archive_with(id: &str, selected: &str, no_text: &[&str]) -> Vec<u8> {
    let mut tar = cashpilot_desktop_native::tar::Writer::new();
    tar.dir("keystore/", 0o700, 0);
    let key = json!({"address": id, "crypto": {"ciphertext": "fixture"}});
    tar.file(
        "keystore/UTC--fixture",
        &serde_json::to_vec(&key).unwrap(),
        0o600,
        0,
        0,
    );
    let remember = json!({"identity": {"address": format!("0x{selected}")}});
    tar.file(
        "keystore/remember.json",
        &serde_json::to_vec(&remember).unwrap(),
        0o600,
        0,
        0,
    );
    for name in no_text {
        let path = format!("keystore/{name}");
        tar.file(&path, &[0xff, 0xfe], 0o600, 0, 0);
    }
    tar.finish()
}

/// The same rule as for a node on the host: only a key file and `remember.json` must be text.
#[test]
fn a_file_that_is_no_text_hides_a_restored_identity_only_when_it_should_hold_one() {
    use cashpilot_desktop_runtime::handover::native_node::restored_mystnodes_identity;
    let id = "a".repeat(40);
    let with = |name| restored_mystnodes_identity(&node_archive_with(&id, &id, &[name]));
    assert_eq!(with("Archive.zip"), Some(id.clone()));
    assert_eq!(with("UTC--second"), None);

    let mut tar = cashpilot_desktop_native::tar::Writer::new();
    let key = json!({"address": id, "crypto": {"ciphertext": "fixture"}}).to_string();
    tar.file("keystore/UTC--fixture", key.as_bytes(), 0o600, 0, 0);
    let mut damaged = cashpilot_desktop_native::tar::Writer::new();
    damaged.file("keystore/UTC--fixture", key.as_bytes(), 0o600, 0, 0);
    damaged.file("keystore/remember.json", &[0xff, 0xfe], 0o600, 0, 0);
    assert_eq!(restored_mystnodes_identity(&tar.finish()), Some(id));
    assert_eq!(restored_mystnodes_identity(&damaged.finish()), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restored_mystnodes_keeps_the_original_id_on_the_fenced_catalog_image() {
    use cashpilot_desktop_runtime::handover::native_node::restored_mystnodes_identity;
    let home = Home::new();
    home.docker.add_volume(VOLUME);
    let id = "a".repeat(40);
    let archive = node_archive(&id, &id);
    assert_eq!(restored_mystnodes_identity(&archive), Some(id));
    home.docker.keystore(archive);
    let app = mystnodes(&home);
    let deploys = &app.desktop.deploys;
    let step = deploys.admin_step(MYST).await.unwrap();
    let pin = app.desktop.services.get_service(MYST).unwrap().docker.image;
    assert!(pin.contains("@sha256:"));
    let mut choice = Choice {
        approval: Some(step),
        ..Choice::default()
    };
    for other in [pin.split('@').next().unwrap(), "other/myst:1"] {
        choice.image = Some(other.into());
        let error = deploys
            .deploy(MYST, &BTreeMap::new(), choice.clone())
            .await
            .unwrap_err();
        assert!(
            error.contains(&say("go.services.pinnedNetAdmin", &[("name", "MystNodes")])),
            "{error}"
        );
        assert!(home.docker.created(NODE).is_none());
    }
    choice.image = Some(pin.clone());
    let saved = deploys
        .deploy(MYST, &BTreeMap::new(), choice)
        .await
        .unwrap();
    assert!(saved.custom_image.is_empty());
    let made = home.docker.created(NODE).unwrap();
    assert_eq!(made["Image"], pin);
    assert_eq!(
        made["HostConfig"]["Mounts"],
        json!([{"Type":"volume","Source":VOLUME,
        "Target":"/var/lib/mysterium-node","VolumeOptions":{"NoCopy":true}}])
    );
    assert_eq!(home.docker.networks(NODE), ["cashpilot-isolated"]);
    let requests = home.docker.requests();
    let node = home.docker.id(NODE).unwrap();
    let asked = |suffix: &str| {
        requests
            .iter()
            .position(|r| r.contains(&format!("/containers/{node}/{suffix}")))
            .unwrap()
    };
    assert!(asked("archive") < asked("start"));
    assert_eq!(home.docker.status(NODE).as_deref(), Some("running"));
    assert_eq!(*home.source.0.lock().unwrap(), 0);
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_unreadable_or_mismatched_keystore_never_starts() {
    let home = Home::new();
    home.docker.add_volume(VOLUME);
    let app = mystnodes(&home);
    let deploys = &app.desktop.deploys;
    let approval = Some(deploys.admin_step(MYST).await.unwrap());
    let choice = Choice {
        approval,
        ..Choice::default()
    };
    for archive in [
        None,
        Some(vec![0; 1024]),
        Some(node_archive(&"a".repeat(40), &"b".repeat(40))),
    ] {
        if let Some(bytes) = archive {
            home.docker.keystore(bytes);
        }
        let before = home.docker.times("/archive?");
        let err = deploys
            .deploy(MYST, &BTreeMap::new(), choice.clone())
            .await
            .unwrap_err();
        assert!(
            err.contains(&say("go.runtime.mystnodes.unreadable", &[])),
            "{err}"
        );
        assert!(home.docker.times("/archive?") > before);
        assert!(home.docker.id(NODE).is_none());
        assert_eq!(home.docker.volumes(), [VOLUME]);
    }
    assert_eq!(*home.source.0.lock().unwrap(), 0);
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_or_busy_volume_invalidates_the_approval() {
    let home = Home::new();
    home.docker.add_volume(VOLUME);
    let app = mystnodes(&home);
    let deploys = &app.desktop.deploys;
    let approval = Some(deploys.admin_step(MYST).await.unwrap());
    let choice = Choice {
        approval,
        ..Choice::default()
    };
    home.docker.lose_volume(VOLUME);
    assert!(
        deploys
            .deploy(MYST, &BTreeMap::new(), choice.clone())
            .await
            .is_err()
    );
    home.docker.add_volume(VOLUME);
    home.docker.add(
        "other-node",
        "other",
        "running",
        json!({
        "HostConfig": {"Binds":["mysterium-data:/var/lib/mysterium-node"]}}),
    );
    assert!(deploys.admin_step(MYST).await.is_err());
    assert!(
        deploys
            .deploy(MYST, &BTreeMap::new(), choice)
            .await
            .is_err()
    );
    assert_eq!(*home.source.0.lock().unwrap(), 0);
    assert!(home.docker.created(NODE).is_none());
    app.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_local_mystnodes_container_blocks_the_restore_even_under_another_name() {
    let home = Home::new();
    home.docker.add_volume(VOLUME);
    let app = mystnodes(&home);
    let deploys = &app.desktop.deploys;
    let approval = Some(deploys.admin_step(MYST).await.unwrap());
    home.docker.add(
        "old-node",
        "other",
        "running",
        json!({
            "Image": "docker.io/mysteriumnetwork/myst:older",
            "HostConfig": {"Binds":["another-copy:/var/lib/mysterium-node"]}
        }),
    );
    let choice = Choice {
        approval,
        ..Choice::default()
    };
    assert!(
        deploys
            .deploy(MYST, &BTreeMap::new(), choice)
            .await
            .is_err()
    );
    assert_eq!(home.docker.status("old-node").as_deref(), Some("running"));
    assert!(home.docker.created(NODE).is_none());
    assert_eq!(*home.source.0.lock().unwrap(), 0);
    app.close().await;
}
