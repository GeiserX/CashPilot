//! A small Docker for tests. It keeps containers, networks and files, and writes down what
//! changes them.
use crate::probe::ProbeHost;
use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_native::tar;
use cashpilot_docker_engine::{
    DockerEngine, EndpointTarget, EngineSession, ResolveEnv, ResolvedEndpoint,
};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

pub enum Reply {
    Json(u16, Value),
    /// An answer that is on its way for a while. Others are answered meanwhile.
    Late(Duration, u16, Value),
    /// The connection ends without an answer.
    Cut,
    /// It is done, and the connection ends without an answer.
    Lost,
    /// No answer while the client waits.
    Silent,
}
type Rule = Box<dyn FnMut(&mut World, &str) -> Option<Reply> + Send>;

#[derive(Clone, Default)]
pub struct Box_ {
    pub id: String,
    pub name: String,
    pub body: Value,
    pub status: String,
    pub started_at: String,
    pub exit: i64,
    pub files: BTreeMap<String, String>,
    /// The networks it was connected to after its create.
    pub joined: Vec<String>,
    /// Received and sent, or nothing when the engine has no counters for it.
    pub bytes: Option<(u64, u64)>,
    /// What its ready file holds while it runs.
    pub ready: String,
}

pub struct World {
    pub boxes: Vec<Box_>,
    pub networks: BTreeMap<String, Value>,
    /// What was asked for that changes something, with names for IDs.
    pub log: Vec<String>,
    /// All request lines.
    pub asked: Vec<String>,
    /// Asked first for each request. Nothing: the usual answer.
    pub rule: Option<Rule>,
    pub version: Value,
    pub engine: String,
    /// The exit that new tunnels prove. Empty: they never do.
    pub exit: String,
    pub clock: u32,
    /// Whether it has counters for what it makes from now on.
    pub counts: bool,
    execs: BTreeMap<String, (String, String)>,
    made: u32,
}
impl World {
    pub fn find(&self, key: &str) -> Option<&Box_> {
        self.boxes.iter().find(|b| b.id == key || b.name == key)
    }
    pub fn get(&mut self, key: &str) -> &mut Box_ {
        let found = |b: &&mut Box_| b.id == key || b.name == key;
        self.boxes
            .iter_mut()
            .find(found)
            .expect("no such container")
    }
    pub fn names(&self) -> Vec<&str> {
        self.boxes.iter().map(|b| &*b.name).collect()
    }
    /// Each later start is a second after the one before it.
    fn now(&mut self) -> String {
        self.clock += 1;
        format!(
            "2026-01-01T{:02}:{:02}:00.5Z",
            self.clock / 60,
            self.clock % 60
        )
    }
    /// A container as a create with `body` leaves it.
    pub fn add(&mut self, name: &str, body: Value) -> String {
        self.made += 1;
        let id = format!("{:064x}", 0xabc000 + self.made);
        self.boxes.push(Box_ {
            id: id.clone(),
            name: name.into(),
            body,
            status: "created".into(),
            started_at: "0001-01-01T00:00:00Z".into(),
            bytes: self.counts.then_some((0, 0)),
            ..Box_::default()
        });
        id
    }
    pub fn run(&mut self, key: &str) {
        let (at, exit) = (self.now(), self.exit.clone());
        let b = self.get(key);
        b.status = "running".into();
        b.started_at = at;
        b.exit = 0;
        b.bytes = b.bytes.map(|_| (0, 0));
        b.ready = exit;
    }
    pub fn end(&mut self, key: &str, exit: i64) {
        let b = self.get(key);
        b.status = "exited".into();
        b.exit = exit;
    }
    fn json(&self, b: &Box_) -> Value {
        let ip = |n: usize| json!({"IPAddress":format!("172.30.0.{}", n + 2)});
        let joined = b.joined.iter().enumerate();
        let networks = joined.map(|(i, n)| (n.clone(), ip(i)));
        json!({
            "Id":b.id,"Name":format!("/{}", b.name),"Created":"2026-01-01T00:00:00Z",
            "State":{"Status":b.status,"StartedAt":b.started_at,"ExitCode":b.exit},
            "Config":{"Labels":b.body["Labels"],"Image":b.body["Image"],"Volumes":b.body["Volumes"],"StopTimeout":b.body["StopTimeout"]},
            "HostConfig":b.body["HostConfig"],
            "NetworkSettings":{"Networks":networks.collect::<serde_json::Map<_, _>>()}
        })
    }

