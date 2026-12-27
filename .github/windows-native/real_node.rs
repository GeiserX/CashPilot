//! Trial branch only. The real Mysterium program, downloaded, started, stopped, killed and started
//! again by the engine, without a network. The workflow copies this file over
//! `crates/desktop-start/tests/native_gate.rs`, which has no harness: the flag that starts a
//! program needs a `main`.
//!
//! The options of `service`, with the service types, are the ones of the catalog. The arguments
//! before that word differ: a local test network, and every server is the one in this file. The
//! plain start of the catalog would look for the real servers.
//!
//! Two parts: a node from its start to its removal, and a node of before that runs already and gets
//! the service types of the catalog.

use cashpilot_desktop_app::{BoxFuture, FakeDirectStart};
use cashpilot_desktop_native::firewall::{
    FirewallError, FirewallHost, HostFirewall, NativeFirewall, firewall_rule_name,
};
use cashpilot_desktop_native::native::{
    Downloader, Gate, NATIVE_GATE_FLAG, NativeDeploySpec, NativeError, NativeProvider,
    NativeService, os_identity, run_native_gate,
};
use cashpilot_desktop_runtime::crypto::NativeRegistryEntry;
use cashpilot_desktop_runtime::process_probe::{
    LiveProcessProbe, is_pid_alive, list_candidate_pids, look_at_pid, signal_pid,
};
use cashpilot_desktop_services::DesktopCatalogProvider;
use cashpilot_desktop_services::catalog_view::shipped;
use cashpilot_desktop_start::native::{Download, ThisFirewall};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SLUG: &str = "mysterium";
/// The order for the process of the second part.
const SECOND: &str = "a-running-node";
const TYPES: &str = "--active-services=";
const NOBODY: &str = "0x0000000000000000000000000000000000000001";
const LIMIT: Duration = Duration::from_secs(5 * 60);

/// The download of the app. For a trial on a computer that must not reach any network, a file.
enum Source {
    Real(Download),
    File(PathBuf),
}

impl Downloader for Source {
    fn get<'a>(&'a self, url: &'a str, max: u64) -> BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
        assert!(url.contains("/1.38.5/"), "{url}");
        match self {
            Self::Real(real) => real.get(url, max),
            Self::File(file) => {
                let read = std::fs::read(file).map_err(|e| e.to_string());
                Box::pin(async move { read.map(|body| (200, body)) })
            }
        }
    }
}

/// Every server that the node knows. It notes what it was asked.
fn stand_in() -> (u16, Arc<Mutex<Vec<String>>>) {
    fn answer(mut stream: TcpStream, port: u16, asked: &Mutex<Vec<String>>) -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut read = BufReader::new(stream.try_clone()?);
        let mut first = String::new();
        read.read_line(&mut first)?;
        let mut length = 0u64;
        loop {
            let mut line = String::new();
            if read.read_line(&mut line)? == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        std::io::copy(&mut read.take(length), &mut std::io::sink())?;
        asked.lock().unwrap().push(first.trim().to_owned());
        let one = format!(
            r#"[{{"hermes_address":"{NOBODY}","operator":"{NOBODY}","url":"http://127.0.0.1:{port}/hermes","version":2,"approved":true}}]"#
        );
        let body = match first.contains("observed/hermes") {
            true => format!(r#"{{"1":{one},"137":{one}}}"#),
            false => "{}".to_owned(),
        };
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let all = Arc::clone(&asked);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let all = Arc::clone(&all);
            std::thread::spawn(move || drop(answer(stream, port, &all)));
        }
    });
    (port, asked)
}

/// The arguments before the word `service`.
fn offline(state: &Path, stand_in: u16, api: u16) -> String {
    let server = format!("http://127.0.0.1:{stand_in}");
    let mut args: Vec<String> = Vec::new();
    // Not the folders of its identity and its settings: a start with these is refused, because the
    // engine names the folder.
    for dir in ["log", "runtime", "script", "node-ui"] {
        std::fs::create_dir_all(state.join(dir)).unwrap();
        args.push(format!("'--{dir}-dir={}'", state.join(dir).display()));
    }
    for chain in ["1", "2"] {
        args.push(format!("--chains.{chain}.knownHermeses={NOBODY}"));
        args.push(format!("--chains.{chain}.hermes={NOBODY}"));
    }
    for name in [
        "ip-detector",
        "discovery.address",
        "transactor.address",
        "mmn.api-address",
        "observer.address",
        "pilvytis.address",
        "affiliator.address",
        "access-policy.address",
        "feedback.url",
        "ether.client.rpcl1",
        "ether.client.rpcl2",
    ] {
        args.push(format!("--{name}={server}"));
    }
    args.push(format!("--tequilapi.port={api}"));
    let fixed = "--network=localnet --ui.enable=false --sse.enable=false \
        --local-service-discovery=false --quality.type=none --location.type=manual \
        --location.country=US --broker-address=nats://127.0.0.1:1 --tequilapi.address=127.0.0.1 \
        --keystore.lightweight=true --log-level=info";
    format!("{} {fixed}", args.join(" "))
}

