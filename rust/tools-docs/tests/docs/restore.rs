//! Runs the restore blocks of docs/backup-restore.md as they stand there. They replace the database,
//! the keys and the worker's identity, so each test stops one at a bad moment and looks what is left.
//!
//! fixtures/docker-restore.sh stands in for docker. It runs the script of `docker run` here, with
//! /data and /backup as folders of the test. These variables steer it:
//! - PAUSE_AT (after-stop, before-up) and PAUSE_AFTER (a file of the backup) hold the block there,
//!   write PAUSE_DIR/reached and go on once PAUSE_DIR/go exists. FAIL_AT makes a step fail.
//! - CALLS is the log of the steps. "copy-running-at-release" in it: the lock went too early.
//! - FAKE_STATE: the copy runs as a child that outlives its `docker run`, as a container does. Its
//!   process id is in container-<name>.pid, and leftover-<name> is a container that never started.
//! - FAIL_RM makes `docker rm` fail. LOCK_FAULT breaks one step of the lock.
//! - FAKE_WORKER_BACKUP, FAKE_WORKER_DATA, FAKE_WORKER_ENV and FAKE_WORKER_MOUNTS describe the
//!   worker, and WORKER_HOOK runs in front of its copy, to wrap `cp`, `mv` or `rm`.
use crate::{
    backup::{PAGE, backup_in, open_docker, server_block},
    shell::{Lab, Ran, Running, block, blocks, contents, mode, names, root_user, shells, text},
};
use cashpilot_tools_docs::{re, read, skip};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

const EVERY: &[&str] = &["sh", "bash", "dash", "zsh"];
const LOCK: &str = "server/.restore.lock";
type Env<'a> = &'a [(&'a str, &'a str)];

fn restore_block() -> String {
    block(PAGE, ".identity_key.restore")
}

fn unlock_block() -> String {
    let page = read(PAGE);
    let (_, section) = page
        .split_once("### Clear a leftover lock")
        .expect("the section");
    blocks(section).remove(0)
}

fn put_back_block() -> String {
    block(PAGE, "The old worker data is back")
}

fn worker_only_block() -> String {
    let page = read(PAGE);
    let (_, section) = page
        .split_once("### The worker's `/data`")
        .expect("the section");
    let (section, _) = section.split_once("## Backup").expect("its end");
    let mut found = blocks(section);
    found.retain(|block| block.contains(".restore-incoming"));
    assert_eq!(found.len(), 1);
    found.remove(0)
}

/// A server with an old database, a saved one in `saved`, and maybe a worker beside it.
struct Install {
    lab: Lab,
    worker: bool,
}

impl Install {
    /// The saved files have no fleet key.
    fn new() -> Self {
        let lab = Lab::new();
        let path = lab.text("");
        assert!(
            !path.contains("/data") && !path.contains("/backup"),
            "the stand-in changes them"
        );
        lab.tool("docker", include_str!("fixtures/docker-restore.sh"));
        lab.file("saved/cashpilot.db", "restored db");
        lab.file("saved/.fernet_key", "restored fernet");
        lab.file("server/cashpilot.db", "old db");
        Self { lab, worker: false }
    }

    /// With a saved worker, and a worker that has run: its identity, its key and a file of its own.
    fn with_worker() -> Self {
        let install = Self {
            worker: true,
            ..Self::new()
        };
        for (file, text) in SAVED_WORKER {
            install.lab.file(&format!("saved-worker/{file}"), text);
        }
        for (file, text) in [
            (".worker_id", "old-id"),
            (".worker_key", "old-key"),
            (".local-only", "x"),
            (".fence_gated_identity/node", "n"),
        ] {
            install.lab.file(&format!("worker/{file}"), text);
        }
        install
    }

    fn start(&self, shell: &str, block: &str, env: Env) -> Running {
        let text = |name: &str| self.lab.text(name);
        let (saved, server, calls) = (text("saved"), text("server"), text("calls"));
        let (saved_worker, worker) = (text("saved-worker"), text("worker"));
        let mut own = vec![
            ("OUT", saved.as_str()),
            ("WORKER_OUT", "none"),
            ("FAKE_BACKUP", &saved),
            ("FAKE_DATA", &server),
            ("CALLS", &calls),
        ];
        if self.worker {
            own.extend([
                ("WORKER_OUT", saved_worker.as_str()),
                ("FAKE_WORKER_BACKUP", &saved_worker),
                ("FAKE_WORKER_DATA", &worker),
            ]);
        }
        self.lab.start(shell, block, "", &[&own, env].concat())
    }

    fn run(&self, shell: &str, block: &str, env: Env) -> Ran {
        let _ = fs::remove_file(self.lab.at("calls"));
        self.lab.finish(&mut self.start(shell, block, env))
    }

    fn restore(&self, env: Env) -> Ran {
        self.run("bash", &restore_block(), env)
    }

    fn steps(&self) -> Steps {
        Steps(self.lab.lines("calls"))
    }

    fn server(&self, file: &str) -> String {
        text(&self.lab.at("server").join(file))
    }

    fn worker(&self, file: &str) -> String {
        text(&self.lab.at("worker").join(file))
    }

