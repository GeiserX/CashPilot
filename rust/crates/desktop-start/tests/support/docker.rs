//! A Docker that answers over a port of this computer, so that two processes can ask it. It keeps
//! its containers and networks, notes each request, and holds one back until a test lets it go.

use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Longer than anything here takes, also on a computer that is busy.
pub const LONG: Duration = Duration::from_secs(180);
const POLL: Duration = Duration::from_millis(5);
pub const AFTER: &str = "after ";
/// Before a part of a request: only when it is about a helper container of Activity.
pub const OF_PROBE: &str = "of a probe: ";

#[derive(Default)]
struct State {
    id: String,
    /// Nothing is answered.
    down: bool,
    /// A connection is taken, and then nothing comes.
    hangs: bool,
    /// It runs Windows containers.
    windows: bool,
    /// It hangs once a request had each of these in it, in this order.
    hangs_at: VecDeque<String>,
    containers: Vec<Value>,
    networks: Vec<Value>,
    volumes: BTreeSet<String>,
    /// The one file of a wallet, as the archive that was written.
    wallet: Option<Vec<u8>>,
    /// What a container that makes a wallet prints, and a helper of Activity.
    prints: String,
    /// The answer to a command in a container, and its exit code, by the name of the container.
    execs: BTreeMap<String, (Vec<u8>, i64)>,
    /// The commands that Docker was asked for: the path and the body.
    asked_execs: Vec<(String, Value)>,
    /// What each new container was made of, also of those that are gone.
    made_of: Vec<(String, Value)>,
    /// `METHOD path?query` without the version, in the order of their arrival.
    requests: Vec<String>,
    /// Part of a request, and what became of it.
    holds: Vec<(String, Hold)>,
    /// Requests that are answered with an error.
    refused: Vec<String>,
    /// What such an error says.
    refusal: Option<String>,
    /// The next request with this in it is, and only that one.
    refused_once: Option<String>,
    made: usize,
    /// The build that each image name stands for, when it is not the usual one.
    builds: BTreeMap<String, String>,
}

