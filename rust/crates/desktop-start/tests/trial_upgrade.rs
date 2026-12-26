//! Disposable hosted Linux only. The Go process is built in an isolated copy of 056620b.
//! Real systemd registration only in disposable trial accounts. All login data are synthetic.
#![cfg(unix)]
#[path = "../../desktop-runtime/tests/support/no_vm.rs"]
mod no_vm;
mod support;

use cashpilot_desktop_app::KeychainBackendAdapter;
use cashpilot_desktop_runtime::{
    handover::flow::{news, news_are_read},
    handover::{guard, preflight},
    paths::TargetOs,
    takeover::*,
    turn::{HelperLock, WorkTurn},
};
use cashpilot_desktop_services::DesktopCatalogProvider;
use cashpilot_docker_engine::{DockerEngine, ResolveEnv};
use rusqlite::Connection;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use support::{Started, keychain, options, parts, with_parts};
use tokio::runtime::Handle;
const DB: &str = "data/cashpilot-desktop.db";
const IMAGE: &str = "alpine:3.21.3";
const HOST: &str = "CASHPILOT_TRIAL_DOCKER";
const NET: &str = "cashpilot-isolated";
type Check = Result<(), String>;
fn check(ok: bool, why: impl Into<String>) -> Check {
    if ok { Ok(()) } else { Err(why.into()) }
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn go(dir: &Path) -> Command {
    let mut cmd = Command::new(env::var_os("TRIAL_GO").unwrap());
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.parent().unwrap())
        .env("CASHPILOT_UPGRADE_FIXTURE", "disposable")
        .env("CASHPILOT_DESKTOP_DATA_DIR", dir);
    cmd
}

fn run(cmd: &mut Command) -> Result<String, String> {
    let out = cmd.output().map_err(err)?;
    check(
        out.status.success(),
        format!("{}: {}", out.status, String::from_utf8_lossy(&out.stderr)),
    )?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().into())
}
fn copy(src: &Path, to: &Path) -> Check {
    fs::create_dir(to).map_err(err)?;
    for e in fs::read_dir(src).map_err(err)? {
        let e = e.map_err(err)?;
        let target = to.join(e.file_name());
        let ty = e.file_type().map_err(err)?;
        if ty.is_dir() {
            copy(&e.path(), &target)?
        } else {
            check(ty.is_file(), "unexpected link")?;
            fs::copy(e.path(), target).map_err(err)?;
        }
    }
    Ok(())
}
type Tree = BTreeMap<PathBuf, Vec<u8>>;
fn tree(root: &Path) -> Result<Tree, String> {
    snapshot_tree(root, None)
}
const REGISTRY: &str = "native/state.json";
fn snapshot_tree(root: &Path, registry: Option<&fs::File>) -> Result<Tree, String> {
    fn walk(root: &Path, dir: &Path, out: &mut Tree, registry: Option<&fs::File>) -> Check {
        for e in fs::read_dir(dir).map_err(err)? {
            let e = e.map_err(err)?;
            let path = e.path();
            let ty = e.file_type().map_err(err)?;
            let key = path.strip_prefix(root).unwrap().to_owned();
            if ty.is_dir() {
                out.insert(key, vec![0]);
                walk(root, &path, out, registry)?
            } else {
                check(ty.is_file(), "link")?;
                let mut bytes = if key == Path::new(REGISTRY)
                    && let Some(mut fd) = registry
                {
                    use std::io::{Read, Seek};
                    fd.rewind().map_err(err)?;
                    let mut buf = vec![];
                    fd.read_to_end(&mut buf).map_err(err)?;
                    buf
                } else {
                    fs::read(&path).map_err(err)?
                };
                bytes.push(1);
                out.insert(key, bytes);
            }
        }
        Ok(())
    }
    let mut files = Tree::new();
    walk(root, root, &mut files, registry)?;
    Ok(files)
}
type Vars = BTreeMap<String, String>;
fn vars(path: &Path) -> Vars {
    [
        (
            "CASHPILOT_DESKTOP_DATA_DIR".into(),
            path.to_string_lossy().into_owned(),
        ),
        (
            "HOME".into(),
            path.parent().unwrap().to_string_lossy().into_owned(),
        ),
    ]
    .into()
}

