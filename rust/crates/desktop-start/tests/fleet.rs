//! The started app as a hub, and as a member of a server.

mod support;

use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{
    AppEvent, AppState, BoxFuture, FakeFirewall, Firewall, FirewallError, FirewallRuleGuard,
    FirewallRuleSpec, FirewallRuleState, JoinRequest, JoinResult,
};
use cashpilot_desktop_earnings::RecordingEarningsEvents;
use cashpilot_desktop_firewall::{SERVER_COMMANDS_RULE_ID, server_commands_rule_spec};
use cashpilot_desktop_fleet::miners::{MinerProbe, MinerSnapshot, MinerTarget};
use cashpilot_desktop_fleet::{
    FakeUpstreamTransport, FleetDevice, FleetReport, HeartbeatPayload, HeartbeatResponse,
    RemoteDeployAnswer, RemoteDeployState, TransportError, UpstreamTransport, WorkerClientError,
    WorkerCommandTransport, WorkerDeployRequest, worker_identity,
};
use cashpilot_desktop_runtime::client_id::ClientIdentity;
use cashpilot_desktop_runtime::config::update_config;
use cashpilot_desktop_services::DesktopCatalogProvider;
use cashpilot_desktop_services::catalog_view::shipped;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use support::docker::FakeDocker;
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const SERVER: &str = "http://192.168.1.10:8080";
const OWN: &str = "9.9.9.9";
const WORKER: &str = "http://192.168.1.80:8081";

/// An app that `change` was done to before its start. It looks at the settings all the time.
fn open(
    docker: &FakeDocker,
    dir: &Path,
    change: impl FnOnce(&mut cashpilot_desktop_start::Parts),
) -> Started {
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.fleet.sync = Duration::from_millis(50);
    change(&mut parts);
    let app = with_parts(parts);
    let opts = options(dir, false);
    app.desktop
        .start(opts, &Handle::current(), &a_turn())
        .unwrap();
    app
}

/// What a yes for the worker "attic" is bound to.
fn attic() -> String {
    let report = FleetReport {
        client_id: "id-attic".to_owned(),
        ..FleetReport::default()
    };
    let device = FleetDevice {
        endpoint: WORKER.to_owned(),
        ..FleetDevice::default()
    };
    worker_identity(&report, &device)
}

/// A server that answers each heartbeat with `answer`.
fn server(answer: Value) -> Arc<FakeUpstreamTransport> {
    let server = Arc::new(FakeUpstreamTransport::default());
    answers(&server, &answer);
    server
}

fn answers(server: &FakeUpstreamTransport, more: &Value) {
    let mut answer = json!({"status": "ok", "worker_id": 1, "worker_key": "issued"});
    for (k, v) in more.as_object().unwrap() {
        answer[k] = v.clone();
    }
    let answer: HeartbeatResponse = serde_json::from_value(answer).unwrap();
    server.set_default(Ok(answer));
}

fn sent(server: &FakeUpstreamTransport) -> Vec<HeartbeatPayload> {
    let all = server.sent_payloads().into_iter();
    all.map(|(at, payload)| {
        assert_eq!(at, SERVER);
        payload
    })
    .collect()
}

impl Started {
    async fn save(&self, key: &str, value: &str) {
        let values = BTreeMap::from([(key.to_owned(), value.to_owned())]);
        self.save_settings(&values).await.unwrap();
    }

    async fn join(&self) -> JoinResult {
        let req = JoinRequest::new(SERVER, "word");
        let joined = self.desktop.fleet.join_cashpilot(&req).await.unwrap();
        assert!(joined.ok, "{joined:?}");
        joined
    }

    /// What the window shows.
    async fn shown(&self) -> AppState {
        let mut state = self.get_app_state().await.unwrap();
        self.desktop.fleet.fill(&mut state).unwrap();
        state
    }

    /// Where the devices report.
    fn hub(&self) -> String {
        self.engines().upstream.fleet_listen_addr().unwrap()
    }

    /// A heartbeat of the worker `name`, with the key of the user.
    async fn beat(&self, name: &str) -> (u16, Value) {
        let key = self.fleet_key().unwrap();
        self.beat_with(name, WORKER, key.expose()).await
    }

    async fn beat_with(&self, name: &str, at: &str, key: &str) -> (u16, Value) {
        let body = json!({
            "name": name, "url": at, "client_id": format!("id-{name}"),
            "containers": [{"slug": "other", "status": "running", "instance": 1}],
            "system_info": {"arch": "x86_64", "os": "linux", "egress_ip": "8.8.4.4"},
        });
        let path = "POST /api/workers/heartbeat";
        let (status, text) = ask(&self.hub(), path, key, &body.to_string()).await;
        (status, serde_json::from_str(&text).unwrap())
    }
}

/// One question over the port, as another computer asks it.
async fn ask(at: &str, what: &str, key: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(at).await.unwrap();
    let request = format!(
        "{what} HTTP/1.1\r\nHost: {at}\r\nAuthorization: Bearer {key}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(30), stream.read_to_string(&mut answer))
        .await
        .expect("fleet hub did not finish its response within 30 seconds")
        .unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, body.to_owned())
}

/// All of a request, or nothing when the other side ends it early.
async fn whole_request(stream: &mut TcpStream) -> Option<String> {
    let (mut request, mut part) = (Vec::new(), [0; 1024]);
    loop {
        let text = String::from_utf8_lossy(&request);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let head = head.to_ascii_lowercase();
            let long = head.split("content-length: ").nth(1);
            let long = long.and_then(|l| l.lines().next()?.parse().ok());
            if body.len() >= long.unwrap_or(0) {
                return Some(text.into_owned());
            }
        }
        match stream.read(&mut part).await {
            Ok(n) if n > 0 => request.extend_from_slice(&part[..n]),
            _ => return None,
        }
    }
}

/// A provider that agrees to everything, and how often it was asked.
async fn provider() -> (String, Arc<AtomicUsize>) {
    let port = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", port.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = port.accept().await {
            let count = Arc::clone(&count);
            tokio::spawn(async move {
                if whole_request(&mut stream).await.is_none() {
                    return;
                }
                count.fetch_add(1, Ordering::SeqCst);
                let body = r#"{"status":"success"}"#;
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            });
        }
    });
    (base, asked)
}

fn config(dir: &Path) -> Value {
    let raw = std::fs::read_to_string(dir.join("config.json")).unwrap();
    serde_json::from_str(&raw).unwrap()
}

/// Another process saves this. It keeps the settings locked meanwhile, like the app does.
fn saved_elsewhere(dir: &Path, key: &str, value: Value) {
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("config.json.lock"))
        .unwrap();
    lock.lock().unwrap();
    let mut now = config(dir);
    now[key] = value;
    let new = dir.join("config.json.elsewhere");
    std::fs::write(&new, now.to_string()).unwrap();
    std::fs::rename(new, dir.join("config.json")).unwrap();
    lock.unlock().unwrap();
}

/// The app reads the settings, another process saves, and then the app writes what it read.
#[test]
fn what_another_process_saves_stays_while_the_app_saves() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    std::fs::write(at.join("config.json"), "{}").unwrap();
    std::thread::scope(|scope| {
        let wait = |file: &std::fs::File| file.lock().map(|()| true).map_err(|e| e.to_string());
        let saved = update_config(at, &wait, |app, _| {
            app.collect_interval_minutes = 17;
            let (done, other) = std::sync::mpsc::channel();
            scope.spawn(move || {
                saved_elsewhere(at, "upstreamHistoryPushedTo", json!(SERVER));
                let _ = done.send(());
            });
            // Without the lock it is done now, and the app writes over it.
            let _ = other.recv_timeout(Duration::from_millis(300));
            true
        });
        assert_eq!(saved, Ok(Some(true)));
    });
    let now = config(at);
    assert_eq!(now["collectIntervalMinutes"], 17);
    assert_eq!(now["upstreamHistoryPushedTo"], SERVER);
}

/// The switch of the settings counts at once, also one that another process saved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_devices_report_to_the_started_app_while_it_is_a_hub() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), |_| {});
    app.in_order().await;
    assert_eq!(app.beat("attic").await.0, 403, "it is no hub yet");
    app.save("fleetServerEnabled", "true").await;
    app.events.0.lock().unwrap().clear();
    let (status, said) = app.beat("attic").await;
    assert_eq!(status, 200, "{said}");
    assert!(app.events.changed(), "the window did not hear of it");

    let fleet = app.desktop.fleet.get_fleet_state().unwrap();
    assert!(fleet.api_listening && fleet.api_key_saved);
    let names = |f: &cashpilot_desktop_fleet::FleetState| -> Vec<String> {
        let others = f.devices.iter().filter(|d| d.kind != "desktop");
        others.map(|d| d.name.clone()).collect()
    };
    assert_eq!(names(&fleet), ["attic"]);
    let shown = app.shown().await;
    assert_eq!(shown.worker_targets[0]["name"], "attic");
    assert_eq!(shown.worker_targets[0]["services"], json!(["other"]));
    assert_eq!((shown.fleet, shown.pairing), (None, None));
    assert_eq!(shown.stalls_server, "");

    let garage = BTreeMap::from([("name".to_owned(), "garage".to_owned())]);
    let added = app.desktop.fleet.add_fleet_device(&garage).unwrap();
    assert_eq!(names(&added).len(), 2);
    let garage = added.devices.iter().find(|d| d.name == "garage").unwrap();
    let left = app.desktop.fleet.remove_fleet_device(garage.id).unwrap();
    assert_eq!(names(&left), ["attic"]);

    saved_elsewhere(dir.path(), "fleetServerEnabled", json!(false));
    let late = std::time::Instant::now() + Duration::from_secs(20);
    // Only a few heartbeats a minute are allowed from one address.
    while app.beat("attic").await.0 != 403 {
        assert!(std::time::Instant::now() < late, "it is still a hub");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(app.shown().await.worker_targets.is_empty());
    app.close().await;
}

