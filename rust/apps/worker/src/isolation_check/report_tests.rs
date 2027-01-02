//! What the isolation check says for what its two probes saw. "Isolated" is the one answer that
//! must never be wrong, so a check that could not look says that instead.
//!
//! The operator's own bridge is used here: no fence of ours, so the probes alone decide. The
//! fence's counters are tested in `tests/worker_lan_fence_live.rs`.
use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex, MutexGuard},
};

use axum::{
    Json, Router,
    body::Bytes,
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use cashpilot_catalog::Catalog;
use cashpilot_worker_runtime::DockerEndpoint;

use super::*;
use crate::WorkerAuthConfig;

const NET: &str = "my-bridge";
const INTERNET: &str = "1.1.1.1:443";

fn open(group: &str, host: &str, port: u16) -> Value {
    json!({"group": group, "host": host, "port": port, "label": "label", "ok": true})
}

fn silent(group: &str, host: &str, port: u16) -> Value {
    let mut target = open(group, host, port);
    target["ok"] = json!(false);
    target
}

fn gateway() -> Value {
    open("lan", "192.168.1.1", 80)
}

fn earner(slug: &str, networks: &[&str]) -> Value {
    let attached: Map<String, Value> = networks
        .iter()
        .map(|n| {
            (
                (*n).to_owned(),
                json!({"Gateway": "172.30.0.1", "GlobalIPv6Address": ""}),
            )
        })
        .collect();
    json!({
        "Id": format!("id-{slug}"),
        "Name": format!("/cashpilot-{slug}"),
        "State": {"Status": "running"},
        "Config": {"Labels": {"cashpilot.managed": "true", "cashpilot.service": slug}},
        "HostConfig": {"NetworkMode": networks[0]},
        "NetworkSettings": {"Networks": attached},
    })
}

/// A Docker whose probe containers answer as told.
struct Docker {
    earners: Vec<Value>,
    /// What the host side found.
    control: Vec<Value>,
    resolvers: Vec<&'static str>,
    /// The addresses the earner side reaches. Anything else is blocked.
    reaches: Vec<&'static str>,
    network: Value,
    published: Vec<Value>,
    port_list_fails: bool,
    /// The probe that ends with an error.
    broken_probe: &'static str,
    /// What the node's own firewall chain prints.
    chain: &'static str,
    /// The worker finds its own container.
    knows_itself: bool,

    probes: HashMap<String, Value>,
    /// Every probe Docker was asked to make.
    created: Vec<Value>,
    removed: Vec<String>,
    commands: Vec<String>,
}

impl Default for Docker {
    fn default() -> Self {
        Self {
            earners: vec![earner("honeygain", &[NET])],
            control: vec![gateway()],
            resolvers: vec![],
            reaches: vec![INTERNET],
            network: json!({"Name": NET}),
            published: vec![],
            port_list_fails: false,
            broken_probe: "",
            chain: "",
            knows_itself: true,
            probes: HashMap::new(),
            created: vec![],
            removed: vec![],
            commands: vec![],
        }
    }
}

fn env_of(body: &Value, key: &str) -> Value {
    let prefix = format!("{key}=");
    body["Env"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|v| v.as_str().unwrap().strip_prefix(&prefix))
        .map(|v| serde_json::from_str(v).unwrap())
        .unwrap()
}

fn stdout(text: &str) -> Response {
    let mut frame = vec![1u8, 0, 0, 0];
    frame.extend_from_slice(&(text.len() as u32).to_be_bytes());
    frame.extend_from_slice(text.as_bytes());
    frame.into_response()
}

impl Docker {
    /// The earner with the fields of Docker's list, which has no `Config`.
    fn listed(c: &Value) -> Value {
        json!({
            "Id": c["Id"],
            "Names": [c["Name"]],
            "State": c["State"]["Status"],
            "Labels": c["Config"]["Labels"],
            "HostConfig": c["HostConfig"],
            "NetworkSettings": c["NetworkSettings"],
        })
    }

    fn answer(&mut self, method: &Method, uri: &Uri, body: &[u8]) -> Response {
        let path = uri.path();
        let query: HashMap<String, String> =
            url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
                .into_owned()
                .collect();
        let gone = || {
            let text = json!({"message": "No such container"});
            (StatusCode::NOT_FOUND, Json(text)).into_response()
        };
        let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
        match (method.as_str(), parts.as_slice()) {
            ("GET", ["_ping"]) => "OK".into_response(),
            ("GET", ["containers", "json"]) => {
                let Some(filters) = query.get("filters") else {
                    if self.port_list_fails {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    return Json(&self.published).into_response();
                };
                let filters: Value = serde_json::from_str(filters).unwrap();
                let (key, value) = filters["label"][0]
                    .as_str()
                    .unwrap()
                    .split_once('=')
                    .unwrap();
                let found: Vec<Value> = self
                    .earners
                    .iter()
                    .filter(|c| c["Config"]["Labels"][key] == value)
                    .filter(|c| query.contains_key("all") || c["State"]["Status"] == "running")
                    .map(Self::listed)
                    .collect();
                Json(found).into_response()
            }
            ("GET", ["networks", NET]) => Json(&self.network).into_response(),
            ("POST", ["containers", "create"]) => {
                let body: Value = serde_json::from_slice(body).unwrap();
                let id = format!("probe-{}", self.created.len());
                let mut made = body.clone();
                made["Id"] = json!(id);
                made["Config"] = json!({"Labels": body["Labels"]});
                made["Name"] = json!(query["name"]);
                self.created.push(body);
                self.probes.insert(id.clone(), made);
                (StatusCode::CREATED, Json(json!({"Id": id}))).into_response()
            }
            ("POST", ["containers", id, "start"]) if self.probes.contains_key(*id) => {
                StatusCode::NO_CONTENT.into_response()
            }
            ("POST", ["containers", id, "wait"]) => {
                let broken = self.probes[*id]["Cmd"][0] == self.broken_probe;
                Json(json!({"StatusCode": i32::from(broken)})).into_response()
            }
            ("GET", ["containers", id, "logs"]) => {
                let probe = &self.probes[*id];
                let out = if probe["Cmd"][0] == "discover" {
                    json!({"candidates": self.control, "resolvers": self.resolvers})
                } else {
                    let results: Vec<bool> = tested(probe)
                        .iter()
                        .map(|a| self.reaches.contains(&a.as_str()))
                        .collect();
                    json!({"results": results})
                };
                stdout(&out.to_string())
            }
            ("DELETE", ["containers", id]) => {
                assert!(query.contains_key("v"), "the probe's own volume stays");
                self.removed.push((*id).to_owned());
                match self.probes.remove(*id) {
                    Some(_) => StatusCode::NO_CONTENT.into_response(),
                    None => gone(),
                }
            }
            ("POST", ["containers", _, "exec"]) => {
                let body: Value = serde_json::from_slice(body).unwrap();
                self.commands
                    .push(body["Cmd"][2].as_str().unwrap().to_owned());
                (StatusCode::CREATED, Json(json!({"Id": "exec-1"}))).into_response()
            }
            ("POST", ["exec", _, "start"]) => stdout(self.chain),
            ("GET", ["exec", _, "json"]) => Json(json!({"ExitCode": 0})).into_response(),
            ("GET", ["containers", "this-worker", "json"]) if self.knows_itself => {
                Json(json!({"Id": "w", "Image": "sha256:worker"})).into_response()
            }
            ("GET", ["containers", id, "json"]) => {
                match self.earners.iter().find(|c| c["Id"] == **id) {
                    Some(c) => Json(c).into_response(),
                    None => gone(),
                }
            }
            _ => gone(),
        }
    }
}

/// The addresses a probe was told to try.
fn tested(probe: &Value) -> Vec<String> {
    env_of(probe, "PROBE_TARGETS")
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            format_address(
                t["host"].as_str().unwrap(),
                t["port"].as_u64().unwrap() as u16,
            )
        })
        .collect()
}