struct Sandbox {
    dir: PathBuf,
    job: Mutex<Option<(String, Vec<String>)>>,
    old: Mutex<Option<Child>>,
    foreground: Mutex<Option<Child>>,
    stubborn: bool,
}
impl Sandbox {
    fn empty(dir: &Path) -> Self {
        Self {
            dir: dir.into(),
            job: Mutex::new(None),
            old: Mutex::new(None),
            foreground: Mutex::new(None),
            stubborn: false,
        }
    }
    fn legacy(dir: &Path, stubborn: bool) -> Result<Self, String> {
        let mut me = Self::empty(dir);
        me.stubborn = stubborn;
        let child = Self::go_process(dir, "--daemon")?;
        *me.job.lock().unwrap() = Some((env::var("TRIAL_GO").unwrap(), vec!["--daemon".into()]));
        *me.old.lock().unwrap() = Some(child);
        Ok(me)
    }
    fn go_process(dir: &Path, mode: &str) -> Result<Child, String> {
        let mut child = go(dir)
            .arg(mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(err)?;
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .map_err(err)?;
        check(line.trim() == "ready", "legacy store helper did not open")?;
        Ok(child)
    }
    fn take(&self) -> Result<TakeoverOutcome, String> {
        let keys = keychain();
        let backend = KeychainBackendAdapter(&keys);
        let exe = env::current_exe().map_err(err)?;
        let env = vars(&self.dir);
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Linux,
            &self.dir,
            Some(&self.dir),
            &env,
            std::process::id(),
            None,
            exe.to_str().unwrap(),
            10000,
            self,
            self,
            &backend,
            &SystemClock,
        )
        .with_vm_host(&no_vm::NoVm)
        .with_legacy_hostname("trial-machine")
        .with_timeouts(
            Duration::from_secs(4),
            Duration::from_secs(2),
            Duration::from_millis(40),
        );
        let result = cashpilot_desktop_runtime::takeover::run(&ctx)?;
        println!(
            "takeover {:?}: {:?} reason={:?} migration={} copy={} registration={:?} stopped={:?} detail={}",
            self.dir.file_name(),
            result.state,
            result.reason,
            result.migrated,
            result.published_copy,
            result.registration,
            result.stopped_pids,
            result.detail
        );
        Ok(result)
    }
    fn done(&self) -> Result<TakeoverOutcome, String> {
        let out = self.take()?;
        check(
            out.state == TakeoverState::Done && out.undecryptable_rows == 0,
            format!("takeover {} {}", out.reason, out.detail),
        )?;
        Ok(out)
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        for slot in [&self.foreground, &self.old] {
            if let Some(mut c) = slot.lock().unwrap().take() {
                let _ = c.stdin.take();
                let _ = c.wait();
            }
        }
    }
}
impl ProcessTable for Sandbox {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        Ok([&self.old, &self.foreground]
            .iter()
            .filter_map(|p| p.lock().unwrap().as_ref().map(Child::id))
            .collect())
    }
    fn probe(&self, pid: u32) -> ProcProbe {
        for (slot, role) in [
            (&self.old, ObservedProcessRole::Daemon),
            (&self.foreground, ObservedProcessRole::Window),
        ] {
            if let Some(c) = slot.lock().unwrap().as_mut()
                && c.id() == pid
                && matches!(c.try_wait(), Ok(None))
            {
                return ProcProbe::Alive(ProcIdentity {
                    exe_path: env::var("TRIAL_GO").unwrap(),
                    start_time_ms: 1000,
                    role,
                    argv_known: true,
                    data_dir: None,
                    env_known: true,
                    env_vars: vars(&self.dir),
                });
            }
        }
        ProcProbe::Gone
    }
    fn signal(&self, pid: u32, _: StopSignal) -> Check {
        if self.stubborn {
            return Err("trial helper refused shutdown".into());
        }
        let mut held = self.old.lock().unwrap();
        let child = held.as_mut().ok_or("no trial helper")?;
        check(pid == child.id(), "unknown PID")?;
        child.stdin.take();
        check(
            child.wait().map_err(err)?.success(),
            "legacy helper close failed",
        )?;
        *held = None;
        Ok(())
    }
}
impl HelperRegistrar for Sandbox {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        Ok(self.job.lock().unwrap().as_ref().map(|j| j.0.clone()))
    }
    fn registered_args(&self) -> Result<Option<Vec<String>>, String> {
        Ok(self.job.lock().unwrap().as_ref().map(|j| j.1.clone()))
    }
    fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
        Ok(self.registered_args()?.as_deref() == Some(args))
    }
    fn registered_helper_env(&self) -> Result<Option<Vars>, String> {
        Ok(Some(vars(&self.dir)))
    }
    fn registered_env_data_dir(&self) -> Result<Option<String>, String> {
        Ok(Some(self.dir.display().to_string()))
    }
    fn registration_content(&self) -> Result<Option<String>, String> {
        Ok(self.job.lock().unwrap().as_ref().map(|j| format!("{j:?}")))
    }
    fn fence_launch_authority(
        &self,
        exe: &str,
        args: &[String],
        _: MayEnd<'_>,
    ) -> Result<RewriteResult, String> {
        self.rewrite_in_place(exe, args, false)
    }
    fn rewrite_in_place(
        &self,
        exe: &str,
        args: &[String],
        _: bool,
    ) -> Result<RewriteResult, String> {
        let mut job = self.job.lock().unwrap();
        let to = Some((exe.into(), args.to_owned()));
        if *job == to {
            return Ok(RewriteResult::Unchanged);
        }
        *job = to;
        Ok(RewriteResult::Rewritten)
    }
}
fn backups(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir.join("backups")).map_err(err)? {
        let path = entry.map_err(err)?.path();
        if path.join(DB).is_file() {
            found.push(path)
        }
    }
    Ok(found)
}
fn read(dir: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(dir.join(DB), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(err)
}
fn rows(dir: &Path) -> Result<Vec<(String, f64, String, String)>, String> {
    let db = read(dir)?;
    let mut stmt = db
        .prepare("SELECT platform,balance,currency,created_at FROM earnings ORDER BY id")
        .map_err(err)?;
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)
}
fn same_data(base: &Path, dir: &Path, legacy: bool) -> Check {
    let saved = rows(base)?;
    let history = rows(dir)?;
    check(history == saved && history.len() == 4, "history differs")?;
    let mut latest = BTreeMap::new();
    for (slug, value, currency, _) in &history {
        check(currency == "USD", "currency")?;
        latest.insert(slug, value);
    }
    let total: f64 = latest.values().map(|v| **v).sum();
    check(latest.len() == 2 && total == 10.0, "balance total")?;
    let db = read(dir)?;
    let integrity: String = db
        .query_row("pragma integrity_check", [], |r| r.get(0))
        .map_err(err)?;
    check(integrity == "ok", "integrity check")?;
    for (table, n) in [
        ("deployments", 3),
        ("usage_hourly", 26),
        ("activity_samples", 1),
    ] {
        let got: i64 = db
            .query_row(&format!("select count(*) from {table}"), [], |r| r.get(0))
            .map_err(err)?;
        check(got == n, format!("{table} got {got} expected {n}"))?;
    }
    let config: Value =
        serde_json::from_slice(&fs::read(dir.join("config.json")).map_err(err)?).map_err(err)?;
    check(
        (if legacy {
            config["timezone"] == "Europe/Madrid" && config["autoUpdate"] == true
        } else {
            config.get("timezone").is_none() && config.get("autoUpdate").is_none()
        }) && config["displayCurrency"] == "EUR"
            && config["activityEnabled"] == true
            && config["collectIntervalMinutes"] == 47
            && config["mode"] == "lead"
            && config["retentionDays"] == 120
            && config["isolation"] == "on",
        "lost settings",
    )?;
    println!(
        "four original timed readings, two latest balances total {total:.2} USD, usage=26 activity=1, integrity and settings OK"
    );
    Ok(())
}
fn rollback(base: &Path, dir: &Path, ids: &[String], name: &str) -> Check {
    let all = backups(dir)?;
    check(
        all.len() == 1,
        format!("expected one original backup, got {}", all.len()),
    )?;
    let original = tree(&all[0])?;
    let restored = dir.with_file_name(name);
    copy(&all[0], &restored)?;
    same_data(base, &restored, true)?;
    let msg = run(go(&restored).arg("check").args(ids))?;
    println!("rollback on separate copy: {msg}");
    check(tree(&all[0])? == original, "rollback changed the backup")
}
fn refusal(base: &Path, dir: &Path, key: &str, sql: &str, reason: &str) -> Check {
    copy(base, dir)?;
    if key == "wal" {
        let db = Connection::open(dir.join(DB)).map_err(err)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; UPDATE earnings SET balance=balance+1 WHERE id=1").map_err(err)?;
        let path = dir.join(format!("{DB}-wal"));
        let bytes = fs::read(&path).map_err(err)?;
        drop(db);
        fs::remove_file(dir.join(DB)).map_err(err)?;
        fs::write(path, bytes).map_err(err)?;
    } else if sql.is_empty() {
        let file = dir.join("config.json");
        let mut cfg: Value = serde_json::from_slice(&fs::read(&file).map_err(err)?).map_err(err)?;
        cfg["mode"] = if key == "server" {
            "follower"
        } else {
            "future"
        }
        .into();
        cfg["serverCommandsChosen"] = true.into();
        cfg["serverCommandsOff"] = false.into();
        fs::write(file, cfg.to_string()).map_err(err)?;
    } else {
        Connection::open(dir.join(DB))
            .map_err(err)?
            .execute_batch(sql)
            .map_err(err)?;
    }
    let _turn = window(dir)?;
    let before = tree(dir)?;
    let setup = setup(dir);
    println!("setup {key} {setup:?}");
    let result = Sandbox::empty(dir).take()?;
    let after = tree(dir)?;
    if before != after {
        for k in before.keys().chain(after.keys()) {
            if before.get(k) != after.get(k) {
                println!("{key} changed {k:?}")
            }
        }
    }
    check(
        setup == Err(reason)
            && result.state == TakeoverState::Refused
            && result.reason == reason
            && before == after,
        format!("{key} refused incorrectly or wrote to disk"),
    )
}
const REASONS: [(&str, &str, &str); 9] = [
    (
        "route",
        "INSERT INTO routes(slug,proxy_id,created_at) VALUES ('trial',1,'then')",
        "feature_missing",
    ),
    (
        "vm",
        "INSERT INTO securevm_placements(slug,state,install_id) VALUES ('trial','placed','fixture')",
        "feature_missing",
    ),
    (
        "proxy",
        "INSERT INTO proxied_copies(proxy_id,slug,created_at) VALUES (1,'trial','then')",
        "feature_missing",
    ),
    ("server", "", "feature_missing"),
    (
        "backup",
        "INSERT INTO state_backups(slug,method,confirmed_at) VALUES ('trial','export','then')",
        "feature_missing",
    ),
    (
        "restore",
        "INSERT INTO restore_holds(slug,started_at) VALUES ('trial','then')",
        "feature_missing",
    ),
    ("mode", "", "feature_unknown"),
    ("newer", "PRAGMA user_version=999", "database_incompatible"),
    ("wal", "", "database_unreadable"),
];