/// A join of a hub while another process takes the settings right after the write of the join and
/// keeps them. `broken`: that process also leaves a file that nobody can read. The join turned
/// the hub off, and what is still in memory does not turn it on again.
///
/// The app reads the settings again only on a thread for blocking work. All of them are taken before
/// the join, and they are free again when the other process has the settings. So the app always comes
/// after it, however busy the computer is.
fn a_join_that_is_not_in_memory(broken: bool) {
    const THREADS: usize = 4;
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    let runtime = runtime.worker_threads(4).max_blocking_threads(THREADS);
    let runtime = runtime.enable_all().build().unwrap();
    runtime.block_on(async {
        let docker = FakeDocker::new("ENGINE-1");
        let dir = tempfile::tempdir().unwrap();
        let app = open(&docker, dir.path(), |parts| {
            parts.fleet.upstream = server(json!({}));
        });
        app.in_order().await;
        app.save("fleetServerEnabled", "true").await;
        assert_eq!(app.beat("attic").await.0, 200);

        let at = dir.path().to_owned();
        let mut lock = std::fs::File::options();
        let lock = lock.read(true).write(true);
        let lock = lock.open(at.join("config.json.lock")).unwrap();
        let all_taken = Arc::new(std::sync::Barrier::new(THREADS));
        // Dropped when the other process has the settings, and also when it fails.
        let (keeps, free) = std::sync::mpsc::channel::<()>();
        let free = Arc::new(Mutex::new(free));
        for _ in 1..THREADS {
            let (all_taken, free) = (Arc::clone(&all_taken), Arc::clone(&free));
            tokio::task::spawn_blocking(move || {
                all_taken.wait();
                let _ = free.lock().unwrap().recv();
            });
        }
        let (begins, begun) = tokio::sync::oneshot::channel();
        let other = tokio::task::spawn_blocking(move || {
            let _keeps = keeps;
            all_taken.wait();
            begins.send(()).unwrap();
            let late = std::time::Instant::now() + Duration::from_secs(120);
            while config(&at)["upstreamUrl"].as_str().unwrap_or("").is_empty() {
                assert!(std::time::Instant::now() < late, "the join saved nothing");
                std::thread::sleep(Duration::from_millis(1));
            }
            lock.lock().unwrap();
            if broken {
                std::fs::write(at.join("config.json"), "{").unwrap();
            }
            lock
        });
        begun.await.unwrap();
        app.join().await;
        let kept = other.await.unwrap();
        let in_memory = || app.live_config().unwrap().fleet_server_enabled;
        assert!(
            in_memory(),
            "the app read the settings before the other process had them"
        );
        assert_eq!(app.beat("attic").await.0, 403, "a member is a hub");
        // A round of the app gives up on the settings after 15 seconds.
        tokio::time::sleep(Duration::from_secs(17)).await;
        assert!(in_memory());
        assert_eq!(app.beat("attic").await.0, 403, "a member is a hub again");
        drop(kept);
        app.close().await;
    });
}

#[test]
fn a_join_turns_the_hub_off_while_the_settings_are_kept() {
    a_join_that_is_not_in_memory(false);
}

#[test]
fn a_join_turns_the_hub_off_also_when_the_settings_cannot_be_read() {
    a_join_that_is_not_in_memory(true);
}

/// The port is taken. The user reads that, and everything else goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_port_that_is_taken_does_not_stop_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let server = server(json!({}));
    let app = open(&docker, dir.path(), |parts| {
        parts.fleet.listen = |_, _| Err(std::io::ErrorKind::AddrInUse.into());
        parts.fleet.upstream = Arc::clone(&server) as _;
    });
    let errors = app.events.errors();
    let told = |e: &&String| e.starts_with("listen tcp 127.0.0.1:");
    assert_eq!(errors.iter().filter(told).count(), 1, "{errors:?}");
    assert_eq!(app.engines().upstream.fleet_listen_addr(), None);
    let fleet = app.desktop.fleet.get_fleet_state().unwrap();
    assert!(!fleet.api_listening);
    app.in_order().await;
    app.join().await;
    until("a heartbeat", || sent(&server).len() > 1).await;
    app.close().await;
}

/// The numbers of the user are only for a program here that has the key, and there is none about
/// the health of a service, because nothing measures that yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_metrics_have_the_earnings_and_no_health() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), |_| {});
    let now = chrono::Utc::now();
    for (days, balance) in [(10, 1.0), (1, 5.0), (0, 7.25)] {
        let at = (now - chrono::TimeDelta::days(days)).to_rfc3339();
        let row = |tx: &rusqlite::Transaction<'_>| {
            tx.execute(
                "INSERT INTO earnings(platform, balance, currency, created_at)
                 VALUES ('earner', ?1, 'USD', ?2)",
                rusqlite::params![balance, at],
            )
        };
        app.with_store_mut(|s| s.write(|tx| Ok(row(tx)?)))
            .unwrap()
            .unwrap();
    }
    let key = app.fleet_key().unwrap();
    assert_eq!(
        ask(&app.hub(), "GET /metrics", key.expose(), "").await.0,
        404
    );
    app.close().await;

    saved_elsewhere(dir.path(), "metricsEnabled", json!(true));
    saved_elsewhere(dir.path(), "collectIntervalMinutes", json!(17));
    let app = open(&docker, dir.path(), |_| {});
    // The keychain of this test is a new one.
    let key = app.fleet_key().unwrap();
    let wrong = ask(&app.hub(), "GET /metrics", "wrong", "").await;
    assert_eq!(wrong.0, 401);
    let (status, text) = ask(&app.hub(), "GET /metrics", key.expose(), "").await;
    assert_eq!(status, 200, "{text}");
    let latest = app.desktop.earnings.latest_earnings().unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let sum = &app.desktop.earnings;
    let sum = sum.compute_earnings_summary_at(&latest, now);
    assert!(sum.today > 0.0 && sum.total > sum.today, "{sum:?}");
    for line in [
        "cashpilot_collect_interval_minutes 17".to_owned(),
        "cashpilot_service_balance{platform=\"earner\",currency=\"USD\"} 7.25".to_owned(),
        format!("cashpilot_earnings_usd_total {}", sum.total),
        format!("cashpilot_earnings_usd_today {}", sum.today),
        format!("cashpilot_earnings_usd_month {}", sum.month),
    ] {
        assert!(text.lines().any(|l| l == line), "no {line} in {text}");
    }
    // As in Go, the names of the series are always there. Only a value would say something.
    for of_health in [
        "cashpilot_service_health_score{",
        "cashpilot_service_uptime_percent{",
    ] {
        assert!(!text.contains(of_health), "{text}");
    }
    app.close().await;
}

/// A server that watches the copies here gives the alert itself, so this app has none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_leaves_the_alert_for_a_silent_copy_to_its_server() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let server = server(json!({ "fleet_exits": [] }));
    let app = open(&docker, dir.path(), |parts| {
        parts.fleet.upstream = Arc::clone(&server) as _;
        parts.usage_every = Duration::from_millis(50);
    });
    app.in_order().await;
    a_silent_copy(&docker, dir.path());
    app.bell_with(SILENT).await;

    // Logins as a file, which only a build with the start program can do.
    saved_elsewhere(dir.path(), "earnerSecrets", json!("file"));
    app.join().await;
    let built = app.engines().runtime.start_programs().any();
    let expected = if built { "file" } else { "unavailable" };
    let last = || sent(&server).pop().unwrap().system_info.earner_secrets;
    until("the report", || last() == Some(json!(expected))).await;
    app.bell_without(SILENT).await;
    let mut shown = app.shown().await;
    app.desktop.fill_stalls(&mut shown).unwrap();
    assert_eq!(
        (shown.stalls.len(), shown.stalls_server.as_str()),
        (0, SERVER)
    );
    app.close().await;
}