struct Checked {
    report: Value,
    docker: Arc<Mutex<Docker>>,
}

impl Checked {
    fn docker(&self) -> MutexGuard<'_, Docker> {
        self.docker.lock().unwrap()
    }

    fn status(&self) -> &str {
        self.report["status"].as_str().unwrap()
    }

    fn reason(&self) -> &str {
        self.report["reason"].as_str().unwrap()
    }

    fn findings(&self) -> Vec<(&str, &str)> {
        self.report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| (f["kind"].as_str().unwrap(), f["detail"].as_str().unwrap()))
            .collect()
    }

    fn kinds(&self) -> Vec<&str> {
        self.findings().into_iter().map(|f| f.0).collect()
    }

    /// The row of one address.
    fn row(&self, address: &str) -> Value {
        self.report["groups"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["targets"].as_array().unwrap())
            .find(|t| t["address"] == address)
            .cloned()
            .unwrap_or_else(|| panic!("{address} is not in {}", self.report))
    }
}

async fn check_with(docker: Docker, tune: impl FnOnce(&mut WorkerState)) -> Checked {
    let docker = Arc::new(Mutex::new(docker));
    let served = docker.clone();
    let app = Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
        let answer = served.lock().unwrap().answer(&method, &uri, &body);
        async move { answer }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let client = DockerClient::new(DockerEndpoint::Tcp {
        host: "127.0.0.1".to_owned(),
        port,
    });
    let dir = tempfile::tempdir().unwrap();
    let auth = WorkerAuthConfig {
        worker_key: None,
        fleet_key: None,
        key_pending: false,
        worker_name: "box".to_owned(),
        worker_url: String::new(),
    };
    let mut state = WorkerState::new(auth, client);
    state.data_dir = dir.path().to_path_buf();
    state.hostname = "this-worker".to_owned();
    state.helper_image = None;
    state.ui_url = String::new();
    state.container_network = Some(NET.to_owned());
    tune(&mut state);
    let report = run(&state).await.unwrap();
    server.abort();
    Checked { report, docker }
}