// A process used solely to exercise on-disk migration. No Docker or host adapters.
#[test]
#[ignore = "spawned only from the isolated upgrade trial"]
fn cut() {
    let root = PathBuf::from(env::var_os("HOME").unwrap());
    let point = env::var("TRIAL_POINT").unwrap();
    assert!(matches!(point.as_str(), "commit" | "committed"));
    assert!(
        root.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("cpapp.")
    );
    let dir = root.join(&point);
    assert_eq!(dir.canonicalize().unwrap(), dir);
    cashpilot_desktop_runtime::fault::set_hook(Some(Box::new(move |p| {
        if p == format!("{point} cashpilot-desktop.db") {
            println!("CUT {p}");
            std::io::stdout().flush()?;
            std::thread::sleep(Duration::from_secs(45));
        }
        Ok(())
    })));
    let _turn = window(&dir).unwrap();
    let _ = Sandbox::empty(&dir).take();
    panic!("kill point missed")
}
fn interrupt(base: &Path, point: &str) -> Check {
    use std::os::unix::process::ExitStatusExt;
    let dir = base.with_file_name(point);
    copy(base, &dir)?;
    let mut child = Command::new(env::current_exe().map_err(err)?)
        .args(["--ignored", "--exact", "cut", "--nocapture"])
        .env("TRIAL_POINT", point)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(err)?;
    let mut cut = false;
    for line in BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
    {
        println!("child {line}");
        if line.starts_with("CUT ") {
            child.kill().map_err(err)?;
            cut = true;
            break;
        }
    }
    let exit = child.wait().map_err(err)?;
    check(cut && exit.signal() == Some(9), "missed real kill")?;
    println!("SIGKILL pid {} at {point}", child.id());
    let _turn = window(&dir)?;
    let sandbox = Sandbox::empty(&dir);
    sandbox.done()?;
    check(
        sandbox.registered_exe()?.is_none(),
        "created unsolicited registration",
    )?;
    same_data(base, &dir, false)?;
    check(!backups(&dir)?.is_empty(), "lost backup during crash")
}

const DOCKER: &str = "/usr/bin/docker";
const NAMES: [&str; 6] = [
    "cashpilot-trial",
    "cashpilot-trial-2",
    "cashpilot-guard",
    "cashpilot-pending",
    "outsider",
    "listener",
];
struct Trial {
    host: String,
    id: String,
    data: PathBuf,
}
impl Trial {
    fn new() -> Result<Self, String> {
        check(
            cfg!(target_os = "linux")
                && env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
                && env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted"),
            "only on hosted Linux",
        )?;
        let host = env::var(HOST).map_err(err)?;
        check(
            host == "unix:///var/run/docker.sock"
                && fs::canonicalize("/var/run/docker.sock").map_err(err)?
                    == Path::new("/run/docker.sock")
                && env::var_os("DOCKER_HOST").is_none()
                && env::var_os("DOCKER_CONTEXT").is_none(),
            "unsafe endpoint",
        )?;
        let home = PathBuf::from(env::var("HOME").map_err(err)?);
        let root = PathBuf::from(env::var("RUNNER_TEMP").map_err(err)?);
        check(
            home.canonicalize().map_err(err)? == home
                && home.parent() == Some(root.as_path())
                && home
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("cpapp.")
                && fs::read_dir(&home).map_err(err)?.next().is_none(),
            "need private empty HOME",
        )?;
        check(
            PathBuf::from(env::var("TRIAL_GO").map_err(err)?) == root.join("CashPilot-Desktop"),
            "wrong legacy binary",
        )?;
        let mut trial = Trial {
            host,
            id: String::new(),
            data: home.join("live"),
        };
        trial.id = trial.identity()?;
        check(
            !trial.id.is_empty() && trial.d(&["ps", "-aq"])?.is_empty(),
            "expected empty engine",
        )?;
        println!("verified empty engine {}", trial.id);
        Ok(trial)
    }
    fn identity(&self) -> Result<String, String> {
        self.d(&["info", "-f", "{{.ID}}"])
    }
    fn d(&self, args: &[&str]) -> Result<String, String> {
        run(Command::new(DOCKER)
            .env("PATH", "/usr/bin:/bin")
            .env("DOCKER_CONFIG", self.data.parent().unwrap().join(".docker"))
            .args(["--host", &self.host])
            .args(args))
    }

    fn start(&self, turn: &WorkTurn) -> Result<(Started, DockerEngine), String> {
        // Reuse only the fixture catalog plumbing, fake keychain, registrar and offline providers.
        // Neither constructor opens a socket. Install the trial engine before Desktop::new.
        let mut p = parts(0, Arc::new(keychain()));
        // The explicit host in this private resolver snapshot disables fallback candidates.
        p.engine = DockerEngine::found_in(ResolveEnv {
            vars: [("DOCKER_HOST".to_owned(), self.host.clone())].into(),
            ..Default::default()
        });
        let engine = p.engine.clone();
        check(
            engine.endpoint().map_err(|e| e.to_string())?.target.key() == self.host,
            "wrong resolved address",
        )?;
        p.round = Duration::from_secs(2);
        let files = ["trial", "guard", "pending"].map(|slug| {
            let extra = match slug {
                "guard"|"pending" => "  fence_gated: true\n",
                "trial" => "  entrypoint: [sleep]\n  health_signals:\n    - pattern: 'trial idle'\n      means: 'Trial idle.'\n      state: idle\n",
                _ => "  entrypoint: [sleep, '3600']\n",
            };
            (PathBuf::from(format!("{slug}.yml")), format!(
                "name: {slug}\nslug: {slug}\ncategory: bandwidth\nstatus: active\ndescription: Trial\nshort_description: Trial\ndocker:\n  image: {IMAGE}\n{extra}"))
        });
        let files = files
            .iter()
            .map(|(path, text)| (path.clone(), text.as_bytes()));
        let cat = cashpilot_catalog::Catalog::load_entries(files, None).unwrap();
        assert!(cat.diagnostics().is_empty(), "{:?}", cat.diagnostics());
        p.catalog = Arc::new(DesktopCatalogProvider::new(Arc::new(cat)));
        let app = with_parts(p);
        app.desktop
            .start(options(&self.data, false), &Handle::current(), turn)?;
        Ok((app, engine))
    }