/// What a heartbeat says about this computer, and what the window shows of the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_member_says_what_runs_here_and_shows_what_the_server_said() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    docker.add("cashpilot-earner", "earner", "running", json!({}));
    let gated = json!({
        "HostConfig": {"NetworkMode": "cashpilot-isolated", "RestartPolicy": {"Name": "no"}},
        "Networks": {"bridge": null, "cashpilot-isolated": {"NetworkID": "net-gone"}},
    });
    docker.add("cashpilot-gated", "gated", "exited", gated);
    let server = server(json!({
        "features": ["desktop_commands"], "fleet_exits": ["8.8.8.8", OWN],
        "earnings": {"window_days": 30, "currency": "USD", "total_usd": 4.5, "platforms": []},
    }));
    let app = open(&docker, dir.path(), |parts| {
        parts.fleet.upstream = Arc::clone(&server) as _;
        parts.lookup = || Box::pin(async { OWN.to_owned() });
    });
    app.in_order().await;
    let known = || app.engines().lan_fence.known_egress_ip().is_some();
    until("the own address", known).await;
    app.save("fleetServerEnabled", "true").await;
    let joined = app.join().await;
    // Nothing here takes a command yet, whatever is saved.
    assert!(!joined.server_commands_on);
    assert_ne!(config(dir.path())["serverCommandsOff"], true);
    assert!(joined.hub_was_on);
    assert_eq!(app.beat("attic").await.0, 403, "it is a hub and a member");

    until("a heartbeat", || sent(&server).len() > 1).await;
    let all = sent(&server);
    let (join, beat) = (&all[0], &all[1]);
    assert_eq!(join.client_id, beat.client_id);
    assert_eq!(beat.url, "", "it names an address for commands");
    let info = &beat.system_info;
    assert_eq!(info.version, "4.0.0-test");
    assert_eq!(join.system_info.version, info.version);
    assert_eq!(info.egress_ip, OWN);
    assert!(info.gpu_grants.is_some());
    assert_eq!(info.proxied, None, "nothing reads those");
    assert_eq!(info.containers_listed, Some(true), "Docker was not asked");
    let secrets = info.earner_secrets.as_ref().unwrap();
    assert_eq!(secrets, "env");
    let here = |slug: &str| {
        let all = beat.containers.iter();
        all.filter(|c| c.slug == slug).count()
    };
    assert_eq!((here("earner"), here("gated")), (1, 1), "{beat:?}");

    until("the answer", || {
        let on = app.desktop.fleet.get_fleet_state();
        on.is_ok() && docker.envs("cashpilot-fence").len() > 1
    })
    .await;
    let shown = app.shown().await;
    assert_eq!(shown.fleet.unwrap()["totalUsd"], 4.5);
    let pairing = shown.pairing.unwrap();
    assert_eq!(pairing["serverUrl"], SERVER);
    assert_ne!(pairing["lastHeartbeat"], "");
    assert_eq!(shown.stalls_server, SERVER);
    assert!(shown.worker_targets.is_empty());
    let mode = app.desktop.fleet.get_mode_state().await.unwrap();
    assert_eq!((mode.mode.as_str(), mode.hub_on), ("follower", false));
    app.close().await;
    let after = sent(&server).len();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(sent(&server).len(), after);
}

/// The public addresses of the user's other computers: the ones that report here, and the ones
/// that the server knows. The filter of the fence follows each change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_fence_blocks_the_addresses_that_the_server_names() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let gated = json!({
        "HostConfig": {"NetworkMode": "cashpilot-isolated", "RestartPolicy": {"Name": "no"}},
        "Networks": {"bridge": null, "cashpilot-isolated": {"NetworkID": "net-gone"}},
    });
    docker.add("cashpilot-gated", "gated", "exited", gated);
    let server = server(json!({"fleet_exits": null}));
    let app = open(&docker, dir.path(), |parts| {
        parts.fleet.upstream = Arc::clone(&server) as _;
        parts.lookup = || Box::pin(async { OWN.to_owned() });
    });
    app.in_order().await;
    let last = || docker.envs("cashpilot-fence").pop().unwrap_or_default();
    let says = |exits: &str, complete: &str| {
        let env = last();
        env.contains(&format!("FENCE_EXITS={exits}"))
            && env.contains(&format!("FENCE_EXITS_COMPLETE={complete}"))
    };
    until("the filter", || says("", "1")).await;
    app.save("fleetServerEnabled", "true").await;
    assert_eq!(app.beat("attic").await.0, 200);
    app.join().await;
    // The server could not read its list, so nobody knows whether there are others.
    let cancel = CancellationToken::new();
    let fence = &app.engines().lan_fence;
    fence.reconcile(cancel.clone()).await.unwrap();
    assert!(says("8.8.4.4", "0"), "{:?}", last());

    // Nobody asks for a check here: the answer does.
    answers(&server, &json!({"fleet_exits": ["8.8.8.8", OWN]}));
    app.save("miners", "").await;
    until("the new filter", || says("8.8.4.4,8.8.8.8", "1")).await;
    app.desktop.fleet.switch_to_lead().await.unwrap();
    fence.reconcile(cancel).await.unwrap();
    assert!(says("8.8.4.4", "1"), "{:?}", last());
    app.close().await;
}

/// A leave: the balances are read here again, at once, and the note about the history that was
/// sent to the server survives. Only a join clears it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_a_leave_the_balances_are_read_here_again() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let first = open(&docker, dir.path(), |_| {});
    let address = format!("4{}", "A".repeat(94));
    let login = BTreeMap::from([("SUPPORTXMR_ADDRESS".to_owned(), address)]);
    first.save_credentials("supportxmr", &login).unwrap();
    first.close().await;
    let pushed = "upstreamHistoryPushedTo";
    saved_elsewhere(dir.path(), pushed, json!(SERVER));

    let (base, asked) = provider().await;
    let server = server(json!({}));
    let app = open(&docker, dir.path(), |parts| {
        parts.fleet.upstream = Arc::clone(&server) as _;
        parts.providers = asked_at(&base);
    });
    until("the first balance", || asked.load(Ordering::SeqCst) > 0).await;
    app.join().await;
    app.save("collectIntervalMinutes", "17").await;
    // This server is too old to take the history, so there is no new note.
    let noted = config(dir.path())[pushed].clone();
    assert_eq!(noted.as_str().unwrap_or_default(), "");
    saved_elsewhere(dir.path(), pushed, json!(SERVER));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = asked.load(Ordering::SeqCst);
    let left = app.desktop.fleet.switch_to_lead().await.unwrap();
    assert_eq!(left.server_url, SERVER);
    assert_eq!(left.firewall_error, "");
    until("a new balance", || asked.load(Ordering::SeqCst) > before).await;
    let now = config(dir.path());
    assert_eq!(
        (&now[pushed], &now["mode"]),
        (&json!(SERVER), &json!("lead"))
    );
    let shown = app.shown().await;
    assert_eq!((shown.fleet, shown.pairing), (None, None));
    let sent_before = sent(&server).len();
    app.save("collectIntervalMinutes", "18").await;
    assert_eq!(sent(&server).len(), sent_before, "it still reports");
    app.close().await;
}

/// A server that takes the history, or answers with an error status. It keeps the key, the rows
/// and the status of each request.
#[derive(Default)]
struct Hub {
    beats: FakeUpstreamTransport,
    status: AtomicUsize,
    history: Mutex<Vec<(String, Value, u16)>>,
}

impl UpstreamTransport for Hub {
    fn send_heartbeat<'a>(
        &'a self,
        server: &'a str,
        token: &'a str,
        payload: &'a HeartbeatPayload,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HeartbeatResponse, TransportError>> {
        self.beats.send_heartbeat(server, token, payload, cancel)
    }

    fn send_history<'a>(
        &'a self,
        server: &'a str,
        token: &'a str,
        payload: &'a Value,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Value, TransportError>> {
        assert_eq!(server, SERVER);
        let code = self.status.load(Ordering::SeqCst) as u16;
        let got = (token.to_owned(), payload.clone(), code);
        self.history.lock().unwrap().push(got);
        let taken = payload["readings"].as_array().unwrap().len();
        Box::pin(async move {
            match code {
                0 => Ok(json!({"status": "ok", "imported": taken})),
                _ => Err(TransportError::Status {
                    code,
                    body: token.to_owned(),
                    is_json: false,
                }),
            }
        })
    }
}

