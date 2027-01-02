//! Browser desktops on the worker: they run only behind a proven fence, and keep their logins.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state, desktops, lan_fence,
    read_routes::list_managed_containers,
};
use cashpilot_worker_runtime::DockerClient;
use serde_json::{Value, json};
use tower::ServiceExt;

const BROWSER: &str = "cashpilot-browser-default";
const PROFILE: &str = "cashpilot-browser-profile-default";
const TITAN: &str = "flemjfpeajijmofcpgfgckfbmomdflck";

#[derive(Default)]
struct Docker {
    containers: BTreeMap<String, Value>,
    volumes: BTreeMap<String, Value>,
    archives: HashMap<String, Bytes>,
    /// Every file of a profile never ends.
    endless: bool,
    /// How many of those are read now, and how many were at once.
    reading: (usize, usize),
    fence_ok: bool,
    /// Podman or a proxy that answers a filtered list with everything.
    ignores_filters: bool,
    /// The socket proxy of 4.0.
    old_proxy: bool,
    stop_fails: bool,
    /// Runs when a browser is looked at, once.
    on_look: Option<Box<dyn FnOnce() + Send>>,
    made: usize,
    log: Vec<String>,
}

type Shared = Arc<Mutex<Docker>>;

fn missing() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"message": "No such object"})),
    )
        .into_response()
}

impl Docker {
    fn find(&mut self, id: &str) -> Option<&mut Value> {
        let name = format!("/{id}");
        self.containers
            .values_mut()
            .find(|c| c["Id"] == id || c["Name"] == name.as_str())
    }
}

/// The mounts as Docker shows them: a volume without a name gets one.
fn live_mounts(host: &Value) -> Value {
    let mounts = host["Mounts"].as_array().cloned().unwrap_or_default();
    mounts
        .iter()
        .map(|mount| {
            json!({
                "Type": mount["Type"],
                "Name": mount["Source"].as_str().unwrap_or("anonymous"),
                "Destination": mount["Target"],
            })
        })
        .collect()
}

async fn create(
    State(docker): State<Shared>,
    Query(query): Query<HashMap<String, String>>,
    Json(mut config): Json<Value>,
) -> Response {
    let mut docker = docker.lock().unwrap();
    let name = query["name"].clone();
    let options = config["HostConfig"]["SecurityOpt"].to_string();
    if docker.old_proxy && options.contains("seccomp=") {
        // What the released 4.0.6 proxy answers, word for word.
        let answer = json!({
            "message": "request denied by sockguard policy",
            "method": "POST",
            "path": "/containers/create",
            "reason": "container create denied: an inline seccomp profile is not allowed while deny_unconfined_seccomp is set",
            "reason_code": "request_body_policy_denied",
        });
        return (StatusCode::FORBIDDEN, Json(answer)).into_response();
    }
    docker.made += 1;
    let id = format!("{:064x}", docker.made);
    let mut host = config["HostConfig"].take();
    // As Docker fills them in. A list without one of these counts as a broken fence.
    host["MaskedPaths"] = json!([
        "/proc/kcore",
        "/proc/keys",
        "/proc/sched_debug",
        "/proc/timer_list",
        "/sys/firmware",
    ]);
    host["ReadonlyPaths"] = json!([
        "/proc/bus",
        "/proc/fs",
        "/proc/irq",
        "/proc/sys",
        "/proc/sysrq-trigger",
    ]);
    let network = host["NetworkMode"].as_str().unwrap_or("bridge").to_owned();
    docker.log.push(format!("create {name}"));
    docker.containers.insert(
        id.clone(),
        json!({
            "Id": id,
            "Name": format!("/{name}"),
            "Image": "sha256:one",
            "State": {"Status": "created", "Running": false},
            "Config": config,
            "Mounts": live_mounts(&host),
            "HostConfig": host,
            "NetworkSettings": {"Networks": {network: {"IPAddress": ""}}},
        }),
    );
    (StatusCode::CREATED, Json(json!({"Id": id}))).into_response()
}