async fn check(docker: Docker) -> Checked {
    check_with(docker, |_| {}).await
}

#[tokio::test]
async fn blocked_everywhere_with_internet_is_isolated() {
    let seen = check(Docker {
        control: vec![
            gateway(),
            silent("lan", "192.168.1.1", 22),
            open("host", "192.168.1.10", 22),
            open("metadata", "169.254.169.254", 80),
        ],
        ..Default::default()
    })
    .await;
    assert_eq!(seen.status(), "isolated", "{}", seen.report);
    assert!(seen.findings().is_empty());
    assert_eq!(
        seen.report["internet"],
        json!({"address": INTERNET, "reachable": true})
    );
    // What does not answer from the host proves nothing when it is blocked, so it is not tried.
    assert_eq!(
        seen.report["not_answering_from_host"],
        json!(["192.168.1.1:22"])
    );
    assert_eq!(
        tested(&seen.docker().created[1]),
        [
            "192.168.1.1:80",
            "192.168.1.10:22",
            "169.254.169.254:80",
            INTERNET
        ]
    );
}

#[tokio::test]
async fn one_reachable_address_is_exposed_and_named_in_its_group() {
    let seen = check(Docker {
        control: vec![gateway(), open("host", "192.168.1.10", 22)],
        reaches: vec!["192.168.1.1:80", INTERNET],
        ..Default::default()
    })
    .await;
    assert_eq!(seen.status(), "exposed");
    assert_eq!(
        seen.findings(),
        [(
            "reachable_lan",
            "Your LAN: an earner reaches 192.168.1.1:80."
        )]
    );
    assert_eq!(seen.report["findings"][0]["docs"], FIX_PAGE);
    assert_eq!(seen.row("192.168.1.1:80")["reachable"], true);
    assert_eq!(seen.row("192.168.1.10:22")["reachable"], false);
}

#[tokio::test]
async fn a_check_that_could_not_look_is_never_isolated() {
    let nothing_answers = Docker {
        control: vec![silent("lan", "192.168.1.1", 80)],
        ..Default::default()
    };
    let no_internet = Docker {
        reaches: vec![],
        ..Default::default()
    };
    let no_discovery = Docker {
        broken_probe: "discover",
        ..Default::default()
    };
    let no_test = Docker {
        broken_probe: "test",
        ..Default::default()
    };
    let no_image = Docker {
        knows_itself: false,
        ..Default::default()
    };
    for (docker, why, probes) in [
        // Without something to compare with, no earner is probed.
        (nothing_answers, "Nothing answered from the host", 1),
        (no_internet, "cannot reach the internet", 2),
        (no_discovery, "status 1", 1),
        (no_test, "status 1", 2),
        (no_image, "cannot find its own container", 0),
    ] {
        let seen = check(docker).await;
        assert_eq!(seen.status(), "could_not_test", "{why}");
        assert!(seen.reason().contains(why), "{why}: {}", seen.reason());
        let docker = seen.docker();
        assert_eq!(docker.created.len(), probes, "{why}");
        assert!(docker.probes.is_empty(), "{why}: a probe was left behind");
        assert_eq!(docker.removed.len(), probes, "{why}");
    }

    let no_side = Docker {
        earners: vec![],
        ..Default::default()
    };
    let seen = check_with(no_side, |s| {
        s.container_network = None;
        s.isolation_env = "off".to_owned();
    })
    .await;
    assert_eq!(seen.status(), "could_not_test");
    assert!(
        seen.reason().contains("no earner side"),
        "{}",
        seen.reason()
    );
}