/// The started app after a join: a request that the server refuses leaves the join as it is, and
/// the next heartbeat hands over the rows from before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_joined_app_hands_over_what_it_recorded_before() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let hub = Arc::new(Hub::default());
    hub.status.store(401, Ordering::SeqCst);
    let own = ["made", "own", "here"].join("-");
    answers(&hub.beats, &json!({ "worker_key": own }));
    let app = open(&docker, dir.path(), |parts| {
        parts.fleet.upstream = Arc::clone(&hub) as _;
    });
    app.in_order().await;
    let row = "INSERT INTO earnings (platform, balance, currency, created_at) \
               VALUES ('honeygain', 4.0, 'USD', datetime('now', '-2 days'))";
    db(dir.path()).execute(row, []).unwrap();
    app.join().await;
    assert!(hub.history.lock().unwrap().is_empty(), "not confirmed yet");
    // From now on the server knows the key.
    answers(&hub.beats, &json!({"worker_key": ""}));
    let asked = || hub.history.lock().unwrap().len();
    app.save("collectIntervalMinutes", "17").await;
    // The heartbeat of the join can have brought one already, so there can be more.
    until("a refused request", || asked() > 0).await;
    let noted = || {
        let noted = config(dir.path())["upstreamHistoryPushedTo"].clone();
        noted.as_str().unwrap_or_default().to_owned()
    };
    assert_eq!(noted(), "", "a refused request leaves no note");
    hub.status.store(0, Ordering::SeqCst);
    app.save("collectIntervalMinutes", "18").await;
    until("the note", || noted() == SERVER).await;
    let with_the_note = asked();
    let pairing = app.shown().await.pairing.unwrap();
    assert_eq!(pairing["errorCode"], "", "{pairing}");
    assert_ne!(pairing["suspended"], true, "{pairing}");
    let beats = hub.beats.sent_payloads().len();
    app.save("collectIntervalMinutes", "19").await;
    until("another heartbeat", || {
        hub.beats.sent_payloads().len() > beats
    })
    .await;
    app.close().await;

    let sent = hub.history.lock().unwrap().clone();
    assert_eq!(sent.len(), with_the_note, "it went out again");
    let codes: Vec<u16> = sent.iter().map(|r| r.2).collect();
    let refused = codes.iter().take_while(|c| **c == 401).count();
    let taken = &codes[refused..];
    assert!(refused > 0, "{codes:?}");
    // The save above can end the link after the server took the rows and before the note is there.
    // Then the next link sends them again, and the server replaces what it has.
    assert!(
        !taken.is_empty() && taken.iter().all(|c| *c == 0),
        "the note came without a request that the server took: {codes:?}"
    );
    let beats = hub.beats.sent_payloads();
    let id = &beats.last().unwrap().1.client_id;
    for (key, what, _) in &sent {
        assert!(*key == own, "not with the own key");
        assert_eq!(what["client_id"], **id);
        assert_eq!(what["readings"][0]["slug"], "honeygain");
        assert_eq!(what["readings"][0]["balance"], 4.0);
    }
    let kept = "SELECT count(*) FROM earnings WHERE platform = 'honeygain'";
    let kept: i64 = db(dir.path()).query_row(kept, [], |r| r.get(0)).unwrap();
    assert_eq!(kept, 1);
    assert!(!app.events.said().contains(&own));
}

/// A provider that refuses everything and says the whole request back.
async fn a_provider_that_repeats() -> (String, Arc<Mutex<String>>) {
    let port = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("127.0.0.1:{}", port.local_addr().unwrap().port());
    let asked = Arc::new(Mutex::new(String::new()));
    let all = Arc::clone(&asked);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = port.accept().await {
            let all = Arc::clone(&all);
            tokio::spawn(async move {
                let Some(request) = whole_request(&mut stream).await else {
                    return;
                };
                all.lock().unwrap().push_str(&request);
                let body = json!({"error": request, "message": request, "detail": request});
                let body = body.to_string();
                let answer = format!(
                    "HTTP/1.1 418 No\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            });
        }
    });
    (base, asked)
}

/// The login of `address`, as a request to it carries it. For a started app, which has set up TLS.
fn coded(address: &str) -> String {
    let request = reqwest::Client::new().get(address).build().unwrap();
    let login = request.headers()["authorization"].to_str().unwrap();
    login.strip_prefix("Basic ").unwrap().to_owned()
}

/// The started app as a hub, with a worker, while two providers refuse a login. No event, no log
/// line and nothing in the state of the app holds a key or a login.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_secret_is_in_an_event_a_log_line_or_the_state() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let (provider, asked) = a_provider_that_repeats().await;
    let app = open(&docker, dir.path(), |parts| {
        parts.catalog = Arc::new(DesktopCatalogProvider::new(shipped().catalog()));
        parts.providers = asked_at(&format!("http://{provider}"));
    });
    let told = Arc::new(RecordingEarningsEvents::default());
    app.desktop.earnings.set_events(Arc::clone(&told) as _);
    app.in_order().await;
    app.save("fleetServerEnabled", "true").await;

    // The key of the user lets the worker in. Then it has one of its own.
    let (status, said) = app.beat("attic").await;
    assert_eq!(status, 200);
    let issued = said["worker_key"].as_str().unwrap().to_owned();
    assert_eq!(app.beat_with("attic", WORKER, &issued).await.0, 200);
    let made = |what: &str| ["made", what, "here"].join("-");
    let (typed, in_address) = (made("typed"), made("address"));
    let shared = app.fleet_key().unwrap().expose().to_owned();
    // This one says an address with a login in it.
    let with_login = |at: &str| format!("http://me:{in_address}@{at}");
    let shed = with_login("192.168.1.81:8081");
    assert_eq!(app.beat_with("shed", &shed, &shared).await.0, 200);

    let save = |slug: &str, login: &[(&str, &str)]| {
        let login = login.iter();
        let login = login.map(|(k, v)| ((*k).to_owned(), (*v).to_owned()));
        app.save_credentials(slug, &login.collect()).unwrap();
    };
    let login = [
        ("HONEYGAIN_EMAIL", "me@example.test"),
        ("HONEYGAIN_PASSWORD", typed.as_str()),
    ];
    save("honeygain", &login);
    // With two nodes, an error names the address of the node.
    let nodes = [with_login(&provider), with_login("127.0.0.1:9")].join(",");
    save("storj", &[("STORJ_API_URL", nodes.as_str())]);
    // A new interval begins with a collection.
    app.save("collectIntervalMinutes", "17").await;
    let refused = |slug: &str| {
        let row = "SELECT COUNT(*) FROM earnings WHERE platform = ?1 AND error <> ''";
        let rows: i64 = db(dir.path()).query_row(row, [slug], |r| r.get(0)).unwrap();
        rows > 0
    };
    until("two refusals", || refused("honeygain") && refused("storj")).await;
    // The answer to one question goes out as an event too.
    let mut read = String::new();
    for slug in ["honeygain", "storj"] {
        read += &format!("{:?}", app.desktop.earnings.collect_service(slug).await);
    }
    assert!(asked.lock().unwrap().contains(&typed), "no login was sent");
    let coded = coded(&shed);

    let mut state = app.desktop.earnings.get_app_state().await.unwrap();
    app.desktop.fleet.fill(&mut state).unwrap();
    let page = app.desktop.fleet.get_fleet_state().unwrap();
    app.close().await;
    let places = [
        (
            "the Fleet page",
            serde_json::to_string(&page).unwrap(),
            "192.168.1.81:8081",
        ),
        // Each with something that is there, so that an empty place does not pass.
        (
            "the Fleet page",
            serde_json::to_string(&page).unwrap(),
            "192.168.1.81:8081",
        ),
        ("the state", serde_json::to_string(&state).unwrap(), "attic"),
        (
            "the state",
            serde_json::to_string(&state).unwrap(),
            "Storj node 1 at http",
        ),
        ("an event of the app", app.events.said(), "Changed"),
        (
            "an event about money",
            format!("{:?}", told.events()),
            "honeygain",
        ),
        ("an answer", read, "Storj node 1 at http"),
        ("the log", log_of(dir.path()), "startup: ready"),
    ];
    // The start of a key is enough to find all of it.
    let secrets = [
        ("the key of the fleet", shared[..12].to_owned()),
        ("the key of the worker", issued[..12].to_owned()),
        ("a login", typed),
        ("a login in an address", in_address),
        ("a login in an address, coded", coded),
    ];
    holds_none(&places, &secrets);
}

/// Every place has the text that must be there, and none of the secrets.
fn holds_none(places: &[(&str, String, &str)], secrets: &[(&str, String)]) {
    for (place, text, there) in places {
        assert!(text.contains(there), "{place} has no {there:?}");
        for (what, secret) in secrets {
            assert!(secret.len() > 9);
            // The text itself stays out of the message.
            assert!(!text.contains(secret), "{place} holds {what}");
        }
    }
}

fn log_of(dir: &Path) -> String {
    let files = std::fs::read_dir(cashpilot_desktop_app::logs_dir(dir)).unwrap();
    let read = |file: std::io::Result<std::fs::DirEntry>| {
        std::fs::read_to_string(file.unwrap().path()).unwrap()
    };
    files.map(read).collect()
}