async fn list(
    State(docker): State<Shared>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<Value> {
    let docker = docker.lock().unwrap();
    let filters: Value = query
        .get("filters")
        .map(|raw| serde_json::from_str(raw).unwrap())
        .unwrap_or_default();
    let wanted = filters["label"].as_array().cloned().unwrap_or_default();
    let has = |c: &Value, label: &Value| {
        let label = label.as_str().unwrap();
        let (key, value) = label.split_once('=').unwrap_or((label, ""));
        let found = c["Config"]["Labels"].get(key).and_then(Value::as_str);
        found.is_some_and(|found| value.is_empty() || found == value)
    };
    docker
        .containers
        .values()
        .filter(|c| docker.ignores_filters || wanted.iter().all(|label| has(c, label)))
        .map(|c| {
            json!({
                "Id": c["Id"],
                "Names": [c["Name"]],
                "Image": c["Config"]["Image"],
                "State": c["State"]["Status"],
                "Labels": c["Config"]["Labels"],
                "HostConfig": {"NetworkMode": c["HostConfig"]["NetworkMode"]},
                "NetworkSettings": {"Networks": c["NetworkSettings"]["Networks"]},
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .collect::<Value>()
        .into()
}

async fn inspect(State(docker): State<Shared>, Path(id): Path<String>) -> Response {
    let mut docker = docker.lock().unwrap();
    let Some(container) = docker.find(&id).cloned() else {
        return missing();
    };
    if name_of(&container) == BROWSER
        && let Some(then) = docker.on_look.take()
    {
        then();
    }
    Json(container).into_response()
}

async fn remove(State(docker): State<Shared>, Path(id): Path<String>) -> Response {
    let mut docker = docker.lock().unwrap();
    let Some(container) = docker.find(&id).cloned() else {
        return missing();
    };
    docker.log.push(format!("remove {}", name_of(&container)));
    docker.containers.remove(container["Id"].as_str().unwrap());
    StatusCode::NO_CONTENT.into_response()
}

fn name_of(container: &Value) -> String {
    container["Name"].as_str().unwrap()[1..].to_owned()
}

async fn act(State(docker): State<Shared>, Path((id, action)): Path<(String, String)>) -> Response {
    let mut docker = docker.lock().unwrap();
    if docker.stop_fails && action == "stop" {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let Some(container) = docker.find(&id) else {
        return missing();
    };
    let name = name_of(container);
    match action.as_str() {
        "start" | "stop" => {
            let up = action == "start";
            let status = if up { "running" } else { "exited" };
            container["State"] = json!({"Status": status, "Running": up});
            let networks = container["NetworkSettings"]["Networks"].as_object_mut();
            for network in networks.unwrap().values_mut() {
                network["IPAddress"] = json!(if up { "172.18.0.9" } else { "" });
            }
            docker.log.push(format!("{action} {name}"));
            StatusCode::NO_CONTENT.into_response()
        }
        "wait" => Json(json!({"StatusCode": 0})).into_response(),
        other => panic!("unexpected {other}"),
    }
}

/// What the fence helper prints.
async fn logs(State(docker): State<Shared>) -> Vec<u8> {
    let ok = docker.lock().unwrap().fence_ok;
    let text = json!({
        "backend": "nft", "ok": ok, "changed": false, "error": if ok { "" } else { "failed" },
        "present": ok, "matches": ok, "counters": {"host": 0},
    })
    .to_string()
        + "\n";
    let mut out = vec![1, 0, 0, 0];
    out.extend((text.len() as u32).to_be_bytes());
    out.extend(text.as_bytes());
    out
}

async fn put_archive(
    State(docker): State<Shared>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let mut docker = docker.lock().unwrap();
    let Some(container) = docker.find(&id) else {
        return missing();
    };
    let entry = format!("write {} {}", name_of(container), query["path"]);
    docker.log.push(entry);
    docker.archives.insert(query["path"].clone(), body);
    StatusCode::OK.into_response()
}

/// Counts one reader of an endless file, until the worker lets go of it.
struct Reader(Shared);

impl Drop for Reader {
    fn drop(&mut self) {
        self.0.lock().unwrap().reading.0 -= 1;
    }
}

fn endless(shared: &Shared) -> Response {
    let drip = futures_util::stream::unfold(Reader(shared.clone()), async |reader| {
        tokio::time::sleep(Duration::from_millis(5)).await;
        Some((
            Ok::<_, std::io::Error>(Bytes::from_static(&[0; 512])),
            reader,
        ))
    });
    Body::from_stream(drip).into_response()
}

async fn get_archive(
    State(shared): State<Shared>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let mut docker = shared.lock().unwrap();
    if docker.endless && query["path"].starts_with("/data/profile/") {
        docker.reading.0 += 1;
        docker.reading.1 = docker.reading.1.max(docker.reading.0);
        return endless(&shared);
    }
    let folder = query["path"].rsplit_once('/').unwrap().0;
    match docker.archives.get(folder) {
        Some(tar) => tar.clone().into_response(),
        None => missing(),
    }
}

async fn volume(
    State(docker): State<Shared>,
    method: Method,
    Path(name): Path<String>,
) -> Response {
    let mut docker = docker.lock().unwrap();
    let Some(volume) = docker.volumes.get(&name).cloned() else {
        return missing();
    };
    if method == Method::DELETE {
        docker.log.push(format!("remove volume {name}"));
        docker.volumes.remove(&name);
        return StatusCode::NO_CONTENT.into_response();
    }
    Json(volume).into_response()
}

async fn create_volume(State(docker): State<Shared>, Json(body): Json<Value>) -> Json<Value> {
    let mut docker = docker.lock().unwrap();
    let name = body["Name"].as_str().unwrap().to_owned();
    if !docker.volumes.contains_key(&name) {
        docker.log.push(format!("volume {name}"));
        docker.volumes.insert(name.clone(), body);
    }
    Json(docker.volumes[&name].clone())
}

fn network() -> Value {
    json!({
        "Id": "net-1",
        "Name": "cashpilot-isolated",
        "Driver": "bridge",
        "Options": {
            "com.docker.network.bridge.name": "cp-isolated",
            "com.docker.network.bridge.enable_ip_masquerade": "false",
            "com.docker.network.bridge.enable_icc": "false"
        },
        "Labels": {"cashpilot.isolation": "managed"},
        "IPAM": {"Config": [{"Subnet": "172.18.0.0/16", "Gateway": "172.18.0.1"}]},
        "Containers": {}
    })
}

struct Box_ {
    docker: Shared,
    state: Arc<WorkerState>,
    _dir: tempfile::TempDir,
}

impl Box_ {
    async fn new() -> Self {
        Self::set_up(|_| ()).await
    }

    async fn set_up(change: impl FnOnce(&mut WorkerState)) -> Self {
        let docker = Arc::new(Mutex::new(Docker {
            fence_ok: true,
            containers: BTreeMap::from([(
                "w1".to_owned(),
                json!({
                    "Id": "w1",
                    "Name": "/cashpilot-worker",
                    "Image": "sha256:w",
                    "State": {"Status": "running", "Running": true},
                    "Config": {"Image": "drumsergio/cashpilot-worker:test", "Labels": {}},
                    "HostConfig": {"NetworkMode": "bridge"},
                    "NetworkSettings": {"Networks": {}}
                }),
            )]),
            ..Docker::default()
        }));
        let app = Router::new()
            .route("/_ping", get(|| async { "OK" }))
            .route(
                "/version",
                get(|| async { Json(json!({"ApiVersion": "1.44", "Components": []})) }),
            )
            .route("/networks", get(|| async { Json(json!([network()])) }))
            .route("/networks/{id}", get(|| async { Json(network()) }))
            .route("/containers/json", get(list))
            .route("/containers/create", post(create))
            .route("/containers/{id}", axum::routing::delete(remove))
            .route("/containers/{id}/json", get(inspect))
            .route("/containers/{id}/logs", get(logs))
            .route(
                "/containers/{id}/archive",
                get(get_archive).put(put_archive),
            )
            .route("/containers/{id}/{action}", post(act))
            .route(
                "/images/{*name}",
                get(|| async { Json(json!({"Id": "sha256:one", "Config": {}})) }),
            )
            .route("/volumes/create", post(create_volume))
            .route("/volumes/{name}", get(volume).delete(volume))
            .with_state(docker.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("tcp://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });

        let dir = tempfile::tempdir().unwrap();
        let mut state = WorkerState::new(
            WorkerAuthConfig {
                worker_key: Some(Secret::new("k")),
                fleet_key: None,
                key_pending: false,
                worker_name: "t".into(),
                worker_url: "http://127.0.0.1:1".into(),
            },
            DockerClient::from_host(&host).unwrap(),
        );
        state.data_dir = dir.path().into();
        state.hostname = "cashpilot-worker".into();
        state.helper_image = Some("drumsergio/cashpilot-worker:test".into());
        state.isolation_env = "on".into();
        state.desktops.image_override = Some("browser:test".into());
        change(&mut state);
        Self {
            docker,
            state: Arc::new(state),
            _dir: dir,
        }
    }

    async fn ask(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/desktops{path}"))
            .header("authorization", "Bearer k")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let answer = build_worker_router_with_state(self.state.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = answer.status();
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn make(&self) -> (StatusCode, Value) {
        let body = json!({"name": "Chrome", "extensions": ["titan"]});
        self.ask(Method::POST, "", body).await
    }

    async fn is(&self, status: &str) -> Value {
        let mut last = Value::Null;
        for _ in 0..200 {
            last = self.ask(Method::GET, "/default", Value::Null).await.1;
            if last["status"] == status {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("not {status}: {last}\n{:?}", self.log());
    }

    /// What happened to the browser and its volume since the last look.
    fn log(&self) -> Vec<String> {
        let mut log = std::mem::take(&mut self.docker.lock().unwrap().log);
        log.retain(|line| line.contains("browser"));
        log
    }

    fn running(&self) -> bool {
        let mut docker = self.docker.lock().unwrap();
        docker
            .find(BROWSER)
            .is_some_and(|c| c["State"]["Running"] == true)
    }

    fn fence(&self, ok: bool) {
        self.docker.lock().unwrap().fence_ok = ok;
    }

    async fn guard(&self) {
        lan_fence::guard(&self.state).await;
        desktops::guard(&self.state).await;
    }
}

#[tokio::test]
async fn a_new_browser_gets_its_volume_and_its_extensions_before_it_starts() {
    let worker = Box_::new().await;
    let (status, made) = worker.make().await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let browser = worker.is("running").await;
    assert_eq!(
        worker.log(),
        [
            format!("volume {PROFILE}"),
            format!("create {BROWSER}"),
            format!("write {BROWSER} /run/cashpilot-secret"),
            format!("start {BROWSER}"),
        ]
    );
    assert_eq!(browser["extensions"][0]["extension_id"], TITAN);
    {
        let docker = worker.docker.lock().unwrap();
        let labels = &docker.volumes[PROFILE]["Labels"];
        assert_eq!(labels["cashpilot.deployed-by"], "worker");
        let list = &docker.archives["/run/cashpilot-secret"];
        assert!(String::from_utf8_lossy(list).contains(TITAN));
    }
    // The guard finds nothing wrong with it, and it is no earner.
    worker.guard().await;
    assert!(worker.running());
    assert!(worker.log().is_empty());
    let card = worker.is("running").await;
    assert!(card["security"].is_object(), "{card}");
    assert!(
        list_managed_containers(&worker.state)
            .await
            .unwrap()
            .is_empty()
    );
}

/// A new worker beside the proxy of 4.0, as an update that recreated only the worker leaves them.
#[tokio::test]
async fn an_old_socket_proxy_is_named_and_not_shown_as_a_docker_error() {
    let worker = Box_::new().await;
    worker.docker.lock().unwrap().old_proxy = true;
    assert_eq!(worker.make().await.0, StatusCode::CREATED);
    let browser = worker.is("error").await;
    let said = browser.to_string();
    assert!(said.contains("reason.browser.proxy_refused"), "{said}");
    assert!(said.contains("cashpilot-socket-proxy image"), "{said}");
    assert!(said.contains("an inline seccomp profile"), "{said}");
    assert!(!said.contains("HTTP 403"), "{said}");

    // With the new proxy the same browser starts.
    worker.docker.lock().unwrap().old_proxy = false;
    let (status, why) = worker
        .ask(Method::POST, "/default/start", Value::Null)
        .await;
    assert!(status.is_success(), "{why}");
    worker.is("running").await;
}

#[tokio::test]
async fn without_a_proven_fence_nothing_starts() {
    let worker = Box_::new().await;
    worker.fence(false);
    let (status, why) = worker.make().await;
    assert_eq!(status, StatusCode::CONFLICT, "{why}");
    worker.guard().await;
    assert!(worker.log().is_empty());

    // Not for a browser that is there already, either.
    worker.fence(true);
    worker.make().await;
    worker.is("running").await;
    worker.ask(Method::POST, "/default/stop", Value::Null).await;
    worker.log();
    worker.fence(false);
    let (status, why) = worker
        .ask(Method::POST, "/default/start", Value::Null)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{why}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!worker.running() && worker.log().is_empty());
}

#[tokio::test]
async fn losing_the_fence_stops_the_browser_until_it_is_back() {
    let worker = Box_::new().await;
    worker.make().await;
    worker.is("running").await;
    worker.log();

    worker.fence(false);
    desktops::guard(&worker.state).await;
    assert!(!worker.running());
    assert_eq!(worker.log()[0], format!("stop {BROWSER}"));

    worker.fence(true);
    for _ in 0..200 {
        // A failed start waits before the next one, so drop that wait by asking for it.
        worker
            .ask(Method::POST, "/default/start", Value::Null)
            .await;
        if worker.running() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    worker.is("running").await;
}

/// The guard read "off", and the owner presses Start before it acts on that.
#[tokio::test]
async fn the_guard_does_not_stop_a_browser_that_was_just_started() {
    let worker = Box_::new().await;
    worker.make().await;
    worker.is("running").await;
    let list = worker.state.data_dir.join("desktops.json");
    let save = |running: bool| {
        let list = list.clone();
        move || {
            let mut saved: Value = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
            saved["default"]["running"] = json!(running);
            std::fs::write(&list, saved.to_string()).unwrap();
        }
    };
    worker.log();

    save(false)();
    worker.docker.lock().unwrap().on_look = Some(Box::new(save(true)));
    desktops::guard(&worker.state).await;
    assert!(worker.docker.lock().unwrap().on_look.is_none());
    assert!(worker.running());
    assert!(worker.log().is_empty());

    // A stop that Docker did not finish is still finished here.
    save(false)();
    desktops::guard(&worker.state).await;
    assert!(!worker.running());
}

#[tokio::test]
async fn a_running_browser_still_says_what_went_wrong() {
    let worker = Box_::new().await;
    worker.make().await;
    worker.is("running").await;
    // This Docker downloads no image, so the browser of before stays.
    worker
        .ask(Method::POST, "/default/update-image", Value::Null)
        .await;
    let browser = worker.is("running").await;
    assert_eq!(
        browser["status_reason"]["code"], "reason.browser.pull_failed",
        "{browser}"
    );

    // Without its fence it must stop. When Docker does not stop it, the page says so.
    worker.fence(false);
    worker.docker.lock().unwrap().stop_fails = true;
    desktops::guard(&worker.state).await;
    assert!(worker.running());
    let browser = worker.is("held").await;
    assert_eq!(
        browser["status_reason"]["code"], "reason.browser.not_stopped",
        "{browser}"
    );
}

/// After a later version was taken back.
#[tokio::test]
async fn a_saved_way_out_that_this_version_does_not_know_keeps_the_browser_stopped() {
    let worker = Box_::new().await;
    worker.make().await;
    worker.is("running").await;
    worker.log();
    let list = worker.state.data_dir.join("desktops.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    saved["default"]["route"] = json!({"via": "a_later_way"});
    std::fs::write(&list, saved.to_string()).unwrap();

    worker.guard().await;
    let browser = worker.is("held").await;
    assert!(!worker.running());
    assert_eq!(
        browser["status_reason"]["code"],
        "reason.browser.route_unknown"
    );
    let (status, why) = worker
        .ask(Method::POST, "/default/start", Value::Null)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{why}");
    assert_eq!(worker.log(), [format!("stop {BROWSER}")]);
}

/// This version has no tunnel that only one browser uses, so it refuses a proxy for a browser.
#[tokio::test]
async fn no_browser_runs_behind_a_proxy() {
    let worker = Box_::new().await;
    let proxy = json!({"via": "proxy", "proxy_id": 7});
    let refused = async |method, path: &str, body| {
        let (status, why) = worker.ask(method, path, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{why}");
        assert_eq!(why["detail"]["code"], "reason.browser.no_proxy", "{why}");
    };
    let body = json!({"name": "Chrome", "route": proxy});
    refused(Method::POST, "", body).await;
    assert!(worker.log().is_empty());

    // A change of the route leaves the browser as it is.
    worker.make().await;
    worker.is("running").await;
    worker.log();
    refused(Method::PATCH, "/default", json!({"route": proxy})).await;
    assert!(worker.running() && worker.log().is_empty());

    // One that is saved with a proxy, for example by a build before the release.
    let list = worker.state.data_dir.join("desktops.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    saved["default"]["route"] = proxy;
    std::fs::write(&list, saved.to_string()).unwrap();
    worker.guard().await;
    let browser = worker.is("held").await;
    assert_eq!(browser["status_reason"]["code"], "reason.browser.no_proxy");
    refused(Method::POST, "/default/start", Value::Null).await;
    assert!(!worker.running());
    assert_eq!(worker.log(), [format!("stop {BROWSER}")]);
}

/// The owner said that nothing leaves this worker without a proxy, and a browser cannot use one.
#[tokio::test]
async fn no_browser_runs_on_a_worker_for_proxies_only() {
    let worker = Box_::set_up(|state| state.proxied_only = true).await;
    let (status, why) = worker.make().await;
    assert_eq!(status, StatusCode::CONFLICT, "{why}");
    assert_eq!(why["detail"]["code"], "reason.browser.proxied_only");

    // Saved before the setting was made.
    let list = worker.state.data_dir.join("desktops.json");
    let saved = json!({"default": {"name": "Chrome", "running": true, "route": {"via": "fenced"}}});
    std::fs::write(list, saved.to_string()).unwrap();
    worker.guard().await;
    let browser = worker.is("held").await;
    assert_eq!(
        browser["status_reason"]["code"],
        "reason.browser.proxied_only"
    );
    assert!(worker.log().is_empty());
}

/// For example from a list that somebody changed by hand. The worker's own connection is a choice,
/// never a guess.
#[tokio::test]
async fn a_saved_browser_without_a_way_out_stays_stopped() {
    let worker = Box_::new().await;
    worker.make().await;
    worker.is("running").await;
    worker.log();
    let list = worker.state.data_dir.join("desktops.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
    saved["default"].as_object_mut().unwrap().remove("route");
    std::fs::write(&list, saved.to_string()).unwrap();

    worker.guard().await;
    let browser = worker.is("held").await;
    assert_eq!(
        browser["status_reason"]["code"],
        "reason.browser.route_unknown"
    );
    assert_eq!(worker.log(), [format!("stop {BROWSER}")]);
}

/// The guard finds `change` in the running browser.
async fn is_replaced_after(change: impl FnOnce(&mut Value)) {
    let worker = Box_::new().await;
    worker.make().await;
    worker.is("running").await;
    worker.log();
    change(worker.docker.lock().unwrap().find(BROWSER).unwrap());
    desktops::guard(&worker.state).await;
    worker.is("running").await;
    assert_eq!(
        worker.log(),
        [
            format!("stop {BROWSER}"),
            format!("remove {BROWSER}"),
            format!("create {BROWSER}"),
            format!("write {BROWSER} /run/cashpilot-secret"),
            format!("start {BROWSER}"),
        ]
    );
}

#[tokio::test]
async fn a_second_network_stops_the_browser_and_a_new_container_replaces_it() {
    is_replaced_after(|browser| {
        browser["NetworkSettings"]["Networks"]["bridge"] = json!({"IPAddress": "172.17.0.5"});
    })
    .await;
}

#[tokio::test]
async fn a_root_it_can_write_to_stops_the_browser_and_a_new_container_replaces_it() {
    is_replaced_after(|browser| browser["HostConfig"]["ReadonlyRootfs"] = json!(false)).await;
    is_replaced_after(|browser| browser["HostConfig"]["Tmpfs"] = json!({})).await;
}

#[tokio::test]
async fn a_volume_that_is_not_ours_is_never_used_and_never_removed() {
    for labels in [json!(null), json!({"cashpilot.deployed-by": "someone"})] {
        let worker = Box_::new().await;
        let theirs = json!({"Name": PROFILE, "Labels": labels});
        let volumes = || worker.docker.lock().unwrap().volumes.clone();
        worker
            .docker
            .lock()
            .unwrap()
            .volumes
            .insert(PROFILE.to_owned(), theirs.clone());
        worker.make().await;
        let browser = worker.is("error").await;
        assert!(
            browser["status_detail"].as_str().unwrap().contains(PROFILE),
            "{browser}"
        );
        let taken = json!({"code": "reason.browser.volume_taken", "params": {"name": PROFILE}});
        assert_eq!(browser["status_reason"], taken);
        let (status, why) = worker
            .ask(Method::DELETE, "/default?delete_profile=true", Value::Null)
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let why = &why["detail"];
        assert_eq!(why["code"], taken["code"]);
        assert!(why["message"].as_str().unwrap().contains(PROFILE), "{why}");
        assert!(worker.log().is_empty());
        assert_eq!(volumes()[PROFILE], theirs);
    }
}

#[tokio::test]
async fn a_stop_lasts_and_only_a_named_delete_takes_the_logins() {
    let worker = Box_::new().await;
    worker.make().await;
    worker.is("running").await;
    worker.ask(Method::POST, "/default/stop", Value::Null).await;
    worker.is("stopped").await;
    worker.guard().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!worker.running());

    let has_volume = || worker.docker.lock().unwrap().volumes.contains_key(PROFILE);
    let (status, _) = worker.ask(Method::DELETE, "/default", Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(has_volume());

    worker.make().await;
    worker.is("running").await;
    worker
        .ask(Method::DELETE, "/default?delete_profile=true", Value::Null)
        .await;
    assert!(!has_volume() && !worker.running());
    let (_, all) = worker.ask(Method::GET, "", Value::Null).await;
    assert_eq!(all, json!([]));
}

#[tokio::test]
async fn the_routes_need_the_worker_s_key() {
    let worker = Box_::new().await;
    let router = build_worker_router_with_state(worker.state.clone());
    let request = Request::get("/api/desktops").body(Body::empty()).unwrap();
    let answer = router.oneshot(request).await.unwrap();
    assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
}

/// The socket proxy allows the browser's wider system call filter to every container, so this
/// client is what keeps it to browsers.
#[tokio::test]
async fn no_other_container_gets_the_browser_s_system_call_filter() {
    let worker = Box_::new().await;
    worker.make().await;
    worker.is("running").await;
    let options = {
        let mut docker = worker.docker.lock().unwrap();
        docker.find(BROWSER).unwrap()["HostConfig"]["SecurityOpt"].clone()
    };
    let body = json!({"Image": "earner:1", "HostConfig": {"SecurityOpt": options}});
    let made = worker.state.docker.create_container("earner", &body).await;
    assert!(made.is_err());
    let mut docker = worker.docker.lock().unwrap();
    assert!(docker.find("earner").is_none());
}

/// An extension can write the files the worker looks at, so one may never end.
#[tokio::test]
async fn a_profile_that_never_ends_reads_as_unknown_and_holds_nothing_up() {
    let mut worker = Box_::new().await;
    let wait = Duration::from_secs(2);
    Arc::get_mut(&mut worker.state).unwrap().desktops.probe_wait = Some(wait);
    let (status, made) = worker.make().await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let (status, made) = worker.make().await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let second = format!("/{}", made["id"].as_str().unwrap());

    worker.is("running").await;
    let limit = Duration::from_secs(20);
    let running = async {
        while worker.ask(Method::GET, &second, Value::Null).await.1["status"] != "running" {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    tokio::time::timeout(limit, running).await.unwrap();

    // The guard starts the looks. It does not wait for them.
    worker.docker.lock().unwrap().endless = true;
    let guarded = tokio::time::timeout(wait, worker.guard()).await;
    assert!(guarded.is_ok(), "the guard waited");
    let ended = async {
        loop {
            let (now, most) = worker.docker.lock().unwrap().reading;
            if now == 0 && most > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    let ended = tokio::time::timeout(limit, ended).await;
    assert!(ended.is_ok(), "the look into a profile never ended");
    // Both had the same time, and only one of them had the turn.
    assert_eq!(worker.docker.lock().unwrap().reading.1, 1, "two at once");
    let both = [
        worker.ask(Method::GET, "/default", Value::Null).await.1,
        worker.ask(Method::GET, &second, Value::Null).await.1,
    ];
    for browser in both {
        let extension = &browser["extensions"][0];
        assert_eq!(extension["extension_id"], TITAN, "{browser}");
        assert_eq!(extension["installed"], Value::Null, "{browser}");
        assert_eq!(extension["auth"], "unknown", "{browser}");
    }
    assert!(worker.running());
}

/// The guard stops a browser it has no record of. An earner in the same answer is none.
#[tokio::test]
async fn a_list_that_was_not_filtered_stops_no_earner() {
    let worker = Box_::new().await;
    {
        let mut docker = worker.docker.lock().unwrap();
        docker.ignores_filters = true;
        for (name, labels) in [
            (
                "cashpilot-honeygain",
                json!({"cashpilot.service": "honeygain"}),
            ),
            ("empty", json!({"cashpilot.browser": ""})),
            ("no-id", json!({"cashpilot.browser": "../x"})),
            ("no-text", json!({"cashpilot.browser": 7})),
            ("no-labels", Value::Null),
            (
                "cashpilot-browser-lost",
                json!({"cashpilot.browser": "lost"}),
            ),
        ] {
            let container = json!({
                "Id": name,
                "Name": format!("/{name}"),
                "State": {"Status": "running", "Running": true},
                "Config": {"Image": "some:1", "Labels": labels},
                "HostConfig": {"NetworkMode": "bridge"},
                "NetworkSettings": {"Networks": {"bridge": {}}}
            });
            docker.containers.insert(name.to_owned(), container);
        }
    }
    desktops::guard(&worker.state).await;
    let log = worker.docker.lock().unwrap().log.clone();
    assert_eq!(log, ["stop cashpilot-browser-lost"]);
}