    fn worker_data(&self) -> BTreeMap<String, Option<String>> {
        contents(&self.lab.at("worker"))
    }

    fn locked(&self) -> bool {
        self.lab.at(LOCK).exists()
    }
}

const SAVED_WORKER: [(&str, &str); 3] = [
    (".node-accounts.db", "accounts"),
    (".worker_id", "saved-id"),
    (".worker_key", "saved-key"),
];

fn saved_worker() -> BTreeMap<String, Option<String>> {
    SAVED_WORKER
        .map(|(file, text)| (file.to_owned(), Some(text.to_owned())))
        .into()
}

#[derive(Debug)]
struct Steps(Vec<String>);

impl Steps {
    fn has(&self, step: &str) -> bool {
        self.0.iter().any(|line| line == step)
    }

    fn count(&self, step: &str) -> usize {
        self.0.iter().filter(|line| *line == step).count()
    }

    fn at(&self, step: &str) -> usize {
        let at = self.0.iter().position(|line| line == step);
        at.unwrap_or_else(|| panic!("no {step}: {:?}", self.0))
    }

    /// Nothing was stopped, copied or started.
    fn changed_nothing(&self) -> bool {
        let real = [
            "docker stop",
            "docker start",
            "stop",
            "up",
            "worker-copy",
            "cp-into-worker",
        ];
        !self
            .0
            .iter()
            .any(|line| real.iter().any(|step| line.starts_with(step)))
    }
}

fn restored(ran: &Ran) -> bool {
    ran.out.contains("compose up ran")
}

// --- The server alone.

#[test]
fn a_restore_puts_the_database_and_the_keys_in_place() {
    let install = Install::new();
    install.lab.file("saved/.identity_key", "saved fleet key");
    install
        .lab
        .file("server/.identity_key", "current fleet key");
    let ran = install.restore(&[]);
    assert!(restored(&ran), "{}", ran.err);
    assert_eq!(install.server("cashpilot.db"), "restored db");
    assert_eq!(install.server(".fernet_key"), "restored fernet");
    assert_eq!(install.server(".identity_key"), "saved fleet key");
    assert!(
        !names(&install.lab.at("server"))
            .iter()
            .any(|name| name.ends_with(".restore"))
    );
}

/// A restore that was cut off leaves .identity_key.restore. It belongs to another backup.
#[test]
fn a_key_that_an_earlier_restore_left_is_never_put_in_place() {
    let install = Install::new();
    for (file, text) in [
        (".identity_key", "current fleet key"),
        (".identity_key.restore", "stale fleet key"),
        (".secret_key.restore", "stale session key"),
    ] {
        install.lab.file(&format!("server/{file}"), text);
    }
    let ran = install.restore(&[]);
    assert!(restored(&ran), "{}", ran.err);
    assert_eq!(install.server(".identity_key"), "current fleet key");
    assert_eq!(
        names(&install.lab.at("server")),
        [".fernet_key", ".identity_key", "cashpilot.db"]
    );
}

#[test]
fn a_failed_copy_changes_nothing_and_gives_the_lock_back() {
    let install = Install::new();
    fs::remove_file(install.lab.at("saved/.fernet_key")).expect("it goes");
    // `cp` refuses a folder.
    install.lab.file("saved/.fernet_key/x", "x");
    let ran = install.restore(&[]);
    assert!(!restored(&ran));
    assert_eq!(names(&install.lab.at("server")), ["cashpilot.db"]);
    assert_eq!(install.server("cashpilot.db"), "old db");
}

#[test]
fn a_failed_stop_or_start_gives_the_lock_back() {
    for (step, said) in [("stop", "docker stop failed"), ("up", "compose up failed")] {
        let install = Install::new();
        let ran = install.restore(&[("FAIL_AT", step)]);
        assert!(ran.err.contains(said) && !restored(&ran), "{}", ran.err);
        assert!(!install.locked(), "{step}");
        if step == "stop" {
            assert_eq!(names(&install.lab.at("server")), ["cashpilot.db"]);
            assert_eq!(install.server("cashpilot.db"), "old db");
        }
        assert!(restored(&install.restore(&[])), "the next one runs");
    }
}

/// Only an existing lock means that another restore runs.
#[test]
fn a_lock_that_cannot_be_taken_says_why() {
    if root_user() {
        return skip("root can write into a read-only folder");
    }
    let install = Install::new();
    mode(&install.lab.at("server"), 0o555);
    let ran = install.restore(&[]);
    mode(&install.lab.at("server"), 0o755);
    assert!(!ran.err.contains("Another restore is running"));
    assert!(
        ran.err.contains("Could not take the restore lock"),
        "{}",
        ran.err
    );
    assert!(ran.err.contains("ermission denied"), "{}", ran.err);
    assert!(install.steps().changed_nothing());
    assert_eq!(install.server("cashpilot.db"), "old db");
}