type Events = Arc<Mutex<Vec<String>>>;

/// An engine on `dir`, as each start of the app makes one.
fn engine_on(dir: &Path, events: &Events, catalog: Option<NativeService>) -> Arc<NativeProvider> {
    let source = match std::env::var_os("REAL_NODE_FILE") {
        Some(file) => Source::File(file.into()),
        None => Source::Real(Download::product()),
    };
    let mut engine = NativeProvider::new(
        dir,
        Arc::new(FakeDirectStart::default()),
        Arc::new(HostFirewall(ThisFirewall)),
        Arc::new(source),
    );
    engine.set_gate(Gate::of_this_app());
    if let Some(service) = catalog {
        engine.set_catalog(move |slug| (slug == SLUG).then(|| service.clone()));
    }
    let all = Arc::clone(events);
    engine.set_event_recorder(move |_, event, detail| {
        println!("event {event}: {detail}");
        all.lock().unwrap().push(format!("{event} {detail}"));
    });
    Arc::new(engine)
}

/// The service of the catalog, its options after the word `service`, and the types in them.
fn of_the_catalog() -> (NativeService, String, BTreeSet<String>) {
    let catalog = DesktopCatalogProvider::new(shipped().catalog());
    let service = NativeService::from_catalog(&catalog.get(SLUG).unwrap().raw);
    let (before, options) = service.command.split_once(" service ").unwrap();
    // The offline arguments replace these, and the level has to be the one of the catalog.
    assert!(before.contains("--log-level=info "));
    let chosen = options
        .split_whitespace()
        .find_map(|option| option.strip_prefix(TYPES))
        .expect("the catalog chooses no service types");
    let chosen = chosen.split(',').map(str::to_owned).collect();
    let options = options.to_owned();
    (service, options, chosen)
}

/// What the stand-in was asked. The node only reads.
fn only_read(asked: &Mutex<Vec<String>>) {
    let asked = asked.lock().unwrap().clone();
    let mut kinds = BTreeMap::new();
    for one in &asked {
        *kinds.entry(one.as_str()).or_insert(0) += 1;
    }
    println!("the stand-in was asked: {kinds:#?}");
    assert!(!asked.is_empty(), "the node did not use the stand-in");
    let changes = asked.iter().filter(|a| !a.starts_with("GET "));
    let changes: Vec<_> = changes.collect();
    assert!(
        changes.is_empty(),
        "it wanted to change something: {changes:?}"
    );
}

fn free_port() -> u16 {
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    free.local_addr().unwrap().port()
}

struct Node {
    engine: Arc<NativeProvider>,
    dir: PathBuf,
    /// The home folder that the service has.
    home: PathBuf,
    api: u16,
    /// The service types that the catalog chooses.
    chosen: BTreeSet<String>,
    events: Events,
}

impl Node {
    /// The service with everything that a deploy of it needs.
    fn spec(&self, service: NativeService) -> NativeDeploySpec {
        // On Windows the engine makes its own rule of the firewall, beside the one of the workflow.
        let step = self.engine.admin_step(&service, SLUG).unwrap();
        assert_eq!(step.needed, cfg!(windows), "{step:?}");
        NativeDeploySpec {
            slug: SLUG.into(),
            service,
            admin_approval: Some(step),
            ..Default::default()
        }
    }

    fn program(&self) -> PathBuf {
        let name = if cfg!(windows) { "myst.exe" } else { "myst" };
        self.dir.join("native").join(SLUG).join(name)
    }

    /// Each process of this very program file.
    fn running(&self) -> Vec<u32> {
        processes_of(&self.program())
    }

    fn entry(&self) -> NativeRegistryEntry {
        self.engine.read_registry().unwrap().entries[SLUG].clone()
    }