    fn answer(&mut self, line: &str, body: &[u8]) -> Reply {
        let ok = |v| Reply::Json(200, v);
        let none = || Reply::Json(404, json!({"message":"No such container"}));
        let (method, path) = line.split_once(' ').unwrap();
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let parts = path.trim_matches('/').split('/').collect::<Vec<_>>();
        let sent = || serde_json::from_slice::<Value>(body).unwrap();
        match (method, &parts[..]) {
            (_, ["_ping"]) => ok(json!({})),
            (_, ["info"]) => ok(json!({"ID":self.engine})),
            (_, ["version"]) => ok(self.version.clone()),
            (_, ["images", ..]) => ok(json!({})),
            ("POST", ["containers", "create"]) => {
                let name = query.strip_prefix("name=").unwrap().to_owned();
                self.log.push(format!("create {name}"));
                if self.find(&name).is_some() {
                    return Reply::Json(409, json!({"message":"Conflict"}));
                }
                ok(json!({"Id":self.add(&name, sent())}))
            }
            ("GET", ["containers", "json"]) => {
                let filters = query.rsplit("filters=").next().unwrap();
                let filters = percent_decode_str(filters).decode_utf8().unwrap();
                let filters: Value = serde_json::from_str(&filters).unwrap();
                let wanted = filters["label"].as_array().unwrap();
                let has = |b: &&Box_| {
                    wanted.iter().all(|w| {
                        let (k, v) = w
                            .as_str()
                            .unwrap()
                            .split_once('=')
                            .map_or((w.as_str().unwrap(), None), |(k, v)| (k, Some(v)));
                        let label = b.body["Labels"][k].as_str();
                        label.is_some() && (v.is_none() || label == v)
                    })
                };
                let row = |b: &Box_| json!({"Id":b.id,"Names":[format!("/{}", b.name)],"State":b.status,"Labels":b.body["Labels"],"Created":0});
                ok(self.boxes.iter().filter(has).map(row).collect())
            }
            ("GET", ["containers", key, "json"]) => match self.find(key) {
                Some(b) => ok(self.json(b)),
                None => none(),
            },
            ("GET", ["containers", key, "stats"]) => {
                let Some(b) = self.find(key) else {
                    return none();
                };
                let up = b.status == "running";
                ok(match b.bytes.filter(|_| up) {
                    Some((rx, tx)) => json!({"networks":{"eth0":{"rx_bytes":rx,"tx_bytes":tx}}}),
                    None => json!({}),
                })
            }
            ("GET", ["containers", _, "logs"]) => ok(json!("log")),
            ("PUT", ["containers", key, "archive"]) => {
                if self.find(key).is_none() {
                    return none();
                }
                let files = tar::read_all(body).unwrap();
                let b = self.get(key);
                for f in files {
                    b.files.insert(f.name, String::from_utf8(f.data).unwrap());
                }
                let name = b.name.clone();
                self.log.push(format!("hand {name}"));
                ok(json!({}))
            }
            ("POST", ["containers", key, "exec"]) => {
                let Some(b) = self.find(key) else {
                    return none();
                };
                let id = b.id.clone();
                let exec = format!("{:064x}", 0xe000 + self.execs.len());
                let file = sent()["Cmd"][1].as_str().unwrap().to_owned();
                self.execs.insert(exec.clone(), (id, file));
                ok(json!({"Id":exec}))
            }
            ("POST", ["containers", key, "update"]) => {
                let Some(b) = self.find(key) else {
                    return none();
                };
                let name = b.name.clone();
                let policy = sent()["RestartPolicy"].clone();
                self.log.push(format!(
                    "policy {name} {}",
                    policy["Name"].as_str().unwrap()
                ));
                self.get(&name).body["HostConfig"]["RestartPolicy"] = policy;
                ok(json!({}))
            }
            ("POST", ["containers", key, "rename"]) => {
                let Some(b) = self.find(key) else {
                    return none();
                };
                let (old, new) = (b.name.clone(), query.strip_prefix("name=").unwrap());
                self.log.push(format!("rename {old} {new}"));
                if self.find(new).is_some() {
                    return Reply::Json(409, json!({}));
                }
                self.get(&old).name = new.into();
                ok(json!({}))
            }
            ("POST", ["containers", key, what @ ("start" | "stop" | "restart")]) => {
                let Some(b) = self.find(key) else {
                    return none();
                };
                let (name, up) = (b.name.clone(), b.status == "running");
                let mode = b.body["HostConfig"]["NetworkMode"]
                    .as_str()
                    .unwrap_or_default();
                let over = mode.strip_prefix("container:").map(str::to_owned);
                self.log.push(format!("{what} {name}"));
                if *what == "stop" {
                    if !up {
                        return Reply::Json(304, json!({}));
                    }
                    self.end(&name, 0);
                } else {
                    if over.is_some_and(|id| self.find(&id).is_none_or(|t| t.status != "running")) {
                        return Reply::Json(409, json!({"message":"cannot join network"}));
                    }
                    if !up || *what == "restart" {
                        self.run(&name);
                    }
                }
                ok(json!({}))
            }
            ("DELETE", ["containers", key]) => {
                let Some(b) = self.find(key) else {
                    return none();
                };
                let (id, name) = (b.id.clone(), b.name.clone());
                self.log.push(format!(
                    "delete {name}{}",
                    if query.contains("v=1") {
                        " and volumes"
                    } else {
                        ""
                    }
                ));
                self.boxes.retain(|b| b.id != id);
                ok(json!({}))
            }
            ("POST", ["networks", "create"]) => {
                let mut net = sent();
                let name = net["Name"].as_str().unwrap().to_owned();
                net["Id"] = json!(name);
                self.log.push(format!("network {name}"));
                self.networks.insert(name, net);
                ok(json!({}))
            }
            ("GET", ["networks"]) => ok(self.networks.values().cloned().collect()),
            ("GET", ["networks", name]) => match self.networks.get(*name) {
                Some(net) => ok(net.clone()),
                None => none(),
            },
            ("POST", ["networks", name, "connect"]) => {
                let key = sent()["Container"].as_str().unwrap().to_owned();
                let b = self.get(&key);
                b.joined.push((*name).into());
                let what = format!("connect {}", b.name);
                self.log.push(what);
                ok(json!({}))
            }
            ("DELETE", ["networks", name]) => {
                self.log.push(format!("delete network {name}"));
                self.networks.remove(*name);
                ok(json!({}))
            }
            _ => panic!("unexpected request: {line}"),
        }
    }