/// Waits until the block has written `file`. It fails when the block ends first.
fn reached(install: &Install, running: &mut Running, file: &str) {
    let end = Instant::now() + Duration::from_secs(15);
    while !install.lab.at(file).exists() {
        let ended = running.0.try_wait().expect("its state").is_some();
        assert!(
            !ended && Instant::now() < end,
            "{:?}",
            install.lab.lines("err")
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// Two restores at once must not mix their files, from the first stop to the last start.
#[test]
fn a_second_restore_while_one_runs_changes_nothing() {
    for wait in [
        ("PAUSE_AT", "after-stop"),
        ("PAUSE_AFTER", ".fernet_key"),
        ("PAUSE_AT", "before-up"),
    ] {
        let first = Install::new();
        first.lab.file("server/.fernet_key", "old key");
        first.lab.folder("pause");
        let pause = first.lab.text("pause");
        let mut running = first.start("bash", &restore_block(), &[("PAUSE_DIR", &pause), wait]);
        reached(&first, &mut running, "pause/reached");

        let second = Install::new();
        second.lab.file("saved/cashpilot.db", "other db");
        second.lab.file("saved/.fernet_key", "other key");
        let before = contents(&first.lab.at("server"));
        let ran = second.restore(&[("FAKE_DATA", &first.lab.text("server"))]);
        assert!(
            ran.err.contains("Another restore is running"),
            "{}",
            ran.err
        );
        assert!(second.steps().changed_nothing(), "{:?}", second.steps());
        assert_eq!(contents(&first.lab.at("server")), before, "{wait:?}");
        assert!(first.locked(), "the lock of the first one");

        first.lab.file("pause/go", "");
        let ran = first.lab.finish(&mut running);
        assert!(restored(&ran), "{}", ran.err);
        assert_eq!(
            names(&first.lab.at("server")),
            [".fernet_key", "cashpilot.db"]
        );
        assert_eq!(first.server("cashpilot.db"), "restored db");
        assert_eq!(first.server(".fernet_key"), "restored fernet");
    }
}

/// Ctrl-C can hit each step that takes or drops the lock, also after another restore has it.
#[test]
fn an_interrupted_lock_is_dropped_or_the_reader_learns_how_to_clear_it() {
    thread::scope(|scope| {
        for shell in shells(&["bash", "zsh", "dash"]) {
            for (kind, block) in [("backup", server_block()), ("restore", restore_block())] {
                let block = &*Box::leak(block.into_boxed_str());
                scope.spawn(move || {
                    for fault in [
                        "take",
                        "partial",
                        "drop",
                        "signal",
                        "halfdrop",
                        "successor",
                        "foreign",
                        "stuck",
                    ] {
                        interrupt_the_lock(shell, block, fault, kind);
                    }
                });
            }
        }
    });
}

fn interrupt_the_lock(shell: &str, block: &str, fault: &str, kind: &str) {
    let case = format!("{kind} {shell} {fault}");
    let install = Install::new();
    for key in [
        ".fernet_key",
        ".secret_key",
        ".identity_key",
        "cashpilot.db-wal",
    ] {
        install.lab.file(&format!("server/{key}"), key);
    }
    if fault == "foreign" {
        install.lab.folder("server/.restore.lock/other");
    }
    let ran = install.run(shell, block, &[("LOCK_FAULT", fault)]);
    let steps = install.steps();
    assert!(steps.has("take-lock"), "{case}: {steps:?}");
    if ["take", "partial", "foreign"].contains(&fault) {
        assert!(!ran.ok(), "{case}");
        assert!(steps.changed_nothing(), "{case}: {steps:?}");
        assert!(!steps.has("rm cashpilot-restore-copy"), "{case}");
        assert_eq!(install.server("cashpilot.db"), "old db", "{case}");
    } else {
        assert!(steps.has("docker stop cashpilot-ui"), "{case}: {}", ran.err);
        assert!(steps.count("release-lock") >= 2, "{case}: {steps:?}");
    }
    match fault {
        "foreign" | "successor" => assert!(install.lab.at(LOCK).join("other").is_dir(), "{case}"),
        "stuck" | "partial" | "halfdrop" => {
            assert!(install.locked() && !ran.ok(), "{case}");
            if fault == "stuck" {
                assert_eq!(steps.count("release-lock"), 5, "{case}");
            }
            let help = r#"follow "Clear a leftover lock" on the backup and restore page"#;
            assert!(ran.err.contains(help), "{case}: {}", ran.err);
            assert!(install.run(shell, &unlock_block(), &[]).ok(), "{case}");
            assert!(!install.locked(), "{case}");
        }
        _ => {
            assert!(!install.locked(), "{case}: {steps:?} {}", ran.err);
            assert!(ran.ok() || fault == "take", "{case}: {}", ran.err);
        }
    }
}

#[test]
fn the_steps_for_a_leftover_lock_refuse_while_a_copy_runs() {
    let page = read(PAGE);
    let (before, _) = page.split_once("## Restore").expect("Restore");
    assert!(before.contains("(#clear-a-leftover-lock)"));
    for (marker, copy_runs) in [(false, false), (true, false), (true, true)] {
        let install = Install::new();
        install.lab.folder(LOCK);
        if marker {
            install.lab.folder("server/.restore.lock/marker");
        }
        let live: Env = &[("FAIL_RM", "1"), ("LIVE_COPY", "yes")];
        let ran = install.run("bash", &unlock_block(), if copy_runs { live } else { &[] });
        assert_eq!(ran.ok(), !copy_runs, "{}", ran.err);
        assert_eq!(install.locked(), copy_runs);
        assert!(!copy_runs || install.lab.at(LOCK).join("marker").is_dir());
    }
}

// --- The copy runs in a container, and a container goes on when its `docker run` ends.

fn kill(process: &str) {
    let done = Command::new("kill")
        .args(["-KILL", process.trim()])
        .status();
    assert!(done.expect("kill").success());
}

fn alive(process: &str) -> bool {
    let out = Command::new("kill").args(["-0", process.trim()]).output();
    out.expect("kill").status.success()
}

/// Kills the process of a copy that a failed test leaves waiting.
struct Copy(String);

impl Drop for Copy {
    fn drop(&mut self) {
        if alive(&self.0) {
            kill(&self.0);
        }
    }
}

/// Ctrl-C or a closed terminal ends `docker run`. The lock must stay until the copy is gone too, or
/// a second restore writes into the same folder.
#[test]
fn a_copy_never_outlives_the_lock() {
    thread::scope(|scope| {
        for shell in shells(EVERY) {
            for stuck in [false, true] {
                scope.spawn(move || cut_off_the_copy(shell, false, stuck));
            }
        }
        for stuck in [false, true] {
            scope.spawn(move || cut_off_the_copy("bash", true, stuck));
        }
    });
}

fn cut_off_the_copy(shell: &str, of_the_worker: bool, stuck: bool) {
    let case = format!("{shell}, worker {of_the_worker}, stuck {stuck}");
    let install = if of_the_worker {
        Install::with_worker()
    } else {
        Install::new()
    };
    install.lab.folder("pause");
    install.lab.folder("state");
    let worker_before = of_the_worker.then(|| install.worker_data());
    let (pause, state) = (install.lab.text("pause"), install.lab.text("state"));
    let mut env = vec![("PAUSE_DIR", pause.as_str()), ("FAKE_STATE", &state)];
    env.push(if of_the_worker {
        (
            "WORKER_HOOK",
            r#"cp() { command cp "$@" || return; : > "$PAUSE_DIR/reached"; while [ ! -e "$PAUSE_DIR/go" ]; do sleep 0.05; done; }"#,
        )
    } else {
        ("PAUSE_AFTER", ".fernet_key")
    });
    if stuck {
        env.push(("FAIL_RM", "1"));
    }
    let mut running = install.start(shell, &restore_block(), &env);
    reached(&install, &mut running, "pause/reached");
    let copies: Vec<_> = names(&install.lab.at("state"))
        .into_iter()
        .filter(|name| name.starts_with("container-"))
        .map(|name| text(&install.lab.at("state").join(name)))
        .filter(|process| alive(process))
        .collect();
    assert_eq!(copies.len(), 1, "{case}");
    let copy = Copy(copies[0].clone());
    kill(&text(&install.lab.at("state/client.pid")));
    let ran = install.lab.finish(&mut running);
    let steps = install.steps();
    assert!(!steps.has("copy-running-at-release"), "{case}: {steps:?}");
    assert!(!steps.has("up") && !restored(&ran), "{case}: {steps:?}");
    let remove = steps.at("rm cashpilot-restore-copy");
    if stuck {
        assert!(
            steps.0.iter().any(|step| step.starts_with("ps ")),
            "{case}: {steps:?}"
        );
        assert!(
            !steps.has("release-lock") && install.locked(),
            "{case}: {steps:?}"
        );
        let said = "Could not remove the copy container cashpilot-restore-copy";
        assert!(ran.err.contains(said), "{case}: {}", ran.err);
        assert!(alive(&copy.0), "{case}: the copy ended by itself");
    } else {
        assert!(remove < steps.at("release-lock"), "{case}: {steps:?}");
        assert!(!alive(&copy.0), "{case}: the copy still runs");
        assert!(!install.locked(), "{case}");
        if let Some(before) = worker_before {
            let mut left = install.worker_data();
            left.retain(|name, _| !name.starts_with(".restore-incoming"));
            assert_eq!(left, before, "{case}");
        }
    }
    install.lab.file("pause/go", "");
}

/// Ctrl-C while Docker creates the container leaves one that never ran, and its name is taken.
#[test]
fn a_container_that_an_earlier_restore_left_goes_first_or_nothing_changes() {
    for shell in shells(EVERY) {
        for (left, stuck) in [(false, false), (true, false), (true, true)] {
            let install = Install::with_worker();
            install.lab.folder("state");
            let container = install.lab.at("state/leftover-cashpilot-restore-copy");
            if left {
                fs::write(&container, "").expect("a container");
            }
            let before = [contents(&install.lab.at("server")), install.worker_data()];
            let state = install.lab.text("state");
            let mut env = vec![("FAKE_STATE", state.as_str())];
            if stuck {
                env.push(("FAIL_RM", "1"));
            }
            let ran = install.run(shell, &restore_block(), &env);
            let steps = install.steps();
            let taken = steps.at("take-lock");
            if stuck {
                assert!(!ran.ok() && steps.changed_nothing(), "{steps:?}");
                assert!(
                    ran.err.contains("Could not remove cashpilot-restore-copy"),
                    "{}",
                    ran.err
                );
                assert!(ran.err.contains("nothing changed"), "{}", ran.err);
                assert_eq!(
                    [contents(&install.lab.at("server")), install.worker_data()],
                    before
                );
                continue;
            }
            assert!(ran.ok() && restored(&ran), "{steps:?} {}", ran.err);
            let removed = steps.at("rm cashpilot-restore-copy");
            assert!(taken < removed && removed < steps.at("docker stop cashpilot-worker"));
            assert!(!ran.err.contains("cashpilot-restore-copy"), "{}", ran.err);
            assert!(!container.exists() && !install.locked());
            assert_eq!(install.server("cashpilot.db"), "restored db");
            assert_eq!(install.worker(".worker_id"), "saved-id");
        }
    }
}

// --- The worker beside the server. One that starts without its saved identity joins as a new
// machine, and the Fleet page then shows it twice.

#[test]
fn a_restore_puts_the_workers_identity_back_before_anything_starts() {
    let install = Install::with_worker();
    let ran = install.restore(&[]);
    assert!(restored(&ran), "{}", ran.err);
    assert_eq!(install.server("cashpilot.db"), "restored db");
    assert_eq!(install.worker_data(), saved_worker());
    assert!(ran.out.contains("Worker identity and key restored"));
    let steps = install.steps();
    assert_eq!(steps.count("up"), 1, "{steps:?}");
    assert!(steps.at("docker stop cashpilot-worker") < steps.at("docker stop cashpilot-ui"));
    assert!(steps.at("worker-copy") < steps.at("up"));
    assert!(steps.has("up-saw-worker-id saved-id"), "{steps:?}");
    assert!(!install.locked());
}

#[test]
fn a_saved_worker_without_its_identity_changes_nothing() {
    for missing in [".worker_id", ".worker_key"] {
        let install = Install::with_worker();
        fs::remove_file(install.lab.at("saved-worker").join(missing)).expect("it goes");
        let before = install.worker_data();
        let ran = install.restore(&[]);
        let said = ".worker_id or .worker_key is missing from the worker backup";
        assert!(ran.err.contains(said), "{}", ran.err);
        assert!(!restored(&ran) && install.steps().changed_nothing());
        assert_eq!(install.server("cashpilot.db"), "old db");
        assert_eq!(install.worker_data(), before);
    }
}

/// To leave the worker out is a choice, so the block has no default for it.
#[test]
fn the_restore_asks_about_the_worker() {
    let install = Install::new();
    let ran = install.restore(&[("WORKER_OUT", "")]);
    assert!(ran.err.contains("WORKER_OUT"), "{}", ran.err);
    assert!(!restored(&ran));
    assert_eq!(install.server("cashpilot.db"), "old db");
}

/// `cp` works, and then the copied identity is gone.
const LOSE_THE_ID: &str =
    r#"cp() { command cp "$@" || return; rm -f "$DATA/.restore-incoming/.worker_id"; }"#;
/// The last step fails as on a full disk, after the old data has been set aside.
const FULL_DISK: &str = r#"cp() { case "$1 $2" in *".restore-incoming/. "*) echo "No space left on device" >&2; return 1;; esac; command cp "$@"; }
mv() { case "$1" in *.restore-incoming/.worker_key) echo "No space left on device" >&2; return 1;; esac; command mv "$@"; }"#;

#[test]
fn a_restore_that_fails_late_keeps_the_data_that_the_worker_had() {
    for (hook, said) in [
        (LOSE_THE_ID, ".worker_id or .worker_key did not arrive"),
        (FULL_DISK, "Putting the worker backup in place failed"),
        ("cp() { return 1; }", ""),
    ] {
        let install = Install::with_worker();
        let before = install.worker_data();
        let ran = install.restore(&[("WORKER_HOOK", hook)]);
        let steps = install.steps();
        assert!(steps.has("worker-copy") && !steps.has("up"), "{steps:?}");
        assert!(!ran.out.contains("Worker identity and key restored") && !restored(&ran));
        assert!(ran.err.contains(said), "{}", ran.err);
        assert_eq!(install.worker_data(), before, "{}", ran.err);
        assert_eq!(install.server("cashpilot.db"), "old db");
        assert!(!install.locked());
    }
}

#[test]
fn a_restore_that_cannot_undo_itself_says_where_the_old_data_is() {
    let install = Install::with_worker();
    let hook = FULL_DISK.replace(
        "*.restore-incoming/.worker_key)",
        "*.restore-incoming/.worker_key|*.restore-previous/*)",
    );
    let ran = install.restore(&[("WORKER_HOOK", &hook)]);
    assert!(!install.steps().has("up") && !install.locked());
    assert!(ran.err.contains(".restore-previous"), "{}", ran.err);
    assert_eq!(install.worker(".restore-previous/.worker_id"), "old-id");
    assert_eq!(install.worker(".restore-previous/.local-only"), "x");

    let again = install.restore(&[]);
    assert!(again.err.contains(".restore-previous") && !restored(&again));
    assert_eq!(install.worker(".restore-previous/.worker_id"), "old-id");
    assert_eq!(install.server("cashpilot.db"), "old db");
}

/// With CASHPILOT_DATA_DIR the worker reads another folder than the root of its volume.
#[test]
fn a_worker_with_its_own_data_folder_gets_its_identity_there() {
    for exists in [true, false] {
        let install = Install::with_worker();
        fs::remove_dir_all(install.lab.at("worker")).expect("it goes");
        install.lab.file("worker/kept-at-the-root", "r");
        if exists {
            install.lab.file("worker/state/.worker_id", "fresh-id");
            install.lab.file("worker/state/.made-after-the-backup", "x");
        }
        let ran = install.restore(&[
            ("FAKE_WORKER_ENV", "CASHPILOT_DATA_DIR=/data/state"),
            ("FAKE_WORKER_READS", "state"),
        ]);
        assert!(restored(&ran), "{}", ran.err);
        assert!(install.steps().has("up-saw-worker-id saved-id"));
        assert_eq!(contents(&install.lab.at("worker/state")), saved_worker());
        assert_eq!(
            names(&install.lab.at("worker")),
            ["kept-at-the-root", "state"]
        );
    }
}

/// What the copy container writes outside the worker's volume is gone when it ends.
#[test]
fn a_data_folder_outside_the_workers_volume_changes_nothing() {
    for folder in ["/state", "state", "", "/data/../etc"] {
        let install = Install::with_worker();
        let before = install.worker_data();
        let ran = install.restore(&[("FAKE_WORKER_ENV", &format!("CASHPILOT_DATA_DIR={folder}"))]);
        assert!(ran.err.contains("CASHPILOT_DATA_DIR"), "{}", ran.err);
        assert!(ran.err.contains("nothing changed"), "{}", ran.err);
        assert!(install.steps().changed_nothing(), "{:?}", install.steps());
        assert_eq!(install.server("cashpilot.db"), "old db");
        assert_eq!(install.worker_data(), before);
        assert!(!install.locked());
    }
}

#[test]
fn a_data_folder_behind_a_link_is_not_followed() {
    for reads in ["state", "state/inner"] {
        let install = Install::with_worker();
        let outside = install.lab.folder("outside");
        symlink(&outside, install.lab.at("worker/state")).expect("a link");
        let before = install.worker_data();
        let ran = install.restore(&[
            (
                "FAKE_WORKER_ENV",
                &format!("CASHPILOT_DATA_DIR=/data/{reads}"),
            ),
            ("FAKE_WORKER_READS", reads),
        ]);
        assert!(!ran.out.contains("Worker identity and key restored") && !restored(&ran));
        assert!(!install.steps().has("up"));
        assert_eq!(
            names(&outside),
            [""; 0],
            "the restore wrote outside the volume"
        );
        assert!(
            ran.err.contains("is a link") && ran.err.contains("nothing changed"),
            "{}",
            ran.err
        );
        assert_eq!(install.worker_data(), before);
        assert_eq!(install.server("cashpilot.db"), "old db");
        assert!(!install.locked());
    }
}

// --- The worker alone, and the steps after an interruption.

fn restore_the_worker_only(install: &Install, hook: &str) -> Ran {
    let saved = format!("BACKUP={}", install.lab.text("saved-worker"));
    let given = "BACKUP=cashpilot-worker-backup-YYYYMMDD-HHMMSS";
    let block = worker_only_block();
    assert!(block.contains(given));
    install.run(
        "bash",
        &block.replace(given, &saved),
        &[("WORKER_HOOK", hook)],
    )
}

#[test]
fn the_restore_of_the_worker_alone_replaces_its_data() {
    for left in [false, true] {
        let install = Install::with_worker();
        if left {
            // What an interrupted restore was deleting.
            install
                .lab
                .file("worker/.restore-incoming/.old-only", "old");
        }
        let ran = restore_the_worker_only(&install, "");
        assert!(ran.ok(), "{}", ran.err);
        assert_eq!(install.worker_data(), saved_worker());
        let steps = install.steps();
        assert_eq!(
            steps.0.last().map(String::as_str),
            Some("docker start cashpilot-worker")
        );
    }
}

/// .restore-previous holds the only copy of the old data after a restore that failed.
#[test]
fn the_restore_of_the_worker_alone_keeps_what_was_set_aside() {
    let install = Install::with_worker();
    fs::remove_dir_all(install.lab.at("worker")).expect("it goes");
    for (file, text) in [
        (".restore-previous/.worker_id", "old-id"),
        (".restore-previous/.worker_key", "old-key"),
        (".restore-previous/.local-only", "x"),
        (".worker_id", "half-restored"),
    ] {
        install.lab.file(&format!("worker/{file}"), text);
    }
    let before = install.worker_data();
    let hook = r#"cp() { case "$*" in *".restore-incoming/. ."*) echo "No space left on device" >&2; return 1;; esac; command cp "$@"; }"#;
    let ran = restore_the_worker_only(&install, hook);
    assert!(!ran.ok());
    assert_eq!(install.worker_data(), before);
    let said = "holds the worker data an interrupted restore set aside";
    assert!(
        ran.err.contains(said) && ran.err.contains("nothing changed"),
        "{}",
        ran.err
    );
    let steps = install.steps();
    for step in ["docker stop", "docker start", "cp-into-worker"] {
        assert!(
            !steps.0.iter().any(|line| line.starts_with(step)),
            "{steps:?}"
        );
    }
    let block = worker_only_block();
    let find: Vec<_> = block
        .lines()
        .filter(|line| line.contains("find "))
        .collect();
    assert_eq!(find.len(), 1);
    for kept in ["! -name .restore-incoming", "! -name .restore-previous"] {
        assert!(find[0].contains(kept), "{}", find[0]);
    }
}

/// The old data is in two folders then, and both can hold a folder with the same name.
#[test]
fn the_old_data_of_the_worker_can_be_put_back() {
    for backup_in_place in [false, true] {
        let install = Install::with_worker();
        let worker = install.lab.at("worker");
        fs::remove_dir_all(&worker).expect("it goes");
        for (file, text) in [
            (".kept/a", "old a"),
            (".worker_id", "old id"),
            ("..odd", "old odd"),
            ("-dash", "old dash"),
        ] {
            install
                .lab
                .file(&format!("worker/.restore-previous/{file}"), text);
        }
        symlink("nowhere", worker.join(".restore-previous/gone")).expect("a link");
        if backup_in_place {
            install.lab.file("worker/.kept/b", "backup b");
            install.lab.file("worker/.worker_id", "backup id");
        } else {
            install.lab.file("worker/zz-not-moved-yet", "old z");
        }
        let ran = install.run("bash", &put_back_block(), &[]);
        assert!(ran.ok(), "{}", ran.err);
        assert!(ran.out.contains("The old worker data is back"));
        let mut wanted = vec!["-dash", "..odd", ".kept", ".worker_id", "gone"];
        if !backup_in_place {
            wanted.push("zz-not-moved-yet");
        }
        assert_eq!(names(&worker), wanted);
        assert_eq!(names(&worker.join(".kept")), ["a"]);
        assert_eq!(install.worker(".worker_id"), "old id");
        assert_eq!(
            install.worker("..odd") + &install.worker("-dash"),
            "old oddold dash"
        );
        assert!(is_link(&worker.join("gone")));
    }
}

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|entry| entry.is_symlink())
}