    fn pid(&self) -> i32 {
        self.entry().pid
    }

    /// What the node wrote in each start so far.
    fn starts(&self) -> Vec<String> {
        let log = std::fs::read(self.dir.join("native").join(SLUG).join("log")).unwrap_or_default();
        let log = String::from_utf8_lossy(&log).into_owned();
        let starts = log.split("Starting Mysterium Node 1.38.5").skip(1);
        starts.map(str::to_owned).collect()
    }

    /// The identity of each start so far, as the node says it, or nothing while it has none yet.
    fn identities(&self) -> Vec<String> {
        let starts = self.starts();
        // It can say it twice.
        let said = starts
            .iter()
            .map(|s| s.rsplit_once("Unlocked identity: ").map(|(_, id)| id));
        said.map(|id| id.unwrap_or_default().chars().take(42).collect())
            .collect()
    }

    /// The service types of each start so far. The node notes the options of each one that it runs.
    fn service_types(&self) -> Vec<BTreeSet<String>> {
        let of = |start: &String| {
            let options = start.split("Service start options: {").skip(1);
            let types = options.filter_map(|o| o.lines().next()?.split_once(" Type:"));
            types
                .filter_map(|(_, t)| t.split_whitespace().next())
                .map(str::to_owned)
                .collect()
        };
        self.starts().iter().map(of).collect()
    }

    /// The folder that a node uses by itself, in the home folder that the service has here.
    fn folder(&self) -> PathBuf {
        self.home.join(".mysterium")
    }

    /// The engine named this folder to the process, and no other one.
    fn uses_its_folder(&self, pid: i32) {
        let LiveProcessProbe::Alive(node) = look_at_pid(pid) else {
            panic!("process {pid} cannot be read");
        };
        assert!(node.argv_known, "the arguments cannot be read");
        let named = node
            .data_dir
            .expect("the node was started without a folder");
        let real = |path: &Path| std::fs::canonicalize(path).unwrap();
        assert_eq!(real(Path::new(&named)), real(&self.folder()));
    }

    /// It wrote no debug line in spite of its log level.
    fn keeps_its_log_level(&self) {
        let log = std::fs::read(self.dir.join("native").join(SLUG).join("log")).unwrap();
        let log = String::from_utf8_lossy(&log).into_owned();
        let levels: Vec<&str> = log.split("Log level: ").skip(1).collect();
        assert!(!levels.is_empty(), "the log does not name its level");
        for level in levels {
            assert!(level.starts_with("info"), "{:?}", level.lines().next());
        }
        let (all, wrong) = debug_lines(&log);
        let all = all.join("\n");
        assert!(
            wrong.is_empty(),
            "debug lines: {wrong:#?}\nof all these:\n{all}"
        );
    }

    /// The files of the identity with what is in them.
    fn keys(&self) -> BTreeMap<String, Vec<u8>> {
        let files = std::fs::read_dir(self.folder().join("keystore"));
        let files = files.into_iter().flatten().flatten();
        let files = files.map(|f| (f.file_name().to_string_lossy().into_owned(), f.path()));
        let files = files.filter(|(name, _)| name.starts_with("UTC--"));
        files.map(|(n, p)| (n, std::fs::read(p).unwrap())).collect()
    }

    fn api_answers(&self) -> bool {
        let to = ([127, 0, 0, 1], self.api).into();
        TcpStream::connect_timeout(&to, Duration::from_millis(500)).is_ok()
    }

    /// The `nth` start is over: one process, the right program, its identity, its interface and the
    /// service types of the catalog.
    async fn is_up(&self, nth: usize) -> i32 {
        self.is_up_with(nth, 0).await
    }

    /// As [`Self::is_up`], with at least `more` other service types.
    async fn is_up_with(&self, nth: usize, more: usize) -> i32 {
        until("the identity of the node", || {
            self.identities()
                .get(nth - 1)
                .is_some_and(|id| id.len() == 42)
        })
        .await;
        until("the interface of the node", || self.api_answers()).await;
        until("the service types of the node", || {
            self.service_types()[nth - 1].len() >= self.chosen.len() + more
        })
        .await;
        let types = self.service_types().swap_remove(nth - 1);
        match more {
            0 => assert_eq!(types, self.chosen, "other types"),
            _ => assert!(types.is_superset(&self.chosen), "not the types of before"),
        }
        let pid = self.pid();
        assert!(pid > 0 && is_pid_alive(pid));
        assert_eq!(self.running(), [pid as u32], "not exactly one process");
        assert_eq!(self.identities().len(), nth, "it started more often");
        assert_eq!(self.keys().len(), 1, "not exactly one identity");
        self.uses_its_folder(pid);
        println!(
            "start {nth}: process {pid}, identity {}, {} service types",
            self.identities()[nth - 1],
            types.len()
        );
        pid
    }