    /// What `cat` says for an exec.
    fn cat(&self, exec: &str) -> String {
        let (id, file) = &self.execs[exec];
        let missing = format!("cat: can't open '{file}'\n");
        let Some(b) = self.find(id).filter(|b| b.status == "running") else {
            return missing;
        };
        match file.strip_prefix("/run/cashpilot-secret/") {
            Some(name) => b.files.get(name).cloned().unwrap_or(missing),
            None if b.ready.is_empty() => missing,
            None => json!({"ip":b.ready,"country":"DE"}).to_string(),
        }
    }
}

pub struct Fake {
    engine: DockerEngine,
    world: Arc<Mutex<World>>,
    /// What the fence answers.
    pub fence: Mutex<Result<String, String>>,
    pub fence_asked: AtomicUsize,
    over: Arc<AtomicBool>,
    port: u16,
}

fn request(socket: &mut BufReader<TcpStream>) -> Option<(String, Vec<u8>)> {
    let mut first = String::new();
    if socket.read_line(&mut first).ok()? == 0 {
        return None;
    }
    let mut len = 0;
    loop {
        let mut line = String::new();
        if socket.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line == "\r\n" {
            break;
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            len = v.trim().parse().ok()?
        }
    }
    let mut body = vec![0; len];
    socket.read_exact(&mut body).ok()?;
    let line = first.trim_end().trim_end_matches(" HTTP/1.1").to_owned();
    Some((line, body))
}

/// Whether the client sent something or left. False once the fixture is over.
fn comes(socket: &BufReader<TcpStream>, over: &AtomicBool) -> bool {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    let stream = socket.get_ref();
    let limit = |time| stream.set_read_timeout(Some(time)).is_ok();
    while !over.load(SeqCst) && limit(Duration::from_millis(50)) {
        let idle = socket.buffer().is_empty()
            && stream
                .peek(&mut [0])
                .is_err_and(|e| matches!(e.kind(), TimedOut | WouldBlock));
        if !idle {
            return limit(Duration::from_secs(15));
        }
    }
    false
}