#[test]
fn an_interrupted_put_back_can_be_done_again() {
    for after in [".local-only", ".restore-incoming/.node-accounts.db"] {
        let install = Install::with_worker();
        let before = install.worker_data();
        let hook = format!(
            r#"mv() {{ command mv "$@" || exit 1; case "$1" in */{after}) kill -KILL "$$" ;; esac; }}"#
        );
        let ran = install.restore(&[("WORKER_HOOK", &hook)]);
        assert!(!install.steps().has("up"), "{}", ran.out);
        let worker = install.lab.at("worker");
        assert!(worker.join(".restore-previous/.local-only").exists());
        let moved_in = after.starts_with(".restore-incoming/");
        assert_eq!(worker.join(".node-accounts.db").exists(), moved_in);

        let stop = r#"mv() { command mv "$@" || exit 1; exit 9; }"#;
        let ran = install.run("bash", &put_back_block(), &[("WORKER_HOOK", stop)]);
        assert_eq!(ran.code, Some(9));
        assert!(install.run("bash", &put_back_block(), &[]).ok());
        let mut left = install.worker_data();
        left.retain(|name, _| name.split('/').next() != Some(".restore-incoming"));
        assert_eq!(left, before);
    }
}

/// Once the backup is in place, what is left of the old data must not come back over it.
#[test]
fn an_interrupted_last_delete_cannot_put_half_the_old_data_back() {
    let install = Install::with_worker();
    let hook = r#"rm() {
      if [ "$1" = -rf ] && [ -f "$2/.local-only" ]; then
        command rm -f "$2/.worker_id"; exit 9
      fi
      command rm "$@"
    }"#;
    install.restore(&[("WORKER_HOOK", hook)]);
    assert!(!install.steps().has("up"));
    assert_eq!(install.server("cashpilot.db"), "restored db");
    let ran = install.run("bash", &put_back_block(), &[]);
    assert!(ran.err.contains("nothing to put back"), "{}", ran.err);
    assert_eq!(install.worker(".worker_id"), "saved-id");
    assert_eq!(install.worker(".worker_key"), "saved-key");
    assert!(!install.lab.at("worker/.restore-previous").exists());
    assert!(
        install
            .lab
            .at("worker/.restore-incoming/.local-only")
            .exists()
    );
    let again = install.restore(&[]);
    assert!(restored(&again), "{}", again.err);
    assert_eq!(install.worker_data(), saved_worker());
}