/// The same search over what a hub says to its workers and to a program that reads its metrics,
/// and over what a member shows of its server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_secret_is_in_a_command_the_metrics_or_a_join() {
    let made = |what: &str| ["made", what, "here"].join("-");
    let (word, in_address, member) = (made("typed"), made("address"), made("member"));
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let app = open(&docker, dir.path(), |_| {});
    app.save("fleetServerEnabled", "true").await;
    app.close().await;

    saved_elsewhere(dir.path(), "metricsEnabled", json!(true));
    let server = server(json!({ "worker_key": member }));
    let app = open(&docker, dir.path(), |parts| {
        parts.fleet.upstream = Arc::clone(&server) as _;
        parts.fleet.workers = Arc::new(Worker::default());
    });
    app.in_order().await;
    let fleet = &app.desktop.fleet;
    let shared = app.fleet_key().unwrap().expose().to_owned();
    let (_, said) = app.beat("attic").await;
    let issued = said["worker_key"].as_str().unwrap().to_owned();
    assert_eq!(app.beat_with("attic", WORKER, &issued).await.0, 200);
    let id = said["worker_id"].as_i64().unwrap();
    let req = WorkerDeployRequest {
        worker_id: id,
        confirmed: true,
        worker_identity: attic(),
        ..WorkerDeployRequest::default()
    };
    let deployed = fleet.deploy_to_worker("earner", &req).await;
    let done = fleet.command_worker_copy(id, "other", "stop", 1, &[]).await;
    let (status, metrics) = ask(&app.hub(), "GET /metrics", &shared, "").await;
    assert_eq!(status, 200);
    let now = chrono::Utc::now().timestamp();
    fleet.retry_links(now, CancellationToken::new()).await;

    let with_login = format!("http://me:{in_address}@192.168.1.10:8080");
    let coded = coded(&with_login);
    let refused = JoinRequest::new(&with_login, &word);
    let refused = fleet.join_cashpilot(&refused).await.unwrap();
    assert!(!refused.ok);
    let joined = JoinRequest::new(SERVER, &word);
    let joined = fleet.join_cashpilot(&joined).await.unwrap();
    assert!(joined.ok, "the join failed: {}", joined.code);
    until("a heartbeat", || sent(&server).len() > 1).await;
    let state = app.get_app_state().await.unwrap();
    until("the answer", || {
        let mut state = state.clone();
        fleet.fill(&mut state).unwrap();
        state
            .pairing
            .as_ref()
            .is_some_and(|p| p["lastHeartbeat"] != "")
    })
    .await;
    let shown = app.shown().await;
    let mode = fleet.get_mode_state().await.unwrap();
    let left = fleet.switch_to_lead().await.unwrap();
    app.close().await;

    let places = [
        (
            "the answer of a deploy",
            format!("{deployed:?}"),
            "the test ends here",
        ),
        ("the answer of a command", format!("{done:?}"), "Ok"),
        ("the metrics", metrics, "cashpilot_collect_interval_minutes"),
        ("a refused join", format!("{refused:?}"), "input"),
        ("a join", format!("{joined:?}"), SERVER),
        ("the state", serde_json::to_string(&shown).unwrap(), SERVER),
        ("the mode", format!("{mode:?}"), "follower"),
        ("a leave", format!("{left:?}"), SERVER),
        ("an event of the app", app.events.said(), "Changed"),
        ("the log", log_of(dir.path()), "startup: ready"),
    ];
    let secrets = [
        ("the key of the fleet", shared[..12].to_owned()),
        ("the key of the worker", issued[..12].to_owned()),
        ("the key of the server", word),
        ("the key of this computer", member),
        ("a login in an address", in_address),
        ("a login in an address, coded", coded),
    ];
    holds_none(&places, &secrets);
}

/// The device that a deploy could not add yet is added later, and the window is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_the_provider_did_not_know_is_added_later() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let (base, _) = provider().await;
    let app = open(&docker, dir.path(), |parts| {
        parts.catalog = Arc::new(DesktopCatalogProvider::new(shipped().catalog()));
        parts.fleet.links = fleet_at(&base).links;
    });
    let device = "a".repeat(64);
    let login = [("API_KEY", "word"), ("UUID", device.as_str())];
    let login = login.map(|(k, v)| (k.to_owned(), v.to_owned()));
    app.save_credentials("proxyrack", &login.into()).unwrap();
    // Due only later, so that the loop of the app does not take it before the look below.
    let due = chrono::Utc::now().timestamp() + 1000;
    let waits = |tx: &rusqlite::Transaction<'_>| {
        tx.execute_batch(&format!(
            "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
             VALUES ('proxyrack', 'c', 'cashpilot-proxyrack', 'i', 'running', 'docker', '', '');
             INSERT INTO pending_device_links(slug, device_id, first_at, next_at)
             VALUES ('proxyrack', '{device}', {due}, {due});"
        ))
    };
    app.with_store_mut(|s| s.write(|tx| Ok(waits(tx)?)))
        .unwrap()
        .unwrap();
    assert!(app.shown().await.added_devices.is_empty());
    app.events.0.lock().unwrap().clear();
    let fleet = &app.desktop.fleet;
    fleet.retry_links(due, CancellationToken::new()).await;
    let left = "SELECT COUNT(*) FROM pending_device_links";
    let left: i64 = db(dir.path()).query_row(left, [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
    assert_eq!(app.shown().await.added_devices["proxyrack"], device);
    assert!(app.events.changed());
    app.close().await;
}

/// Notes which miners it was asked for.
#[derive(Default)]
struct Miners(Mutex<Vec<String>>);

impl MinerProbe for Miners {
    fn read_all<'a>(
        &'a self,
        all: &'a [MinerTarget],
        _: CancellationToken,
    ) -> BoxFuture<'a, MinerSnapshot> {
        let mut asked = self.0.lock().unwrap();
        asked.extend(all.iter().map(|m| m.host.clone()));
        Box::pin(async { MinerSnapshot::default() })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_miners_of_the_settings_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    open(&docker, dir.path(), |_| {}).close().await;
    saved_elsewhere(dir.path(), "miners", json!("axeos://192.168.1.60"));
    let miners = Arc::new(Miners::default());
    let app = open(&docker, dir.path(), |parts| {
        parts.fleet.miners = Arc::clone(&miners) as _;
    });
    until("the miner", || {
        miners.0.lock().unwrap().iter().any(|m| m == "192.168.1.60")
    })
    .await;
    assert!(
        app.desktop
            .fleet
            .get_fleet_state()
            .unwrap()
            .miners
            .is_some()
    );
    app.close().await;
}

/// Notes what a worker was asked, and with which key.
/// Copy 1 takes the others with it. One that the worker reported after the question was asked is
/// not taken away unasked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_takes_only_the_copies_of_its_question() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let worker = Arc::new(Worker::default());
    let app = open(&docker, dir.path(), |parts| {
        parts.fleet.workers = Arc::clone(&worker) as _;
    });
    app.save("fleetServerEnabled", "true").await;
    let (_, said) = app.beat("attic").await;
    let id = said["worker_id"].as_i64().unwrap();
    let issued = said["worker_key"].as_str().unwrap();
    let copy = |n: i32, by: &str| json!({"slug": "other", "status": "running", "instance": n, "deployed_by": by});
    let body = json!({
        "name": "attic", "url": WORKER, "client_id": "id-attic",
        "containers": [copy(1, "cashpilot"), copy(2, "cashpilot"), copy(3, "external")],
        "system_info": {"arch": "x86_64", "os": "linux", "egress_ip": "8.8.4.4"},
    });
    let path = "POST /api/workers/heartbeat";
    assert_eq!(
        ask(&app.hub(), path, issued, &body.to_string()).await.0,
        200
    );
    let fleet = &app.desktop.fleet;
    let changed = say("go.services.removalChanged", &[]);
    for named in [&[1][..], &[]] {
        let done = fleet
            .command_worker_copy(id, "other", "remove", 1, named)
            .await;
        assert_eq!(done.unwrap_err(), changed);
    }
    assert!(worker.0.lock().unwrap().is_empty(), "the worker was asked");
    // One of them can be gone meanwhile, and the third is not one that the app made.
    let done = fleet.command_worker_copy(id, "other", "remove", 1, &[1, 2, 4]);
    done.await.unwrap();
    let asked = worker.0.lock().unwrap().clone();
    assert_eq!(asked, [format!("{WORKER} {issued} remove other 1")]);
    app.close().await;
}

#[derive(Default)]
struct Worker(Mutex<Vec<String>>);

impl WorkerCommandTransport for Worker {
    fn deploy_state<'a>(
        &'a self,
        at: &'a str,
        key: &'a str,
        slug: &'a str,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployState, WorkerClientError>> {
        self.0
            .lock()
            .unwrap()
            .push(format!("{at} {key} state {slug}"));
        Box::pin(async { Err(WorkerClientError::failed("the test ends here")) })
    }

    fn legacy_deploy_target_exists<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<bool, WorkerClientError>> {
        unreachable!()
    }

    fn deploy<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
        _: &'a cashpilot_desktop_fleet::RemoteDeploySpec,
        _: bool,
        _: Duration,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployAnswer, WorkerClientError>> {
        unreachable!()
    }

    fn command<'a>(
        &'a self,
        at: &'a str,
        key: &'a str,
        slug: &'a str,
        command: &'a str,
        instance: i32,
        _: Duration,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<(), WorkerClientError>> {
        let line = format!("{at} {key} {command} {slug} {instance}");
        self.0.lock().unwrap().push(line);
        Box::pin(async { Ok(()) })
    }
}