#[tokio::test]
async fn the_probes_run_bare_on_the_host_and_inside_the_earner() {
    let seen = check(Docker::default()).await;
    let created = seen.docker().created.clone();
    let [control, earner] = created.as_slice() else {
        panic!("two probes, not {}", created.len());
    };
    assert_eq!(control["HostConfig"]["NetworkMode"], "host");
    assert_eq!(
        earner["HostConfig"]["NetworkMode"],
        "container:id-honeygain"
    );
    for probe in [control, earner] {
        assert_eq!(probe["Image"], "sha256:worker", "nothing is pulled");
        assert_eq!(probe["User"], "65534:65534");
        let host = &probe["HostConfig"];
        assert_eq!(host["CapDrop"], json!(["ALL"]));
        assert_eq!(host["ReadonlyRootfs"], true);
        assert_eq!(host["Privileged"], false);
        assert_eq!(host["SecurityOpt"], json!([NO_NEW_PRIVILEGES]));
    }
    // The earner's own gateway is an address of the host, so the host side tries it first.
    assert_eq!(env_of(control, "PROBE_FIRST"), json!(["172.30.0.1"]));

    // With no earner to join, the probe stands on the isolated network itself.
    let seen = check(Docker {
        earners: vec![],
        network: json!({"Name": NET, "IPAM": {"Config": [{"Gateway": "172.31.0.1"}]}}),
        ..Default::default()
    })
    .await;
    let docker = seen.docker();
    assert_eq!(docker.created[1]["HostConfig"]["NetworkMode"], NET);
    assert_eq!(
        env_of(&docker.created[0], "PROBE_FIRST"),
        json!(["172.31.0.1"])
    );
}

#[tokio::test]
async fn the_host_side_knows_the_ports_docker_publishes() {
    let port = |ip: &str, public: u16, kind: &str| json!({"IP": ip, "PrivatePort": 80, "PublicPort": public, "Type": kind});
    let published = vec![
        json!({"Id": "a", "Ports": [port("0.0.0.0", 1993, "tcp"), port("::", 1993, "tcp")]}),
        json!({"Id": "b", "Ports": [port("192.168.50.110", 5353, "udp")]}),
        json!({"Id": "c", "Ports": [{"PrivatePort": 9000, "Type": "tcp"}]}),
        json!({"Id": "d", "Ports": [port("192.168.50.110", 8081, "tcp")]}),
    ];
    let seen = check(Docker {
        published,
        ..Default::default()
    })
    .await;
    assert_eq!(
        env_of(&seen.docker().created[0], "PROBE_PUBLISHED"),
        json!([["0.0.0.0", 1993], ["192.168.50.110", 8081]])
    );

    let seen = check(Docker {
        port_list_fails: true,
        ..Default::default()
    })
    .await;
    assert_eq!(seen.status(), "isolated");
    assert_eq!(
        env_of(&seen.docker().created[0], "PROBE_PUBLISHED"),
        json!([])
    );
}

/// One port for each address and path, the best known one, and port 53 beside it.
#[test]
fn one_port_of_each_way_in_is_kept() {
    let ports = |candidates: &[Value]| -> Vec<u64> {
        keep_candidates(candidates)
            .iter()
            .map(|t| t["port"].as_u64().unwrap())
            .collect()
    };
    let by = |via: &str, port: u16| {
        let mut target = open("host", "192.168.50.110", port);
        target["via"] = json!(via);
        target
    };
    for (open_ports, kept) in [
        (&[3551, 9100, 443, 22][..], 22),
        (&[3551, 8080, 443, 80][..], 80),
        (&[3551, 8080, 443][..], 443),
        (&[9100, 3551][..], 3551),
    ] {
        let all: Vec<Value> = open_ports.iter().map(|p| by("host", *p)).collect();
        assert_eq!(ports(&all), [kept]);
    }
    // The port of a container answered first and must not push out the host's own sshd.
    let both_ways = [
        by("forwarded", 1993),
        by("forwarded", 2020),
        by("host", 22),
        by("host", 80),
    ];
    assert_eq!(ports(&both_ways), [1993, 22]);
    assert_eq!(
        ports(&[
            open("lan", "192.168.1.2", 80),
            open("lan", "192.168.1.2", 443),
            open("lan", "192.168.1.2", 53),
            silent("lan", "192.168.1.3", 80),
        ]),
        [80, 53]
    );
}