#[test]
fn the_last_delete_does_not_move_the_old_data_into_another_folder() {
    let install = Install::with_worker();
    let hook = r#"if [ -d "$DATA/.restore-previous" ]; then mkdir "$DATA/.restore-incoming"; fi"#;
    install.restore(&[("WORKER_HOOK", hook)]);
    assert!(!install.steps().has("up"));
    assert_eq!(install.worker(".restore-previous/.worker_key"), "old-key");
    assert_eq!(names(&install.lab.at("worker/.restore-incoming")), [""; 0]);
}

/// A second start on the page, or one before the worker's copy, brings the double entry back.
#[test]
fn only_the_last_step_of_the_restore_starts_anything() {
    let page = read(PAGE);
    let (_, restore) = page.split_once("## Restore").expect("Restore");
    let (restore, _) = restore
        .split_once("### What the logs should say")
        .expect("its end");
    let mut starts = blocks(restore);
    starts.retain(|block| re("compose up|docker start").is_match(block));
    let block = restore_block();
    assert_eq!(starts, [block.as_str()]);
    let at = |step: &str| block.find(step).expect("the step");
    assert_eq!(block.matches("docker compose up -d").count(), 1);
    assert!(at("--volumes-from cashpilot-worker") < at("docker compose up -d"));
    assert!(at("docker stop cashpilot-worker") < at("docker stop cashpilot-ui"));
    // Ctrl-C during this one can leave the block waiting.
    assert!(!block.contains("docker compose stop"));
}

