//! What the window calls for a service without Docker, on every system, Windows too. The program
//! of the service is this file under another name, and never a real node. There is no harness of
//! the tests, because `main` handles the flag that starts a program first, as the one of the app
//! does.

mod support;

use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_earnings::DesktopOverlay;
use cashpilot_desktop_native::firewall::{HostFirewall, NoWindowsFirewall};
use cashpilot_desktop_native::native::{
    Downloader, Gate, NATIVE_GATE_FLAG, go_os_arch, run_native_gate,
};
use cashpilot_desktop_runtime::fault::set_hook;
use cashpilot_desktop_runtime::process_probe::{is_pid_alive, signal_pid};
use cashpilot_desktop_runtime::takeover::TakeoverState;
use cashpilot_desktop_services::DesktopCatalogProvider;
use cashpilot_desktop_services::lifecycle::RemovalRequest;
use cashpilot_desktop_start::Parts;
use cashpilot_desktop_start::deploy::Choice;
use cashpilot_desktop_start::native::NativeParts;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use support::docker::{FakeDocker, LONG};
use support::first_start::Computer;
use support::*;
use tokio::runtime::{Handle, Runtime};

const NODE: &str = "--test-node";
const MOST: Duration = Duration::from_secs(5 * 60);
const SLUG: &str = "program";
/// The folder of the app is in a user folder with an accent, a letter that no code page of Western
/// Europe has, and a space.
const USER: &str = "Bego\u{f1}a \u{141}ukasz ";
/// The program notes each of its processes here.
const RAN: &str = "ran";
const YML: &str = r#"
name: Program
slug: program
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/program:1
"#;

struct ItselfAsProgram;

impl Downloader for ItselfAsProgram {
    fn get<'a>(&'a self, _: &'a str, _: u64) -> BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
        Box::pin(async { Ok((200, itself())) })
    }
}

fn itself() -> Vec<u8> {
    std::fs::read(std::env::current_exe().unwrap()).unwrap()
}

/// The program of the service: it stays, but never longer than two minutes.
fn the_program() {
    let own = std::env::current_exe().unwrap();
    let mut ran = std::fs::OpenOptions::new();
    let ran = ran.create(true).append(true);
    let mut ran = ran.open(own.ancestors().nth(3).unwrap().join(RAN)).unwrap();
    let line = format!("{}\n", std::process::id());
    ran.write_all(line.as_bytes()).unwrap();
    std::thread::sleep(Duration::from_secs(120));
}

/// A data folder on a computer without Docker. The programs in it end with the test.
struct Home {
    dir: tempfile::TempDir,
    docker: FakeDocker,
}

impl Home {
    fn new() -> Self {
        let docker = FakeDocker::new("ENGINE-1");
        docker.set_down(true);
        let dir = tempfile::Builder::new().prefix(USER).tempdir().unwrap();
        Self { dir, docker }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn parts(&self) -> Parts {
        let mut parts = parts(self.docker.port, Arc::new(keychain()));
        let (os, arch) = go_os_arch();
        parts.catalog = Arc::new(catalog(&json!({
            "os": os, "arch": arch, "url": "https://example.invalid/program",
            "sha256": digest(&itself()), "archive": "none", "bin": "program.exe",
        })));
        parts.native = NativeParts {
            platform: (os.to_owned(), arch.to_owned()),
            firewall: Arc::new(HostFirewall(NoWindowsFirewall)),
            downloader: Arc::new(ItselfAsProgram),
            gate: Gate::of_this_app(),
        };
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

    /// The status and the process of the row.
    fn row(&self) -> Option<(String, String)> {
        let row = "SELECT runtime, status, container_id FROM deployments WHERE slug = ?1";
        let row = db(self.path()).query_row(row, [SLUG], |r| {
            Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?))
        });
        let (runtime, status, pid) = row.ok()?;
        assert_eq!(runtime, "native");
        Some((status, pid))
    }

    /// The processes that ran.
    fn ran(&self) -> Vec<i32> {
        let text = std::fs::read_to_string(self.path().join(RAN)).unwrap_or_default();
        text.lines().map(|pid| pid.parse().unwrap()).collect()
    }