#[tokio::test]
async fn dns_alone_is_told_apart_from_a_missing_fence() {
    const TS_DNS: &str = "100.100.100.100:53";
    const TS_PAGE: &str = "100.100.100.100:80";
    const DNS: &str = "192.168.1.2:53";
    const WEB: &str = "192.168.1.2:80";
    let tailscale = || {
        vec![
            open("overlay", TAILSCALE_DNS, 53),
            open("overlay", TAILSCALE_DNS, 80),
        ]
    };
    let resolver = || {
        vec![
            open("lan", "192.168.1.2", 80),
            open("lan", "192.168.1.2", 53),
        ]
    };
    let without = |mut all: Vec<Value>, port: u16| {
        for t in all.iter_mut().filter(|t| t["port"] == port) {
            t["ok"] = json!(false);
        }
        all
    };
    for (control, reaches, status, dns, note) in [
        // The other port is blocked, so the fence works and only DNS passes.
        (
            tailscale(),
            vec![TS_DNS],
            "isolated",
            TS_DNS,
            "so the fence works",
        ),
        (
            tailscale(),
            vec![TS_DNS, TS_PAGE],
            "exposed",
            TS_DNS,
            "Can also mean",
        ),
        // Port 53 alone cannot tell a rewrite from a missing fence.
        (
            without(tailscale(), 80),
            vec![TS_DNS],
            "exposed",
            TS_DNS,
            "Can also mean",
        ),
        (
            resolver(),
            vec![DNS],
            "isolated",
            DNS,
            "port 80 on the same address is blocked",
        ),
        (resolver(), vec![DNS, WEB], "exposed", DNS, ""),
        (
            without(resolver(), 80),
            vec![DNS],
            "isolated",
            DNS,
            "cannot tell",
        ),
    ] {
        let case = format!("{reaches:?} {status}");
        let seen = check(Docker {
            control,
            reaches: reaches.into_iter().chain([INTERNET]).collect(),
            ..Default::default()
        })
        .await;
        assert_eq!(seen.status(), status, "{case}");
        let row = seen.row(dns);
        assert_eq!(row["reachable"], true, "{case}");
        assert_eq!(row["expected"] == true, status == "isolated", "{case}");
        let said = row["note"].as_str().unwrap_or("");
        assert!(said.contains(note), "{case}: {said}");
        assert_eq!(said.is_empty(), note.is_empty(), "{case}: {said}");
    }

    let seen = check(Docker {
        control: tailscale(),
        reaches: vec![TS_DNS, TS_PAGE, INTERNET],
        ..Default::default()
    })
    .await;
    assert_eq!(seen.report["findings"][0]["docs"], OVERLAY_PAGE);
}

#[tokio::test]
async fn an_earner_no_rule_covers_is_exposed_whatever_the_probes_say() {
    let on_bridge = || earner("honeygain", &[NET]);
    let mut stopped = earner("repocket", &["bridge"]);
    stopped["State"]["Status"] = json!("exited");
    for (case, stray, kind, says) in [
        (
            "off the bridge",
            earner("repocket", &["bridge"]),
            "not_on_isolated_network",
            "cashpilot-repocket",
        ),
        // It is exposed again the moment it starts.
        (
            "off the bridge and stopped",
            stopped,
            "not_on_isolated_network",
            "cashpilot-repocket",
        ),
        (
            "on a second network",
            earner("traffmonetizer", &[NET, "bridge"]),
            "also_on_other_network",
            "cashpilot-traffmonetizer (bridge)",
        ),
    ] {
        let seen = check(Docker {
            earners: vec![stray, on_bridge()],
            ..Default::default()
        })
        .await;
        assert_eq!(seen.status(), "exposed", "{case}");
        assert_eq!(seen.kinds(), [kind], "{case}");
        let detail = seen.findings()[0].1.to_owned();
        assert!(detail.contains(says), "{case}: {detail}");
        assert!(!detail.contains("honeygain"), "{case}: {detail}");
    }

    let seen = check_with(
        Docker {
            earners: vec![earner("honeygain", &["bridge"])],
            ..Default::default()
        },
        |s| {
            s.container_network = None;
            s.isolation_env = "off".to_owned();
        },
    )
    .await;
    assert_eq!(seen.status(), "exposed");
    assert_eq!(seen.kinds(), ["no_isolated_network"]);

    // An earner on the host's network is on no bridge. It counts when it can change the firewall.
    let mut node = earner("node", &["host"]);
    let seen = check(Docker {
        earners: vec![on_bridge(), node.clone()],
        ..Default::default()
    })
    .await;
    assert_eq!(seen.status(), "isolated", "{}", seen.report);
    for (key, value, held) in [
        (
            "CapAdd",
            json!(["cap_net_admin"]),
            "cashpilot-node (NET_ADMIN)",
        ),
        ("CapAdd", json!(["SYS_ADMIN"]), "cashpilot-node (SYS_ADMIN)"),
        (
            "Privileged",
            json!(true),
            "cashpilot-node (NET_ADMIN, SYS_ADMIN)",
        ),
    ] {
        node["HostConfig"] = json!({"NetworkMode": "host", key: value});
        let seen = check(Docker {
            earners: vec![on_bridge(), node.clone()],
            ..Default::default()
        })
        .await;
        assert_eq!(seen.status(), "exposed", "{held}");
        assert_eq!(seen.kinds(), ["net_admin_in_host_netns"]);
        assert!(seen.findings()[0].1.contains(held), "{}", seen.report);
    }
}