    async fn is_gone(&self, pid: i32) {
        assert!(!is_pid_alive(pid), "process {pid} is still there");
        assert_eq!(self.running(), [0u32; 0], "a process is left");
        assert!(!self.api_answers(), "something still answers on its port");
        assert_eq!(self.pid(), 0, "the list still names a process");
    }

    fn count(&self, event: &str) -> usize {
        let events = self.events.lock().unwrap();
        events.iter().filter(|e| e.starts_with(event)).count()
    }
}

/// All debug lines with their number, and those of them that should not be there. The node notes how
/// it reads its settings and sets up its log file before the level counts, so these two places may
/// have some, and only in the first lines of a start, which are the ones around its level.
fn debug_lines(log: &str) -> (Vec<String>, Vec<String>) {
    let level = |line: &str| line.contains("Log level: ");
    let starts: Vec<usize> = log
        .lines()
        .enumerate()
        .filter_map(|(at, line)| level(line).then_some(at))
        .collect();
    let (mut all, mut wrong) = (Vec::new(), Vec::new());
    for (at, line) in log.lines().enumerate() {
        if !line.contains("DBG") && !line.contains("TRC") {
            continue;
        }
        let numbered = format!("{}: {line}", at + 1);
        let settings = ["/config/config.go:", "/logconfig/rollingwriter/"];
        let of_the_settings = settings.iter().any(|place| line.contains(place));
        if !of_the_settings || !starts.iter().any(|start| start.abs_diff(at) <= 40) {
            wrong.push(numbered.clone());
        }
        all.push(numbered);
    }
    (all, wrong)
}