/// A deploy and a command go to the worker that reports here, and a service of the user only
/// runs on this computer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_and_a_command_reach_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let worker = Arc::new(Worker::default());
    let app = open(&docker, dir.path(), |parts| {
        parts.fleet.workers = Arc::clone(&worker) as _;
    });
    let mine = serde_json::from_value(json!({"name": "Mine", "image": "example/mine:1"}));
    let services = &app.desktop.services;
    let mine = services.save_custom_service("", &mine.unwrap()).unwrap();
    let fleet = &app.desktop.fleet;
    let no_hub = fleet.command_worker_copy(1, "other", "stop", 1, &[]).await;
    no_hub.unwrap_err();
    app.save("fleetServerEnabled", "true").await;
    let (_, said) = app.beat("attic").await;
    let id = said["worker_id"].as_i64().unwrap();
    let req = WorkerDeployRequest {
        worker_id: id,
        confirmed: true,
        worker_identity: attic(),
        ..WorkerDeployRequest::default()
    };
    let unknown = fleet.deploy_to_worker("nothing", &req).await.unwrap_err();
    assert_eq!(
        unknown,
        say("go.app.unknownService", &[("slug", "nothing")])
    );

    // It only has the key of the user so far, and that one is for joining.
    let joining = say("go.app.lead.reason.joining", &[("name", "attic")]);
    let early = fleet.deploy_to_worker("earner", &req).await.unwrap_err();
    assert_eq!(early, joining);
    let early = fleet.command_worker_copy(id, "other", "stop", 1, &[]).await;
    assert_eq!(early.unwrap_err(), joining);
    assert_eq!(app.shown().await.worker_targets[0]["reason"], joining);
    assert!(worker.0.lock().unwrap().is_empty());

    let issued = said["worker_key"].as_str().unwrap();
    assert_eq!(app.beat_with("attic", WORKER, issued).await.0, 200);
    let own = fleet.deploy_to_worker(&mine.slug, &req).await.unwrap_err();
    assert!(own.contains("Mine"), "{own}");
    let ended = fleet.deploy_to_worker("earner", &req).await.unwrap_err();
    assert!(ended.contains("the test ends here"), "{ended}");
    let done = fleet.command_worker_copy(id, "other", "stop", 1, &[]).await;
    done.unwrap();
    let asked = worker.0.lock().unwrap().clone();
    let stop = format!("{WORKER} {issued} stop other 1");
    assert_eq!(asked, [format!("{WORKER} {issued} state earner"), stop]);
    app.close().await;
}

/// This app opens no port for a server. It needs a rule of the firewall only where an earlier
/// version noted one, or after a leave, so nobody is asked for anything else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_of_the_firewall_is_needed_only_where_one_was_noted() {
    let docker = FakeDocker::new("ENGINE-1");
    let noted = json!({"revision": "r", "serverUrl": SERVER, "firewallProgram": "/app/cp"});
    let to_go = json!({"revision": "r", "removeFirewall": true});
    let left = json!({"revision": "r"});
    let member = json!({"revision": "r", "serverUrl": SERVER});
    for (system, note, needed) in [
        (true, None, false),
        (true, Some(member.to_string()), false),
        (true, Some(left.to_string()), true),
        (true, Some(noted.to_string()), true),
        (true, Some(to_go.to_string()), true),
        (true, Some("{".to_owned()), true),
        (false, Some(noted.to_string()), false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let app = open(&docker, dir.path(), |parts| {
            parts.others.firewall = Arc::new(FakeFirewall::new(system));
        });
        if let Some(note) = &note {
            std::fs::write(dir.path().join("pairing.json"), note).unwrap();
        }
        let firewall = &app.engines().firewall;
        assert_eq!(firewall.rule_needed(), needed, "{system} {note:?}");
        app.close().await;
    }
}

/// Where the setup of 2.3.0 put the program.
const OLD_PROGRAM: &str =
    "C:\\Users\\me\\AppData\\Local\\Programs\\CashPilot Desktop\\CashPilot Desktop.exe";
const NATIVE_RULE: &str = "CashPilot native earner";

/// Windows with the rule of an earlier version for `program`, and one of a service that runs
/// without Docker.
async fn windows_with_a_rule(program: &str) -> Arc<FakeFirewall> {
    let windows = Arc::new(FakeFirewall::new(true));
    let mut native = server_commands_rule_spec(program);
    native.id = NATIVE_RULE.to_owned();
    for rule in [server_commands_rule_spec(program), native] {
        let made = windows.ensure_rule(&rule, None, CancellationToken::new());
        made.await.unwrap();
    }
    windows
}

/// The settings of 2.3.0 on a computer that was never joined to a server, after the takeover. With
/// an identity this version opens the folder.
fn never_joined(dir: &Path) {
    ClientIdentity::load_or_init(dir, None).unwrap();
    let config = json!({"mode": "lead", "firstRunComplete": true});
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
}

fn on_windows(docker: &FakeDocker, dir: &Path, windows: &Arc<FakeFirewall>) -> Started {
    open(docker, dir, |parts| {
        parts.others.firewall = Arc::clone(windows) as _;
    })
}

impl Started {
    /// What Settings says about a rule that has to go.
    async fn rule_to_go(&self) -> String {
        let mode = self.desktop.fleet.get_mode_state().await;
        mode.unwrap().firewall_cleanup
    }
}

/// How often Windows would have asked the user. Those with the two rules of the test are not in it.
fn questions(windows: &FakeFirewall) -> usize {
    let calls = windows.calls();
    calls
        .iter()
        .filter(|c| !c.starts_with("read_rule:"))
        .count()
        - 2
}

async fn is_there(windows: &FakeFirewall, id: &str) -> bool {
    let rule = windows.read_rule(id, CancellationToken::new());
    rule.await.unwrap().found
}

/// 2.3.0 left its rule, and no note names it. Each start of the window looks, Settings says so
/// until the rule is gone, and only the button there has Windows ask the user.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_that_an_earlier_version_left_is_told_until_it_is_gone() {
    let docker = FakeDocker::new("ENGINE-1");
    let dir = tempfile::tempdir().unwrap();
    never_joined(dir.path());
    let windows = windows_with_a_rule(OLD_PROGRAM).await;
    let to_go = say("go.app.firewall.cleanupPending", &[]);

    // The helper starts the same way, and does not look.
    let app = on_windows(&docker, dir.path(), &windows);
    app.in_order().await;
    assert_eq!(windows.calls().len(), 2, "{:?}", windows.calls());
    app.close().await;

    for _ in 0..2 {
        let app = on_windows(&docker, dir.path(), &windows);
        app.desktop.start_for_the_user(dir.path()).await;
        assert_eq!(app.rule_to_go().await, to_go);
        // The note is in the settings of the running app too, so that a save goes on from it.
        app.save("collectIntervalMinutes", "120").await;
        assert_eq!(app.rule_to_go().await, to_go);
        assert_eq!(questions(&windows), 0, "{:?}", windows.calls());
        app.close().await;
    }

    let app = on_windows(&docker, dir.path(), &windows);
    app.desktop.start_for_the_user(dir.path()).await;
    app.desktop.fleet.retry_firewall_removal().await.unwrap();
    assert_eq!(app.rule_to_go().await, "");
    assert!(!is_there(&windows, SERVER_COMMANDS_RULE_ID).await);
    assert!(is_there(&windows, NATIVE_RULE).await);
    app.desktop.fleet.retry_firewall_removal().await.unwrap();
    assert_eq!(questions(&windows), 1, "{:?}", windows.calls());
    // It still joins a server, and still takes no command from one.
    let joined = app.join().await;
    assert!(!joined.server_commands_on);
    assert_eq!(questions(&windows), 1, "{:?}", windows.calls());
    app.close().await;
}

/// The user removed the rule by hand. The next start of the window finds that out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_that_went_by_hand_is_told_no_more() {
    let docker = FakeDocker::new("ENGINE-1");
    let dir = tempfile::tempdir().unwrap();
    never_joined(dir.path());
    let windows = windows_with_a_rule(OLD_PROGRAM).await;
    let app = on_windows(&docker, dir.path(), &windows);
    app.desktop.start_for_the_user(dir.path()).await;
    assert_ne!(app.rule_to_go().await, "");
    app.close().await;
    let gone = windows.remove_rule(SERVER_COMMANDS_RULE_ID, None, CancellationToken::new());
    gone.await.unwrap();
    let app = on_windows(&docker, dir.path(), &windows);
    app.desktop.start_for_the_user(dir.path()).await;
    let note = std::fs::read_to_string(dir.path().join("pairing.json")).unwrap();
    let note: Value = serde_json::from_str(&note).unwrap();
    assert_ne!(note["removeFirewall"], true, "{note}");
    assert_eq!(app.rule_to_go().await, "");
    app.close().await;
}

/// Windows does not answer, or the user says no. Neither means that the rule is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_firewall_that_cannot_be_read_is_not_known() {
    let docker = FakeDocker::new("ENGINE-1");
    let dir = tempfile::tempdir().unwrap();
    never_joined(dir.path());
    let windows = windows_with_a_rule(OLD_PROGRAM).await;
    windows.set_failure(Some(FirewallError::Failed("no answer".to_owned())));
    let app = on_windows(&docker, dir.path(), &windows);
    app.desktop.start_for_the_user(dir.path()).await;
    let unknown = say("go.app.firewall.cleanupQueryFailed", &[]);
    assert_eq!(app.rule_to_go().await, unknown);
    let removal = app.desktop.fleet.retry_firewall_removal().await;
    assert!(removal.is_err());
    assert_eq!(app.rule_to_go().await, unknown);
    windows.set_failure(None);
    let to_go = say("go.app.firewall.cleanupPending", &[]);
    assert_eq!(app.rule_to_go().await, to_go);
    assert_eq!(questions(&windows), 0, "{:?}", windows.calls());
    app.close().await;
}