#[tokio::test]
async fn ipv6_is_named_as_not_tested() {
    let mut with_ipv6 = earner("honeygain", &[NET]);
    with_ipv6["NetworkSettings"]["Networks"][NET]["GlobalIPv6Address"] = json!("2001:db8:1:2::5");
    let enabled = json!({"Name": NET, "EnableIPv6": true});
    for (earners, network, names) in [
        (vec![earner("honeygain", &[NET])], enabled.clone(), NET),
        (
            vec![with_ipv6.clone()],
            json!({"Name": NET}),
            "cashpilot-honeygain",
        ),
        (vec![with_ipv6], enabled, "cashpilot-honeygain"),
    ] {
        let seen = check(Docker {
            earners,
            network,
            ..Default::default()
        })
        .await;
        assert_eq!(seen.kinds(), ["ipv6_not_tested"]);
        let detail = seen.findings()[0].1.to_owned();
        assert!(
            detail.contains("IPv4 only") && detail.contains(names),
            "{detail}"
        );
        assert_eq!(seen.report["findings"][0]["exposure"], false);
    }
}

/// A tunnel's own firewall drops every LAN address, so a probe from inside one would read
/// "isolated" whatever the bridge allows. Docker lists the newest first, so right after a
/// proxied copy is deployed its tunnel comes before every earner.
#[tokio::test]
async fn a_tunnel_is_never_the_earner_probed_from() {
    let mut tunnel = earner("tunnel-honeygain-p1", &[NET]);
    tunnel["Config"]["Labels"] =
        json!({"cashpilot.managed": "true", "cashpilot.role": "tunnel", "cashpilot.proxy": "1"});
    let seen = check(Docker {
        earners: vec![tunnel.clone(), earner("repocket", &[NET])],
        ..Default::default()
    })
    .await;
    assert_eq!(seen.report["tested_from"]["earner"], "cashpilot-repocket");
    assert_eq!(
        seen.docker().created[1]["HostConfig"]["NetworkMode"],
        "container:id-repocket"
    );

    let seen = check(Docker {
        earners: vec![tunnel],
        ..Default::default()
    })
    .await;
    assert_eq!(seen.report["tested_from"]["earner"], Value::Null);
    assert_eq!(seen.docker().created[1]["HostConfig"]["NetworkMode"], NET);

    // An earner on the isolated bridge is asked before one that is off it.
    let seen = check(Docker {
        earners: vec![earner("grass", &["bridge"]), earner("repocket", &[NET])],
        ..Default::default()
    })
    .await;
    assert_eq!(seen.report["tested_from"]["earner"], "cashpilot-repocket");
}

#[tokio::test]
async fn an_earner_with_a_blocked_resolver_is_named() {
    let old = earner("old", &[NET]);
    let mut redeployed = earner("new", &[NET]);
    redeployed["HostConfig"]["Dns"] = json!(["1.1.1.1"]);
    let seen = check(Docker {
        earners: vec![old, redeployed],
        control: vec![open("overlay", TAILSCALE_DNS, 53)],
        resolvers: vec!["127.0.0.53", TAILSCALE_DNS],
        ..Default::default()
    })
    .await;
    assert_eq!(seen.status(), "isolated", "slow lookups are no exposure");
    assert_eq!(seen.kinds(), ["dns_blocked_resolver"]);
    let detail = seen.findings()[0].1.to_owned();
    assert!(
        detail.contains("cashpilot-old (100.100.100.100)"),
        "{detail}"
    );
    assert!(!detail.contains("cashpilot-new"), "{detail}");
}