/// The list of Windows has only the names of the files, and no other program there has this one.
fn processes_of(program: &Path) -> Vec<u32> {
    let name = program.file_name().unwrap();
    let same = |pid: u32, listed: Option<&str>| match cfg!(windows) {
        true => listed.is_some_and(|exe| name.eq_ignore_ascii_case(exe)),
        false => os_identity(pid as i32).is_some_and(|(exe, _)| Path::new(&exe) == program),
    };
    let all = list_candidate_pids().unwrap().into_iter();
    all.filter(|(pid, listed)| same(*pid, listed.as_deref()))
        .map(|(pid, _)| pid)
        .collect()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < end, "waited too long for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// End it as somebody else would, not through the engine.
fn kill_from_outside(pid: i32) {
    let pid = pid.to_string();
    let done = match cfg!(windows) {
        true => Command::new("taskkill").args(["/F", "/PID", &pid]).status(),
        false => Command::new("/bin/kill").args(["-KILL", &pid]).status(),
    };
    assert!(done.unwrap().success());
}

async fn the_real_node(dir: PathBuf) {
    let (port, asked) = stand_in();
    let api = free_port();
    let (mut service, options, chosen) = of_the_catalog();
    println!("the catalog chooses {chosen:?}");
    let before = offline(&dir.join("state"), port, api);
    service.command = format!("{before} service {options}");
    let events = Events::default();
    let node = Node {
        engine: engine_on(&dir, &events, None),
        home: dir.join("home"),
        dir: dir.clone(),
        api,
        chosen,
        events,
    };
    let engine = &node.engine;

    let mut spec = node.spec(service);
    std::fs::create_dir_all(&node.home).unwrap();
    let home = node.home.to_string_lossy().into_owned();
    let folders = ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"];
    spec.env = folders.map(|f| (f.to_owned(), home.clone())).into();

    let held = engine.lock_for_change(SLUG, "Mysterium", 30).await.unwrap();
    engine.deploy(&held, &spec, None).await.unwrap();
    let first = node.is_up(1).await;
    let keys = node.keys();
    engine.stop(&held, SLUG, 30).await.unwrap();
    node.is_gone(first).await;
    println!("stop: nothing is left");

    engine.start(&held, SLUG).await.unwrap();
    // The supervisor needs the lock for its own start.
    drop(held);
    let second = node.is_up(2).await;
    assert_ne!(second, first);
    assert_eq!(node.keys(), keys, "another identity after a stop");

    assert_eq!(node.count("restarted"), 0);
    kill_from_outside(second);
    until("the start by the supervisor", || {
        node.count("restarted") > 0
    })
    .await;
    let third = node.is_up(3).await;
    assert_ne!(third, second);
    assert_eq!(node.keys(), keys, "another identity after a kill");
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(node.is_up(3).await, third, "it did not stay");
    assert_eq!(node.count("process_error"), 1);
    assert_eq!(node.count("restarted"), 1);
    assert_eq!(node.count("restart_error"), 0);
    let said = node.identities();
    assert!(said.iter().all(|i| *i == said[0]), "{said:?}");

    let held = engine.lock_for_change(SLUG, "Mysterium", 30).await.unwrap();
    engine.stop(&held, SLUG, 30).await.unwrap();
    node.is_gone(third).await;
    // The removal takes the log too.
    node.keeps_its_log_level();
    engine.remove(&held, SLUG, 30).await.unwrap();
    assert!(!node.program().exists());
    assert_eq!(node.keys(), keys, "the identity went with the program");
    if cfg!(windows) {
        let rule = firewall_rule_name(SLUG, &node.program().to_string_lossy());
        assert!(
            !ThisFirewall.read_rule(&rule).unwrap().found,
            "{rule} is left"
        );
        println!("removal: the rule of the firewall is gone");
    }
    println!("removal: the program is gone, and its identity stayed");

    only_read(&asked);
}

/// A node of before runs already: it was started without a choice of service types, and its list has
/// an empty field for the ports. The next start of the app gives it the types of the catalog. The
/// engine leaves a service alone that names a home folder, so this one uses the home of this process.
async fn a_running_node(dir: PathBuf) {
    let (port, asked) = stand_in();
    let api = free_port();
    let (service, options, chosen) = of_the_catalog();
    let before = offline(&dir.join("state-of-before"), port, api);
    // The catalog, with its service types in this order.
    let catalog = |types: Vec<&str>| {
        let others = options.split_whitespace().filter(|o| !o.starts_with(TYPES));
        let others: Vec<_> = others.collect();
        let mut service = service.clone();
        service.command = format!(
            "{before} --udp.ports=${{UDP_PORTS}} service {} {TYPES}{}",
            others.join(" "),
            types.join(",")
        );
        service
    };
    let types: Vec<&str> = chosen.iter().map(String::as_str).collect();
    let mut old = service.clone();
    old.command = format!("{before} service --agreed-terms-and-conditions");

    let events = Events::default();
    let mut node = Node {
        engine: engine_on(&dir, &events, None),
        home: home_of_before(&dir),
        dir: dir.clone(),
        api,
        chosen: chosen.clone(),
        events: Arc::clone(&events),
    };
    let spec = node.spec(old);
    let held = node.engine.lock_for_change(SLUG, "Mysterium", 30).await;
    let held = held.unwrap();
    node.engine.deploy(&held, &spec, None).await.unwrap();
    drop(held);
    let first = node.is_up_with(1, 1).await;
    let keys = node.keys();
    node.engine.detach(SLUG).await;

    let state = dir.join("native").join("state.json");
    let mut list: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    let vars = list["entries"][SLUG]["env"].as_array_mut().unwrap();
    vars.retain(|var| !var.as_str().unwrap().starts_with("UDP_PORTS="));
    vars.push("UDP_PORTS=".into());
    std::fs::write(&state, list.to_string()).unwrap();
    assert!(!node.entry().args.iter().any(|a| a.starts_with(TYPES)));

    node.engine = engine_on(&dir, &events, Some(catalog(types.clone())));
    if cfg!(windows) {
        let (program, nets) = (node.entry().bin_path, node.entry().firewall_block);
        assert!(!nets.is_empty(), "it has no networks to block");
        let firewall = HostFirewall(ThisFirewall);
        firewall.remove(SLUG, &program, true).unwrap();
        assert!(!firewall.exists(SLUG, &program).unwrap());
        let refused = node.engine.take_over_slug(SLUG).await.unwrap_err();
        assert!(
            matches!(
                refused,
                NativeError::Firewall(FirewallError::AdminApprovalNeeded { .. })
            ),
            "{refused:?}"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(node.is_up_with(1, 1).await, first, "it did not run on");
        assert!(!node.entry().args.iter().any(|a| a.starts_with(TYPES)));
        assert_eq!(node.count("restarted"), 0);
        println!("without the rule: the same process runs on, and the rule is asked for");
        firewall.ensure(SLUG, &program, &nets, true).unwrap();
    }

    assert!(node.engine.take_over_slug(SLUG).await.unwrap());
    assert_ne!(node.pid(), first, "it runs on with the types of before");
    let second = node.is_up(2).await;
    let args = node.entry().args;
    let ports: Vec<_> = args.iter().filter(|a| a.contains("udp.ports")).collect();
    assert_eq!(ports, ["--udp.ports=23000:23029"]);
    assert_eq!(node.keys(), keys, "another identity with other types");
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(node.is_up(2).await, second, "it did not stay");
    assert_eq!(node.count("restarted"), 1);
    println!("with the catalog: started again once, with {ports:?}");
    node.engine.detach(SLUG).await;

    let reversed = types.into_iter().rev().collect();
    node.engine = engine_on(&dir, &events, Some(catalog(reversed)));
    assert!(node.engine.take_over_slug(SLUG).await.unwrap());
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(node.is_up(2).await, second, "the order started it again");
    assert_eq!(node.entry().args, args);
    assert_eq!(node.count("restarted"), 1);
    assert_eq!(node.count("process_error"), 0);
    println!("the same types in another order: nothing starts again");

    let held = node.engine.lock_for_change(SLUG, "Mysterium", 30).await;
    let held = held.unwrap();
    node.engine.stop(&held, SLUG, 30).await.unwrap();
    node.is_gone(second).await;
    node.engine.remove(&held, SLUG, 30).await.unwrap();
    assert_eq!(node.keys(), keys, "the identity went with the program");
    only_read(&asked);
}

/// The home folder of the second part. A node keeps its last service types beside its identity, so
/// it is not the one of the first part.
fn home_of_before(dir: &Path) -> PathBuf {
    dir.join("home-of-before")
}

/// Run one part to its end, and leave no program behind.
fn run(dir: &Path, part: impl Future<Output = ()> + Send + 'static) {
    let on = tokio::runtime::Runtime::new().unwrap();
    let work = on.spawn(async move { tokio::time::timeout(LIMIT, part).await });
    let done = on.block_on(work);
    // No supervisor any more, so what is ended now stays so.
    on.shutdown_timeout(Duration::from_secs(5));
    let name = if cfg!(windows) { "myst.exe" } else { "myst" };
    for pid in processes_of(&dir.join("native").join(SLUG).join(name)) {
        let _ = signal_pid(pid, true);
    }
    match done {
        Ok(Ok(())) => {}
        Ok(Err(_)) => panic!("the real node took longer than {LIMIT:?}"),
        Err(e) => {
            let log = std::fs::read(dir.join("native").join(SLUG).join("log")).unwrap_or_default();
            println!("the end of its log:\n{}", {
                let log = String::from_utf8_lossy(&log).into_owned();
                let lines: Vec<_> = log.lines().collect();
                lines[lines.len().saturating_sub(60)..].join("\n")
            });
            panic!("real_node failed: {e}");
        }
    }
}

fn main() {
    let order = std::env::args().nth(1);
    if order.as_deref() == Some(NATIVE_GATE_FLAG) {
        std::process::exit(run_native_gate());
    }
    // The workflow blocks the network of the program at this very path first.
    let dir = std::env::var_os("REAL_NODE_DIR").expect("REAL_NODE_DIR is not set");
    let dir = PathBuf::from(dir);
    if order.as_deref() == Some(SECOND) {
        return run(&dir, a_running_node(dir.clone()));
    }
    std::fs::create_dir(&dir).expect("REAL_NODE_DIR has to be new");
    #[cfg(unix)]
    let dir = dir.canonicalize().unwrap();
    run(&dir, the_real_node(dir.clone()));
    println!("the real node: ok");

    let home = home_of_before(&dir);
    std::fs::create_dir(&home).unwrap();
    let mut second = Command::new(std::env::current_exe().unwrap());
    second.arg(SECOND).env("REAL_NODE_DIR", &dir);
    second.env("HOME", &home).env("USERPROFILE", &home);
    assert!(second.status().unwrap().success(), "a running node failed");
    println!("a running node: ok");
    println!("real_node: 2 passed; 0 failed");
}