/// Not Windows, no rule, or a rule of our name that lets another program in: nothing is noted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_a_rule_of_this_app_nothing_is_noted() {
    let docker = FakeDocker::new("ENGINE-1");
    let other = windows_with_a_rule("C:\\Tools\\other.exe").await;
    let empty = Arc::new(FakeFirewall::new(true));
    let mac = Arc::new(FakeFirewall::new(false));
    for (windows, looks) in [(other, true), (empty, true), (mac, false)] {
        let dir = tempfile::tempdir().unwrap();
        never_joined(dir.path());
        let before = windows.calls().len();
        let app = on_windows(&docker, dir.path(), &windows);
        app.desktop.start_for_the_user(dir.path()).await;
        assert_eq!(app.rule_to_go().await, "");
        assert!(!dir.path().join("pairing.json").exists());
        let asked = windows.calls().split_off(before);
        let read = format!("read_rule:{SERVER_COMMANDS_RULE_ID}");
        assert_eq!(asked, vec![read; usize::from(looks)]);
        app.close().await;
    }
}

/// A removal is noted, and the rule of our name lets another program in. The button in Settings
/// could not remove it, so the note goes. One whose program cannot be read can be ours.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_noted_removal_ends_at_a_rule_of_another_program() {
    let docker = FakeDocker::new("ENGINE-1");
    let to_go = say("go.app.firewall.cleanupPending", &[]);
    for (program, said) in [("C:\\Tools\\other.exe", ""), ("", &*to_go)] {
        let dir = tempfile::tempdir().unwrap();
        never_joined(dir.path());
        let waits = removal_waits(dir.path());
        let windows = windows_with_a_rule(program).await;
        let app = on_windows(&docker, dir.path(), &windows);
        app.desktop.start_for_the_user(dir.path()).await;
        assert_eq!(waits.exists(), !said.is_empty(), "{program}");
        assert_eq!(app.rule_to_go().await, said, "{program}");
        let note = std::fs::read_to_string(dir.path().join("pairing.json")).unwrap();
        let note: Value = serde_json::from_str(&note).unwrap();
        assert_eq!(note["removeFirewall"] == true, !said.is_empty(), "{note}");
        assert!(is_there(&windows, SERVER_COMMANDS_RULE_ID).await);
        assert_eq!(questions(&windows), 0, "{:?}", windows.calls());
        app.close().await;
    }
}

/// Settings can be open when the start finds the rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_that_was_found_has_the_screens_read_again() {
    let docker = FakeDocker::new("ENGINE-1");
    let dir = tempfile::tempdir().unwrap();
    never_joined(dir.path());
    let windows = windows_with_a_rule(OLD_PROGRAM).await;
    let app = on_windows(&docker, dir.path(), &windows);
    app.in_order().await;
    let before = app.events.0.lock().unwrap().len();
    app.desktop.start_for_the_user(dir.path()).await;
    let news = app.events.0.lock().unwrap().split_off(before);
    assert!(news.contains(&AppEvent::Changed), "{news:?}");
    app.close().await;
}

/// The user left a server, the rule of an earlier version is there, and no note names it. Settings
/// says so when it is open, and only the button there has Windows ask the user.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_a_leave_settings_tells_of_a_rule_without_a_note() {
    let docker = FakeDocker::new("ENGINE-1");
    let dir = tempfile::tempdir().unwrap();
    never_joined(dir.path());
    let config = json!({"mode": "lead", "firstRunComplete": true, "pairingRevision": "r"});
    std::fs::write(dir.path().join("config.json"), config.to_string()).unwrap();
    let left = json!({"revision": "r"}).to_string();
    std::fs::write(dir.path().join("pairing.json"), left).unwrap();
    let windows = windows_with_a_rule(OLD_PROGRAM).await;
    let made = windows.calls();

    let app = on_windows(&docker, dir.path(), &windows);
    app.desktop.start_for_the_user(dir.path()).await;
    // What the window reads again and again, and a save, do not read the firewall.
    app.shown().await;
    app.save("collectIntervalMinutes", "120").await;
    app.shown().await;
    assert_eq!(windows.calls(), made);

    let to_go = say("go.app.firewall.cleanupPending", &[]);
    assert_eq!(app.rule_to_go().await, to_go);
    assert_eq!(questions(&windows), 0, "{:?}", windows.calls());
    app.desktop.fleet.retry_firewall_removal().await.unwrap();
    assert_eq!(app.rule_to_go().await, "");
    assert!(!is_there(&windows, SERVER_COMMANDS_RULE_ID).await);
    assert!(is_there(&windows, NATIVE_RULE).await);
    assert_eq!(questions(&windows), 1, "{:?}", windows.calls());
    app.close().await;
}

/// [`FakeFirewall`] whose user says no to Windows, until told otherwise.
struct SaysNo {
    windows: Arc<FakeFirewall>,
    no: AtomicBool,
}

impl Firewall for SaysNo {
    fn rule_needed(&self) -> bool {
        self.windows.rule_needed()
    }

    fn read_rule<'a>(
        &'a self,
        id: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<FirewallRuleState, FirewallError>> {
        self.windows.read_rule(id, cancel)
    }

    fn ensure_rule<'a>(
        &'a self,
        spec: &'a FirewallRuleSpec,
        guard: Option<&'a FirewallRuleGuard>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        self.windows.ensure_rule(spec, guard, cancel)
    }

    fn remove_rule<'a>(
        &'a self,
        id: &'a str,
        guard: Option<&'a FirewallRuleGuard>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        if self.no.load(Ordering::SeqCst) {
            return Box::pin(async { Err(FirewallError::ElevationCancelled("no".to_owned())) });
        }
        self.windows.remove_rule(id, guard, cancel)
    }
}

/// The rule of an earlier version is there and the data folder is new. The user joins a server in
/// the first run, leaves it, and says no to Windows. Settings tells of the rule from then on, also
/// after a new start, until the button there removes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_from_before_the_first_run_is_told_after_a_leave() {
    let docker = FakeDocker::new("ENGINE-1");
    let dir = tempfile::tempdir().unwrap();
    let windows = windows_with_a_rule(OLD_PROGRAM).await;
    let user = Arc::new(SaysNo {
        windows: Arc::clone(&windows),
        no: AtomicBool::new(true),
    });
    let start = async || {
        let app = open(&docker, dir.path(), |parts| {
            parts.others.firewall = Arc::clone(&user) as _;
        });
        app.desktop.start_for_the_user(dir.path()).await;
        app
    };
    let to_go = say("go.app.firewall.cleanupPending", &[]);

    let app = start().await;
    app.join().await;
    assert_eq!(app.rule_to_go().await, "", "a member of a server");
    app.desktop.fleet.switch_to_lead().await.unwrap();
    assert_eq!(app.rule_to_go().await, to_go, "after the leave");
    app.close().await;

    let app = start().await;
    assert_eq!(app.rule_to_go().await, to_go, "after a new start");
    assert_eq!(questions(&windows), 0, "{:?}", windows.calls());
    user.no.store(false, Ordering::SeqCst);
    app.desktop.fleet.retry_firewall_removal().await.unwrap();
    assert_eq!(app.rule_to_go().await, "");
    assert!(!is_there(&windows, SERVER_COMMANDS_RULE_ID).await);
    app.close().await;
}

/// The app left a server and could not remove the rule then: the notes of that. Answers the file
/// of the removal that is not over.
fn removal_waits(dir: &Path) -> PathBuf {
    let config = json!({"mode": "lead", "firstRunComplete": true, "pairingRevision": "r"});
    let waits = dir.join(".pairing-firewall-retire.json");
    for (file, text) in [
        (dir.join("config.json"), config),
        (
            dir.join("pairing.json"),
            json!({"revision": "r", "removeFirewall": true}),
        ),
        (
            waits.clone(),
            json!({"revision": "r", "ruleId": SERVER_COMMANDS_RULE_ID}),
        ),
    ] {
        std::fs::write(file, text.to_string()).unwrap();
    }
    waits
}

/// The app left a server and could not remove the rule then. The next starts only look.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removal_that_waits_asks_nothing_at_a_start() {
    let docker = FakeDocker::new("ENGINE-1");
    let dir = tempfile::tempdir().unwrap();
    never_joined(dir.path());
    let windows = windows_with_a_rule(OLD_PROGRAM).await;
    let waits = removal_waits(dir.path());
    let app = on_windows(&docker, dir.path(), &windows);
    app.desktop.start_for_the_user(dir.path()).await;
    let to_go = say("go.app.firewall.cleanupPending", &[]);
    assert!(app.events.said().contains(&to_go), "{}", app.events.said());
    assert_eq!(app.rule_to_go().await, to_go);
    assert_eq!(questions(&windows), 0, "{:?}", windows.calls());
    assert!(waits.exists());
    app.close().await;

    let gone = windows.remove_rule(SERVER_COMMANDS_RULE_ID, None, CancellationToken::new());
    gone.await.unwrap();
    let app = on_windows(&docker, dir.path(), &windows);
    app.desktop.start_for_the_user(dir.path()).await;
    assert!(!waits.exists());
    assert_eq!(app.rule_to_go().await, "");
    app.close().await;
}