/// It uses `cpu` percent of four processors, and `memory` MB beside the files that Docker holds.
pub fn uses(cpu: u64, memory: u64) -> Value {
    json!({
        "cpu_stats": {
            "cpu_usage": {"total_usage": 1_000 + cpu * 25}, "system_cpu_usage": 20_000, "online_cpus": 4,
        },
        "precpu_stats": {"cpu_usage": {"total_usage": 1_000}, "system_cpu_usage": 10_000},
        "memory_stats": {"usage": (memory + 9) << 20, "stats": {"inactive_file": 9 << 20}},
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Hold {
    Waits,
    Arrived,
    Open,
}

#[derive(Clone)]
pub struct FakeDocker {
    state: Arc<Mutex<State>>,
    pub port: u16,
}

type Answer = Response<Full<Bytes>>;

fn answer(status: u16, body: Value) -> Answer {
    let text = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    raw(status, text.into_bytes())
}

fn raw(status: u16, body: Vec<u8>) -> Answer {
    let made = Response::builder().status(StatusCode::from_u16(status).unwrap());
    let made = made.header("API-Version", "1.45");
    made.body(Full::new(Bytes::from(body))).unwrap()
}

fn decoded(text: &str) -> String {
    let mut out = Vec::new();
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        if *first == b'%' && tail.len() >= 2 {
            let hex = std::str::from_utf8(&tail[..2]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            rest = &tail[2..];
        } else {
            out.push(*first);
            rest = tail;
        }
    }
    String::from_utf8(out).unwrap()
}

impl FakeDocker {
    pub fn new(id: &str) -> Self {
        let state = State {
            id: id.to_owned(),
            ..State::default()
        };
        let state = Arc::new(Mutex::new(state));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let docker = Self { state, port };
        let serves = docker.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread();
            let rt = { rt }.enable_all().build().unwrap();
            rt.block_on(serves.serve(listener));
        });
        docker
    }

    async fn serve(self, listener: std::net::TcpListener) {
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let docker = self.clone();
            tokio::spawn(async move {
                let io = hyper_util::rt::TokioIo::new(stream);
                let each = hyper::service::service_fn(move |req| docker.clone().take(req));
                let http = hyper::server::conn::http1::Builder::new();
                let _ = http.serve_connection(io, each).await;
            });
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    async fn take(self, req: Request<Incoming>) -> Result<Answer, std::io::Error> {
        let method = req.method().clone();
        let uri = req.uri().to_string();
        let uri = uri.strip_prefix("/v1.45").unwrap_or(&uri).to_owned();
        let body = req.into_body().collect().await;
        let body = body.map_err(std::io::Error::other)?.to_bytes();
        let line = decoded(&format!("{method} {uri}"));
        let hangs = {
            let mut s = self.lock();
            if s.hangs_at.front().is_some_and(|at| line.contains(at)) {
                s.hangs_at.pop_front();
                s.hangs |= s.hangs_at.is_empty();
            }
            s.hangs
        };
        if hangs {
            self.lock().requests.push(line);
            return std::future::pending().await;
        }
        let held = {
            let mut s = self.lock();
            if s.down {
                return Err(std::io::Error::other("this Docker does not answer"));
            }
            s.requests.push(line.clone());
            let once = s.refused_once.take_if(|r| line.contains(r.as_str()));
            if once.is_some() || s.refused.iter().any(|r| line.contains(r)) {
                let why = s.refusal.as_deref().unwrap_or("refused by the test");
                return Ok(answer(500, json!({"message": why})));
            }
            let of_probe = (s.containers.iter()).any(|c| {
                let name = c["Name"].as_str().unwrap();
                let mut parts = line.split(['/', '?']);
                name.contains("-activity-probe-") && parts.any(|p| c["Id"] == p)
            });
            let held = (s.holds.iter_mut()).find(|(what, how)| {
                let (what, fits) = match what.strip_prefix(OF_PROBE) {
                    Some(what) => (what, of_probe),
                    None => (what.trim_start_matches(AFTER), true),
                };
                *how == Hold::Waits && fits && line.contains(what)
            });
            held.map(|held| {
                held.1 = Hold::Arrived;
                held.0.clone()
            })
        };
        if let Some(what) = &held
            && !what.starts_with(AFTER)
        {
            self.opened(what).await;
        }
        let answered = self.lock().handle(&method, &uri, &body);
        if let Some(what) = held
            && what.starts_with(AFTER)
        {
            self.opened(&what).await;
        }
        Ok(answered)
    }

    async fn opened(&self, what: &str) {
        while !(self.lock().holds.iter()).any(|(w, how)| w == what && *how == Hold::Open) {
            tokio::time::sleep(POLL).await;
        }
    }

    /// Wait until `is` is true for this Docker.
    async fn wait(&self, what: &str, is: impl Fn(&State) -> bool) {
        let until = Instant::now() + LONG;
        while !is(&self.lock()) {
            let late = Instant::now() >= until;
            assert!(!late, "no {what}; asked: {:#?}", self.requests());
            tokio::time::sleep(POLL).await;
        }
    }

    /// Hold back the next request that has `what` in it. With [`AFTER`] before it, Docker does
    /// what it was asked for, and holds back the answer.
    pub fn hold(&self, what: &str) {
        self.lock().holds.push((what.to_owned(), Hold::Waits));
    }

    /// Wait until that request is here.
    pub async fn arrived(&self, what: &str) {
        self.wait(what, |s| {
            (s.holds.iter()).any(|(w, how)| w == what && *how != Hold::Waits)
        })
        .await;
    }

    pub fn let_go(&self, what: &str) {
        for held in &mut self.lock().holds {
            if held.0 == what {
                held.1 = Hold::Open;
            }
        }
    }

    pub fn refuse(&self, what: &str) {
        self.lock().refused.push(what.to_owned());
    }

    /// What Docker says when it refuses.
    pub fn refuse_with(&self, why: &str) {
        self.lock().refusal = Some(why.to_owned());
    }

    pub fn refuse_next(&self, what: &str) {
        self.lock().refused_once = Some(what.to_owned());
    }

    pub fn refuse_nothing(&self) {
        self.lock().refused.clear();
    }

    pub fn set_down(&self, down: bool) {
        self.lock().down = down;
    }

    pub fn hang(&self) {
        self.lock().hangs = true;
    }

    /// Docker Desktop can be switched between Windows and Linux containers while it runs.
    pub fn set_windows(&self, windows: bool) {
        self.lock().windows = windows;
    }

    pub fn hang_at(&self, what: &str) {
        self.hang_at_the_end_of(&[what]);
    }

    /// The same, but at the last of `these`, once the others came before it in this order.
    pub fn hang_at_the_end_of(&self, these: &[&str]) {
        self.lock().hangs_at = these.iter().map(|what| (*what).to_owned()).collect();
    }

    /// Wait until it hangs.
    pub async fn hung(&self) {
        self.wait("request that hangs", |s| s.hangs).await;
    }

    pub fn set_id(&self, id: &str) {
        self.lock().id = id.to_owned();
    }

    pub fn requests(&self) -> Vec<String> {
        self.lock().requests.clone()
    }

    /// The requests from number `from` on that change a container or a network.
    pub fn changes(&self, from: usize) -> Vec<String> {
        let all = self.requests().split_off(from);
        let reads = |r: &String| r.starts_with("GET ");
        all.into_iter().filter(|r| !reads(r)).collect()
    }

    pub fn asked(&self, what: &str) -> bool {
        self.requests().iter().any(|r| r.contains(what))
    }

    /// How often it was asked for `what`.
    pub fn times(&self, what: &str) -> usize {
        let all = self.requests();
        all.iter().filter(|r| r.contains(what)).count()
    }

    pub async fn wait_for(&self, what: &str) {
        self.wait(what, |s| s.requests.iter().any(|r| r.contains(what)))
            .await;
    }

    /// Put a container of the Desktop there. Its ID is its first name.
    pub fn add(&self, name: &str, slug: &str, status: &str, more: Value) {
        let mut c = json!({
            "Id": format!("id-{name}"),
            "Name": format!("/{name}"),
            "Image": "example/earner:1",
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.runtime": "existing-docker",
                "cashpilot.service": slug,
                "cashpilot.instance": "1",
            },
            "Env": [],
            "HostConfig": {"NetworkMode": "bridge", "RestartPolicy": {"Name": "unless-stopped"}},
            "Networks": {"bridge": {"NetworkID": "id-bridge"}},
            "Status": status,
            "Created": "2026-12-25T00:00:00Z",
            "StartedAt": "2026-12-25T00:00:00Z",
        });
        merge(&mut c, more);
        self.lock().containers.push(c);
    }

    /// The image `name` is the build `id` from now on.
    pub fn set_build(&self, name: &str, id: &str) {
        let mut s = self.lock();
        s.builds.insert(name.to_owned(), id.to_owned());
    }

    /// What a container that makes a wallet prints, and a helper of Activity.
    pub fn prints(&self, text: &str) {
        self.lock().prints = text.to_owned();
    }

    /// What a command in the container `name` prints from now on, and its exit code.
    pub fn answers_in(&self, name: &str, text: &str, code: i64) {
        self.sends_in(name, framed(text), code);
    }

    /// The same, but these bytes are the whole answer of Docker.
    pub fn sends_in(&self, name: &str, answer: Vec<u8>, code: i64) {
        self.lock().execs.insert(name.to_owned(), (answer, code));
    }

    pub fn asked_execs(&self) -> Vec<(String, Value)> {
        self.lock().asked_execs.clone()
    }

    /// The data of the service is gone, and its wallet with it.
    pub fn loses_the_wallet(&self) {
        self.lock().wallet = None;
    }

    pub fn keystore(&self, archive: Vec<u8>) {
        self.lock().wallet = Some(archive);
    }

    pub fn created(&self, name: &str) -> Option<Value> {
        self.lock()
            .made_of
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, c)| c.clone())
    }

    pub fn lose_volume(&self, name: &str) {
        self.lock().volumes.remove(name);
    }

    pub fn add_volume(&self, name: &str) {
        self.lock().volumes.insert(name.to_owned());
    }

    pub fn volumes(&self) -> Vec<String> {
        self.lock().volumes.iter().cloned().collect()
    }

    /// The status of the container that has this name now.
    pub fn status(&self, name: &str) -> Option<String> {
        let s = self.lock();
        let c = s.containers.iter().find(|c| is(c, name))?;
        c["Status"].as_str().map(str::to_owned)
    }

    pub fn set_status(&self, name: &str, status: &str) {
        self.lock().find(name).unwrap()["Status"] = json!(status);
    }

    /// What the container has received and sent since its start.
    pub fn set_traffic(&self, name: &str, received: u64, sent: u64) {
        self.lock().find(name).unwrap()["Stats"] = json!({
            "networks": {"eth0": {"rx_bytes": received, "tx_bytes": sent}},
            "memory_stats": {"usage": 64 * 1024 * 1024, "limit": 1024 * 1024 * 1024},
        });
    }

    /// Somebody made this container again.
    pub fn renew(&self, name: &str, id: &str) {
        self.lock().find(name).unwrap()["Id"] = json!(id);
    }

    /// What the container uses, as the engine says it. Without it the engine has no answer.
    pub fn set_stats(&self, name: &str, stats: Value) {
        self.lock().find(name).unwrap()["Stats"] = stats;
    }

    pub fn id(&self, name: &str) -> Option<String> {
        let s = self.lock();
        let c = s.containers.iter().find(|c| is(c, name))?;
        c["Id"].as_str().map(str::to_owned)
    }

    /// The ID of the network that has this name now.
    pub fn network(&self, name: &str) -> String {
        let s = self.lock();
        let n = s.networks.iter().find(|n| n["Name"] == name).unwrap();
        n["Id"].as_str().unwrap().to_owned()
    }

    /// The networks that this container is on.
    pub fn networks(&self, name: &str) -> Vec<String> {
        let s = self.lock();
        let c = s.containers.iter().find(|c| is(c, name)).unwrap();
        let all = c["Networks"].as_object().unwrap();
        all.keys().cloned().collect()
    }

    pub async fn wait_status(&self, name: &str, status: &str) {
        self.wait(&format!("{name} {status}"), |s| {
            (s.containers.iter()).any(|c| is(c, name) && c["Status"] == status)
        })
        .await;
    }

    /// The environment of each container that was made with this name, the oldest first.
    pub fn envs(&self, name: &str) -> Vec<Vec<String>> {
        let s = self.lock();
        let made = s.made_of.iter().filter(|(n, _)| n == name);
        let env = |(_, c): &(String, Value)| serde_json::from_value(c["Env"].clone()).unwrap();
        made.map(env).collect()
    }

    pub fn names(&self) -> BTreeMap<String, String> {
        let text = |v: &Value| v.as_str().unwrap().trim_start_matches('/').to_owned();
        let s = self.lock();
        let all = s.containers.iter();
        all.map(|c| (text(&c["Name"]), text(&c["Status"])))
            .collect()
    }
}