    async fn ready(&self, app: &Started, engine: &DockerEngine) -> Check {
        let until = Instant::now() + Duration::from_secs(45);
        loop {
            if matches!(engine.engine_now().await, Ok((_, false)))
                && app.desktop.services.container_cli().await == "docker"
            {
                return Ok(());
            }
            check(
                Instant::now() < until,
                format!("no first pass: {:?}", app.events.errors()),
            )?;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn open(&self, turn: &WorkTurn) -> Result<Started, String> {
        check(self.identity()? == self.id, "engine changed")?;
        let (app, engine) = self.start(turn)?;
        if let Err(e) = self.ready(&app, &engine).await {
            app.close().await;
            return Err(e);
        }
        Ok(app)
    }

    fn lan(&self, from: &str, url: &str) -> Result<bool, String> {
        let out = Command::new(DOCKER)
            .env("PATH", "/usr/bin:/bin")
            .env("DOCKER_CONFIG", self.data.parent().unwrap().join(".docker"))
            .args([
                "--host", &self.host, "exec", from, "wget", "-T", "3", "-O", "-", url,
            ])
            .output()
            .map_err(|e| e.to_string())?;
        let error = String::from_utf8_lossy(&out.stderr);
        if out.status.success() {
            check(out.stdout == b"trial-lan\n", "unexpected LAN response")?;
            return Ok(true);
        }
        check(
            error.contains("timed out"),
            format!("invalid LAN probe: {error}"),
        )?;
        Ok(false)
    }

    fn blocked(&self, source: &str, url: &str) -> Check {
        check(
            self.lan("outsider", url)?,
            "LAN listener unreachable by control",
        )?;
        check(
            !self.lan(source, url)?,
            "fenced container reached the LAN listener",
        )?;
        let reply = self.d(&[
            "exec",
            source,
            "wget",
            "-T",
            "8",
            "-qO-",
            "http://example.com/",
        ])?;
        check(
            reply.contains("Example Domain"),
            "internet response missing",
        )?;
        println!("outsider reached {url}, {source} timed out, example.com returned Example Domain");
        Ok(())
    }

    fn fixture(&self) -> Result<(Vec<String>, String), String> {
        let opts = cashpilot_desktop_fence::lanfence::fence_network_options();
        let mut args = vec![
            "network".to_string(),
            "create".into(),
            "--driver".into(),
            "bridge".into(),
        ];
        for (k, v) in opts.options {
            args.extend(["--opt".into(), format!("{k}={v}")]);
        }
        for (k, v) in opts.labels {
            args.extend(["--label".into(), format!("{k}={v}")]);
        }
        args.push(NET.into());
        self.d(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
        self.d(&["pull", IMAGE])?;
        let mut ids = vec![];
        for (i, slug) in ["trial", "trial", "guard", "pending"]
            .into_iter()
            .enumerate()
        {
            let name = NAMES[i];
            let copy = if i == 1 { "2" } else { "1" };
            let gated = i >= 2;
            let id = self.d(&[
                "run",
                "-d",
                "--init",
                "--name",
                name,
                "--network",
                NET,
                "--dns",
                "1.1.1.1",
                "--label",
                "cashpilot.managed=true",
                "--label",
                "cashpilot.runtime=existing-docker",
                "--label",
                &format!("cashpilot.service={slug}"),
                "--label",
                &format!("cashpilot.instance={copy}"),
                "--label",
                &format!("cashpilot.fence-gated={gated}"),
                "--restart",
                if gated { "no" } else { "unless-stopped" },
                "-v",
                &format!("{name}-data:/data"),
                IMAGE,
                "sleep",
                "3600",
            ])?;
            self.d(&[
                "exec",
                &id,
                "sh",
                "-c",
                &format!("echo {name} >/data/marker"),
            ])?;
            if gated {
                self.d(&["stop", "-t", "2", &id])?;
            }
            if i != 1 {
                ids.push(id);
            }
        }
        self.d(&[
            "run",
            "-d",
            "--name",
            "outsider",
            "-v",
            "foreign:/data",
            IMAGE,
            "sleep",
            "3600",
        ])?;
        self.d(&[
            "exec",
            "outsider",
            "sh",
            "-c",
            "echo outsider >/data/marker",
        ])?;
        let ip = self.d(&[
            "network",
            "inspect",
            "-f",
            "{{(index .IPAM.Config 0).Gateway}}",
            "bridge",
        ])?;
        check(
            ip.parse::<std::net::Ipv4Addr>()
                .is_ok_and(|addr| addr.is_private()),
            "gateway must be private",
        )?;
        self.d(&["run","-d","--name","listener","--network","host",IMAGE,"sh","-c",
 &format!(r"while :; do printf 'HTTP/1.0 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\ntrial-lan\n' | nc -l -s {ip} -p 18083 >/dev/null || exit 1; done")])?;
        let url = format!("http://{ip}:18083/");
        check(
            self.lan("outsider", &url)? && self.lan("cashpilot-trial", &url)?,
            "pre-fence listener",
        )?;
        Ok((ids, url))
    }
    fn snapshot(&self) -> Result<Value, String> {
        check(self.identity()? == self.id, "engine changed")?;
        let mut args = vec!["container", "inspect"];
        args.extend(NAMES);
        serde_json::from_str(&self.d(&args)?).map_err(err)
    }
    fn exact(&self, before: &Value) -> Check {
        check(
            self.snapshot()? == *before && self.d(&["ps", "-aq"])?.lines().count() == NAMES.len(),
            "container inspection or count changed",
        )
    }
    fn continuity(&self, before: &Value, since: &str) -> Check {
        let now = self.snapshot()?;
        for i in 0..NAMES.len() {
            let a = &before[i];
            let b = &now[i];
            println!(
                "continuity {} id={} start={} restarts={} state={}",
                NAMES[i], b["Id"], b["State"]["StartedAt"], b["RestartCount"], b["State"]["Status"]
            );
            check(
                a["Id"] == b["Id"]
                    && a["State"]["StartedAt"] == b["State"]["StartedAt"]
                    && a["RestartCount"] == b["RestartCount"]
                    && a["State"]["Status"] == b["State"]["Status"]
                    && a["Mounts"] == b["Mounts"],
                format!("{} replaced, restarted or changed", NAMES[i]),
            )?;
            if matches!(i, 0 | 1 | 4) {
                check(
                    self.d(&["exec", NAMES[i], "cat", "/data/marker"])? == NAMES[i],
                    "marker lost",
                )?;
            }
        }
        let until = (chrono::Utc::now().timestamp() + 1).to_string();
        let events = self.d(&[
            "events",
            "--since",
            since,
            "--until",
            &until,
            "--filter",
            "type=container",
            "--format",
            "{{.Actor.ID}} {{.Action}}",
        ])?;
        for line in events.lines() {
            if let Some((id, action)) = line.split_once(' ')
                && before.as_array().unwrap().iter().any(|v| v["Id"] == id)
                && matches!(action, "die" | "start" | "restart" | "stop" | "destroy")
            {
                return Err(format!("unexpected Docker event {line}"));
            }
        }
        Ok(())
    }
}

fn control(n: u8, observed: Check) -> Check {
    match observed {
        Err(reason) => {
            println!("CONTROL U{n} RED: {reason}");
            Ok(())
        }
        Ok(()) => Err(format!("control U{n} unexpectedly passed")),
    }
}
fn verdict(n: u8, result: Check, failed: &mut Vec<u8>) {
    match result {
        Ok(()) => println!("CASE U{n} GREEN"),
        Err(e) => {
            println!("CASE U{n} RED: {e}");
            failed.push(n);
        }
    }
}
fn notice(dir: &Path) -> Check {
    let msg = news(dir).ok_or("no notice for window")?;
    println!("window upgrade notice {msg}");
    check(
        msg.contains("Usage")
            && msg.contains("activity")
            && msg.contains("alert")
            && msg.contains("4.0.1"),
        "incomplete notice",
    )
}
fn stops(dir: &Path, open: &Path) -> Check {
    let names = fs::read_to_string(dir.join("data/fence_gated_stopped")).map_err(err)?;
    println!(
        "recorded stops {:?}, pending marker present={}",
        names.lines().collect::<Vec<_>>(),
        open.exists()
    );
    check(
        !open.exists()
            && ["cashpilot-guard", "cashpilot-pending"]
                .iter()
                .all(|name| names.lines().any(|line| line == *name)),
        "stop absent or still open",
    )
}

impl Trial {
    async fn dashboard(&self, app: &Started, ids: &[String]) -> Check {
        let config = app.live_config()?;
        check(
            config.display_currency == "EUR"
                && config.collect_interval_minutes == 47
                && config.retention_days == 120
                && config.mode == "lead"
                && config.isolation == "on"
                && config.language == "en"
                && config.activity_enabled,
            "live settings differ",
        )?;
        for slug in ["trial", "guard", "pending"] {
            let login = app
                .get_credentials(slug)
                .map_err(|_| format!("unable to decrypt {slug}"))?;
            check(
                login.len() == 1 && login.get("LOGIN") == Some(&format!("trial form text {slug}")),
                format!("{slug} credential mismatch"),
            )?;
        }
        let latest = app.desktop.earnings.latest_earnings()?;
        let amounts: BTreeMap<_, _> = latest
            .iter()
            .map(|row| (row.platform.as_str(), row.balance))
            .collect();
        println!("window latest {amounts:?}, three test logins readable");
        check(
            amounts == [("guard", 6.75), ("trial", 3.25)].into()
                && latest.iter().all(|r| r.currency == "USD"),
            "window earnings differ",
        )?;
        app.desktop.refresh_deployments().await?;
        let mut state = app.desktop.earnings.get_app_state().await?;
        app.desktop.fill_dashboard(&mut state).await?;
        for (i, slug) in ["trial", "guard", "pending"].iter().enumerate() {
            let dep = state
                .deployments
                .iter()
                .find(|d| d.slug == *slug)
                .ok_or(format!("missing {slug}"))?;
            println!("window {slug} {} {}", dep.container_id, dep.status);
            check(
                !dep.container_id.is_empty()
                    && ids[i].starts_with(&dep.container_id)
                    && dep.status == if i == 0 { "running" } else { "exited" },
                "deployment mismatch",
            )?;
        }
        check(
            state.copies.get("trial").is_some_and(|copies| {
                copies.len() == 1 && copies[0].instance == 2 && copies[0].status == "running"
            }),
            "copy missing",
        )
    }
    async fn launch(
        &self,
        turn: &WorkTurn,
        base: &Path,
        ids: &[String],
        before: &Value,
        since: &str,
        url: &str,
    ) -> Check {
        let app = self.open(turn).await?;
        excluded(&self.data)?;
        let result = async {
            let fence = app
                .engines()
                .lan_fence
                .reconcile(app.cancellation_token())
                .await
                .map_err(err)?;
            println!("launch fence {fence:?}");
            check(fence.state == "applied", "LAN fence not applied")?;
            self.continuity(before, since)?;
            self.dashboard(&app, ids).await?;
            same_data(base, &self.data, false)?;
            self.blocked("cashpilot-trial", url)
        }
        .await;
        app.close().await;
        result
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "disposable hosted upgrade trial only"]
async fn upgrade() -> Check {
    let t = Trial::new()?;
    let (ids, url) = t.fixture()?;
    let base = t.data.with_file_name("go-seed");
    println!("{}", run(go(&base).arg("seed").args(&ids))?);
    let before = t.snapshot()?;
    check(
        before
            .as_array()
            .is_some_and(|all| all.len() == NAMES.len()),
        "initial inventory",
    )?;
    for (i, name) in NAMES.iter().enumerate() {
        println!(
            "2.x {name} id={} start={} state={}",
            before[i]["Id"], before[i]["State"]["StartedAt"], before[i]["State"]["Status"]
        );
        check(
            before[i]["State"]["Running"] == !matches!(i, 2 | 3),
            "bad initial state",
        )?;
    }
    t.exact(&before)?;
    let since = (chrono::Utc::now().timestamp() + 1).to_string();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let mut failed = vec![];
    for n in [9, 10, 11] {
        let result = ordinary(n, &ids).and_then(|_| t.continuity(&before, &since));
        verdict(n, result, &mut failed);
    }
    let refusals = (|| -> Check {
        let mut failures = vec![];
        let pre = setup_trials(&base);
        println!("U3 setup preflight {pre:?}");
        if pre.is_err() {
            failures.push("setup");
        }
        for (k, sql, reason) in REASONS {
            let test = refusal(&base, &base.with_file_name(k), k, sql, reason);
            let docker = t.exact(&before);
            println!("U3 {k} refusal and bytes={test:?}, Docker={docker:?}");
            if test.is_err() || docker.is_err() {
                failures.push(k)
            }
        }
        // Change one file on a private control copy after snapshotting.
        let rejected = base.with_file_name("vm");
        let old = tree(&rejected)?;
        fs::write(rejected.join("changed-control"), "changed").map_err(err)?;
        control(3, check(tree(&rejected)? == old, "detected added file"))?;
        check(failures.is_empty(), format!("bad refusals: {failures:?}"))
    })();
    verdict(3, refusals, &mut failed);
    let crashes = (|| -> Check {
        let mut failures = vec![];
        for point in ["commit", "committed"] {
            let test = interrupt(&base, point).and_then(|_| t.exact(&before));
            println!("U5 {point} {test:?}");
            if test.is_err() {
                failures.push(point)
            }
        }
        let damaged = base.with_file_name("damaged");
        copy(&base, &damaged)?;
        Connection::open(damaged.join(DB))
            .map_err(err)?
            .execute("DELETE FROM earnings WHERE id=1", [])
            .map_err(err)?;
        control(5, same_data(&base, &damaged, true))?;
        check(
            failures.is_empty(),
            format!("interrupted points {failures:?}"),
        )
    })();
    verdict(5, crashes, &mut failed);
    let dir = &t.data;
    copy(&base, dir)?;
    // A separate Rust hold record models the stop cut short between Docker's
    // stop and telling the guard. 2.x itself wrote the completed guard stop.
    let engine = DockerEngine::found_in(ResolveEnv {
        vars: [("DOCKER_HOST".into(), t.host.clone())].into(),
        ..Default::default()
    });
    let folder = engine.engine_now().await.map_err(err)?.0;
    let pending = dir
        .join("data/direct_holds/stops")
        .join(folder)
        .join(&ids[2]);
    fs::create_dir_all(pending.parent().unwrap()).map_err(err)?;
    fs::write(&pending, []).map_err(err)?;
    let stop_control = control(6, stops(dir, &pending));
    let first_turn = window(dir)?;
    let sandbox = Sandbox::legacy(dir, false)?;
    let handoff = (|| -> Check {
        let stubborn = base.with_file_name("resistant");
        copy(&base, &stubborn)?;
        let test = Sandbox::legacy(&stubborn, true)?;
        let old = fs::read(stubborn.join(DB)).map_err(err)?;
        let refused = test.take()?;
        check(
            refused.state == TakeoverState::Refused
                && refused.reason == "old_helper_alive"
                && fs::read(stubborn.join(DB)).map_err(err)? == old
                && !refused.migrated,
            "resistant helper was not respected",
        )?;
        drop(test);
        t.exact(&before)?;
        let pid = sandbox.list_pids()?;
        let out = sandbox.done()?;
        check(
            out.migrated
                && out.published_copy
                && pid.len() == 1
                && out.stopped_pids == pid
                && sandbox.list_pids()?.is_empty(),
            "wrong helper handoff",
        )?;
        check(
            sandbox.registered_exe()?.as_deref() == env::current_exe().map_err(err)?.to_str()
                && sandbox.registered_args()?.as_deref()
                    == Some(&[
                        "--daemon".into(),
                        "--data-dir".into(),
                        dir.display().to_string(),
                    ]),
            "wrong replacement registration",
        )?;
        Ok(())
    })();
    let taken = handoff.is_ok();
    let mut wrong = before.clone();
    wrong[0]["Id"] = "wrong".into();
    let first = async {
        control(1, t.continuity(&wrong, &since))?;
        handoff?;
        t.launch(&first_turn, &base, &ids, &before, &since, &url)
            .await
    }
    .await;
    drop(first_turn);
    verdict(1, first, &mut failed);
    let restore = (|| -> Check {
        let mut incorrect = ids.clone();
        incorrect[0] = "wrong".into();
        control(2, rollback(&base, dir, &incorrect, "bad-rollback"))?;
        rollback(&base, dir, &ids, "rollback")
    })();
    verdict(2, restore, &mut failed);
    let news_test = (|| -> Check {
        notice(dir)?;
        news_are_read(dir)?;
        control(4, notice(dir))
    })();
    verdict(4, news_test, &mut failed);
    let stop_test = stop_control
        .and_then(|_| stops(dir, &pending))
        .and_then(|_| t.continuity(&before, &since));
    verdict(6, stop_test, &mut failed);
    let second = async {
        check(taken, "first takeover did not finish")?;
        let picture = || -> Result<_, String> {
            Ok((
                tree(&dir.join("backups"))?,
                fs::read(dir.join("data/.client_id")).map_err(err)?,
                fs::read(dir.join("config.json")).map_err(err)?,
                sandbox.registered_args()?,
                rows(dir)?,
            ))
        };
        let old = picture()?;
        let mut broken = old.clone();
        broken.1.clear();
        control(7, check(old == broken, "identity loss detected"))?;
        let turn = window(dir)?;
        let again = sandbox.done()?;
        check(
            !again.migrated
                && !again.published_copy
                && again.stopped_pids.is_empty()
                && again.registration == RegistrationStatus::Unchanged,
            "repeated takeover",
        )?;
        t.launch(&turn, &base, &ids, &before, &since, &url).await?;
        stops(dir, &pending)?;
        check(
            news(dir).is_none() && picture()? == old,
            "identity, backup, settings, registration, history or notice changed",
        )
    }
    .await;
    verdict(7, second, &mut failed);
    println!(
        "final containers {}\nvolumes {}",
        t.d(&["ps", "-a", "--format", "{{.Names}} {{.ID}} {{.State}}"])?,
        t.d(&["volume", "ls", "-q"])?
    );
    check(failed.is_empty(), format!("failed U cases: {failed:?}"))
}

fn window(dir: &Path) -> Result<WorkTurn, String> {
    WorkTurn::for_window(dir, Duration::ZERO, &|| false).map_err(|e| format!("turn {e:?}"))
}
fn excluded(dir: &Path) -> Check {
    let helper = HelperLock::try_take(dir)
        .map_err(err)?
        .ok_or("unexpected helper")?;
    check(
        WorkTurn::for_helper(dir, &helper).map_err(err)?.is_none(),
        "helper also took work turn",
    )?;
    println!("window holds work turn, concurrent helper refused");
    Ok(())
}
fn setup(dir: &Path) -> Result<bool, &'static str> {
    guard::check_upgrade(dir, &vars(dir), &Sandbox::empty(dir), &no_vm::NoVm).map_err(|s| s.reason)
}
fn setup_trials(base: &Path) -> Check {
    use std::os::unix::fs::PermissionsExt;
    let raw: Value =
        serde_json::from_slice(&fs::read(base.join("config.json")).map_err(err)?).map_err(err)?;
    check(
        raw["autoUpdate"] == true
            && raw["timezone"] == "Europe/Madrid"
            && raw["updateCheckOff"] == true,
        "unexpected Go defaults",
    )?;
    for label in ["legacy-data", "earlier-helper"] {
        let dir = base.with_file_name(label);
        copy(base, &dir)?;
        if label == "earlier-helper" {
            let _turn = window(&dir)?;
            Sandbox::empty(&dir).done()?;
            fs::remove_file(dir.join("data/takeover.json")).map_err(err)?;
        }
        let old = tree(&dir)?;
        let allowed = setup(&dir);
        let full = preflight::check(&preflight::Preflight {
            app_dir: &dir,
            keychain: None,
            free: &|_| Ok(0),
            read_only: true,
        })
        .map_err(|s| s.reason);
        fs::set_permissions(dir.join(DB), fs::Permissions::from_mode(0o400)).map_err(err)?;
        let denied = setup(&dir);
        println!("setup {label} normal={allowed:?} zero free={full:?} read-only DB={denied:?}");
        check(
            allowed == Ok(true)
                && full == Err("insufficient_disk_space")
                && denied == Err("backup_failed")
                && old == tree(&dir)?,
            "wrong setup outcome or changed files",
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "folder-only rehearsal on Studio2"]
fn rehearsal() -> Check {
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    assert!(
        home.is_absolute()
            && home
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("cpapp.")
            && fs::read_dir(&home).unwrap().next().is_none()
    );
    let ids = ["first".into(), "stopped".into(), "pending".into()];
    let base = home.join("base");
    println!("{}", run(go(&base).arg("seed").args(&ids))?);
    setup_trials(&base)?;
    for (k, s, r) in REASONS {
        refusal(&base, &home.join(k), k, s, r)?;
    }
    for p in ["commit", "committed"] {
        interrupt(&base, p)?;
    }
    let dir = home.join("legacy");
    copy(&base, &dir)?;
    let world = Sandbox::legacy(&dir, false)?;
    {
        let _turn = window(&dir)?;
        excluded(&dir)?;
        world.done()?;
        same_data(&base, &dir, false)?;
        rollback(&base, &dir, &ids, "restored")?;
        notice(&dir)?;
    }
    let _again = window(&dir)?;
    check(!world.done()?.migrated, "second migration")
}

// Standalone. A fresh trial HOME, the Go fixture and an inert child are all
// that is needed. No Docker client, installer, system process list or GUI.
struct Sleeper(Child);
impl Drop for Sleeper {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}
fn manifest(dir: &Path, registry: Option<&fs::File>) -> Result<(Tree, String), String> {
    let files = snapshot_tree(dir, registry)?;
    let hasher = || {
        let mut cmd = if cfg!(target_os = "macos") {
            let mut cmd = Command::new("/usr/bin/shasum");
            cmd.args(["-a", "256"]);
            cmd
        } else {
            Command::new("/usr/bin/sha256sum")
        };
        cmd.current_dir(dir)
            .env_clear()
            .env("PATH", "/usr/bin:/bin");
        cmd
    };
    let mut sums = run(hasher().args(files.keys().filter(|p| {
        dir.join(p).is_file() && (registry.is_none() || p.as_path() != Path::new(REGISTRY))
    })))?;
    if let Some(mut fd) = registry {
        use std::io::{ErrorKind, Seek};
        use std::os::unix::fs::MetadataExt;
        let path = dir.join(REGISTRY);
        let original = fd.metadata().map_err(err)?;
        let current = fs::symlink_metadata(&path).map_err(err)?;
        check(
            (original.dev(), original.ino()) == (current.dev(), current.ino())
                && current.mode() & 0o777 == 0
                && fs::File::open(&path).is_err_and(|e| e.kind() == ErrorKind::PermissionDenied),
            "registry replaced or readable",
        )?;
        fd.rewind().map_err(err)?;
        let sum = run(hasher().stdin(Stdio::from(fd.try_clone().map_err(err)?)))?;
        sums.push_str(&format!("\n{sum} {REGISTRY}"));
    }
    check(
        !sums.is_empty()
            && sums.lines().count() == files.values().filter(|v| v.last() == Some(&1)).count(),
        "incomplete checksum inventory",
    )?;
    Ok((files, sums))
}
fn native_message(text: &str) -> bool {
    let text = text.to_lowercase();
    (text.contains("native") || text.contains("without docker") || text.contains("mysterium"))
        && (text.contains("earlier") || text.contains("previous") || text.contains("2.x"))
}
fn native_case(home: &Path, name: &str, control: bool) -> Check {
    let unreadable = name == "U8c";
    let stopped = name != "U8";
    let kind = if stopped {
        "native-stopped"
    } else {
        "native-running"
    };
    let dir = home.join(if unreadable {
        "native-unreadable"
    } else {
        kind
    });
    let service = dir.join("native/mysterium");
    let identity = service.join("keystore/identity.fixture");
    fs::create_dir_all(identity.parent().unwrap()).map_err(err)?;
    fs::write(&identity, "trial identity marker only").map_err(err)?;
    let bin = service.join("myst");
    use std::os::unix::fs::PermissionsExt;
    fs::write(&bin, "#!/bin/sh\nexec /bin/sleep 600\n").map_err(err)?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).map_err(err)?;
    let mut node = Sleeper(
        Command::new(&bin)
            .arg("600")
            .env_clear()
            .env("HOME", home)
            .spawn()
            .map_err(err)?,
    );
    let pid = node.0.id();
    run(go(&dir).arg(kind).arg(pid.to_string()))?;
    check(
        node.0.try_wait().map_err(err)?.is_none(),
        "sleeper exited before trial",
    )?;
    if stopped {
        node.0.kill().map_err(err)?;
        node.0.wait().map_err(err)?;
    }
    let pid = if stopped { 0 } else { pid };
    let state = if stopped { "stopped" } else { "running" };
    let registry: Value =
        serde_json::from_slice(&fs::read(dir.join("native/state.json")).map_err(err)?)
            .map_err(err)?;
    let entry = &registry["entries"]["mysterium"];
    let row: (String, String, String) = read(&dir)?
        .query_row(
            "SELECT runtime,status,container_id FROM deployments WHERE slug='mysterium'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(err)?;
    check(
        entry["slug"] == "mysterium"
            && entry["desired"] == state
            && entry["pid"] == pid
            && entry["binPath"] == bin.to_string_lossy().as_ref()
            && row == ("native".into(), state.into(), pid.to_string()),
        "incorrect 2.x native fixture",
    )?;
    let world = Sandbox::legacy(&dir, false)?;
    *world.foreground.lock().unwrap() = Some(Sandbox::go_process(&dir, "--window")?);
    let pids = world.list_pids()?;
    let job = world.registration_content()?;
    let old_program = fs::read(env::var_os("TRIAL_GO").unwrap()).map_err(err)?;
    check(
        pids.len() == 2 && job.is_some(),
        "missing previous program or helper",
    )?;
    // Prepare the empty folder-turn lock files once. They too are hashed.
    drop(window(&dir)?);
    // Revoke path access after seeding a valid 2.x registry. The observer's
    // original descriptor stays open for checksums, never passed to the app.
    let registry = if unreadable {
        let fd = fs::File::open(dir.join(REGISTRY)).map_err(err)?;
        fd.set_permissions(fs::Permissions::from_mode(0))
            .map_err(err)?;
        Some(fd)
    } else {
        None
    };
    let before = manifest(&dir, registry.as_ref())?;
    println!(
        "{name} native {state}, registry PID {pid}, helper and window {pids:?}, {} SHA-256 checksums",
        before.1.lines().count()
    );
    let mut unchanged = |stage: &str| -> Result<bool, String> {
        let after = manifest(&dir, registry.as_ref())?;
        let alive = world.list_pids()? == pids
            && pids
                .iter()
                .all(|p| matches!(world.probe(*p), ProcProbe::Alive(_)));
        let process =
            node.0.try_wait().map_err(err)?.is_some() == stopped && (stopped || node.0.id() == pid);
        let registered = job == world.registration_content()?
            && old_program == fs::read(env::var_os("TRIAL_GO").unwrap()).map_err(err)?;
        let files = after == before;
        println!(
            "{name} {stage} checksums and bytes unchanged={files}, 2.x processes unchanged={alive}, program and registration unchanged={registered}, native state unchanged={process}"
        );
        if !files {
            for f in before.0.keys().chain(after.0.keys()) {
                if before.0.get(f) != after.0.get(f) {
                    println!("{name} {stage} changed {f:?}");
                }
            }
        }
        Ok(files && alive && registered && process)
    };
    let setup = guard::check_upgrade(&dir, &vars(&dir), &world, &no_vm::NoVm);
    let setup_text = setup.as_ref().err().map(guard::message).unwrap_or_default();
    println!(
        "{name} setup {:?} {setup_text}",
        setup.as_ref().map_err(|s| s.reason)
    );
    let setup_safe = unchanged("setup")?;
    check(
        setup_safe,
        "fixture or earlier processes changed during setup",
    )?;
    let _turn = window(&dir)?;
    let out = world.take()?;
    let start_safe = unchanged("start")?;
    let (reason, message): (&str, fn(&str) -> bool) = if unreadable {
        ("feature_unknown", |text| text.contains(REGISTRY))
    } else {
        ("feature_missing", native_message)
    };
    let refused = setup.as_ref().is_err_and(|s| s.reason == reason)
        && message(&setup_text)
        && out.state == TakeoverState::Refused
        && out.reason == reason
        && message(&out.detail)
        && !out.migrated
        && !out.published_copy
        && out.stopped_pids.is_empty()
        && out.registration == RegistrationStatus::Unchanged;
    let observed = check(
        refused && setup_safe && start_safe,
        format!(
            "native refusal absent, unclear or changed state (setup={setup:?}, start={:?}/{})",
            out.state, out.reason
        ),
    );
    if control {
        check(
            !guard::FEATURES
                .iter()
                .any(|f| f.name == "nativeServices" && f.missing)
                && setup == Ok(true)
                && setup_safe
                && out.reason != "feature_missing",
            "control did not reach a guard-free setup and start",
        )?;
        let why = observed.expect_err("disabled guard should fail the native check");
        println!("CONTROL {name} RED: {why}");
        Ok(())
    } else {
        observed?;
        if unreadable {
            // The read fails before nativeServices is consulted. Challenge the same
            // no-change check with a write on this disposable copy after both refusals.
            let extra = dir.join("changed-control");
            fs::write(&extra, "changed").map_err(err)?;
            let detected = !unchanged("control")?;
            fs::remove_file(extra).map_err(err)?;
            check(
                detected && unchanged("restored")?,
                "U8c missed an added file",
            )?;
            println!("CONTROL U8c RED: an added file broke the unchanged manifest");
        }
        Ok(())
    }
}
#[test]
#[ignore = "isolated 2.x native takeover, no Docker"]
fn native_upgrade() -> Check {
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    check(
        home.is_absolute()
            && home.canonicalize().map_err(err)? == home
            && home
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("cpapp.")
            && fs::read_dir(&home).map_err(err)?.next().is_none()
            && env::var_os("DOCKER_HOST").is_none()
            && env::var_os("DOCKER_CONTEXT").is_none()
            && env::var_os(HOST).is_none(),
        "only a fresh offline trial HOME",
    )?;
    let control = env::var("TRIAL_CONTROL").as_deref() == Ok("nativeServices");
    let mut failures = Vec::new();
    for name in ["U8", "U8b", "U8c"] {
        // Registry read errors are checked before the guard row is consulted.
        if control && name == "U8c" {
            continue;
        }
        match native_case(&home, name, control) {
            Ok(()) if !control => println!("CASE {name} GREEN"),
            Ok(()) => (),
            Err(e) => {
                println!(
                    "{} {name} {}: {e}",
                    if control { "CONTROL" } else { "CASE" },
                    if control { "INVALID" } else { "RED" }
                );
                failures.push(name)
            }
        }
    }
    check(
        failures.is_empty(),
        format!("native cases failed {failures:?}"),
    )
}

const UNIT: &str = "cashpilot-helper.service";

fn manager(args: &[&str]) -> Result<String, String> {
    run(Command::new("systemctl").arg("--user").args(args).arg(UNIT))
}

fn check_setup(cli: &Path, dir: &Path) -> Result<(i32, String), String> {
    let output = Command::new(cli)
        .args(["--check", "--upgrade", "--json"])
        .output()
        .map_err(err)?;
    let status = output.status.code().ok_or("upgrade check crashed")?;
    let report: Value = serde_json::from_slice(&output.stdout).map_err(err)?;
    check(
        report["appDir"] == dir.to_string_lossy().as_ref() && report["exitCode"] == status,
        "wrong default folder or check code",
    )?;
    Ok((
        status,
        report["findings"][0]["code"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    ))
}

fn in_use(dir: &Path, cli: &Path) -> Check {
    let uninstall = || {
        Command::new(cli)
            .args(["--uninstall-cleanup", "--delete-data"])
            .output()
            .map_err(err)?
            .status
            .code()
            .ok_or_else(|| "uninstall crashed".to_string())
    };
    // A helper sees the window ask for the folder and gives way before cleanup starts.
    let helper = HelperLock::try_take(dir)
        .map_err(err)?
        .ok_or("helper already there")?;
    let work = WorkTurn::for_helper(dir, &helper)
        .map_err(err)?
        .ok_or("helper did not start")?;
    let turn = std::thread::scope(|scope| -> Result<WorkTurn, String> {
        let opening = scope.spawn(|| WorkTurn::for_window(dir, Duration::from_secs(15), &|| false));
        let limit = Instant::now() + Duration::from_secs(10);
        while !cashpilot_desktop_runtime::turn::window_is_there(dir).map_err(err)? {
            check(Instant::now() < limit, "window did not ask for the folder")?;
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(work);
        drop(helper);
        opening
            .join()
            .map_err(|_| "opening panicked")?
            .map_err(|e| format!("window lost its turn: {e:?}"))
    })?;
    // The window has acquired its turn but has yet to read the store.
    let saved = tree(dir)?;
    check(
        saved.contains_key(Path::new(DB)) && saved.contains_key(Path::new("config.json")),
        "empty uninstall fixture",
    )?;
    let kept = || -> Check {
        check(dir.is_dir(), "the installation disappeared")?;
        let now = tree(dir)?;
        check(
            saved
                .iter()
                .all(|(path, bytes)| now.get(path) == Some(bytes)),
            "a file changed during uninstall",
        )
    };
    let status = uninstall()?;
    println!("U11 --delete-data with opening window: exit {status}");
    check(status == 4, "uninstall did not return the in-use code")?;
    kept()?;
    drop(turn);
    // Repeat on this same throwaway installation, now without a window.
    let status = uninstall()?;
    check(
        status == 0 && !dir.exists(),
        format!("uncontended erase failed: {status}"),
    )?;
    control(11, kept())
}

#[test]
#[ignore = "fresh hosted Linux user created by registered.sh only"]
fn registered() -> Check {
    use cashpilot_desktop_runtime::paths::resolve_app_dir_and_override;
    let home = PathBuf::from(env::var("HOME").map_err(err)?);
    let n = match home.to_str() {
        Some("/home/cptrial9") => 9,
        Some("/home/cptrial10") => 10,
        Some("/home/cptrial11") => 11,
        _ => return Err("unexpected trial account".into()),
    };
    check(
        cfg!(target_os = "linux")
            && env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
            && env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted")
            && env::var("USER") == Ok(format!("cptrial{n}"))
            && home.join(".hosted-trial").is_file()
            && env::current_exe().map_err(err)? == home.join("probe")
            && env::var_os("DOCKER_HOST").is_none()
            && env::var_os("DOCKER_CONTEXT").is_none(),
        "not a disposable account",
    )?;
    let (dir, custom) = resolve_app_dir_and_override(None)?;
    check(
        custom.is_none() && dir == home.join(".local/share/cashpilot-desktop"),
        "unexpected data folder override",
    )?;
    let cli = home.join("cashpilot-desktop");
    if n == 11 {
        return in_use(&dir, &cli);
    }

    let old = home.join("CashPilot-Desktop");
    let seed = home.join("before");
    copy(&dir, &seed)?;
    run(Command::new(&old).arg("install"))?;
    let ready = home.join(".helper-ready");
    let until = Instant::now() + Duration::from_secs(20);
    let pid = loop {
        if let Some(id) = fs::read_to_string(&ready)
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
        {
            break id;
        }
        check(
            Instant::now() < until,
            "registered Go helper did not open its store",
        )?;
        std::thread::sleep(Duration::from_millis(50));
    };
    let procs = OsProcessTable::new();
    let registrar = OsHelperRegistrar::new(&dir);
    let registered_as = |exe: &Path| -> Check {
        let loaded = manager(&["show", "--property=ExecStart", "--value"])?;
        check(
            registrar.registered_exe()?.as_deref() == exe.to_str()
                && registrar.registered_args_match(&["--daemon".into()])?
                && loaded.contains(&format!("path={} ;", exe.display()))
                && loaded.contains(&format!("argv[]={}", exe.display()))
                && !loaded.contains("--data-dir")
                && manager(&["is-enabled"])?.trim() == "enabled",
            "wrong systemd registration",
        )
    };
    registered_as(&old)?;
    let main_pid = || {
        manager(&["show", "--property=MainPID", "--value"])?
            .trim()
            .parse::<u32>()
            .map_err(err)
    };
    check(
        main_pid()? == pid
            && pid > 1
            && fs::read_link(format!("/proc/{pid}/exe")).map_err(err)? == old,
        "wrong systemd helper PID",
    )?;
    if n == 10 {
        manager(&["stop"])?;
    }
    let expected = if n == 9 { pid } else { 0 };
    check(main_pid()? == expected, "wrong starting state")?;
    // Alter only the registered helper's environment. The calling window still has its usual HOME.
    let unit = home.join(".config/systemd/user").join(UNIT);
    let original = fs::read_to_string(&unit).map_err(err)?;
    let bad = original.replace(
        "[Service]",
        "[Service]\nEnvironment=CASHPILOT_DESKTOP_DATA_DIR=relative",
    );
    check(bad != original, "missing Service section")?;
    fs::write(&unit, bad).map_err(err)?;
    let negative = check_setup(&cli, &dir);
    fs::write(&unit, &original).map_err(err)?;
    run(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
    let (code, reason) = negative?;
    check(
        code == 3 && reason == guard::REASON_UNKNOWN,
        format!("control refused for wrong reason: {code} {reason}"),
    )?;
    let accepted = |status| check(status == 0, format!("--check --upgrade returned {status}"));
    control(n, accepted(code))?;
    let (code, _) = check_setup(&cli, &dir)?;
    accepted(code)?;
    check(
        main_pid()? == expected && fs::read_to_string(&unit).map_err(err)? == original,
        "upgrade check changed helper",
    )?;
    println!(
        "U{n} systemd enabled, running={}, --check --upgrade exit {code}",
        expected != 0
    );
    let _turn = window(&dir)?;
    let keys = keychain();
    let backend = KeychainBackendAdapter(&keys);
    let vars = cashpilot_desktop_runtime::config::current_env_map_for_cli(None)?;
    let ctx = TakeoverContext::new(
        CallerRole::Window,
        TargetOs::Linux,
        &dir,
        None,
        &vars,
        std::process::id(),
        OsProcessTable::current_parent_pid(),
        cli.to_str().unwrap(),
        procs.current_start_time_ms()?,
        &procs,
        &registrar,
        &backend,
        &SystemClock,
    )
    .with_vm_host(&no_vm::NoVm);
    let out = cashpilot_desktop_runtime::takeover::run(&ctx)?;
    println!(
        "U{n} {:?} registration={:?} stopped={} reason={}",
        out.state,
        out.registration,
        out.stopped_pids.len(),
        out.reason
    );
    check(
        out.state == TakeoverState::Done
            && out.registration == RegistrationStatus::Rewritten
            && out.migrated
            && out.published_copy
            && out.undecryptable_rows == 0
            && if n == 9 {
                out.stopped_pids == [pid]
            } else {
                out.stopped_pids.is_empty()
            },
        format!("incomplete takeover: {} {}", out.reason, out.detail),
    )?;
    registered_as(&cli)?;
    check(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "old helper still alive",
    )?;
    same_data(&seed, &dir, false)?;
    manager(&["stop"])?;
    Ok(())
}

fn ordinary(n: u8, ids: &[String]) -> Check {
    let script = PathBuf::from(env::var("RUNNER_TEMP").map_err(err)?).join("registered.sh");
    let output = Command::new("/bin/bash")
        .arg(script)
        .arg(n.to_string())
        .args(ids)
        .output()
        .map_err(err)?;
    let text = String::from_utf8_lossy(&output.stdout);
    print!("{text}");
    check(
        output.status.success()
            && text.contains("test result: ok. 1 passed")
            && text
                .lines()
                .any(|line| line.starts_with(&format!("CONTROL U{n} RED:"))),
        format!(
            "registered case failed {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}