/// The list or status endpoint answers independently of the balance. Status 0: not yet, and
/// meanwhile the channel has a second receiver. A device is added only once the status is 200.
async fn device_provider() -> (String, watch::Sender<(u16, Value)>) {
    let port = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", port.local_addr().unwrap());
    let (list, answer) = watch::channel((503, Value::Null));
    let reply = |mut stream: TcpStream, answer: Arc<watch::Receiver<(u16, Value)>>| async move {
        let Some(request) = whole_request(&mut stream).await else {
            return;
        };
        let (status, body) = if request.starts_with("GET /dashboard/api/devices?")
            || request.starts_with("POST /api/device/status ")
        {
            let mut answer = watch::Receiver::clone(&answer);
            answer.wait_for(|a| a.0 != 0).await.unwrap().clone()
        } else if request.starts_with("POST /api/device/add ") {
            let mut answer = watch::Receiver::clone(&answer);
            answer.wait_for(|a| a.0 == 200).await.unwrap();
            (200, json!({"status": "success"}))
        } else if request.starts_with("GET /dashboard/api/") {
            (200, json!({"balance": 1}))
        } else {
            (200, json!({"data": {"balance": 1}}))
        };
        let body = body.to_string();
        let reply = format!(
            "HTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(reply.as_bytes()).await;
    };
    tokio::spawn(async move {
        let answer = Arc::new(answer);
        while let Ok((stream, _)) = port.accept().await {
            tokio::spawn(reply(stream, Arc::clone(&answer)));
        }
    });
    (base, list)
}

fn device_app(docker: &FakeDocker, dir: &Path, base: &str) -> Started {
    let mut parts = parts(docker.port, Arc::new(keychain()));
    parts.catalog = Arc::new(DesktopCatalogProvider::new(shipped().catalog()));
    parts.providers = asked_at(base);
    parts.fleet.links = fleet_at(base).links;
    let app = with_parts(parts);
    // Start the store without scheduling automatic reads between our checks.
    let mut opts = options(dir, false);
    opts.os_locales = vec!["en".into()];
    app.startup(opts).unwrap();
    app
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unlinked_device_bell_follows_the_last_conclusive_check() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let (base, list) = device_provider().await;
    let app = device_app(&docker, dir.path(), &base);
    let save_as = |id: &str, account: &str| {
        let fields = [("EARNAPP_UUID", id), ("EARNAPP_OAUTH_TOKEN", account)];
        app.save_credentials("earnapp", &fields.map(|(k, v)| (k.into(), v.into())).into())
            .unwrap();
    };
    let save = |id: &str| save_as(id, "example");
    save("first");
    let earnings = &app.desktop.earnings;
    let read = || async {
        let rec = earnings.collect_service("earnapp").await.unwrap();
        assert_eq!(rec.error, "");
        assert_eq!(rec.balance, 1.0);
    };
    let title = "EarnApp device not on your account";
    let bell = || async {
        let state = earnings.get_app_state().await.unwrap();
        let items = |all: Vec<cashpilot_desktop_app::Notification>| {
            all.into_iter()
                .filter(|n| n.title == title)
                .collect::<Vec<_>>()
        };
        let shown = items(state.notifications);
        assert_eq!(shown, items(app.notifications().await.unwrap()));
        shown
    };
    list.send_replace((200, json!([])));
    read().await;
    assert!(bell().await.is_empty(), "saved login without a deployment");
    db(dir.path()).execute_batch(
        "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
         VALUES ('earnapp','one','cashpilot-earnapp','i','running','docker','','');"
    ).unwrap();
    let warning = bell().await;
    assert_eq!(warning.len(), 1, "deployed device absent from the list");
    assert_eq!(warning[0].level, "warning");
    assert!(
        warning[0]
            .message
            .contains("first https://earnapp.com/r/first")
    );
    read().await;
    assert_eq!(bell().await, warning, "one alert per service");
    list.send_replace((503, Value::Null));
    read().await;
    assert_eq!(bell().await, warning, "an outage proves nothing");
    list.send_replace((200, json!([{"uuid": "first"}])));
    read().await;
    assert!(bell().await.is_empty(), "listed again");
    for unknown in [Value::Null, json!({}), json!(""), json!([{"uuid": 1}])] {
        list.send_replace((200, unknown));
        read().await;
        assert!(bell().await.is_empty(), "an unreadable list proves nothing");
    }
    list.send_replace((200, json!([])));
    read().await;
    assert_eq!(bell().await, warning, "a fresh miss after recovery");
    // The same device in another account: nobody asked about it there.
    save_as("first", "another");
    assert!(bell().await.is_empty(), "the answer of the old account");
    read().await;
    assert_eq!(bell().await, warning, "missing in the new one too");
    // The account changes while the provider is asked.
    list.send_replace((0, Value::Null));
    let changed = async {
        while list.receiver_count() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        save("first");
        list.send_replace((200, json!([])));
    };
    let (late, ()) = tokio::join!(earnings.collect_service("earnapp"), changed);
    late.unwrap_err();
    assert!(bell().await.is_empty(), "a late answer of the old account");
    read().await;
    assert_eq!(bell().await, warning);
    save("second");
    assert!(bell().await.is_empty(), "an old device after replacement");
    read().await;
    assert_eq!(bell().await.len(), 1);
    app.close().await;
    let fresh = device_app(&docker, dir.path(), &base);
    assert!(
        fresh
            .get_credentials("earnapp")
            .unwrap()
            .contains_key("EARNAPP_UUID")
    );
    assert!(
        !fresh.bell().await.contains(title),
        "no check since restart"
    );
    fresh.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unlinked_device_bell_requires_an_exact_refusal_and_leaves_retries_alone() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let (base, reply) = device_provider().await;
    let app = device_app(&docker, dir.path(), &base);
    let login = [("API_KEY", "example"), ("UUID", "peer")];
    app.save_credentials(
        "proxyrack",
        &login.map(|(k, v)| (k.into(), v.into())).into(),
    )
    .unwrap();
    let conn = db(dir.path());
    conn.execute_batch(
        "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
         VALUES ('proxyrack','one','cashpilot-proxyrack','i','running','docker','',''),
                ('traffmonetizer','two','cashpilot-traffmonetizer','i','running','docker','','');"
    ).unwrap();
    let earnings = &app.desktop.earnings;
    app.save_credentials(
        "traffmonetizer",
        &[("TRAFFMONETIZER_TOKEN".into(), "example".into())].into(),
    )
    .unwrap();
    let other = earnings.collect_service("traffmonetizer").await.unwrap();
    assert_eq!(other.balance, 1.0);
    assert!(!app.bell().await.contains("device not on your account"));

    let check = async |status, body| {
        reply.send_replace((status, body));
        let rec = earnings.collect_service("proxyrack").await.unwrap();
        assert_eq!(rec.balance, 1.0);
        app.bell()
            .await
            .contains("ProxyRack device not on your account")
    };
    assert!(!check(429, Value::Null).await);
    let refusal = |reason: &str| json!({"details":{"device_id": reason}});
    assert!(!check(400, refusal("Device id is invalid for this request")).await);
    let absent = refusal("The selected device id is invalid.");
    assert!(check(400, absent.clone()).await);
    conn.execute_batch(
        "INSERT INTO pending_device_links(slug,device_id,first_at,next_at)
        VALUES ('proxyrack','peer',1,2)",
    )
    .unwrap();
    assert!(!check(400, absent).await);
    conn.execute_batch("UPDATE pending_device_links SET gave_up=1")
        .unwrap();
    assert!(app.bell().await.contains("never accepted the device peer"));
    assert!(!check(200, json!({"status":"success"})).await);
    app.close().await;
}

/// The device is registered for the old account while the new one is saved and asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_registration_of_the_old_account_keeps_the_warning_of_the_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let docker = FakeDocker::new("ENGINE-1");
    let (base, reply) = device_provider().await;
    let app = device_app(&docker, dir.path(), &base);
    let save = |account: &str| {
        let login = [("API_KEY", account), ("UUID", "peer")];
        app.save_credentials(
            "proxyrack",
            &login.map(|(k, v)| (k.into(), v.into())).into(),
        )
        .unwrap();
    };
    save("example");
    // Due only later, so that the loop of the app does not take it.
    let due = chrono::Utc::now().timestamp() + 1000;
    let conn = db(dir.path());
    conn.execute_batch(&format!(
        "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
         VALUES ('proxyrack','one','cashpilot-proxyrack','i','running','docker','','');
         INSERT INTO pending_device_links(slug, device_id, first_at, next_at)
         VALUES ('proxyrack', 'peer', {due}, {due});"
    ))
    .unwrap();
    let title = "ProxyRack device not on your account";
    let read = || app.desktop.earnings.collect_service("proxyrack");
    let fleet = &app.desktop.fleet;
    let changed = async {
        while reply.receiver_count() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        save("another");
        let absent = json!({"details": {"device_id": "The selected device id is invalid."}});
        reply.send_replace((400, absent));
        read().await.unwrap();
        // A row that waits keeps the bell quiet.
        conn.execute_batch("DELETE FROM pending_device_links")
            .unwrap();
        assert!(app.bell().await.contains(title), "missing in the new one");
        reply.send_replace((200, json!({"status": "success"})));
    };
    tokio::join!(fleet.retry_links(due, CancellationToken::new()), changed);
    assert!(app.bell().await.contains(title), "added to the old one");
    read().await.unwrap();
    assert!(!app.bell().await.contains(title), "found in the new one");
    app.close().await;
}