fn merge(to: &mut Value, more: Value) {
    match (to, more) {
        (Value::Object(to), Value::Object(more)) => {
            for (k, v) in more {
                if v.is_null() {
                    to.remove(&k);
                    continue;
                }
                merge(to.entry(k).or_insert(Value::Null), v);
            }
        }
        (to, more) => *to = more,
    }
}

fn is(c: &Value, wanted: &str) -> bool {
    let name = c["Name"].as_str().unwrap().trim_start_matches('/');
    c["Id"] == wanted || name == wanted
}

/// The value of `key` in the query of `uri`.
fn asked_for(uri: &str, key: &str) -> Option<String> {
    let query = uri.split_once('?')?.1;
    let mut pairs = query.split('&').filter_map(|p| p.split_once('='));
    pairs.find(|(k, _)| *k == key).map(|(_, v)| decoded(v))
}

fn matches(c: &Value, filters: &Value) -> bool {
    let of = |key: &str| filters[key].as_array().cloned().unwrap_or_default();
    let label = |want: &Value| {
        let want = want.as_str().unwrap();
        let (key, value) = want.split_once('=').unwrap_or((want, ""));
        let has = c["Labels"][key].as_str();
        has.is_some_and(|has| !want.contains('=') || has == value)
    };
    let networks = c["Networks"].as_object().unwrap();
    let on = |want: &Value| {
        let named = |(name, n): (&String, &Value)| *want == json!(name) || n["NetworkID"] == *want;
        networks.iter().any(named)
    };
    let some = |all: Vec<Value>, is: &dyn Fn(&Value) -> bool| all.is_empty() || all.iter().any(is);
    of("label").iter().all(label)
        && some(of("status"), &|s| c["Status"] == *s)
        && some(of("network"), &on)
        && some(of("volume"), &|v| {
            mounted(c).iter().any(|m| m["Name"] == *v)
        })
}