#[test]
fn the_dashboard_is_a_target_where_the_worker_finds_it() {
    let at = |url: &str| -> Vec<(String, String)> {
        dashboard_targets(url)
            .iter()
            .map(|t| {
                let port = t["port"].as_u64().unwrap() as u16;
                (
                    t["group"].as_str().unwrap().to_owned(),
                    format_address(t["host"].as_str().unwrap(), port),
                )
            })
            .collect()
    };
    let one = |group: &str, address: &str| vec![(group.to_owned(), address.to_owned())];
    assert_eq!(
        at("http://192.168.1.5:8080"),
        one("lan", "192.168.1.5:8080")
    );
    assert_eq!(at(" https://192.168.1.5/x "), one("lan", "192.168.1.5:443"));
    assert_eq!(at("http://100.70.1.2"), one("overlay", "100.70.1.2:80"));
    // On the host these would mean the host itself.
    for none in [
        "",
        "not a url",
        "http://127.0.0.1:8080",
        "http://0.0.0.0",
        "http://[::1]",
    ] {
        assert!(at(none).is_empty(), "{none}");
    }
}

/// A node with its own firewall for its customers (Mysterium).
async fn node_with_chain(chain: &'static str) -> Checked {
    check(Docker {
        earners: vec![earner("honeygain", &[NET]), earner("mysterium", &[NET])],
        chain,
        ..Default::default()
    })
    .await
}

#[tokio::test]
async fn a_range_the_node_leaves_open_to_its_customers_is_exposed() {
    let seen = node_with_chain(
        "-N MYST
-A MYST -d 10.0.0.0/8 -j DNAT --to-destination 240.0.0.1
-A MYST -d 172.16.0.0/12 -j DNAT --to-destination 240.0.0.1:0
-A MYST -d 192.168.0.0/16 -j DNAT --to-destination 240.0.0.10
-A MYST -d 127.0.0.0/8 -j DNAT --to-destination 240.0.0.1
",
    )
    .await;
    assert_eq!(seen.status(), "exposed");
    assert_eq!(seen.kinds(), ["node_firewall_unprotected"]);
    let node = &seen.report["node_firewall"];
    assert_eq!(node["service"], "MystNodes");
    assert_eq!(node["container"], "cashpilot-mysterium");
    // 240.0.0.10 is another address than 240.0.0.1.
    assert_eq!(
        node["missing"],
        json!(["192.168.0.0/16", "100.64.0.0/10", "169.254.0.0/16"])
    );
    assert!(seen.findings()[0].1.contains("100.64.0.0/10"));
    {
        let docker = seen.docker();
        let [command] = docker.commands.as_slice() else {
            panic!("{:?}", docker.commands);
        };
        assert!(command.contains("-S MYST"), "{command}");
        for write in ["-A ", "-I ", "-F ", "-D "] {
            assert!(!command.contains(write), "{command}");
        }
    }

    // The node writes the chain when a session starts. Before that, nobody can tell.
    let seen = node_with_chain("").await;
    assert_eq!(seen.report["node_firewall"]["readable"], false);
    assert!(
        seen.report["node_firewall"]["detail"]
            .as_str()
            .unwrap()
            .contains("run the check again")
    );
    assert!(seen.kinds().is_empty(), "{}", seen.report);
}

/// The chain goes into a shell command, so a catalog entry that is no chain name is not run.
#[tokio::test]
async fn a_firewall_entry_that_does_not_parse_is_never_run() {
    let bundled = crate::state::bundled_catalog();
    let mysterium = bundled.get("mysterium").unwrap().data().clone();
    let declared = |chain: &str, blackhole: &str| {
        let mut entry = mysterium.clone();
        entry.as_object_mut().unwrap().remove("rating");
        entry["docker"]["node_firewall"]["chain"] = json!(chain);
        entry["docker"]["node_firewall"]["blackhole"] = json!(blackhole);
        // JSON is YAML too.
        let text = entry.to_string();
        let file = std::path::PathBuf::from("bandwidth/mysterium.yml");
        let Ok(catalog) = Catalog::load_entries([(file, text.as_bytes())], None) else {
            return 0;
        };
        let client = DockerClient::new(DockerEndpoint::Tcp {
            host: "127.0.0.1".to_owned(),
            port: 9,
        });
        let auth = WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "box".to_owned(),
            worker_url: String::new(),
        };
        let mut state = WorkerState::new(auth, client);
        state.catalog = Arc::new(catalog);
        node_firewalls(&state).len()
    };
    assert_eq!(declared("NODE-FW", "240.0.0.9"), 1);
    for (chain, blackhole) in [
        ("MYST; reboot", "240.0.0.1"),
        ("$(id)", "240.0.0.1"),
        ("", "240.0.0.1"),
        ("MYST", "not-an-address"),
    ] {
        assert_eq!(declared(chain, blackhole), 0, "{chain:?} {blackhole:?}");
    }
}