// --- Pasted into zsh, the shell of macOS. It takes a comment for a command.

/// The lines where the shell of the reader sees a comment: a `#` at the start of a word, outside
/// quotes. A `#` in a quoted script belongs to the shell in the container.
fn comments(block: &str) -> Vec<usize> {
    let (mut found, mut quote) = (Vec::new(), None);
    for (number, line) in block.lines().enumerate() {
        let (mut before, mut chars) = (' ', line.chars());
        while let Some(c) = chars.next() {
            match (quote, c) {
                (None | Some('"'), '\\') => {
                    chars.next();
                }
                (None, '\'' | '"') => quote = Some(c),
                (None, '#') if " \t;&|()<>".contains(before) => {
                    found.push(number);
                    break;
                }
                (Some(open), c) if c == open => quote = None,
                _ => {}
            }
            before = c;
        }
    }
    found
}

#[test]
fn no_block_on_the_page_holds_a_comment_for_the_readers_shell() {
    let sample = "# a whole line\necho a  # after a command\nsh -c '\n  # inside the container script\n  true'\necho '#' \"#\"\ndocker compose create;# first install only\ntrue && # after an and\ntrue&&# no space\necho a#b ${#x} $#\n";
    assert_eq!(comments(sample), [0, 1, 6, 7, 8]);
    let blocks = blocks(&read(PAGE));
    assert!(blocks.contains(&server_block()) && blocks.contains(&restore_block()));
    for block in &blocks {
        assert_eq!(comments(block), [0; 0], "{block}");
    }
}