impl State {
    fn find(&mut self, wanted: &str) -> Option<&mut Value> {
        self.containers.iter_mut().find(|c| is(c, wanted))
    }

    fn handle(&mut self, method: &Method, uri: &str, sent: &[u8]) -> Answer {
        let at = decoded(uri.split('?').next().unwrap());
        let parts: Vec<&str> = at.trim_start_matches('/').split('/').collect();
        let body = || serde_json::from_slice::<Value>(sent).unwrap_or(Value::Null);
        let missing = || answer(404, json!({"message": "No such container"}));
        let filters = asked_for(uri, "filters").map_or(Value::Null, |f| f.parse().unwrap());
        if let ("POST", ["containers", _, "exec"] | ["exec", _, "start"]) =
            (method.as_str(), parts.as_slice())
        {
            self.asked_execs.push((parts.join("/"), body()));
        }
        match (method.as_str(), parts.as_slice()) {
            ("GET", ["_ping"]) => raw(200, b"OK".to_vec()),
            ("GET", ["info"]) => {
                let os = if self.windows { "windows" } else { "linux" };
                answer(
                    200,
                    json!({"ID": self.id, "OSType": os, "Runtimes":{"runc":{}}}),
                )
            }
            ("GET", ["version"]) => answer(200, json!({"Version": "27.3.1", "ApiVersion": "1.45"})),
            ("GET", ["images", name @ .., "json"]) => {
                let name = name.join("/");
                let usual = match name.starts_with("sha256:") {
                    true => &name,
                    false => "sha256:image",
                };
                let id = self.builds.get(&name).map_or(usual, String::as_str);
                let digests = ["repo@sha256:d"];
                answer(200, json!({"Id": id, "RepoDigests": digests, "Config": {}}))
            }
            ("GET", ["distribution", ..]) => {
                answer(200, json!({"Descriptor": {"digest": "sha256:d"}}))
            }
            ("POST", ["images", "create"]) => answer(200, json!({"status": "ok"})),
            ("GET", ["containers", "json"]) => {
                let all = self.containers.iter().filter(|c| matches(c, &filters));
                answer(200, all.map(listed).collect())
            }
            ("POST", ["containers", "create"]) => {
                let name = asked_for(uri, "name").unwrap();
                if self.find(&name).is_some() {
                    return answer(409, json!({"message": "the name is already in use"}));
                }
                self.made += 1;
                let id = format!("made-{}", self.made);
                let made = body();
                self.made_of.push((name.clone(), made.clone()));
                let mut c = json!({
                    "Id": id, "Name": format!("/{name}"), "Status": "created",
                    "Image": made["Image"], "Labels": made["Labels"], "Env": made["Env"],
                    "HostConfig": made["HostConfig"], "Networks": {},
                    "Created": chrono::Utc::now().to_rfc3339(), "StartedAt": "",
                });
                let on = made["NetworkingConfig"]["EndpointsConfig"].as_object();
                let mode = made["HostConfig"]["NetworkMode"]
                    .as_str()
                    .unwrap_or("bridge");
                let mut on: Vec<String> =
                    on.into_iter().flatten().map(|(n, _)| n.clone()).collect();
                if on.is_empty() {
                    on.push(mode.to_owned());
                }
                for name in on {
                    let net = self.networks.iter().find(|n| n["Name"] == *name);
                    let id = net.map_or(json!(format!("id-{name}")), |n| n["Id"].clone());
                    c["Networks"][name] = json!({ "NetworkID": id });
                }
                self.containers.push(c);
                answer(201, json!({ "Id": id }))
            }
            ("DELETE", ["containers", id]) => {
                let before = self.containers.len();
                self.containers.retain(|c| !is(c, id));
                if self.containers.len() == before {
                    return missing();
                }
                answer(204, Value::Null)
            }
            ("GET", ["containers", _, "archive"]) => match &self.wallet {
                Some(wallet) => raw(200, wallet.clone()),
                None => missing(),
            },
            ("PUT", ["containers", _, "archive"]) => {
                self.wallet = Some(sent.to_vec());
                answer(200, Value::Null)
            }
            // Only a container that has a reading, see `set_traffic`.
            ("GET", ["containers", id, "stats"]) => match self.find(id) {
                Some(c) if !c["Stats"].is_null() => answer(200, c["Stats"].clone()),
                _ => missing(),
            },
            ("POST", ["containers", id, "exec"]) => match self.find(id) {
                Some(c) => {
                    let name = c["Name"].as_str().unwrap().trim_start_matches('/');
                    answer(201, json!({"Id": format!("exec-{name}")}))
                }
                None => missing(),
            },
            (_, ["exec", id, what]) => {
                let name = id.strip_prefix("exec-").unwrap();
                let (said, code) = self.execs.get(name).cloned().unwrap_or_default();
                match *what {
                    "start" => raw(200, said),
                    _ => answer(200, json!({"Running": false, "ExitCode": code})),
                }
            }
            (_, ["containers", id, what]) => {
                self.made += 1;
                let now = format!("2026-12-25T01:00:00.{:09}Z", self.made);
                let prints = self.prints.clone();
                let free = asked_for(uri, "name").is_none_or(|n| self.find(&n).is_none());
                let Some(c) = self.find(id) else {
                    return missing();
                };
                match *what {
                    "json" => return answer(200, inspected(c)),
                    "start" | "restart" => {
                        c["Status"] = json!("running");
                        c["StartedAt"] = json!(now);
                    }
                    "stop" => c["Status"] = json!("exited"),
                    "update" => {
                        c["HostConfig"]["RestartPolicy"] = body()["RestartPolicy"].clone();
                        return answer(200, json!({}));
                    }
                    "rename" if !free => {
                        return answer(409, json!({"message": "the name is already in use"}));
                    }
                    "rename" => {
                        c["Name"] = json!(format!("/{}", asked_for(uri, "name").unwrap()));
                    }
                    "wait" => {
                        c["Status"] = json!("exited");
                        return answer(200, json!({"StatusCode": 0}));
                    }
                    "logs" => {
                        let text = json!({
                            "backend": "nftables", "ok": true, "present": true, "matches": true,
                        });
                        let name = c["Name"].as_str().unwrap();
                        let prints_it =
                            name.ends_with("-wallet-new") || name.contains("-activity-probe-");
                        let text = match prints_it {
                            true => prints,
                            false => text.to_string(),
                        };
                        return raw(200, framed(&text));
                    }
                    _ => return answer(404, json!({"message": "unknown to this Docker"})),
                }
                answer(204, Value::Null)
            }
            ("GET" | "DELETE", ["volumes", name]) => {
                let there = match method.as_str() {
                    "GET" => self.volumes.contains(*name),
                    _ => self.volumes.remove(*name),
                };
                match there {
                    true => answer(
                        200,
                        json!({ "Name": name, "CreatedAt": "2026-12-01T00:00:00Z" }),
                    ),
                    false => answer(404, json!({ "message": format!("no such volume: {name}") })),
                }
            }
            ("GET", ["networks"]) => {
                let part = filters["name"][0].as_str().unwrap_or_default();
                let named = |n: &&Value| n["Name"].as_str().unwrap().contains(part);
                answer(200, self.networks.iter().filter(named).cloned().collect())
            }
            ("POST", ["networks", "create"]) => {
                let mut n = body();
                let id = format!("net-{}", self.networks.len() + 1);
                n["Id"] = json!(id);
                n["IPAM"] = json!({"Config": [{"Subnet": "172.30.0.0/16"}]});
                self.networks.push(n);
                answer(201, json!({ "Id": id }))
            }
            ("GET", ["networks", id]) => {
                let mut nets = self.networks.iter();
                let Some(n) = nets.find(|n| n["Id"] == *id || n["Name"] == *id) else {
                    return answer(404, json!({"message": "No such network"}));
                };
                let mut n = n.clone();
                n["Containers"] = json!({});
                for c in &self.containers {
                    let on = c["Networks"].as_object().unwrap();
                    if c["Status"] == "running" && on.values().any(|x| x["NetworkID"] == n["Id"]) {
                        n["Containers"][c["Id"].as_str().unwrap()] = json!({});
                    }
                }
                answer(200, n)
            }
            ("POST", ["networks", id, how]) => {
                let net = self.networks.iter().find(|n| n["Id"] == *id);
                let Some(net) = net.cloned() else {
                    return answer(404, json!({"message": "No such network"}));
                };
                let name = net["Name"].as_str().unwrap().to_owned();
                let wanted = body()["Container"].as_str().unwrap().to_owned();
                let Some(c) = self.find(&wanted) else {
                    return missing();
                };
                if *how == "connect" {
                    c["Networks"][name] = json!({"NetworkID": net["Id"]});
                } else {
                    c["Networks"].as_object_mut().unwrap().remove(&name);
                }
                answer(200, Value::Null)
            }
            _ => answer(404, json!({"message": "unknown to this Docker"})),
        }
    }
}

