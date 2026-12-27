//! A service without Docker from an earlier version to this one, and from the window to the
//! helper and back. Each has a process of its own here, and so has the program. This file has no
//! harness of the tests, because its `main` handles the flag that starts a program first, as the
//! one of the app does.

#[cfg(unix)]
mod support;

#[cfg(unix)]
mod tests {
    use crate::support::docker::{FakeDocker, LONG};
    use crate::support::first_start::Computer;
    use crate::support::*;
    use cashpilot_desktop_app::BoxFuture;
    use cashpilot_desktop_app::i18n::say;
    use cashpilot_desktop_native::firewall::{HostFirewall, NoWindowsFirewall};
    use cashpilot_desktop_native::native::{Downloader, go_os_arch};
    use cashpilot_desktop_runtime::fault::set_hook;
    use cashpilot_desktop_runtime::native_registry::LIST_WAIT;
    use cashpilot_desktop_runtime::takeover::{
        OsProcessTable, ProcProbe, ProcessTable, TakeoverOutcome, TakeoverState,
    };
    use cashpilot_desktop_runtime::turn::{HelperLock, WORK_WAIT, WorkTurn};
    use cashpilot_desktop_start::Parts;
    use cashpilot_desktop_start::deploy::Choice;
    use cashpilot_desktop_start::helper::{EndSignal, LogEvents, wait_for_the_work, work};
    use cashpilot_desktop_start::native::NativeParts;
    use cashpilot_desktop_start::program::{Answer, OwnProgram};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{BufRead, BufReader, Error, ErrorKind, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};

    const LIST: &str = include_str!("../../desktop-runtime/tests/support/mysterium_of_2x.json");
    const STATE: &str = "native/state.json";
    const PROGRAM: &str = "native/mysterium/myst";
    const KEYS: &str = ".mysterium/keystore";
    /// The program notes each start here, in the home folder that it sees.
    const STARTS: &str = ".mysterium/starts";
    /// Which of the two variables that the tests ask about the last start got, by name.
    const VARIABLES: &str = ".mysterium/variables";
    /// The login that the list of the earlier version has.
    const LOGIN: &str = "MYSTNODES_EMAIL";
    const ADDRESS: &str = "00112233445566778899aabbccddeeff00112233";
    /// The process ends hard while it takes over, before it stopped anything.
    const CUT_OFF: &str = "CASHPILOT_TEST_CUT_OFF";
    const UNREADABLE: &str = "CASHPILOT_TEST_UNREADABLE_LIST";
    const DATA: &str = "CASHPILOT_TEST_DATA";
    /// The catalog has the program of the earlier version, for this processor or only for
    /// [`ANOTHER`], and chooses its service types.
    const CHOOSES: &str = "CASHPILOT_TEST_CHOOSES_TYPES";
    const ANOTHER: &str = "another processor";
    const CHOSEN: &str = "--udp.ports=${UDP_PORTS} service --agreed-terms-and-conditions \
                          --active-services=data_transfer,dvpn,monitoring";
    /// What an order to the window came to.
    const ANSWER: &str = "answer: ";
    const YML: &str = r#"
name: MystNodes
slug: mysterium
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/myst:1
"#;