    /// What the list says that the service shall do.
    fn wish(&self) -> String {
        let list = std::fs::read(self.path().join("native/state.json")).unwrap();
        let list: serde_json::Value = serde_json::from_slice(&list).unwrap();
        list["entries"][SLUG]["desired"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn there(&self) -> Vec<i32> {
        let ran = self.ran().into_iter();
        ran.filter(|pid| is_pid_alive(*pid)).collect()
    }

    /// A new process runs, no other one is there, and the row has it.
    async fn a_new_one_runs(&self, before: usize) {
        until("the new program", || self.ran().len() > before).await;
        let ran = self.ran();
        assert_eq!(ran.len(), before + 1, "{ran:?}");
        assert_eq!(self.there(), ran[before..]);
        let row = ("running".to_owned(), ran[before].to_string());
        assert_eq!(self.row(), Some(row));
    }

    /// None is there, and none comes back when the app looks after its services.
    async fn none_runs(&self, app: &Started) {
        let ran = self.ran().len();
        app.desktop.native.look_after().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(self.there(), [0; 0]);
        assert_eq!(self.ran().len(), ran, "it came back");
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for pid in self.there() {
            let _ = signal_pid(pid as u32, true);
        }
    }
}

fn catalog(binary: &serde_json::Value) -> DesktopCatalogProvider {
    let file = format!("{SLUG}.yml");
    let files = [(PathBuf::from(&file), YML.as_bytes())];
    let catalog = cashpilot_catalog::Catalog::load_entries(files, None).unwrap();
    assert!(catalog.diagnostics().is_empty());
    let overlay = tempfile::tempdir().unwrap();
    // JSON is YAML too.
    let native = json!({"native": {"binaries": [binary], "command": NODE, "env": []}});
    std::fs::write(overlay.path().join(file), native.to_string()).unwrap();
    let overlay = DesktopOverlay::load(overlay.path(), &catalog).unwrap();
    DesktopCatalogProvider::with_overlay(Arc::new(catalog), overlay)
}

fn digest(data: &[u8]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Everything that the user does with a service in the window. The program goes on without the
/// app, and the next app stops this one and starts no second.
async fn the_window_starts_stops_and_removes_a_program() {
    let home = Home::new();
    let app = home.open();
    let d = &app.desktop;
    let login = BTreeMap::new();
    let deployed = d.deploys.deploy(SLUG, &login, Choice::default());
    deployed.await.unwrap();
    home.a_new_one_runs(0).await;

    d.stop_service(SLUG).await.unwrap();
    home.none_runs(&app).await;
    assert_eq!(home.row().unwrap().0, "stopped");
    d.start_service(SLUG).await.unwrap();
    home.a_new_one_runs(1).await;
    d.restart_service(SLUG).await.unwrap();
    home.a_new_one_runs(2).await;
    assert_eq!(app.events.errors(), [""; 0]);
    app.close().await;
    drop(app);
    assert_eq!(home.there(), home.ran()[2..], "it goes on without the app");

    let app = home.open();
    let d = &app.desktop;
    d.native.look_after().await;
    assert_eq!(home.there(), home.ran()[2..], "it is the same one");
    d.stop_service(SLUG).await.unwrap();
    home.none_runs(&app).await;
    d.start_service(SLUG).await.unwrap();
    home.a_new_one_runs(3).await;
    let asked = RemovalRequest::default();
    d.plan_service_removal(SLUG).await.unwrap();
    d.remove_service_report(SLUG, &asked).await.unwrap();
    home.none_runs(&app).await;
    assert_eq!(home.row(), None);
    assert!(!home.path().join("native").join(SLUG).exists());
    assert!(d.native.names().unwrap().is_empty());
    assert_eq!(app.events.errors(), [""; 0]);
    app.close().await;
}

/// The user stops the service while an update has ended the old program and the new one waits for
/// its "go". The stop itself has to wait for the update. So the update saves it, before anybody else
/// gets the service and starts it again.
async fn a_stop_during_an_update_is_saved() {
    let home = Home::new();
    let app = home.open();
    let login = BTreeMap::new();
    let deploy = || app.desktop.deploys.deploy(SLUG, &login, Choice::default());
    deploy().await.unwrap();
    home.a_new_one_runs(0).await;

    // The stop waits here, before it asks for the lock.
    let (free, freed) = std::sync::mpsc::channel::<()>();
    let (waits, waiting) = std::sync::mpsc::channel();
    let (tell, stopping) = std::sync::mpsc::channel();
    let (desktop, on) = (app.desktop.clone(), Handle::current());
    let own = on.clone();
    let mut stop = Some(move || {
        set_hook(Some(Box::new(move |point| {
            if point == "waits for program" {
                waits.send(()).unwrap();
                let _ = freed.recv_timeout(LONG);
            }
            Ok(())
        })));
        let done = own.block_on(desktop.stop_service(SLUG));
        set_hook(None);
        done
    });
    set_hook(Some(Box::new(move |point| {
        if point == "noted program"
            && let Some(stop) = stop.take()
        {
            tell.send(on.spawn_blocking(stop)).unwrap();
            waiting.recv_timeout(LONG).expect("nobody stops it");
        }
        Ok(())
    })));
    let done = deploy().await;
    set_hook(None);
    let wish = home.wish();
    app.desktop.native.look_after().await;
    let there = home.there();
    let _ = free.send(());
    let stopping = stopping
        .try_recv()
        .expect("the update did not get that far");
    let stopped = stopping.await.unwrap();

    assert_eq!(wish, "stopped", "the update did not save the stop");
    assert_eq!(there, [0; 0], "a round started it again");
    assert_eq!(done.unwrap_err(), say("go.runtime.start.stopped", &[]));
    stopped.unwrap();
    home.none_runs(&app).await;
    assert_eq!(home.ran().len(), 1, "the new program ran");
    app.desktop.start_service(SLUG).await.unwrap();
    home.a_new_one_runs(1).await;
    app.desktop.stop_service(SLUG).await.unwrap();
    home.none_runs(&app).await;
    app.close().await;
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some(NODE) => return the_program(),
        Some(NATIVE_GATE_FLAG) => std::process::exit(run_native_gate()),
        _ => {}
    }
    // No test hangs: it ends itself.
    std::thread::spawn(|| {
        std::thread::sleep(MOST);
        eprintln!("the tests take longer than {MOST:?}");
        std::process::exit(1);
    });
    let mut failed = 0;
    let mut test = |name: &str, test: &dyn Fn(&Runtime)| {
        println!("case {name}");
        let on = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();
        // In this thread, because the points of a start are told to one thread.
        let done = catch_unwind(AssertUnwindSafe(|| test(&on)));
        set_hook(None);
        on.shutdown_timeout(Duration::from_secs(5));
        failed += usize::from(done.is_err());
        println!(
            "test {name} ... {}",
            if done.is_ok() { "ok" } else { "FAILED" }
        );
    };
    test("the_window_starts_stops_and_removes_a_program", &|on| {
        on.block_on(the_window_starts_stops_and_removes_a_program());
    });
    test("a_stop_during_an_update_is_saved", &|on| {
        on.block_on(a_stop_during_an_update_is_saved());
    });
    println!("native_window: {} passed; {failed} failed", 2 - failed);
    std::process::exit(i32::from(failed > 0));
}