fn serve(stream: TcpStream, world: &Mutex<World>, over: &AtomicBool) {
    let mut socket = BufReader::new(stream);
    while comes(&socket, over) {
        let Some((line, body)) = request(&mut socket) else {
            return;
        };
        let exec = line.strip_prefix("POST /exec/").map(str::to_owned);
        let reply = {
            let mut w = world.lock().unwrap();
            w.asked.push(line.clone());
            let mut rule = w.rule.take();
            let said = rule.as_mut().and_then(|r| r(&mut w, &line));
            if w.rule.is_none() {
                w.rule = rule;
            }
            match (said, exec) {
                (Some(Reply::Lost), _) => {
                    w.answer(&line, &body);
                    Reply::Cut
                }
                (Some(said), _) => said,
                (None, Some(exec)) => {
                    // This stream ends with its connection, as Docker's does.
                    let text = w.cat(exec.strip_suffix("/start").unwrap());
                    let mut out = b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.docker.raw-stream\r\n\r\n\x01\0\0\0".to_vec();
                    out.extend((text.len() as u32).to_be_bytes());
                    out.extend(text.as_bytes());
                    let _ = socket.get_mut().write_all(&out);
                    return;
                }
                (None, None) => w.answer(&line, &body),
            }
        };
        let reply = match reply {
            Reply::Late(takes, status, body) => {
                std::thread::sleep(takes);
                Reply::Json(status, body)
            }
            reply => reply,
        };
        match reply {
            Reply::Late(..) | Reply::Lost => unreachable!(),
            Reply::Json(status, body) => {
                let body = if status == 304 {
                    String::new()
                } else {
                    body.to_string()
                };
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                // The client may be gone.
                let _ = socket.get_mut().write_all((head + &body).as_bytes());
            }
            Reply::Cut => return,
            Reply::Silent => {}
        }
    }
}

impl Fake {
    pub fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".into(),
            port,
            base_path: String::new(),
            tls: None,
        };
        let endpoint = ResolvedEndpoint {
            target,
            context: String::new(),
            api_version: String::new(),
            named: false,
            given: String::new(),
        };
        let world = Arc::new(Mutex::new(World {
            boxes: vec![],
            networks: BTreeMap::new(),
            log: vec![],
            asked: vec![],
            rule: None,
            version: json!({"Components":[{"Name":"Engine"}]}),
            engine: "FAKE-ENGINE".into(),
            exit: "203.0.113.7".into(),
            clock: 0,
            counts: true,
            execs: BTreeMap::new(),
            made: 0,
        }));
        let over = Arc::new(AtomicBool::new(false));
        let (shared, ends) = (world.clone(), over.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if ends.load(SeqCst) {
                    return;
                }
                let (Ok(stream), shared, ends) = (stream, shared.clone(), ends.clone()) else {
                    continue;
                };
                std::thread::spawn(move || serve(stream, &shared, &ends));
            }
        });
        Self {
            engine: DockerEngine::with_endpoint(endpoint, ResolveEnv::default()),
            world,
            fence: Mutex::new(Ok(String::new())),
            fence_asked: AtomicUsize::new(0),
            over,
            port,
        }
    }
    pub fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }
    pub fn rule(&self, rule: impl FnMut(&mut World, &str) -> Option<Reply> + Send + 'static) {
        self.world().rule = Some(Box::new(rule));
    }
    pub async fn session(&self) -> Arc<EngineSession> {
        Arc::new(self.engine.open_engine_session().await.unwrap())
    }
    pub fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut self.world().log)
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        self.over.store(true, SeqCst);
        // For the thread that waits for the next connection.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}
impl ProbeHost for Fake {
    fn engine(&self) -> &DockerEngine {
        &self.engine
    }
    fn sidecar_network<'a>(
        &'a self,
        _: &'a EngineSession,
    ) -> BoxFuture<'a, Result<String, String>> {
        self.fence_asked.fetch_add(1, SeqCst);
        let answer = self.fence.lock().unwrap().clone();
        Box::pin(async move { answer })
    }
}