/// The command that reads the chain, with the real `sh` and fake iptables. Asking the legacy
/// backend for a nat table the host does not have would load its kernel module there. A hung
/// iptables would hold the check, so each call runs under `timeout` where the image has it.
#[test]
fn the_chain_is_read_from_the_backends_that_have_it() {
    let read = |legacy_nat: bool, default: &str, with_timeout: bool| {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let program = |name: &str, body: String| {
            let path = bin.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let (calls, timed) = (dir.path().join("calls"), dir.path().join("timed"));
        for name in ["iptables-nft", "iptables-legacy", "iptables"] {
            let version =
                format!("[ \"$1\" = -V ] && {{ echo 'iptables v1.8.9 ({default})'; exit 0; }}\n");
            program(
                name,
                format!("{version}echo {name} >> {}\n", calls.display()),
            );
        }
        if with_timeout {
            program(
                "timeout",
                format!(
                    "[ \"$1\" = 5 ] || exit 99\nshift\necho $1 >> {}\nexec \"$@\"\n",
                    timed.display()
                ),
            );
        }
        let grep = ["/usr/bin/grep", "/bin/grep"]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists())
            .unwrap();
        std::os::unix::fs::symlink(grep, bin.join("grep")).unwrap();
        let tables = dir.path().join("ip_tables_names");
        std::fs::write(
            &tables,
            if legacy_nat {
                "filter\nnat\n"
            } else {
                "filter\n"
            },
        )
        .unwrap();
        let command = chain_read_cmd("MYST").replace(IPT_NAMES, tables.to_str().unwrap());
        std::process::Command::new("/bin/sh")
            .args(["-c", &command])
            .env_clear()
            .env("PATH", &bin)
            .status()
            .unwrap();
        let lines = |path: &std::path::Path| -> Vec<String> {
            std::fs::read_to_string(path)
                .unwrap_or_default()
                .lines()
                .map(ToOwned::to_owned)
                .collect()
        };
        (lines(&calls), lines(&timed))
    };
    let all = ["iptables-nft", "iptables-legacy", "iptables"];
    assert_eq!(read(false, "legacy", true).0, ["iptables-nft"]);
    assert_eq!(
        read(false, "nf_tables", true).0,
        ["iptables-nft", "iptables"]
    );
    let (calls, timed) = read(true, "legacy", true);
    assert_eq!(calls, all);
    assert_eq!(timed, all);
    let (calls, timed) = read(true, "legacy", false);
    assert_eq!(calls, all);
    assert!(timed.is_empty());
}

#[tokio::test]
async fn the_report_is_in_the_language_of_the_dashboard() {
    let exposed = || Docker {
        reaches: vec!["192.168.1.1:80", INTERNET],
        ..Default::default()
    };
    let seen = crate::i18n::with_locale("es", check(exposed())).await;
    assert_eq!(seen.report["groups"][0]["label"], "Tu LAN");
    assert!(
        seen.findings()[0].1.starts_with("Tu LAN: "),
        "{}",
        seen.report
    );

    let unknown = Docker {
        knows_itself: false,
        ..Default::default()
    };
    let seen = crate::i18n::with_locale("es", check(unknown)).await;
    assert!(
        seen.reason().starts_with("El worker no encuentra"),
        "{}",
        seen.reason()
    );
}

/// The dashboard waits 120 s for the answer (`worker_routes.rs` in the server).
#[test]
fn both_probes_fit_in_the_time_the_dashboard_waits() {
    assert!(2 * (PROBE_TIMEOUT + DOCKER_TIMEOUT) < Duration::from_secs(120));
    assert!(DOCKER_TIMEOUT < PROBE_TIMEOUT);
}

/// The node's own default list leaves out carrier NAT and the metadata address.
#[test]
fn mysterium_blocks_every_private_range_for_its_customers() {
    let bundled = crate::state::bundled_catalog();
    let command = bundled.get("mysterium").unwrap().data()["docker"]["command"].clone();
    let (global, _) = command.as_str().unwrap().split_once(" service ").unwrap();
    let ranges = global
        .split_whitespace()
        .find_map(|word| word.strip_prefix("--firewall.protected.networks="))
        .expect("a global flag comes before `service`");
    for range in [
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "127.0.0.0/8",
        "100.64.0.0/10",
        "169.254.0.0/16",
    ] {
        assert!(ranges.split(',').any(|r| r == range), "{range} is missing");
    }
}