    /// This file under the name of the program: it stays longer than any
    /// test waits, but not for ever.
    pub fn the_program() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let keys = fs::read_dir(home.join(KEYS)).unwrap().count();
        let names = ["HOME", LOGIN].map(|name| std::env::var_os(name).map(|_| name));
        fs::write(home.join(VARIABLES), format!("{names:?}")).unwrap();
        let mut starts = fs::OpenOptions::new();
        let starts = starts.create(true).append(true).open(home.join(STARTS));
        // In one piece, for who reads meanwhile.
        let line = format!("{} {keys}\n", std::process::id());
        starts.unwrap().write_all(line.as_bytes()).unwrap();
        std::thread::sleep(2 * LONG);
    }

    /// The window or the helper on the folder of a [`Computer2x`].
    pub fn a_process(who: &str) {
        let dir = PathBuf::from(std::env::var_os(DATA).unwrap());
        match who {
            "the_helper" => the_helper(&dir),
            _ => the_window(&dir),
        }
    }

    struct NoDownload;

    impl Downloader for NoDownload {
        fn get<'a>(&'a self, _: &'a str, _: u64) -> BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
            panic!("the program is there")
        }
    }

    fn our_parts(docker: &FakeDocker) -> Parts {
        let mut parts = parts(docker.port, Arc::new(keychain()));
        let (os, arch) = go_os_arch();
        let mut binary = json!({
            "os": os, "arch": arch, "url": "https://example.com/myst", "sha256": "0".repeat(64),
            "archive": "none", "bin": "myst",
        });
        let (mut command, mut env) = ("run", json!([]));
        if let Ok(processor) = std::env::var(CHOOSES) {
            if processor == ANOTHER {
                binary["arch"] = json!(if arch == "arm64" { "amd64" } else { "arm64" });
            }
            let list: Value = serde_json::from_str(&LIST.replace("@PID@", "0")).unwrap();
            binary["sha256"] = list["entries"]["mysterium"]["sha256"].clone();
            command = CHOSEN;
            env = json!([{"key": "UDP_PORTS", "default": "23000:23029"}]);
        }
        only_program(&mut parts, "mysterium", YML, binary, command, &env);
        parts.native = NativeParts {
            platform: (os.to_owned(), arch.to_owned()),
            firewall: Arc::new(HostFirewall(NoWindowsFirewall)),
            downloader: Arc::new(NoDownload),
            ..NativeParts::product()
        };
        parts.round = Duration::from_millis(100);
        parts.each_round = |_, name| println!("{name}");
        parts
    }

    fn no_docker() -> FakeDocker {
        let docker = FakeDocker::new("ENGINE-1");
        docker.set_down(true);
        docker
    }

    /// Every process does this before it opens the folder, as the one of the app does.
    fn takes_over(dir: &Path) {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let cut_off = std::env::var_os(CUT_OFF).is_some();
        set_hook(Some(Box::new(move |point| {
            if cut_off && point.starts_with("write UTC--") {
                signal(std::process::id(), "-KILL");
            }
            Ok(())
        })));
        let done = on_this_computer(&home, dir);
        set_hook(None);
        assert_eq!(done.state, TakeoverState::Done, "{}", done.detail);
        println!("takeover done");
    }

    fn on_this_computer(home: &Path, dir: &Path) -> TakeoverOutcome {
        let mut processes = starts(home);
        processes.retain(|pid| signal(*pid, "-0"));
        let env = BTreeMap::from([("HOME".to_owned(), home.display().to_string())]);
        Computer { processes, env }.first_start(dir)
    }

    /// The process of each start until now. Every one of them saw the identity.
    fn starts(home: &Path) -> Vec<u32> {
        let all = fs::read_to_string(home.join(STARTS)).unwrap_or_default();
        let all = all.lines().map(|line| {
            let (pid, keys) = line.split_once(' ').unwrap();
            assert_eq!(keys, "1", "another identity");
            pid.parse().unwrap()
        });
        all.collect()
    }

    fn the_helper(dir: &Path) {
        let on = tokio::runtime::Runtime::new().unwrap();
        let docker = on.block_on(async { no_docker() });
        let signal = EndSignal::listen().unwrap();
        let lock = HelperLock::try_take(dir).unwrap().unwrap();
        let program = std::env::current_exe().unwrap();
        let mut program = OwnProgram::with(program, Duration::ZERO, |_| Answer::Works);
        loop {
            let turn = wait_for_the_work(dir, &lock, &signal, &mut program).unwrap();
            takes_over(dir);
            let (parts, opts) = (our_parts(&docker), options(dir, false));
            work(
                turn,
                parts,
                opts,
                Arc::new(LogEvents),
                &signal,
                &mut program,
            )
            .unwrap();
        }
    }

    fn the_window(dir: &Path) {
        let on = tokio::runtime::Runtime::new().unwrap();
        on.block_on(async {
            let docker = no_docker();
            let turn = WorkTurn::for_window(dir, WORK_WAIT, &|| false).unwrap();
            takes_over(dir);
            let app = with_parts(our_parts(&docker));
            let on = tokio::runtime::Handle::current();
            // The takeover succeeded. Only the first read by this window fails.
            let fails = std::env::var_os(UNREADABLE).is_some();
            let failed = Arc::new(AtomicBool::new(false));
            let once = Arc::clone(&failed);
            set_hook(Some(Box::new(move |point| {
                let now = fails && point == "read state.json" && !once.swap(true, Ordering::SeqCst);
                match now {
                    true => Err(Error::other("the disk")),
                    false => Ok(()),
                }
            })));
            let started = app.desktop.start(options(dir, false), &on, &turn);
            set_hook(None);
            assert_eq!(failed.load(Ordering::SeqCst), fails);
            started.unwrap();
            loop {
                let order = tokio::task::spawn_blocking(|| std::io::stdin().lines().next());
                let order = order.await.unwrap().and_then(Result::ok);
                let done = match order.as_deref() {
                    Some("restart") => app.desktop.restart_service("mysterium").await,
                    Some("deploy") => {
                        let deploys = &app.desktop.deploys;
                        let none = BTreeMap::new();
                        let done = deploys.deploy("mysterium", &none, Choice::default());
                        done.await.map(drop)
                    }
                    _ => break,
                };
                println!("{ANSWER}{done:?}");
            }
            app.close().await;
        });
    }

    struct Process {
        child: Child,
        to: ChildStdin,
        lines: Receiver<String>,
        taken: tokio::sync::watch::Receiver<bool>,
    }

    impl Process {
        async fn rounds(&self) {
            self.lines.try_iter().for_each(drop);
            // The third one begins after the second one is over. Each has the whole time.
            for round in ["a round", "a second round", "a third round"] {
                until(round, || self.lines.try_iter().any(|l| l == "programs")).await;
            }
        }

        async fn ask(&mut self, order: &str) -> String {
            writeln!(self.to, "{order}").unwrap();
            let answer = std::cell::OnceCell::new();
            until("an answer", || {
                let mut new = self.lines.try_iter();
                let new = new.find_map(|l| l.strip_prefix(ANSWER).map(str::to_owned));
                new.is_some_and(|new| answer.set(new).is_ok())
            })
            .await;
            answer.into_inner().unwrap()
        }

        async fn close(mut self) {
            writeln!(self.to, "close").unwrap();
            let late = Instant::now() + LONG;
            while self.child.try_wait().unwrap().is_none() {
                assert!(Instant::now() < late, "the window never ended");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// A computer on which the earlier version runs the program.
    struct Computer2x {
        _tmp: tempfile::TempDir,
        app: PathBuf,
        home: PathBuf,
    }

    impl Drop for Computer2x {
        fn drop(&mut self) {
            for pid in self.running() {
                signal(pid, "-KILL");
            }
        }
    }

    fn key_file() -> String {
        format!("UTC--2025-01-02T03-04-05.000000006Z--{ADDRESS}")
    }

    fn signal(pid: u32, name: &str) -> bool {
        let mut kill = Command::new("/bin/kill");
        let done = kill.args([name, &pid.to_string()]).stderr(Stdio::null());
        done.status().unwrap().success()
    }

    impl Computer2x {
        async fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(tmp.path()).unwrap();
            let (app, home) = (root.join("app"), root.join("home"));
            fs::create_dir_all(home.join(KEYS)).unwrap();

            fs::create_dir_all(app.join("data")).unwrap();
            fs::create_dir_all(app.join("native/mysterium")).unwrap();
            fs::write(app.join("config.json"), "{}").unwrap();
            let store = cashpilot_store_desktop::Store::open(app.join("data")).unwrap();
            store.close().unwrap();
            db(&app)
                .execute_batch(
                    "INSERT INTO deployments
                       (slug, container_id, name, image, status, runtime, created_at, updated_at)
                     VALUES ('mysterium', '', 'MystNodes', '', 'running', 'native', 'then', 'then')",
                )
                .unwrap();
            let program = app.join(PROGRAM);
            fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();

            let all = Self {
                _tmp: tmp,
                app,
                home,
            };
            all.set_identity(&"f".repeat(8));
            all.the_earlier_version_starts_it().await;
            all
        }

        fn starts(&self) -> Vec<u32> {
            starts(&self.home)
        }

        /// The ones that run now. One that has ended still has its number until its parent has
        /// asked for it, and then a signal says nothing.
        fn running(&self) -> Vec<u32> {
            Self::running_of(self.starts())
        }

        fn running_of(mut all: Vec<u32>) -> Vec<u32> {
            let table = OsProcessTable::new();
            all.retain(|pid| signal(*pid, "-0") && table.look(*pid) != ProcProbe::Gone);
            all
        }

        /// What the list says about the program.
        fn list(&self) -> Value {
            let list = fs::read(self.app.join(STATE)).unwrap();
            let mut list: Value = serde_json::from_slice(&list).unwrap();
            list["entries"]["mysterium"].take()
        }

        fn change_the_list(&self, change: impl FnOnce(&mut Value)) {
            let mut entry = self.list();
            change(&mut entry);
            let list = json!({"entries": {"mysterium": entry}});
            fs::write(self.app.join(STATE), list.to_string()).unwrap();
        }

        fn first_start(&self) -> TakeoverOutcome {
            on_this_computer(&self.home, &self.app)
        }

        /// The identity of the node, which has `sealed` in its key.
        fn set_identity(&self, sealed: &str) {
            let key = json!({
                "address": ADDRESS, "crypto": {"ciphertext": sealed}, "version": 3,
            });
            fs::write(self.home.join(KEYS).join(key_file()), key.to_string()).unwrap();
        }

        /// How many copies of the identity with `sealed` are kept.
        fn copies(&self, sealed: &str) -> usize {
            let all = fs::read_dir(self.app.join("backups")).into_iter().flatten();
            let all = all.map(|copy| fs::read_to_string(copy.unwrap().path().join(key_file())));
            all.filter(|key| key.as_ref().is_ok_and(|key| key.contains(sealed)))
                .count()
        }

        /// The earlier version starts the program and writes its list over the one that is there.
        async fn the_earlier_version_starts_it(&self) -> u32 {
            let before = self.starts().len();
            // Not a child of this process, as its end is waited for from outside.
            let mut shell = Command::new("/bin/sh");
            shell.args(["-c", "\"$0\" </dev/null >/dev/null 2>&1 &"]);
            let started = shell.arg(self.app.join(PROGRAM)).env("HOME", &self.home);
            assert!(started.status().unwrap().success());
            until("the program", || self.starts().len() > before).await;
            let pid = self.starts()[before];
            let ProcProbe::Alive(is) = OsProcessTable::new().probe(pid) else {
                panic!("it ended")
            };
            let list = LIST.replace("@APP@", self.app.to_str().unwrap());
            let mut list: Value =
                serde_json::from_str(&list.replace("@PID@", &pid.to_string())).unwrap();
            let entry = &mut list["entries"]["mysterium"];
            entry["createTime"] = json!(is.start_time_ms);
            let sum = entry["sha256"].as_str().unwrap().to_owned();
            let mark = self.app.join("native/mysterium/.verified-sha256");
            fs::write(mark, sum).unwrap();
            fs::write(self.app.join(STATE), list.to_string()).unwrap();
            pid
        }

        fn open(&self, who: &str) -> Process {
            self.open_with(who, &[])
        }

        fn open_with(&self, who: &str, env: &[(&str, &str)]) -> Process {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .arg(who)
                .envs(env.iter().copied())
                .env(DATA, &self.app)
                .env("HOME", &self.home)
                // A start looks through the whole folder, and the one of the computer can be full.
                .env("TMPDIR", &self.home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let out = BufReader::new(child.stdout.take().unwrap());
            let (tell, lines) = std::sync::mpsc::channel();
            let (done, taken) = tokio::sync::watch::channel(false);
            std::thread::spawn(move || {
                for line in out.lines().map_while(Result::ok) {
                    if line == "takeover done" {
                        done.send_replace(true);
                    } else {
                        let _ = tell.send(line);
                    }
                }
            });
            let to = child.stdin.take().unwrap();
            Process {
                child,
                to,
                lines,
                taken,
            }
        }

        /// Exactly one runs, it is the one of the last start, and it is noted in the list and in
        /// the row. A new program notes its start a moment after it was started, so wait for that
        /// first ([`Self::starts_again`]).
        fn the_only_one(&self) -> u32 {
            let starts = self.starts();
            let running = Self::running_of(starts.clone());
            assert_eq!(running.len(), 1, "{running:?} of {starts:?}");
            assert_eq!(starts.last(), running.first());
            let entry = self.list();
            assert_eq!(entry["pid"], json!(running[0]), "{entry}");
            assert_eq!(entry["desired"], "running");
            running[0]
        }

        async fn starts_again(&self, process: &Process, times: usize) {
            // Only this process can tell us. A previous takeover can already say "done" on disk.
            let mut taken = process.taken.clone();
            tokio::time::timeout(LONG, taken.wait_for(|done| *done))
                .await
                .expect("takeover did not finish in time")
                .expect("the process ended before takeover finished");
            let started = until("a new start", || self.starts().len() >= times);
            tokio::time::timeout(Duration::from_secs(60), started)
                .await
                .unwrap_or_else(|_| panic!("no start number {times} in 60 seconds after takeover"));
        }
    }

    /// The takeover ends the program of the earlier version, and this version starts it again by
    /// itself with the same identity. It runs on when the window closes, and the helper looks
    /// after it, and then the next window. There is one at any time.
    async fn an_upgrade_keeps_the_service() {
        let computer = Computer2x::new().await;
        let old = computer.starts()[0];
        let raw = || fs::read_to_string(computer.app.join(STATE)).unwrap();
        assert!(raw().contains(LOGIN));
        let done = computer.first_start();
        assert_eq!(done.state, TakeoverState::Done, "{}", done.detail);
        assert_eq!(computer.running(), [0; 0], "the takeover starts nothing");

        let window = computer.open("the_window");
        computer.starts_again(&window, 2).await;
        window.rounds().await;
        let ours = computer.the_only_one();
        assert_ne!(ours, old);
        assert!(!raw().contains(LOGIN), "the list keeps a login");
        let got = fs::read_to_string(computer.home.join(VARIABLES)).unwrap();
        assert!(got.contains("HOME") && !got.contains(LOGIN), "{got}");
        let helper = computer.open("the_helper");
        window.rounds().await;
        window.close().await;
        assert_eq!(computer.the_only_one(), ours, "it ended with the window");
        helper.rounds().await;
        assert_eq!(computer.the_only_one(), ours);

        signal(ours, "-KILL");
        computer.starts_again(&helper, 3).await;
        helper.rounds().await;
        let again = computer.the_only_one();
        let restarted = || recorded(&computer.app, "mysterium", "restarted").len();
        until("the first restart event", || restarted() >= 1).await;
        assert_eq!(restarted(), 1, "nobody looked after it");

        let window = computer.open("the_window");
        window.rounds().await;
        assert_eq!(computer.the_only_one(), again);
        // The helper lives, but only the window looks after it.
        signal(again, "-KILL");
        computer.starts_again(&window, 4).await;
        window.rounds().await;
        computer.the_only_one();
        until("the second restart event", || restarted() >= 2).await;
        assert_eq!(restarted(), 2);
        window.close().await;
        helper.rounds().await;
        computer.the_only_one();
        assert_eq!(computer.starts().len(), 4);
        assert_eq!(restarted(), 2);
    }

    /// Mysterium offers several service types, and the catalog chooses the ones that CashPilot
    /// supports. A program without that choice is started once with the arguments of the catalog,
    /// after a takeover and when it runs already. The settings of the user stay, and an empty one
    /// is the default. No other difference starts it again.
    async fn a_program_gets_the_service_types_of_the_catalog() {
        let chosen = |ports: &str| {
            let args = CHOSEN.replace("${UDP_PORTS}", ports);
            json!(args.split_whitespace().collect::<Vec<_>>())
        };
        let default = chosen("23000:23029");
        let computer = Computer2x::new().await;
        let old = computer.list()["args"].clone();
        let restarted = || recorded(&computer.app, "mysterium", "restarted").len();
        let look = async |processor: &str| {
            let window = computer.open_with("the_window", &[(CHOOSES, processor)]);
            window.rounds().await;
            window.rounds().await;
            window.close().await;
            computer.list()["args"].clone()
        };

        computer.change_the_list(|entry| {
            entry["env"]
                .as_array_mut()
                .unwrap()
                .push(json!("UDP_PORTS="));
        });
        let window = computer.open_with("the_window", &[(CHOOSES, "")]);
        computer.starts_again(&window, 2).await;
        window.rounds().await;
        window.close().await;
        assert_eq!(computer.list()["args"], default, "after the takeover");
        let mut last = computer.the_only_one();
        assert_eq!((computer.starts().len(), restarted()), (2, 0));

        let own = chosen("24000:24029");
        let runs = [
            ("UDP_PORTS=", &default, ""),
            ("UDP_PORTS=24000:24029", &own, ""),
            ("UDP_PORTS=24000:24029", &own, ANOTHER),
        ];
        for (times, (saved, expected, processor)) in (1..).zip(runs) {
            computer.change_the_list(|entry| {
                entry["args"] = old.clone();
                entry["env"] = json!([saved]);
            });
            assert_eq!(&look(processor).await, expected, "{saved} {processor}");
            let now = computer.the_only_one();
            assert_ne!(now, last);
            last = now;
            assert_eq!((computer.starts().len(), restarted()), (2 + times, times));
        }

        // Other ports alone, the same types in another order, and another version of the program,
        // which may not know the choice.
        let ports = chosen("25000:25029");
        let mut order = own.clone();
        order[3] = json!("--active-services=monitoring,data_transfer,dvpn");
        let other = "1".repeat(64);
        for (args, sum) in [(&ports, None), (&order, None), (&old, Some(&other))] {
            computer.change_the_list(|entry| {
                entry["args"] = args.clone();
                if let Some(sum) = sum {
                    entry["sha256"] = json!(sum);
                    let mark = computer.app.join("native/mysterium/.verified-sha256");
                    fs::write(mark, sum).unwrap();
                }
            });
            assert_eq!(&look("").await, args);
            assert_eq!(computer.the_only_one(), last, "{args}");
            assert_eq!((computer.starts().len(), restarted()), (5, 3));
        }
    }

    /// The takeover fails after it ended the program. Until the next start finishes it, nothing
    /// runs, and then the program starts again by itself. When this version ends in the middle of
    /// that start, the next one goes on with the same process.
    async fn an_upgrade_that_failed_goes_on_at_the_next_start() {
        let computer = Computer2x::new().await;
        let old = computer.starts()[0];
        set_hook(Some(Box::new(move |point| {
            match point.starts_with("write takeover.json") && !signal(old, "-0") {
                true => Err(Error::new(ErrorKind::StorageFull, "disk full")),
                false => Ok(()),
            }
        })));
        let failed = computer.first_start();
        set_hook(None);
        assert_eq!(failed.state, TakeoverState::Refused);
        assert_eq!(computer.running(), [0; 0], "it failed too early");

        let done = computer.first_start();
        assert_eq!(done.state, TakeoverState::Done, "{}", done.detail);
        assert_eq!(computer.running(), [0; 0]);
        let window = computer.open("the_window");
        computer.starts_again(&window, 2).await;
        window.rounds().await;
        window.close().await;
        let ours = computer.the_only_one();
        computer.change_the_list(|entry| entry["starting"] = json!(true));
        let window = computer.open("the_window");
        until("the end of the start", || {
            computer.list()["starting"].is_null()
        })
        .await;
        window.rounds().await;
        window.close().await;
        assert_eq!(computer.the_only_one(), ours);
        assert_eq!(computer.starts().len(), 2);

        // Cut off again, and this time nothing runs. The wish of before counts: it was stopped.
        signal(ours, "-KILL");
        until("its end", || computer.running().is_empty()).await;
        computer.change_the_list(|entry| {
            entry["desired"] = json!("stopped");
            entry["starting"] = json!(true);
            entry["wantedWhenStarted"] = json!(true);
        });
        let window = computer.open("the_window");
        until("the end of the start", || {
            computer.list()["starting"].is_null()
        })
        .await;
        window.rounds().await;
        window.rounds().await;
        window.close().await;
        assert_eq!(computer.list()["desired"], json!("stopped"));
        assert_eq!(computer.running(), [0; 0]);
        assert_eq!(computer.starts().len(), 2);
    }

    /// The user goes back to the earlier version and runs the service there. When this version is
    /// opened again, it ends that program, keeps a copy of its identity, and starts it once. What
    /// was stopped there stays stopped.
    async fn it_was_used_in_the_earlier_version_meanwhile() {
        for (now, starts) in [("runs", 4), ("ended", 4), ("stopped", 3)] {
            let computer = Computer2x::new().await;
            let window = computer.open("the_window");
            computer.starts_again(&window, 2).await;
            window.rounds().await;
            window.close().await;
            signal(computer.the_only_one(), "-KILL");

            let sealed = "e".repeat(8);
            computer.set_identity(&sealed);
            let theirs = computer.the_earlier_version_starts_it().await;
            if now != "runs" {
                signal(theirs, "-KILL");
                until("its end", || computer.running().is_empty()).await;
            }
            if now == "stopped" {
                computer.change_the_list(|entry| {
                    entry["pid"] = json!(0);
                    entry["desired"] = json!("stopped");
                });
            }
            assert_eq!(computer.copies(&sealed), 0);

            let window = computer.open("the_window");
            if now != "stopped" {
                computer.starts_again(&window, 4).await;
            }
            window.rounds().await;
            window.close().await;
            assert_eq!(computer.copies(&sealed), 1, "{now}");
            assert_eq!(computer.starts().len(), starts, "{now}");
            match now {
                "stopped" => assert_eq!(computer.running(), [0; 0]),
                _ => assert_ne!(computer.the_only_one(), theirs),
            }
        }
    }

    /// The second takeover is cut off before it stopped anything. The last one is still noted as
    /// done, and the program of the earlier version runs. The next process finds it.
    async fn a_second_takeover_that_was_cut_off() {
        let computer = Computer2x::new().await;
        assert_eq!(computer.first_start().state, TakeoverState::Done);
        let sealed = "e".repeat(8);
        computer.set_identity(&sealed);
        let theirs = computer.the_earlier_version_starts_it().await;
        let mut window = computer.open_with("the_window", &[(CUT_OFF, "1")]);
        let ended = tokio::task::spawn_blocking(move || window.child.wait().unwrap());
        assert!(!ended.await.unwrap().success());
        let noted = fs::read_to_string(computer.app.join("data/takeover.json"));
        assert!(noted.unwrap().contains("\"done\""));
        assert_eq!(computer.running(), [theirs]);
        assert_eq!(computer.copies(&sealed), 0);

        let helper = computer.open("the_helper");
        computer.starts_again(&helper, 3).await;
        helper.rounds().await;
        assert_ne!(computer.the_only_one(), theirs);
        assert_eq!(computer.copies(&sealed), 1);
        assert_eq!(computer.starts().len(), 3);
    }

    /// The earlier version is opened while this one runs. It looks after its program itself, so
    /// this one does not, and starts none beside it. The next start takes over again.
    async fn the_earlier_version_runs_beside_this_one() {
        let computer = Computer2x::new().await;
        let window = computer.open("the_window");
        computer.starts_again(&window, 2).await;
        window.rounds().await;
        let ours = computer.the_only_one();
        let theirs = computer.the_earlier_version_starts_it().await;
        signal(ours, "-KILL");
        // Once nobody looks after ours any more, this one sees theirs.
        let left_alone = || recorded(&computer.app, "mysterium", "takeover_error").len();
        until("a program that is left alone", || left_alone() == 1).await;
        assert_eq!(computer.running(), [theirs]);
        signal(theirs, "-KILL");
        window.rounds().await;
        window.rounds().await;
        assert_eq!(
            computer.starts().len(),
            3,
            "it started one beside the other"
        );
        window.close().await;

        let window = computer.open("the_window");
        computer.starts_again(&window, 4).await;
        window.rounds().await;
        computer.the_only_one();
        window.close().await;
        assert_eq!(computer.starts().len(), 4);
    }

    /// The earlier version ran the program with another home or data folder, so its identity is
    /// there. This version starts nothing, says so once, and leaves the entry as it is. Without that
    /// variable or argument the next deploy would make a new identity.
    async fn an_identity_in_another_folder_is_left_alone() {
        let computer = Computer2x::new().await;
        assert_eq!(computer.first_start().state, TakeoverState::Done);
        let theirs = computer.the_earlier_version_starts_it().await;
        let other = format!("HOME={}", computer.home.join("other").display());
        computer.change_the_list(|entry| {
            entry["env"].as_array_mut().unwrap().push(json!(other));
        });
        let raw = || fs::read_to_string(computer.app.join(STATE)).unwrap();
        let before = raw();
        assert!(before.contains(&other) && before.contains(LOGIN));
        let why = "it uses another data folder than usual";
        let refused = computer.first_start();
        assert_eq!(refused.state, TakeoverState::Refused);
        assert!(refused.detail.contains(why), "{}", refused.detail);

        // There is nothing to take over once it has ended, and only its start is refused.
        signal(theirs, "-KILL");
        until("its end", || computer.running().is_empty()).await;
        let done = computer.first_start();
        assert_eq!(done.state, TakeoverState::Done, "{}", done.detail);
        let elsewhere = computer.home.join("other").display().to_string();
        let args = |more: &[&str]| {
            computer.change_the_list(|entry| {
                entry["env"] = json!([]);
                entry["args"] = json!(more);
            });
        };
        for case in 0..5 {
            match case {
                0 => assert!(raw() == before),
                1 => args(&[&format!("--data-dir={elsewhere}"), "service"]),
                2 => args(&["--data-dir", &elsewhere, "service"]),
                3 => args(&[&format!("--config-dir={elsewhere}"), "service"]),
                _ => args(&["--config-dir", &elsewhere, "service"]),
            }
            let before = raw();
            let docker = no_docker();
            let app = with_parts(our_parts(&docker));
            let turn = WorkTurn::for_window(&computer.app, WORK_WAIT, &|| false).unwrap();
            let on = tokio::runtime::Handle::current();
            let opts = options(&computer.app, false);
            app.desktop.start(opts, &on, &turn).unwrap();
            let told = || {
                app.events
                    .errors()
                    .iter()
                    .filter(|e| e.contains(why))
                    .count()
            };
            until("the reason", || told() > 0).await;
            for _ in 0..3 {
                app.desktop.native.look_after().await;
            }
            assert_eq!(told(), 1, "each round tells it");
            let deploys = &app.desktop.deploys;
            for refused in [
                app.desktop.start_service("mysterium").await,
                app.desktop.restart_service("mysterium").await,
                deploys
                    .deploy("mysterium", &BTreeMap::new(), Choice::default())
                    .await
                    .map(drop),
            ] {
                assert!(refused.unwrap_err().contains(why), "case {case}");
            }
            app.close().await;
            assert!(raw() == before, "the entry changed, case {case}");
        }
        assert_eq!(computer.running(), [0; 0]);
    }

    /// A start names the identity folder to the node, and the list does not have that. So a node of
    /// this version is never taken for one with another folder: the user can restart it and deploy
    /// it again, and the next window goes on with it.
    async fn a_node_of_this_version_has_the_usual_folder() {
        let computer = Computer2x::new().await;
        let mut window = computer.open("the_window");
        computer.starts_again(&window, 2).await;
        window.rounds().await;
        let folder = fs::canonicalize(computer.home.join(".mysterium")).unwrap();
        let folder = format!("--data-dir={}", folder.display());
        let check = |when: &str| {
            let node = computer.the_only_one();
            let mut ps = Command::new("ps");
            ps.args(["-ww", "-o", "args=", "-p", &node.to_string()]);
            let told = String::from_utf8(ps.output().unwrap().stdout).unwrap();
            assert!(told.contains(&folder), "{when}: {told}");
            let saved = computer.list()["args"].to_string();
            assert!(!saved.contains("data-dir"), "{when}: {saved}");
            node
        };
        let first = check("the first start");
        assert_eq!(window.ask("restart").await, "Ok(())");
        computer.starts_again(&window, 3).await;
        let second = check("a restart");
        // The program is there, so the deploy has nothing to download.
        let mark = computer.app.join("native/mysterium/.verified-sha256");
        fs::write(mark, "0".repeat(64)).unwrap();
        assert_eq!(window.ask("deploy").await, "Ok(())");
        computer.starts_again(&window, 4).await;
        let third = check("a deploy");
        assert!(first != second && second != third);
        window.close().await;

        let mut window = computer.open("the_window");
        window.rounds().await;
        assert_eq!(check("the next window"), third);
        assert_eq!(window.ask("restart").await, "Ok(())");
        computer.starts_again(&window, 5).await;
        check("a restart in the next window");
        assert_eq!(computer.starts().len(), 5);
        // None ended by itself, not even before it noted its start.
        let ended = recorded(&computer.app, "mysterium", "process_error");
        assert_eq!(ended, [""; 0]);
        window.close().await;
    }

    /// A failed read after takeover must not make the same old entry look like a new one.
    async fn the_list_is_readable_again() {
        let computer = Computer2x::new().await;
        let old = computer.starts()[0];
        let window = computer.open_with("the_window", &[(UNREADABLE, "1")]);
        window.rounds().await;
        computer.starts_again(&window, 2).await;
        window.rounds().await;
        assert_ne!(computer.the_only_one(), old);
        assert_eq!(computer.starts().len(), 2);
        window.close().await;
    }

    /// An unreadable setting blocks a direct start. It does not mean that the user asked to stop.
    async fn the_setting_is_readable_again() {
        let computer = Computer2x::new().await;
        let window = computer.open("the_window");
        computer.starts_again(&window, 2).await;
        window.rounds().await;
        let current = computer.the_only_one();
        let settings = computer.app.join("config.json");
        let saved = settings.with_extension("saved");
        fs::rename(&settings, &saved).unwrap();
        assert!(signal(current, "-KILL"));
        until("a policy error", || {
            !recorded(&computer.app, "mysterium", "restart_error").is_empty()
        })
        .await;
        assert_eq!(computer.starts().len(), 2);
        assert!(computer.running().is_empty());
        fs::rename(&saved, &settings).unwrap();
        window.rounds().await;
        assert_eq!(computer.list()["desired"], "running");
        computer.starts_again(&window, 3).await;
        window.rounds().await;
        let again = computer.the_only_one();
        assert_ne!(again, current);
        window.close().await;
        let window = computer.open("the_window");
        window.rounds().await;
        assert_eq!(computer.the_only_one(), again);
        assert_eq!(computer.starts().len(), 3);
        window.close().await;
    }

    const OURS: &str = "program";
    const OURS_YML: &str = r#"
name: Program
slug: program
category: bandwidth
status: active
description: Shares bandwidth
short_description: Shares bandwidth
docker:
  image: example/program:1
"#;
    static ROUNDS: AtomicUsize = AtomicUsize::new(0);
    /// While it is set, no thread of [`unwritable`] can write the list.
    static UNWRITABLE: AtomicBool = AtomicBool::new(false);
    static FAILED_WRITES: AtomicUsize = AtomicUsize::new(0);

    /// The hook is one of a thread, and the early save of a stop is a task on any of them.
    fn unwritable() -> tokio::runtime::Runtime {
        let fails = || {
            set_hook(Some(Box::new(|point| {
                if point == "write state.json" && UNWRITABLE.load(Ordering::SeqCst) {
                    FAILED_WRITES.fetch_add(1, Ordering::SeqCst);
                    return Err(std::io::Error::other("somebody has it open"));
                }
                Ok(())
            })));
        };
        let mut on = tokio::runtime::Builder::new_multi_thread();
        on.enable_all().on_thread_start(fails).build().unwrap()
    }

    /// A program with two versions. Each start notes its version and its process.
    struct TwoVersions {
        dir: tempfile::TempDir,
    }

    impl Drop for TwoVersions {
        fn drop(&mut self) {
            for start in self.starts() {
                signal(start.split_once(' ').unwrap().1.parse().unwrap(), "-KILL");
            }
        }
    }

    struct Bodies([Vec<u8>; 2]);

    impl Downloader for Bodies {
        fn get<'a>(
            &'a self,
            url: &'a str,
            _: u64,
        ) -> BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
            let body = self.0[usize::from(url.ends_with("/two"))].clone();
            Box::pin(async move { Ok((200, body)) })
        }
    }

    fn digest(data: &[u8]) -> String {
        use sha2::Digest;
        let digest = sha2::Sha256::digest(data);
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    impl TwoVersions {
        fn app(&self) -> PathBuf {
            self.dir.path().join("app")
        }

        /// It stays, but never longer than two minutes. `/bin/sh` of macOS starts another shell.
        /// Told to end, it notes that and goes on while there is a file `held`.
        fn body(&self, version: &str) -> Vec<u8> {
            let shell = if cfg!(target_os = "macos") {
                "bash"
            } else {
                "sh"
            };
            let starts = self.dir.path().join("starts");
            let (starts, dir) = (starts.display(), self.dir.path().display());
            format!(
                "#!/bin/{shell}\n\
                 trap 'touch \"{dir}/told\"; while [ -e \"{dir}/held\" ]; do sleep 0.1; done; exit 0' TERM\n\
                 echo \"{version} $$\" >>'{starts}'\ni=0\n\
                 while [ $i -lt 1200 ]; do sleep 0.1; i=$((i+1)); done\n"
            )
            .into_bytes()
        }

        fn starts(&self) -> Vec<String> {
            let all = fs::read_to_string(self.dir.path().join("starts")).unwrap_or_default();
            all.lines().map(str::to_owned).collect()
        }

        /// Exactly the versions that started until now.
        fn versions(&self) -> Vec<String> {
            let all = self.starts().into_iter();
            all.map(|s| s.split_once(' ').unwrap().0.to_owned())
                .collect()
        }

        fn running(&self) -> usize {
            let all = self.starts().into_iter();
            all.filter(|s| signal(s.split_once(' ').unwrap().1.parse().unwrap(), "-0"))
                .count()
        }

        fn entry(&self) -> Value {
            let list = fs::read(self.app().join(STATE)).unwrap();
            let mut list: Value = serde_json::from_slice(&list).unwrap();
            list["entries"][OURS].take()
        }

        /// The app whose catalog has `version`.
        fn open(&self, docker: &FakeDocker, version: &str) -> Started {
            let first = Computer::default().first_start(&self.app());
            assert_eq!(first.state, TakeoverState::Done, "{}", first.detail);
            let mut parts = our_parts(docker);
            let (os, arch) = go_os_arch();
            let binary = json!({
                "os": os, "arch": arch, "url": format!("https://example.com/{version}"),
                "sha256": digest(&self.body(version)), "archive": "none", "bin": "program",
            });
            only_program(&mut parts, OURS, OURS_YML, binary, "run", &json!([]));
            parts.native.downloader = Arc::new(Bodies([self.body("one"), self.body("two")]));
            parts.each_round = |_, name| {
                if name == "programs" {
                    ROUNDS.fetch_add(1, Ordering::SeqCst);
                }
            };
            let app = with_parts(parts);
            let on = tokio::runtime::Handle::current();
            let opts = options(&self.app(), false);
            app.desktop.start(opts, &on, &a_turn()).unwrap();
            app
        }
    }

    async fn rounds() {
        let now = ROUNDS.load(Ordering::SeqCst);
        // The third one begins after the second one is over.
        let done = || ROUNDS.load(Ordering::SeqCst) >= now + 3;
        until("three rounds", done).await;
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum End {
        Stop,
        /// The new program was told to run, and it does.
        StopAfterGo,
        /// The list cannot be written when the update saves the stop.
        StopUnsaved,
        /// The app closes before the stop has its turn.
        StopThenClose,
        Close,
    }

    /// The user stops the service or closes the app when an update has ended the old program and
    /// the new one waits for its "go". Nothing starts any more, and the old version is there again.
    /// After a close it has its wish, so the next app starts it if it `ran`. A stop is saved before
    /// anybody else gets the service, and also counts when the app closes at once.
    async fn an_update_ends_after_the_old_program(how: End, ran: bool) {
        let all = TwoVersions {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(all.app()).unwrap();
        let docker = no_docker();
        let deploy = async |app: &Started| {
            let deploys = &app.desktop.deploys;
            let none = BTreeMap::new();
            deploys.deploy(OURS, &none, Choice::default()).await
        };
        let app = all.open(&docker, "one");
        deploy(&app).await.unwrap();
        until("the first version", || all.starts().len() == 1).await;
        if !ran {
            app.desktop.stop_service(OURS).await.unwrap();
        }
        app.close().await;

        let app = all.open(&docker, "two");
        rounds().await;
        let before = all.entry();
        assert_eq!(before["desired"], if ran { "running" } else { "stopped" });
        assert_eq!(all.running(), usize::from(ran));
        // The stop waits here, before it asks for the lock.
        let (free, freed) = std::sync::mpsc::channel::<()>();
        let (waits, waiting) = std::sync::mpsc::channel();
        let (tell, ending) = std::sync::mpsc::channel();
        let desktop = app.desktop.clone();
        let on = tokio::runtime::Handle::current();
        let mut stop = (how != End::Close).then(|| {
            let (desktop, on) = (desktop.clone(), on.clone());
            move || {
                set_hook(Some(Box::new(move |point| {
                    if point == "waits for program" {
                        waits.send(()).unwrap();
                        let _ = freed.recv_timeout(LONG);
                    }
                    Ok(())
                })));
                let done = on.block_on(desktop.stop_service(OURS));
                set_hook(None);
                done
            }
        });
        let starts = all.dir.path().join("starts");
        let (mut is_noted, mut is_ended, mut is_back) = (false, false, false);
        set_hook(Some(Box::new(move |point| {
            assert!(!is_ended || point != "noted program", "a second start");
            if is_ended {
                // The entry of before comes back first.
                is_back |= point == "renamed state.json";
                let fails = how == End::StopUnsaved && is_back && point == "write state.json";
                return match fails {
                    true => Err(Error::other("the disk")),
                    false => Ok(()),
                };
            }
            is_noted |= point == "noted program";
            let after_go = how == End::StopAfterGo;
            if !is_noted || after_go && point != "renamed state.json" {
                return Ok(());
            }
            is_ended = true;
            let late = Instant::now() + LONG;
            let wait = |what: &str, is_so: &dyn Fn() -> bool| {
                while !is_so() {
                    assert!(Instant::now() < late, "no {what}");
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            if after_go {
                let count = || fs::read_to_string(&starts).unwrap().lines().count();
                wait("start of the new version", &|| count() == 2);
            }
            if let Some(stop) = stop.take() {
                tell.send(on.spawn_blocking(stop)).unwrap();
                waiting.recv_timeout(LONG).expect("nobody stops it");
            }
            if matches!(how, End::StopThenClose | End::Close) {
                let app = desktop.app.cancellation_token();
                let desktop = desktop.clone();
                let close = on.spawn_blocking(move || desktop.app.shutdown());
                tell.send(close).unwrap();
                wait("close", &|| app.is_cancelled());
            }
            Ok(())
        })));
        let done = deploy(&app).await;
        set_hook(None);
        let is_stopped = matches!(how, End::Stop | End::StopAfterGo | End::StopThenClose);
        if is_stopped {
            assert_eq!(
                all.entry()["desired"],
                "stopped",
                "{how:?}: it is not saved"
            );
            assert_eq!(all.running(), 0, "{how:?}");
        }
        if matches!(how, End::Stop | End::StopAfterGo) {
            app.desktop.native.look_after().await;
            assert_eq!(
                all.running(),
                0,
                "{how:?}: a round came first and started it"
            );
        }
        match how {
            End::StopAfterGo => assert_eq!(done.unwrap().status, "stopped"),
            End::Stop | End::StopUnsaved => {
                assert_eq!(done.unwrap_err(), say("go.runtime.start.stopped", &[]));
            }
            End::StopThenClose | End::Close => {
                assert_eq!(done.unwrap_err(), say("go.runtime.lock.closing", &[]));
            }
        }
        let errors = app.events.errors();
        if how == End::StopUnsaved {
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert!(errors[0].contains("the disk"), "{errors:?}");
            assert_eq!(recorded(&all.app(), OURS, "stop_error").len(), 1);
        } else {
            assert_eq!(errors, [""; 0]);
        }
        let _ = free.send(());
        let ends: Vec<_> = ending.try_iter().collect();
        assert_eq!(ends.len(), 1 + usize::from(how == End::StopThenClose));
        for (n, end) in ends.into_iter().enumerate() {
            let end = end.await.unwrap();
            match how == End::StopThenClose && n == 0 {
                true => assert_eq!(end.unwrap_err(), say("go.runtime.lock.closing", &[])),
                false => end.unwrap(),
            }
        }
        // After the "go" the new version is the one that is there.
        let (now, mut versions) = match how {
            End::StopAfterGo => ("two", vec!["one", "two"]),
            _ => ("one", vec!["one"]),
        };
        if how != End::StopUnsaved {
            assert_eq!(all.versions(), versions, "something started after the end");
        }
        assert_eq!(all.running(), 0);
        let folder = all.app().join("native").join(OURS);
        assert_eq!(fs::read(folder.join("program")).unwrap(), all.body(now));
        let mark = fs::read_to_string(folder.join(".verified-sha256")).unwrap();
        assert_eq!(mark, digest(&all.body(now)));

        if how == End::Close {
            assert_eq!(all.entry(), before, "the entry of before");
        }
        let app = match how {
            End::StopThenClose | End::Close => all.open(&docker, "two"),
            _ => app,
        };
        if how == End::StopUnsaved {
            // Until the stop had its turn, a round could start the old one.
            versions = vec!["one"; all.versions().len()];
        }
        rounds().await;
        if how == End::Close && ran {
            until("the old version", || all.starts().len() == 2).await;
            rounds().await;
            assert_eq!(all.entry()["desired"], "running");
        } else {
            assert_eq!(all.versions(), versions, "{how:?}: a round started it");
            assert_eq!(all.entry()["desired"], "stopped");
            app.desktop.start_service(OURS).await.unwrap();
            until("the next start", || all.starts().len() > versions.len()).await;
        }
        versions.push(now);
        assert_eq!(all.versions(), versions);
        assert_eq!(all.running(), 1);
        app.desktop.stop_service(OURS).await.unwrap();
        assert_eq!(all.running(), 0);
        app.close().await;
    }

    /// The old program takes its time to end during an update, longer than a close of the app waits.
    /// A stop by the user is in the list before that program has ended, and a close alone is not.
    /// With `fails` the list cannot be written at first, for longer than one save tries.
    async fn a_stop_does_not_wait_for_the_old_program(is_stop: bool, fails: bool) {
        let all = TwoVersions {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(all.app()).unwrap();
        let docker = no_docker();
        let none = BTreeMap::new();
        let app = all.open(&docker, "one");
        let deploys = &app.desktop.deploys;
        let first = deploys.deploy(OURS, &none, Choice::default()).await;
        first.unwrap();
        until("the first version", || all.starts().len() == 1).await;
        app.close().await;

        let app = all.open(&docker, "two");
        rounds().await;
        let before = all.entry();
        assert_eq!(before["desired"], "running");
        let [held, told] = ["held", "told"].map(|name| all.dir.path().join(name));
        let _ = fs::remove_file(&told);
        fs::write(&held, "").unwrap();
        let deploy = async {
            let deploys = &app.desktop.deploys;
            deploys.deploy(OURS, &none, Choice::default()).await
        };
        let end = async {
            until("word to the old program", || told.exists()).await;
            UNWRITABLE.store(fails, Ordering::SeqCst);
            if is_stop {
                app.desktop.stop_service(OURS).await.unwrap();
            } else {
                app.close().await;
            }
        };
        let look = async {
            until("word to the old program", || told.exists()).await;
            if !is_stop {
                app.desktop.app.cancellation_token().cancelled().await;
            }
            if fails {
                until("a save that fails", || {
                    FAILED_WRITES.load(Ordering::SeqCst) > 0
                })
                .await;
                tokio::time::sleep(LIST_WAIT + Duration::from_millis(500)).await;
                assert_eq!(all.entry()["desired"], "running");
                UNWRITABLE.store(false, Ordering::SeqCst);
            }
            // Long enough for a write, and much shorter than the old program is given.
            let late = Instant::now() + Duration::from_secs(3);
            while Instant::now() < late && all.entry()["desired"] == "running" {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let seen = (all.entry()["desired"].clone(), all.running());
            fs::remove_file(&held).unwrap();
            seen
        };
        let (done, (), seen) = tokio::join!(deploy, end, look);
        let wish = if is_stop { "stopped" } else { "running" };
        assert_eq!(seen, (json!(wish), 1), "while the old program still ended");
        let why = match is_stop {
            true => "go.runtime.start.stopped",
            false => "go.runtime.lock.closing",
        };
        assert_eq!(done.unwrap_err(), say(why, &[]));
        assert_eq!(all.entry()["desired"], wish);
        assert_eq!(all.versions(), ["one"]);
        assert_eq!(all.running(), 0);
        if is_stop {
            app.close().await;
        }
    }

    /// The user stops an update when the new program is noted. Before its "go" the entry of before
    /// comes back, and after it the start is confirmed. Both would say "running". The list is read
    /// while the deploy still has it, right after that write, so nobody else can have corrected it.
    async fn a_stop_is_in_the_next_write(after_go: bool) {
        let all = TwoVersions {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(all.app()).unwrap();
        let docker = no_docker();
        let none = BTreeMap::new();
        let app = all.open(&docker, "one");
        let deploys = &app.desktop.deploys;
        let first = deploys.deploy(OURS, &none, Choice::default()).await;
        first.unwrap();
        until("the first version", || all.starts().len() == 1).await;
        app.close().await;

        let app = all.open(&docker, "two");
        rounds().await;
        assert_eq!(all.entry()["desired"], "running");
        let list = all.app().join(STATE);
        let wish = move || {
            let list: Value = serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
            list["entries"][OURS]["desired"].clone()
        };
        let (tell, seen) = std::sync::mpsc::channel();
        let (tell_stop, stopping) = std::sync::mpsc::channel();
        let (desktop, events) = (app.desktop.clone(), Arc::clone(&app.events));
        let on = tokio::runtime::Handle::current();
        let (mut is_noted, mut is_stopped) = (false, false);
        set_hook(Some(Box::new(move |point| {
            is_noted |= point == "noted program";
            // The confirmation has the list then, and asks for the stop after that.
            let now = match after_go {
                true => "look at the list",
                false => "noted program",
            };
            if is_stopped && point == "written state.json" {
                tell.send(wish()).unwrap();
            } else if is_noted && !is_stopped && point == now {
                is_stopped = true;
                let desktop = desktop.clone();
                let stop = on.spawn(async move { desktop.stop_service(OURS).await });
                tell_stop.send(stop).unwrap();
                let waits = say("go.runtime.lock.waiting", &[("name", "Program")]);
                let late = Instant::now() + LONG;
                // Before the "go" the stop also saves itself first, so that it cannot come later.
                while !events.said().contains(&waits) || !after_go && wish() != "stopped" {
                    assert!(Instant::now() < late, "nobody stops it");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Ok(())
        })));
        let done = app.desktop.deploys.deploy(OURS, &none, Choice::default());
        let done = done.await;
        set_hook(None);
        let seen = seen.try_recv().expect("the deploy wrote nothing");
        assert_eq!(seen, "stopped", "after go: {after_go}");
        match after_go {
            true => assert_eq!(done.unwrap().status, "stopped"),
            false => assert_eq!(done.unwrap_err(), say("go.runtime.start.stopped", &[])),
        }
        stopping.try_recv().unwrap().await.unwrap().unwrap();
        assert_eq!(all.entry()["desired"], "stopped");
        assert_eq!(all.running(), 0);
        assert_eq!(app.events.errors(), [""; 0]);
        app.close().await;
    }

    pub fn all() {
        /// The name comes first, so that a red one can be told from the lines before it.
        macro_rules! case {
            ($on:expr, $case:expr) => {{
                println!("case {}", stringify!($case));
                $on.block_on($case);
            }};
        }
        let on = tokio::runtime::Runtime::new().unwrap();
        case!(on, the_list_is_readable_again());
        case!(on, the_setting_is_readable_again());
        case!(on, an_upgrade_keeps_the_service());
        case!(on, a_program_gets_the_service_types_of_the_catalog());
        case!(on, an_upgrade_that_failed_goes_on_at_the_next_start());
        case!(on, it_was_used_in_the_earlier_version_meanwhile());
        case!(on, a_second_takeover_that_was_cut_off());
        case!(on, the_earlier_version_runs_beside_this_one());
        case!(on, an_identity_in_another_folder_is_left_alone());
        case!(on, a_node_of_this_version_has_the_usual_folder());
        case!(on, an_update_ends_after_the_old_program(End::Stop, true));
        case!(
            on,
            an_update_ends_after_the_old_program(End::StopAfterGo, true)
        );
        case!(
            on,
            an_update_ends_after_the_old_program(End::StopUnsaved, true)
        );
        case!(
            on,
            an_update_ends_after_the_old_program(End::StopThenClose, true)
        );
        case!(on, an_update_ends_after_the_old_program(End::Close, true));
        case!(on, an_update_ends_after_the_old_program(End::Close, false));
        case!(on, a_stop_does_not_wait_for_the_old_program(true, false));
        case!(on, a_stop_does_not_wait_for_the_old_program(false, false));
        case!(
            unwritable(),
            a_stop_does_not_wait_for_the_old_program(true, true)
        );
        case!(on, a_stop_is_in_the_next_write(false));
        case!(on, a_stop_is_in_the_next_write(true));
        println!("native_gate: 21 passed; 0 failed");
    }
}

fn main() {
    #[cfg(unix)]
    {
        use cashpilot_desktop_native::native::{NATIVE_GATE_FLAG, run_native_gate};
        let program = std::env::args_os().next().unwrap_or_default();
        if std::path::Path::new(&program).ends_with("myst") {
            return tests::the_program();
        }
        match std::env::args().nth(1) {
            Some(flag) if flag == NATIVE_GATE_FLAG => std::process::exit(run_native_gate()),
            Some(who) if who.starts_with("the_") => tests::a_process(&who),
            _ => tests::all(),
        }
    }
}
