//! The window and the background helper use one data folder and one Docker, so what the app does
//! alone has to be alone in both.

mod support;

use cashpilot_desktop_services::lifecycle::DeployOptions;
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};
use support::docker::{AFTER, FakeDocker, LONG};
use support::*;
use tokio::io::{AsyncBufReadExt, BufReader};

const ENGINE: &str = "ENGINE-1";
const EARNER: &str = "cashpilot-earner";
const DATA: &str = "CASHPILOT_TEST_DATA";
const PORT: &str = "CASHPILOT_TEST_PORT";
/// How long nothing may happen while the other process is in the way.
const QUIET: Duration = Duration::from_secs(2);

/// The app in a process of its own. It ends with this.
struct Process {
    child: Child,
    to: ChildStdin,
    lines: std::sync::mpsc::Receiver<String>,
}

impl Process {
    fn new(docker: &FakeDocker, dir: &Path) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "the_other_process", "--nocapture"])
            .env(DATA, dir)
            .env(PORT, docker.port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = std::io::BufReader::new(child.stdout.take().unwrap());
        let (tell, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                // The harness of the tests can have written the start of the line.
                if let Some((_, said)) = line.split_once("@@") {
                    let _ = tell.send(said.to_owned());
                }
            }
        });
        let to = child.stdin.take().unwrap();
        Self { child, to, lines }
    }

    /// Wait until it has saved that the LAN fence is on. A start is refused when the settings
    /// change under it.
    async fn settled(&self, dir: &Path) {
        self.says("in order").await;
        until("the saved state of the fence", || {
            let saved = std::fs::read_to_string(dir.join("config.json"));
            saved.unwrap().contains("\"isolationOn\": true")
        })
        .await;
    }

    fn order(&mut self, what: &str) {
        writeln!(self.to, "{what}").unwrap();
    }

    /// Wait until it says something that begins with `what`.
    async fn says(&self, what: &str) -> String {
        let until = Instant::now() + LONG;
        loop {
            match self.lines.try_recv() {
                Ok(said) if said.starts_with(what) => return said,
                _ => assert!(
                    Instant::now() < until,
                    "the other process never said {what}"
                ),
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Not a test of its own: the app that [`Process`] starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_other_process() {
    let (Ok(dir), Ok(port)) = (std::env::var(DATA), std::env::var(PORT)) else {
        return;
    };
    let app = put_together(port.parse().unwrap());
    let opts = options(Path::new(&dir), false);
    app.desktop
        .start(opts, &tokio::runtime::Handle::current(), &a_turn())
        .unwrap();
    println!("@@ready");
    app.in_order().await;
    println!("@@in order");
    let mut orders = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(order)) = orders.next_line().await {
        let done = match order.split_once(' ') {
            None if order == "deploy" => {
                let (values, opts) = (BTreeMap::new(), DeployOptions::default());
                let deployed = app.desktop.services.deploy("earner", &values, opts);
                deployed.await.map(drop).map_err(|e| e.message)
            }
            None => {
                let cancel = app.cancellation_token();
                let checked = app.engines().lan_fence.reconcile(cancel).await;
                checked.map(drop).map_err(|e| e.to_string())
            }
            Some((who, many)) => (0..many.parse().unwrap()).try_for_each(|n: u32| {
                let (fence, name) = (&app.engines().lan_fence, format!("{who}-{n}"));
                loop {
                    match fence.mark_stopped(&name, true).map_err(|e| e.to_string()) {
                        // The other process writes without a pause, so this one can wait too long.
                        Err(e) if e.contains("is still running") => {}
                        done => return done.map(drop),
                    }
                }
            }),
        };
        println!("@@done {done:?}");
    }
}

/// The second process starts while the first one makes a new container. That deploy goes on, and
/// the new one stays.
#[tokio::test]
async fn a_second_process_leaves_a_deploy_of_the_first_alone() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    docker.add(EARNER, "earner", "running", made_by("attempt-0"));
    let mut first = Process::new(&docker, dir.path());
    first.says("in order").await;
    let create = "/containers/create?name=cashpilot-earner";
    docker.hold(create);
    first.order("deploy");
    docker.arrived(create).await;

    let from = docker.requests().len();
    let second = Process::new(&docker, dir.path());
    second.says("ready").await;
    // It looks at Docker, finds the container that was set aside, and does nothing to it.
    until("a look of the second process", || {
        docker.requests()[from..]
            .iter()
            .any(|r| r.contains("/containers/json"))
    })
    .await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(docker.changes(from), Vec::<String>::new());

    docker.let_go(create);
    assert_eq!(first.says("done").await, "done Ok(())");
    second.says("in order").await;
    let now = docker.names();
    assert_eq!(now.len(), 1, "{now:?}");
    assert!(docker.id(EARNER).unwrap().starts_with("made-"), "{now:?}");
    assert_eq!(now[EARNER], "running");
}

/// The process ends in the middle of a deploy. The next start of the app starts the version from
/// before, at whichever step it was.
#[tokio::test]
async fn a_deploy_that_was_cut_off_is_undone_at_the_next_start() {
    let create = format!("/containers/create?name={EARNER}");
    let start = format!("{AFTER}/start");
    for step in ["/rename", create.as_str(), start.as_str()] {
        let dir = tempfile::tempdir().unwrap();
        let docker = FakeDocker::new(ENGINE);
        docker.add(EARNER, "earner", "running", made_by("attempt-0"));
        let mut first = Process::new(&docker, dir.path());
        first.says("in order").await;
        docker.hold(step);
        first.order("deploy");
        docker.arrived(step).await;
        first.kill();

        let app = support::start(&docker, dir.path(), false);
        app.in_order().await;
        let now = docker.names();
        assert_eq!(
            docker.id(EARNER).unwrap(),
            format!("id-{EARNER}"),
            "{step}: {now:?}"
        );
        assert_eq!(now[EARNER], "running", "{step}: {now:?}");
        assert_eq!(now.len(), 1, "{step}: {now:?}");
        let bell = app.bell().await;
        assert!(bell.contains(EARNER), "{step}: {bell}");
        app.close().await;
    }
}

/// Two processes check the LAN fence: one of them at a time, from the look at the network to the
/// end.
#[tokio::test]
async fn two_processes_check_the_fence_one_after_the_other() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let first = Process::new(&docker, dir.path());
    let helper = "/wait?condition";
    docker.hold(helper);
    first.settled(dir.path()).await;
    docker.arrived(helper).await;

    // Its own first check waits too, not only the one that is ordered.
    let from = docker.requests().len();
    let mut second = Process::new(&docker, dir.path());
    second.says("in order").await;
    second.order("fence");
    tokio::time::sleep(QUIET).await;
    let looked = || {
        let all = docker.requests();
        all[from..].iter().any(|r| r.contains("/networks"))
    };
    assert!(!looked(), "{:#?}", &docker.requests()[from..]);
    docker.let_go(helper);
    assert_eq!(second.says("done").await, "done Ok(())");
    assert!(looked(), "the check of the second process never came");
}

/// Both write the list of what the user stopped, and no entry is lost.
#[tokio::test]
async fn two_processes_write_the_list_of_stops_together() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new(ENGINE);
    let one = Process::new(&docker, dir.path());
    one.settled(dir.path()).await;
    let two = Process::new(&docker, dir.path());
    two.says("in order").await;
    let mut both = [one, two];
    both[0].order("one 200");
    both[1].order("two 200");
    for p in &both {
        assert_eq!(p.says("done").await, "done Ok(())");
    }
    let list = std::fs::read_to_string(dir.path().join("data/fence_gated_stopped")).unwrap();
    assert_eq!(list.lines().count(), 400);
}