/// What zsh prints for a line that it cannot run. It goes on then, so the result can look right.
fn zsh_errors(ran: &Ran) -> Vec<&str> {
    let error = re(r"command not found|parse error|unmatched|bad (?:pattern|substitution)");
    ran.err
        .lines()
        .filter(|line| error.is_match(line))
        .collect()
}

#[test]
fn the_blocks_work_pasted_into_zsh() {
    if shells(&["zsh"]).is_empty() {
        return;
    }
    for broken in ["# a comment\necho after\n", "echo )\necho after\n"] {
        let ran = Lab::new().paste_into_zsh(broken, &[]);
        assert!(
            ran.out.contains("after") && !zsh_errors(&ran).is_empty(),
            "{}",
            ran.err
        );
    }

    let lab = Lab::new();
    let docker = open_docker(r#"printf 'key' > "$3""#);
    let ran = lab.paste_into_zsh(&(docker + &server_block()), &[]);
    assert_eq!(zsh_errors(&ran), [""; 0]);
    let saved = lab.at(&backup_in(&lab));
    assert_eq!(
        names(&saved),
        [
            ".fernet_key",
            ".identity_key",
            ".secret_key",
            "cashpilot.db"
        ]
    );
    assert_eq!(text(&saved.join("cashpilot.db")), "db");

    for worker in [false, true] {
        let install = if worker {
            Install::with_worker()
        } else {
            Install::new()
        };
        let path = |name: &str| install.lab.text(name);
        let (saved, server) = (path("saved"), path("server"));
        let (saved_worker, worker_data) = (path("saved-worker"), path("worker"));
        let mut env = vec![
            ("OUT", saved.as_str()),
            ("FAKE_BACKUP", &saved),
            ("FAKE_DATA", &server),
            ("WORKER_OUT", "none"),
        ];
        if worker {
            env.extend([
                ("WORKER_OUT", saved_worker.as_str()),
                ("FAKE_WORKER_BACKUP", &saved_worker),
                ("FAKE_WORKER_DATA", &worker_data),
                ("FAKE_WORKER_ENV", "CASHPILOT_DATA_DIR=/data/state"),
                ("FAKE_WORKER_MOUNTS", "/run/cashpilot-docker\n/data"),
            ]);
        }
        let ran = install.lab.paste_into_zsh(&restore_block(), &env);
        assert_eq!(zsh_errors(&ran), [""; 0]);
        assert!(restored(&ran), "{}", ran.err);
        assert_eq!(install.server("cashpilot.db"), "restored db");
        assert_eq!(install.server(".fernet_key"), "restored fernet");
        assert!(!install.locked());
        if worker {
            assert_eq!(install.worker("state/.worker_id"), "saved-id");
        }
    }
}