/// `text` as Docker sends what a container printed.
pub fn framed(text: &str) -> Vec<u8> {
    let mut all = vec![1, 0, 0, 0];
    all.extend_from_slice(&(text.len() as u32).to_be_bytes());
    all.extend_from_slice(text.as_bytes());
    all
}

fn listed(c: &Value) -> Value {
    json!({
        "Id": c["Id"], "Names": [c["Name"]], "Image": c["Image"], "Labels": c["Labels"],
        "State": c["Status"], "HostConfig": {"NetworkMode": c["HostConfig"]["NetworkMode"]},
        "NetworkSettings": {"Networks": c["Networks"]},
    })
}

/// The volumes that it was made with, as Docker lists them.
fn mounted(c: &Value) -> Vec<Value> {
    let volume = |name: &str, at: &str| json!({"Type": "volume", "Name": name, "Destination": at, "RW": true});
    let of = |key: &str| c["HostConfig"][key].as_array().cloned().unwrap_or_default();
    let mounts = of("Mounts").into_iter().filter(|m| m["Type"] == "volume");
    let mounts =
        mounts.map(|m| volume(m["Source"].as_str().unwrap(), m["Target"].as_str().unwrap()));
    let binds = of("Binds").into_iter().filter_map(|b| {
        let mut parts = b.as_str()?.split(':');
        let (name, at) = (parts.next()?, parts.next()?);
        (!name.starts_with('/')).then(|| volume(name, at))
    });
    mounts.chain(binds).collect()
}

fn inspected(c: &Value) -> Value {
    json!({
        "Id": c["Id"], "Name": c["Name"], "Created": c["Created"],
        "Image": c.get("Build").cloned().unwrap_or(json!("sha256:image")),
        "State": {
            "Status": c["Status"], "Running": c["Status"] == "running",
            "Error": c.get("Error").cloned().unwrap_or(json!("")),
            "StartedAt": c["StartedAt"], "RestartCount": 0,
            "FinishedAt": c.get("FinishedAt").cloned().unwrap_or(json!("")),
        },
        "Config": {"Image": c["Image"], "Env": c["Env"], "Labels": c["Labels"]},
        "HostConfig": c["HostConfig"], "NetworkSettings": {"Networks": c["Networks"]},
        "Mounts": c.get("Mounts").cloned().unwrap_or_else(|| mounted(c).into()),
    })
}
