//! End-to-end tests for the LAN fence, fence guard, isolation check, and CLI helpers
//! (`fence-helper` and `isolation-probe`).
#![cfg(unix)]
#![cfg(unix)]

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, atomic::Ordering};
use std::time::Duration;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{delete, get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_lan_fence::{BRIDGE_INTERFACE, NETWORK_LABEL, NETWORK_LABEL_VALUE, NETWORK_NAME};
use cashpilot_worker::{
    WorkerAuthConfig, WorkerState, build_worker_router_with_state, heartbeat, lan_fence,
};
use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const TEST_KEY: &str = "test-fence-key";

fn docker_mux_frame(stream: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.push(stream);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn worker_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cashpilot-worker")
}

// ---------------------------------------------------------------------------
// 1. CLI helper subcommand tests against fake nft / iptables-legacy
// ---------------------------------------------------------------------------

const FAKE_NFT: &str = r#"#!/bin/sh
store="$FAKE_NFT_DIR/table"
case "$1 $2" in
  "list tables") exit 0 ;;
  "list table") [ -f "$store" ] && cat "$store" && exit 0; exit 1 ;;
  "-f -") echo x >> "$FAKE_NFT_DIR/writes"; sed 's/counter /counter packets 0 bytes 0 /' > "$store"; exit 0 ;;
esac
exit 2
"#;

const FAKE_IPT: &str = r#"#!/bin/sh
d="$FAKE_NFT_DIR/ipt"; mkdir -p "$d"
op=""; chain=""; hook=""; name=""; target=""
while [ $# -gt 0 ]; do
  case "$1" in
    -w) ;;
    -t) shift ;;
    -N|-F|-L) op="$1"; chain="$2"; shift ;;
    -A) op="-A"; chain="$2"; shift ;;
    -C|-I) op="$1"; hook="$2"; shift ;;
    --comment) name="$2"; shift ;;
    -j) target="$2"; shift ;;
  esac
  shift
done
case "$op" in
  -N) [ -f "$d/chain-$chain" ] && exit 1; : > "$d/chain-$chain" ;;
  -F) : > "$d/chain-$chain" ;;
  -A) echo "       0        0 $target  0 -- * * 0.0.0.0/0 0.0.0.0/0 /* $name */" >> "$d/chain-$chain" ;;
  -I) touch "$d/jump-$hook-$target" ;;
  -C) [ -f "$d/jump-$hook-$target" ] || exit 1 ;;
  -L) [ -f "$d/chain-$chain" ] || exit 1; echo "Chain $chain"; cat "$d/chain-$chain" ;;
esac
exit 0
"#;

const FAKE_IPT_RESTORE: &str = r#"#!/bin/sh
set -e
d="$FAKE_NFT_DIR/ipt"; mkdir -p "$d"
stage="$d/stage.$$"; mkdir -p "$stage"
trap 'rm -rf "$stage"' EXIT
committed=0
while IFS= read -r line; do
  case "$line" in
    ""|\#*) ;;
    \*mangle|\*nat) ;;
    :*)
      chain=$(printf '%s\n' "$line" | sed 's/^:\([^ ]*\).*/\1/')
      if [ -f "$d/chain-$chain" ] && [ ! -f "$stage/chain-$chain" ]; then
        cp "$d/chain-$chain" "$stage/chain-$chain"
      elif [ ! -f "$stage/chain-$chain" ]; then
        : > "$stage/chain-$chain"
      fi
      ;;
    "-F "*)
      chain=$(printf '%s\n' "$line" | sed 's/^-F //')
      : > "$stage/chain-$chain"
      ;;
    "-A "*)
      chain=$(printf '%s\n' "$line" | awk '{print $2}')
      name=$(printf '%s\n' "$line" | sed -n 's/.*--comment \([^ ]*\).*/\1/p')
      target=$(printf '%s\n' "$line" | sed -n 's/.*-j \([^ ]*\).*/\1/p')
      echo "       0        0 $target  0 -- * * 0.0.0.0/0 0.0.0.0/0 /* $name */" >> "$stage/chain-$chain"
      ;;
    COMMIT)
      for f in "$stage"/chain-*; do
        [ -f "$f" ] && mv "$f" "$d/$(basename "$f")"
      done
      committed=1
      ;;
    *)
      echo "bad restore line: $line" >&2
      exit 2
      ;;
  esac
done
[ "$committed" -eq 1 ] || exit 2
exit 0
"#;

const ROUTE_FIXTURE: &str = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
eth0\t00000000\t0171A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0
eth0\t0071A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
ens3\t007100CB\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
";

fn setup_fake_tools(dir: &Path) -> std::path::PathBuf {
    let bin_dir = dir.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    for (name, body) in [
        ("nft", FAKE_NFT),
        ("iptables-legacy", FAKE_IPT),
        ("ip6tables-legacy", FAKE_IPT),
        ("iptables-legacy-restore", FAKE_IPT_RESTORE),
        ("ip6tables-legacy-restore", FAKE_IPT_RESTORE),
    ] {
        let path = bin_dir.join(name);
        std::fs::write(&path, body).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
    }
    std::fs::create_dir_all(dir.join("ipv6")).unwrap();
    std::fs::write(
        dir.join("if_inet6"),
        "fe80000000000000a8c1abfffe010203 0c 40 20 80  cp-isolated\n",
    )
    .unwrap();
    bin_dir
}

fn run_fence_helper(
    dir: &Path,
    action: &str,
    extra_env: &[(&str, &str)],
    route_text: Option<&str>,
    ipv6: bool,
) -> Value {
    let bin_dir = setup_fake_tools(dir);
    let route_file = dir.join("route");
    if let Some(text) = route_text {
        std::fs::write(&route_file, text).unwrap();
    } else {
        let _ = std::fs::remove_file(&route_file);
    }
    let path_env = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut cmd = Command::new(worker_bin());
    cmd.args(["fence-helper", action])
        .env("PATH", path_env)
        .env("FAKE_NFT_DIR", dir)
        .env("FENCE_IFACE", BRIDGE_INTERFACE)
        .env("FENCE_SUBNET", "172.18.0.0/16")
        .env("FENCE_FILTER", "1")
        .env("FENCE_BACKEND", "auto")
        .env("FENCE_EGRESS", "")
        .env("FENCE_EXITS", "")
        .env("FENCE_EXITS_COMPLETE", "1")
        .env("FENCE_TUNNELS", "")
        .env("FENCE_PROC_ROUTE", &route_file)
        .env(
            "FENCE_PROC_IPV6",
            dir.join(if ipv6 { "ipv6" } else { "no-ipv6" }),
        )
        .env("FENCE_PROC_IF_INET6", dir.join("if_inet6"));
    for &(k, v) in extra_env {
        cmd.env(k, v);
    }
    let output = cmd.output().expect("spawn fence-helper");
    assert!(
        output.status.success(),
        "fence-helper failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("valid JSON from fence-helper")
}

#[test]
fn fence_helper_nft_idempotent_restore_and_second_subnet() {
    let tmp = tempfile::tempdir().unwrap();
    let base_route = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\neth0\t0071A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\n";

    // Read before apply: not present, never writes.
    let before = run_fence_helper(tmp.path(), "read", &[], Some(base_route), false);
    assert_eq!(before["present"], false);
    assert_eq!(before["matches"], false);
    assert!(!tmp.path().join("writes").exists());

    // First apply writes once.
    let first = run_fence_helper(tmp.path(), "apply", &[], Some(base_route), false);
    assert_eq!(first["ok"], true);
    assert_eq!(first["changed"], true);
    assert_eq!(first["matches"], true);
    assert_eq!(first["backend"], "nft");

    // Second apply is a no-op (keeps counters).
    let second = run_fence_helper(tmp.path(), "apply", &[], Some(base_route), false);
    assert_eq!(second["ok"], true);
    assert_eq!(second["changed"], false);
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("writes"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    // Delete a rule -> read sees matches: false -> apply restores it.
    let table_path = tmp.path().join("table");
    let pruned: String = std::fs::read_to_string(&table_path)
        .unwrap()
        .lines()
        .filter(|l| !l.contains("rfc1918-192"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&table_path, pruned).unwrap();
    assert_eq!(
        run_fence_helper(tmp.path(), "read", &[], Some(base_route), false)["matches"],
        false
    );
    let restored = run_fence_helper(tmp.path(), "apply", &[], Some(base_route), false);
    assert_eq!(restored["changed"], true);
    assert_eq!(restored["matches"], true);

    // Network recreated with a second subnet rewrites the table.
    let new_sub = run_fence_helper(
        tmp.path(),
        "apply",
        &[("FENCE_SUBNET", "172.19.0.0/16")],
        Some(base_route),
        false,
    );
    assert_eq!(new_sub["changed"], true);
    assert_eq!(new_sub["matches"], true);
    assert!(
        std::fs::read_to_string(&table_path)
            .unwrap()
            .contains("ip saddr 172.19.0.0/16")
    );
}

#[test]
fn fence_helper_unreadable_routes_exits_ipv6_tunnels_and_legacy_jump() {
    let tmp = tempfile::tempdir().unwrap();

    // Connected public subnet added, then unreadable route leaves table intact.
    let first = run_fence_helper(tmp.path(), "apply", &[], Some(ROUTE_FIXTURE), true);
    assert_eq!(first["ok"], true);
    assert_eq!(first["ipv6"], true);
    assert_eq!(first["bridge_ipv6"], "fe80::a8c1:abff:fe01:203");
    assert!(first["counters"].get("connected-203.0.113.0/24").is_some());
    assert!(first["counters"].get("ipv6-forward").is_some());
    assert!(first["counters"].get("ipv6-host").is_some());

    let bad = run_fence_helper(tmp.path(), "apply", &[], None, true);
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["changed"], false);
    assert!(
        bad["error"]
            .as_str()
            .unwrap_or("")
            .contains("could not read the host's routes")
    );

    // Reduce (filtered=0) does not need routes and keeps only masquerade.
    let reduced = run_fence_helper(tmp.path(), "apply", &[("FENCE_FILTER", "0")], None, false);
    assert_eq!(reduced["ok"], true);
    assert_eq!(reduced["matches"], true);
    let keys: Vec<&String> = reduced["counters"].as_object().unwrap().keys().collect();
    assert_eq!(keys, vec!["masquerade-172.18.0.0/16"]);

    // Exits, incomplete list keeps existing egress drops, tunnels work.
    let with_exits = run_fence_helper(
        tmp.path(),
        "apply",
        &[
            ("FENCE_EGRESS", "81.61.1.9"),
            ("FENCE_EXITS", "88.1.2.3"),
            (
                "FENCE_TUNNELS",
                "172.18.0.5:udp,172.18.0.6:tcp:88.1.2.3:1080,172.18.0.7:udp:88.1.2.3:51820",
            ),
        ],
        Some(ROUTE_FIXTURE),
        false,
    );
    assert_eq!(with_exits["ok"], true);
    assert!(with_exits["counters"].get("egress-81.61.1.9").is_some());
    assert!(with_exits["counters"].get("egress-88.1.2.3").is_some());
    assert!(
        with_exits["counters"]
            .get("tunnel-172.18.0.5-81.61.1.9-udp")
            .is_some()
    );
    assert!(
        with_exits["counters"]
            .get("tunnel-172.18.0.6-88.1.2.3-tcp1080")
            .is_some()
    );
    assert!(
        with_exits["counters"]
            .get("tunnel-172.18.0.7-88.1.2.3-udp51820")
            .is_some()
    );

    let incomplete = run_fence_helper(
        tmp.path(),
        "apply",
        &[
            ("FENCE_EGRESS", "81.61.1.9"),
            ("FENCE_EXITS", ""),
            ("FENCE_EXITS_COMPLETE", "0"),
        ],
        Some(ROUTE_FIXTURE),
        false,
    );
    assert!(incomplete["counters"].get("egress-88.1.2.3").is_some());

    // Legacy backend restores a lost FORWARD jump.
    let leg = run_fence_helper(
        tmp.path(),
        "apply",
        &[("FENCE_BACKEND", "legacy")],
        Some(ROUTE_FIXTURE),
        false,
    );
    assert_eq!(leg["ok"], true);
    assert_eq!(leg["backend"], "legacy");
    assert_eq!(leg["matches"], true);
    std::fs::remove_file(tmp.path().join("ipt/jump-FORWARD-CP-FWD")).unwrap();
    assert_eq!(
        run_fence_helper(
            tmp.path(),
            "read",
            &[("FENCE_BACKEND", "legacy")],
            Some(ROUTE_FIXTURE),
            false,
        )["matches"],
        false
    );
    let leg2 = run_fence_helper(
        tmp.path(),
        "apply",
        &[("FENCE_BACKEND", "legacy")],
        Some(ROUTE_FIXTURE),
        false,
    );
    assert_eq!(leg2["changed"], true);
    assert_eq!(leg2["matches"], true);
}

#[test]
fn isolation_probe_test_subcommand_connects_to_open_port_and_refuses_closed() {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let open_port = listener.local_addr().unwrap().port();
    let closed_listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let targets = json!([
        {"group": "host", "host": "127.0.0.1", "port": open_port, "label": "open"},
        {"group": "host", "host": "127.0.0.1", "port": closed_port, "label": "closed"},
        {"group": "fence", "host": "127.0.0.1", "port": closed_port, "label": "refused_counts", "refused": true},
    ]);
    let output = Command::new(worker_bin())
        .args(["isolation-probe", "test"])
        .env("PROBE_TARGETS", targets.to_string())
        .output()
        .expect("spawn isolation-probe");
    assert!(output.status.success());
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["results"], json!([true, false, true]));
    drop(listener);
}

// Linux only, where earners run. macOS sends a link-local address through its default
// interface when it has one, and accepts an interface name it does not know.
#[cfg(target_os = "linux")]
#[test]
fn isolation_probe_says_null_for_a_target_it_cannot_send_to() {
    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = listener.local_addr().unwrap().port();
    drop(listener);
    let targets = json!([
        {"group": "host", "host": "127.0.0.1", "port": closed_port, "label": "closed"},
        // A link-local address with no interface: the kernel has nowhere to send it.
        {"group": "host", "host": "fe80::1", "port": 9, "label": "no scope"},
        {"group": "fence", "host": "fe80::1%cpnosuchif9", "port": 9, "label": "lost", "refused": true},
    ]);
    let output = Command::new(worker_bin())
        .args(["isolation-probe", "test"])
        .env("PROBE_TARGETS", targets.to_string())
        .output()
        .expect("spawn isolation-probe");
    assert!(output.status.success());
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["results"], json!([false, null, null]));
}

// ---------------------------------------------------------------------------
// 2. Mock Docker server for live HTTP + guard + deploy + resilience tests
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MockDockerState {
    is_podman: bool,
    networks: BTreeMap<String, Value>,
    containers: BTreeMap<String, Value>,
    helper_read_results: Vec<Value>,
    helper_apply_results: Vec<Value>,
    helper_exit_code: i64,
    helper_stderr: String,
    helper_hang_ms: u64,
    probe_discover_result: Option<Value>,
    probe_test_results: Option<Value>,
    probe_delay_ms: u64,
    start_calls: Vec<String>,
    stop_calls: Vec<String>,
    delete_calls: Vec<String>,
    create_calls: Vec<(String, Value)>,
    disconnect_calls: Vec<(String, String)>,
    connect_calls: Vec<(String, String)>,
    next_id: usize,
}

impl MockDockerState {
    fn with_managed_network(subnet: &str) -> Self {
        let mut s = Self::default();
        s.networks.insert(
            NETWORK_NAME.to_owned(),
            json!({
                "Id": "net-cp-iso-1",
                "Name": NETWORK_NAME,
                "Driver": "bridge",
                "Options": {
                    "com.docker.network.bridge.name": BRIDGE_INTERFACE,
                    "com.docker.network.bridge.enable_ip_masquerade": "false",
                    "com.docker.network.bridge.enable_icc": "false",
                },
                "Labels": { NETWORK_LABEL: NETWORK_LABEL_VALUE },
                "IPAM": { "Config": [{ "Subnet": subnet, "Gateway": "172.18.0.1" }] },
                "Containers": {},
            }),
        );
        s.containers.insert(
            "cashpilot-worker".to_owned(),
            json!({
                "Id": "0000000000000000000000000000000000000000000000000000000000000001",
                "Name": "/cashpilot-worker",
                "Image": "drumsergio/cashpilot-worker:test",
                "State": { "Status": "running", "Running": true },
                "Config": { "Labels": {} },
                "HostConfig": { "NetworkMode": "bridge" },
                "NetworkSettings": { "Networks": {} },
            }),
        );
        s
    }

    fn add_mysterium(&mut self, running: bool, network_mode: &str) {
        let pinned_img = cashpilot_worker::catalog::load(None)
            .get("mysterium")
            .and_then(|s| s.data().pointer("/docker/image").and_then(Value::as_str))
            .unwrap_or("mysteriumnetwork/myst:latest")
            .to_owned();
        let mut nets = serde_json::Map::new();
        nets.insert(
            network_mode.to_owned(),
            json!({ "NetworkID": "net-cp-iso-1", "IPAddress": "172.18.0.10" }),
        );
        let mut bindings = serde_json::Map::new();
        bindings.insert(
            "4449/tcp".into(),
            json!([{"HostIp": "127.0.0.1", "HostPort": "4449"}]),
        );
        for p in 50000..=50002 {
            bindings.insert(format!("{p}/udp"), json!([{"HostPort": p.to_string()}]));
        }
        let c = json!({
            "Id": "myst-id-1",
            "Name": "/cashpilot-mysterium",
            "Names": ["/cashpilot-mysterium"],
            "Image": pinned_img,
            "State": {
                "Status": if running { "running" } else { "exited" },
                "Running": running,
            },
            "Labels": {
                "cashpilot.managed": "true",
                "cashpilot.service": "mysterium",
            },
            "Config": {
                "Image": pinned_img,
                "Env": ["MYST_UDP_PORTS=50000:50002"],
                "Labels": {
                    "cashpilot.managed": "true",
                    "cashpilot.service": "mysterium",
                },
            },
            "HostConfig": {
                "NetworkMode": network_mode,
                "Privileged": false,
                "CapAdd": ["NET_ADMIN"],
                "RestartPolicy": { "Name": "no" },
                "PortBindings": bindings,
            },
            "NetworkSettings": {
                "Networks": nets,
            },
        });
        self.containers
            .insert("cashpilot-mysterium".into(), c.clone());
        self.containers.insert("myst-id-1".into(), c);
    }
}

async fn spawn_mock_docker(mock: Arc<Mutex<MockDockerState>>) -> SocketAddr {
    let app = Router::new()
        .route("/_ping", get(|| async { "OK" }))
        .route(
            "/version",
            get(|State(m): State<Arc<Mutex<MockDockerState>>>| async move {
                let st = m.lock().unwrap();
                if st.is_podman {
                    Json(json!({
                        "ApiVersion": "1.44",
                        "Platform": {"Name": "linux/arm64"},
                        "Components": [{"Name": "Podman Engine", "Version": "5.0"}]
                    }))
                } else {
                    Json(json!({
                        "ApiVersion": "1.44",
                        "Platform": {"Name": "Docker Engine - Community"},
                        "Components": []
                    }))
                }
            }),
        )
        .route(
            "/networks",
            get(|State(m): State<Arc<Mutex<MockDockerState>>>, Query(q): Query<BTreeMap<String, String>>| async move {
                let st = m.lock().unwrap();
                let filter_label = q.get("filters").and_then(|f| {
                    serde_json::from_str::<Value>(f).ok()?.pointer("/label/0")?.as_str().map(ToOwned::to_owned)
                });
                let list: Vec<Value> = st
                    .networks
                    .values()
                    .filter(|n| {
                        if let Some(ref want) = filter_label
                            && let Some((k, v)) = want.split_once('=')
                        {
                            return n.pointer(&format!("/Labels/{k}")).and_then(Value::as_str) == Some(v);
                        }
                        true
                    })
                    .cloned()
                    .collect();
                Json(Value::Array(list))
            }),
        )
        .route(
            "/networks/create",
            post(|State(m): State<Arc<Mutex<MockDockerState>>>, Json(body): Json<Value>| async move {
                let mut st = m.lock().unwrap();
                let name = body["Name"].as_str().unwrap_or(NETWORK_NAME).to_owned();
                let id = format!("net-created-{}", st.next_id);
                st.next_id += 1;
                let net = json!({
                    "Id": id,
                    "Name": name,
                    "Driver": body["Driver"],
                    "Options": body["Options"],
                    "Labels": body["Labels"],
                    "IPAM": { "Config": [{ "Subnet": "172.18.0.0/16", "Gateway": "172.18.0.1" }] },
                    "Containers": {},
                });
                st.networks.insert(name, net);
                (StatusCode::CREATED, Json(json!({ "Id": id })))
            }),
        )
        .route(
            "/networks/{id}",
            get(|State(m): State<Arc<Mutex<MockDockerState>>>, AxumPath(id): AxumPath<String>| async move {
                let st = m.lock().unwrap();
                if let Some(net) = st.networks.get(&id).or_else(|| {
                    st.networks.values().find(|n| n["Id"].as_str() == Some(id.as_str()))
                }) {
                    (StatusCode::OK, Json(net.clone())).into_response()
                } else {
                    (StatusCode::NOT_FOUND, Json(json!({"message": "no such network"}))).into_response()
                }
            })
            .delete(|State(m): State<Arc<Mutex<MockDockerState>>>, AxumPath(id): AxumPath<String>| async move {
                let mut st = m.lock().unwrap();
                st.networks.retain(|k, v| k != &id && v["Id"].as_str() != Some(id.as_str()));
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/networks/{id}/disconnect",
            post(|State(m): State<Arc<Mutex<MockDockerState>>>, AxumPath(id): AxumPath<String>, Json(body): Json<Value>| async move {
                let mut st = m.lock().unwrap();
                st.disconnect_calls.push((id, body["Container"].as_str().unwrap_or("").to_owned()));
                StatusCode::OK
            }),
        )
        .route(
            "/networks/{id}/connect",
            post(|State(m): State<Arc<Mutex<MockDockerState>>>, AxumPath(id): AxumPath<String>, Json(body): Json<Value>| async move {
                let mut st = m.lock().unwrap();
                st.connect_calls.push((id, body["Container"].as_str().unwrap_or("").to_owned()));
                StatusCode::OK
            }),
        )
        .route(
            "/containers/json",
            get(|State(m): State<Arc<Mutex<MockDockerState>>>, Query(q): Query<BTreeMap<String, String>>| async move {
                let st = m.lock().unwrap();
                let all = q.get("all").is_some_and(|v| v == "1" || v == "true");
                let mut seen = std::collections::BTreeSet::new();
                let mut out = Vec::new();
                for c in st.containers.values() {
                    let cid = c["Id"].as_str().unwrap_or("").to_owned();
                    if !seen.insert(cid) {
                        continue;
                    }
                    if c.pointer("/Labels/cashpilot.managed").and_then(Value::as_str) != Some("true") {
                        continue;
                    }
                    let running = c.pointer("/State/Running").and_then(Value::as_bool).unwrap_or(false);
                    if !all && !running {
                        continue;
                    }
                    let status = c
                        .pointer("/State/Status")
                        .and_then(Value::as_str)
                        .unwrap_or("exited");
                    let labels = c
                        .pointer("/Config/Labels")
                        .or_else(|| c.get("Labels"))
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let net_mode = c
                        .pointer("/HostConfig/NetworkMode")
                        .and_then(Value::as_str)
                        .unwrap_or("bridge");
                    let networks = c
                        .pointer("/NetworkSettings/Networks")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let name = c.get("Name").and_then(Value::as_str).unwrap_or("");
                    // Match real Docker's /containers/json short summary (no CapAdd, Privileged, Dns, Config).
                    let item = json!({
                        "Id": c["Id"],
                        "Names": [name],
                        "Image": c.pointer("/Config/Image").or_else(|| c.get("Image")).cloned().unwrap_or(Value::Null),
                        "State": status,
                        "Labels": labels,
                        "HostConfig": { "NetworkMode": net_mode },
                        "NetworkSettings": { "Networks": networks },
                        "Mounts": [],
                        "Ports": [],
                    });
                    out.push(item);
                }
                Json(Value::Array(out))
            }),
        )
        .route(
            "/containers/create",
            post(|State(m): State<Arc<Mutex<MockDockerState>>>, Query(q): Query<BTreeMap<String, String>>, Json(body): Json<Value>| async move {
                let mut st = m.lock().unwrap();
                let name = q.get("name").cloned().unwrap_or_default();
                let id = format!("cid-{}-{}", name, st.next_id);
                st.next_id += 1;
                st.create_calls.push((name.clone(), body.clone()));
                let rec = json!({
                    "Id": id,
                    "Name": format!("/{name}"),
                    "Image": body["Image"],
                    "Cmd": body["Cmd"],
                    "Env": body["Env"],
                    "State": { "Status": "created", "Running": false },
                    "Config": {
                        "Image": body["Image"],
                        "Labels": body["Labels"],
                        "Env": body["Env"],
                    },
                    "HostConfig": body["HostConfig"],
                    "NetworkSettings": {
                        "Networks": {
                            NETWORK_NAME: { "NetworkID": "net-cp-iso-1", "IPAddress": "172.18.0.99" }
                        }
                    }
                });
                st.containers.insert(id.clone(), rec.clone());
                st.containers.insert(name, rec);
                (StatusCode::CREATED, Json(json!({ "Id": id })))
            }),
        )
        .route(
            "/containers/{id}/json",
            get(|State(m): State<Arc<Mutex<MockDockerState>>>, AxumPath(id): AxumPath<String>| async move {
                let st = m.lock().unwrap();
                if let Some(c) = st.containers.get(&id) {
                    (StatusCode::OK, Json(c.clone())).into_response()
                } else {
                    (StatusCode::NOT_FOUND, Json(json!({"message": "No such container"}))).into_response()
                }
            }),
        )
        .route(
            "/containers/{id}/start",
            post(|State(m): State<Arc<Mutex<MockDockerState>>>, AxumPath(id): AxumPath<String>| async move {
                let mut st = m.lock().unwrap();
                st.start_calls.push(id.clone());
                if let Some(c) = st.containers.get_mut(&id) {
                    c["State"]["Running"] = json!(true);
                    c["State"]["Status"] = json!("running");
                }
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/containers/{id}/stop",
            post(|State(m): State<Arc<Mutex<MockDockerState>>>, AxumPath(id): AxumPath<String>| async move {
                let mut st = m.lock().unwrap();
                st.stop_calls.push(id.clone());
                for c in st.containers.values_mut() {
                    if c["Id"].as_str() == Some(id.as_str()) {
                        c["State"]["Running"] = json!(false);
                        c["State"]["Status"] = json!("exited");
                    }
                }
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/containers/{id}/restart",
            post(|State(m): State<Arc<Mutex<MockDockerState>>>, AxumPath(id): AxumPath<String>| async move {
                let mut st = m.lock().unwrap();
                st.start_calls.push(format!("restart:{id}"));
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/containers/{id}/wait",
            post(|State(m): State<Arc<Mutex<MockDockerState>>>, AxumPath(id): AxumPath<String>| async move {
                let (hang_ms, probe_delay_ms, exit_code) = {
                    let st = m.lock().unwrap();
                    let is_helper = id.contains("cashpilot-fence");
                    (
                        if is_helper { st.helper_hang_ms } else { 0 },
                        if !is_helper { st.probe_delay_ms } else { 0 },
                        if is_helper { st.helper_exit_code } else { 0 },
                    )
                };
                if hang_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(hang_ms)).await;
                }
                if probe_delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(probe_delay_ms)).await;
                }
                Json(json!({ "StatusCode": exit_code }))
            }),
        )
        .route(
            "/containers/{id}/logs",
            get(|State(m): State<Arc<Mutex<MockDockerState>>>, AxumPath(id): AxumPath<String>, Query(q): Query<BTreeMap<String, String>>| async move {
                let mut st = m.lock().unwrap();
                if q.get("stderr").map(String::as_str) == Some("1")
                    && q.get("stdout").map(String::as_str) == Some("0")
                {
                    let err = st.helper_stderr.clone();
                    return docker_mux_frame(2, err.as_bytes());
                }
                let cmd = st
                    .containers
                    .get(&id)
                    .and_then(|c| c.pointer("/Cmd/0"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let payload = if id.contains("cashpilot-fence") {
                    if cmd == "read" {
                        if st.helper_read_results.len() > 1 {
                            st.helper_read_results.remove(0)
                        } else {
                            st.helper_read_results.first().cloned().unwrap_or_else(|| {
                                json!({"backend":"nft","ok":true,"present":true,"matches":true,"counters":{}})
                            })
                        }
                    } else if st.helper_apply_results.len() > 1 {
                        st.helper_apply_results.remove(0)
                    } else {
                        st.helper_apply_results.first().cloned().unwrap_or_else(|| {
                            json!({"backend":"nft","ok":true,"changed":true,"present":true,"matches":true,"counters":{"host":0}})
                        })
                    }
                } else if cmd == "discover" {
                    st.probe_discover_result.clone().unwrap_or_else(|| {
                        json!({"candidates":[],"resolvers":[],"addresses_left_out":[]})
                    })
                } else {
                    st.probe_test_results.clone().unwrap_or_else(|| json!({"results":[true]}))
                };
                let line = format!("{payload}\n");
                docker_mux_frame(1, line.as_bytes())
            }),
        )
        .route(
            "/containers/{id}",
            delete(|State(m): State<Arc<Mutex<MockDockerState>>>, AxumPath(id): AxumPath<String>| async move {
                let mut st = m.lock().unwrap();
                st.delete_calls.push(id.clone());
                st.containers.retain(|k, v| k != &id && v["Id"].as_str() != Some(id.as_str()));
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/images/{*rest}",
            get(|AxumPath(rest): AxumPath<String>| async move {
                Json(json!({
                    "Id": format!("sha256:image-{rest}"),
                    "Config": { "Entrypoint": ["/bin/myst"], "Cmd": [] }
                }))
            }),
        )
        .route(
            "/volumes/create",
            post(|Json(body): Json<Value>| async move {
                let name = body["Name"].as_str().unwrap_or("vol");
                (StatusCode::CREATED, Json(json!({ "Name": name, "Labels": {} })))
            }),
        )
        .route(
            "/volumes/{name}",
            get(|AxumPath(name): AxumPath<String>| async move {
                Json(json!({ "Name": name, "Labels": {} }))
            }),
        )
        .route(
            "/images/create",
            post(|| async { (StatusCode::OK, "{\"status\":\"ok\"}\n") }),
        )
        .with_state(mock);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

fn make_worker_state(docker_addr: SocketAddr, data_dir: &Path) -> Arc<WorkerState> {
    let docker = DockerClient::new(DockerEndpoint::Tcp {
        host: docker_addr.ip().to_string(),
        port: docker_addr.port(),
    });
    let auth = WorkerAuthConfig {
        worker_key: Some(Secret::new(TEST_KEY)),
        fleet_key: None,
        key_pending: false,
        worker_name: "box-fence-test".to_owned(),
        worker_url: "http://127.0.0.1:8081".to_owned(),
    };
    let mut st = WorkerState::new(auth, docker);
    st.data_dir = data_dir.to_path_buf();
    st.hostname = "cashpilot-worker".to_owned();
    st.helper_image = Some("drumsergio/cashpilot-worker:test".to_owned());
    st.fence.helper_timeout = Duration::from_millis(250);
    st.fence.helper_grace = Duration::from_millis(50);
    st.fence.helper_poll = Duration::from_millis(10);
    Arc::new(st)
}

async fn send_authed(
    router: &Router,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    use tower::ServiceExt;
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {TEST_KEY}"));
    let body_bytes = if let Some(b) = body {
        req = req.header("content-type", "application/json");
        Bytes::from(b.to_string())
    } else {
        Bytes::new()
    };
    let resp = router
        .clone()
        .oneshot(req.body(axum::body::Body::from(body_bytes)).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let raw = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&raw)
        .unwrap_or_else(|_| json!(String::from_utf8_lossy(&raw).to_string()));
    (status, val)
}

/// REQUIRED SAFETY PROOF:
/// Helper reads back `matches: false` -> gated start and restart answer 503 with 3.x
/// `reason.fence.incomplete`, ZERO Docker start calls are made, and `guard()` stops a
/// gated container that is already running.
#[tokio::test]
async fn matches_false_blocks_gated_start_restart_and_guard_stops_running_container() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mock_state = MockDockerState::with_managed_network("172.18.0.0/16");
    mock_state.add_mysterium(true, NETWORK_NAME);
    mock_state.helper_read_results.push(json!({
        "backend": "nft",
        "ok": true,
        "present": true,
        "matches": false,
        "counters": {"host": 0},
    }));
    // Also fail apply so guard keeps it stopped.
    mock_state.helper_apply_results.push(json!({
        "backend": "nft",
        "ok": false,
        "changed": true,
        "error": "nft failed",
        "present": true,
        "matches": false,
        "counters": {},
    }));
    let mock = Arc::new(Mutex::new(mock_state));
    let addr = spawn_mock_docker(mock.clone()).await;
    let state = make_worker_state(addr, tmp.path());
    let router = build_worker_router_with_state(state.clone());

    // 1. Gated start refuses 503 with 3.x incomplete reason and ZERO Docker start calls on mysterium.
    let (status, body) =
        send_authed(&router, "POST", "/api/containers/mysterium/start", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body={body}");
    let detail = body["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("not complete") || detail.contains("missing a rule"),
        "expected reason.fence.incomplete in {detail:?}"
    );
    {
        let st = mock.lock().unwrap();
        assert!(
            !st.start_calls.iter().any(|c| c == "myst-id-1"),
            "no Docker start call may be made on mysterium: {:?}",
            st.start_calls
        );
    }

    // 2. Gated restart refuses 503 with zero restart calls on mysterium.
    let (rstatus, _rbody) =
        send_authed(&router, "POST", "/api/containers/mysterium/restart", None).await;
    assert_eq!(rstatus, StatusCode::SERVICE_UNAVAILABLE);
    {
        let st = mock.lock().unwrap();
        assert!(
            !st.start_calls.iter().any(|c| c == "restart:myst-id-1"),
            "no Docker restart call may be made on mysterium"
        );
    }

    // 3. Guard stops the already-running gated container and records it in held.
    let held = lan_fence::guard(&state).await;
    assert!(
        held.contains_key("cashpilot-mysterium"),
        "guard must hold cashpilot-mysterium: {held:?}"
    );
    let st = mock.lock().unwrap();
    assert!(
        st.stop_calls.iter().any(|c| c == "myst-id-1"),
        "guard must stop running mysterium when fence matches=false: {:?}",
        st.stop_calls
    );
}

#[tokio::test]
async fn helper_hang_and_crash_clean_up_container_and_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mock_state = MockDockerState::with_managed_network("172.18.0.0/16");
    mock_state.helper_hang_ms = 2000; // exceeds 250ms test helper_timeout
    let mock = Arc::new(Mutex::new(mock_state));
    let addr = spawn_mock_docker(mock.clone()).await;
    let state = make_worker_state(addr, tmp.path());

    let res = lan_fence::apply_fence(&state).await;
    assert!(res.is_err(), "hanging helper must fail");
    {
        let st = mock.lock().unwrap();
        assert!(
            st.delete_calls
                .iter()
                .any(|id| id.contains("cashpilot-fence")),
            "hanging helper container must be removed by ID: {:?}",
            st.delete_calls
        );
    }
    assert_eq!(lan_fence::status_json(&state)["fence"]["state"], "failed");

    // Crash halfway (non-zero exit with stderr)
    {
        let mut st = mock.lock().unwrap();
        st.helper_hang_ms = 0;
        st.helper_exit_code = 137;
        st.helper_stderr = "Killed by OOM".into();
        st.delete_calls.clear();
    }
    let err = lan_fence::apply_fence(&state)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("137"), "expected exit code in {err:?}");
    assert!(err.contains("Killed by OOM"), "expected stderr in {err:?}");
    assert!(
        mock.lock()
            .unwrap()
            .delete_calls
            .iter()
            .any(|id| id.contains("cashpilot-fence"))
    );
}

#[tokio::test]
async fn rules_vanish_mid_run_guard_stops_reapplies_and_restarts_next_pass() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mock_state = MockDockerState::with_managed_network("172.18.0.0/16");
    mock_state.add_mysterium(true, NETWORK_NAME);
    // Pass 1: firewall reload wiped rules -> read returns present: false, matches: false.
    // Apply succeeds and puts rules back.
    mock_state.helper_read_results = vec![
        json!({"backend":"nft","ok":true,"present":false,"matches":false,"counters":{}}),
        json!({"backend":"nft","ok":true,"present":true,"matches":true,"counters":{"host":0}}),
    ];
    mock_state.helper_apply_results = vec![
        json!({"backend":"nft","ok":true,"changed":true,"present":true,"matches":true,"counters":{"host":0}}),
    ];
    let mock = Arc::new(Mutex::new(mock_state));
    let addr = spawn_mock_docker(mock.clone()).await;
    let state = make_worker_state(addr, tmp.path());

    // Pass 1: stops mysterium and re-applies fence.
    let held1 = lan_fence::guard(&state).await;
    assert!(held1.contains_key("cashpilot-mysterium"));
    assert!(
        mock.lock()
            .unwrap()
            .stop_calls
            .iter()
            .any(|c| c == "myst-id-1")
    );

    // Pass 2: fence now reads complete -> guard starts mysterium again!
    let held2 = lan_fence::guard(&state).await;
    assert!(held2.is_empty(), "expected no holds on pass 2: {held2:?}");
    assert!(
        mock.lock()
            .unwrap()
            .start_calls
            .iter()
            .any(|c| c == "myst-id-1")
    );
}

#[tokio::test]
async fn docker_restart_second_subnet_reattaches_stale_earner() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mock_state = MockDockerState::with_managed_network("172.19.0.0/16");
    // Stopped earner bound to old network ID after Docker restart.
    let earner = json!({
        "Id": "earner-stale-1",
        "Name": "/cashpilot-honeygain",
        "Names": ["/cashpilot-honeygain"],
        "State": { "Status": "exited", "Running": false, "Error": "network old-net-id not found" },
        "Labels": { "cashpilot.managed": "true", "cashpilot.service": "honeygain" },
        "HostConfig": { "NetworkMode": NETWORK_NAME },
        "NetworkSettings": {
            "Networks": { NETWORK_NAME: { "NetworkID": "old-net-id" } }
        },
    });
    mock_state
        .containers
        .insert("earner-stale-1".into(), earner);
    let mock = Arc::new(Mutex::new(mock_state));
    let addr = spawn_mock_docker(mock.clone()).await;
    let state = make_worker_state(addr, tmp.path());

    let res = lan_fence::apply_fence(&state).await.unwrap();
    assert!(res.ok);
    let st = mock.lock().unwrap();
    assert!(
        st.disconnect_calls
            .iter()
            .any(|(_, cid)| cid == "earner-stale-1"),
        "stale earner must be disconnected"
    );
    assert!(
        st.connect_calls
            .iter()
            .any(|(_, cid)| cid == "earner-stale-1"),
        "stale earner must be reconnected"
    );
    assert!(
        st.start_calls.iter().any(|c| c == "earner-stale-1"),
        "earner stopped by missing network must be started after reattach"
    );
}

#[tokio::test]
async fn api_isolation_enable_refusals_and_success() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(Mutex::new(MockDockerState::default()));
    {
        let mut st = mock.lock().unwrap();
        st.containers.insert(
            "cashpilot-worker".into(),
            json!({
                "Id": "w1", "Name": "/cashpilot-worker", "Image": "drumsergio/cashpilot-worker:test",
                "State": {"Status":"running","Running":true}, "Config":{"Labels":{}}, "HostConfig":{"NetworkMode":"bridge"}, "NetworkSettings":{"Networks":{}},
            }),
        );
        // One restarting and one stopped earner on default bridge.
        st.containers.insert(
            "e-restarting".into(),
            json!({
                "Id": "e-restarting", "Name": "/cashpilot-earnapp", "Names": ["/cashpilot-earnapp"],
                "State": {"Status":"restarting","Running":false},
                "Labels": {"cashpilot.managed":"true","cashpilot.service":"earnapp"},
                "HostConfig": {"NetworkMode":"bridge"},
                "NetworkSettings": {"Networks":{"bridge":{}}},
            }),
        );
    }
    let addr = spawn_mock_docker(mock.clone()).await;
    let state = make_worker_state(addr, tmp.path());
    let router = build_worker_router_with_state(state.clone());

    // enable != true -> 400
    let (st400, _) = send_authed(
        &router,
        "POST",
        "/api/isolation",
        Some(json!({"enable": false})),
    )
    .await;
    assert_eq!(st400, StatusCode::BAD_REQUEST);

    // enable: true -> creates network, applies fence, writes .isolation_on, splits restarting!
    let (st200, body) = send_authed(
        &router,
        "POST",
        "/api/isolation",
        Some(json!({"enable": true})),
    )
    .await;
    assert_eq!(st200, StatusCode::OK, "body={body}");
    assert_eq!(body["mode"], "on");
    assert_eq!(body["network"], NETWORK_NAME);
    assert_eq!(body["fence"]["state"], "applied");
    assert_eq!(body["earners_outside_restarting"], json!(["earnapp"]));
    assert_eq!(body["earners_outside_stopped"], json!([]));
    assert!(tmp.path().join(".isolation_on").is_file());

    // Podman -> 409
    mock.lock().unwrap().is_podman = true;
    let (st_pod, body_pod) = send_authed(
        &router,
        "POST",
        "/api/isolation",
        Some(json!({"enable": true})),
    )
    .await;
    assert_eq!(st_pod, StatusCode::CONFLICT);
    assert!(
        body_pod["detail"]
            .as_str()
            .unwrap_or("")
            .contains("CashPilot Club")
    );
}

#[tokio::test]
async fn api_isolation_check_proves_fence_counters_and_caller_disconnect_cleans_up() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mock_state = MockDockerState::with_managed_network("172.18.0.0/16");
    // Before and after fence reads: every sentinel counter rises by 1!
    let mut before_c = serde_json::Map::new();
    let mut after_c = serde_json::Map::new();
    for rule in [
        "rfc1918-10",
        "rfc1918-172",
        "rfc1918-192",
        "cgnat",
        "link-local",
        "host",
    ] {
        before_c.insert(rule.into(), json!(0));
        after_c.insert(rule.into(), json!(1));
    }
    mock_state.helper_read_results = vec![
        json!({"backend":"nft","ok":true,"present":true,"matches":true,"counters": before_c}),
        json!({"backend":"nft","ok":true,"present":true,"matches":true,"counters": after_c}),
    ];
    mock_state.probe_discover_result = Some(json!({
        "candidates": [
            {"group": "lan", "host": "192.168.1.1", "port": 80, "label": "default gateway", "ok": true},
            {"group": "lan", "host": "192.168.1.1", "port": 53, "label": "default gateway", "ok": true},
        ],
        "resolvers": ["192.168.1.1"],
        "addresses_left_out": [],
    }));
    // Kept targets (2: 192.168.1.1:80 blocked, 192.168.1.1:53 allowed DNS exception)
    // + 6 sentinels (all blocked) + 1 internet (reachable) = 9 results
    mock_state.probe_test_results = Some(json!({
        "results": [false, true, false, false, false, false, false, false, true]
    }));
    let mock = Arc::new(Mutex::new(mock_state));
    let addr = spawn_mock_docker(mock.clone()).await;
    let state = make_worker_state(addr, tmp.path());
    let router = build_worker_router_with_state(state.clone());

    let (status, report) = send_authed(&router, "POST", "/api/isolation-check", None).await;
    assert_eq!(status, StatusCode::OK, "report={report}");
    assert_eq!(report["status"], "isolated");
    assert_eq!(report["fence"]["matches_expected"], true);
    assert_eq!(report["internet"]["reachable"], true);
    // DNS exception on LAN marked expected: true because port 80 on same IP was blocked.
    let lan_targets = report["groups"][0]["targets"].as_array().unwrap();
    let dns_row = lan_targets
        .iter()
        .find(|r| r["address"] == "192.168.1.1:53")
        .unwrap();
    assert_eq!(dns_row["expected"], true);

    // Caller disconnects halfway during slow probe -> detached task finishes & releases busy lock!
    {
        let mut st = mock.lock().unwrap();
        st.probe_delay_ms = 120;
        st.helper_read_results = vec![
            json!({"backend":"nft","ok":true,"present":true,"matches":true,"counters": {"rfc1918-10":0,"rfc1918-172":0,"rfc1918-192":0,"cgnat":0,"link-local":0,"host":0}}),
            json!({"backend":"nft","ok":true,"present":true,"matches":true,"counters": {"rfc1918-10":1,"rfc1918-172":1,"rfc1918-192":1,"cgnat":1,"link-local":1,"host":1}}),
        ];
    }
    let router_clone = router.clone();
    let aborted = tokio::spawn(async move {
        send_authed(&router_clone, "POST", "/api/isolation-check", None).await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    aborted.abort();
    let _ = aborted.await;
    // Wait for detached cleanup to finish.
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        !state.isolation_check_busy.load(Ordering::Acquire),
        "busy lock must be released even when caller disconnects halfway"
    );
}

#[tokio::test]
async fn heartbeat_advertises_isolation_features_only_when_docker_ok() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(Mutex::new(MockDockerState::with_managed_network(
        "172.18.0.0/16",
    )));
    let addr = spawn_mock_docker(mock).await;
    let state = make_worker_state(addr, tmp.path());

    let ok_payload =
        heartbeat::build_heartbeat_payload(&state, vec![], true, true, None, None).await;
    let ok_feats: Vec<&str> = ok_payload["system_info"]["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(ok_feats.contains(&"isolation_check"));
    assert!(ok_feats.contains(&"isolation_default"));
    assert!(ok_feats.contains(&"fence_gated"));

    let down_payload =
        heartbeat::build_heartbeat_payload(&state, vec![], false, false, Some(15), None).await;
    let down_feats: Vec<&str> = down_payload["system_info"]["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!down_feats.contains(&"isolation_check"));
    assert!(!down_feats.contains(&"isolation_default"));
    assert!(!down_feats.contains(&"fence_gated"));
}

#[tokio::test]
async fn direct_deploy_accepts_mysterium_when_fence_confirmed_and_refuses_when_off() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mock_state = MockDockerState::with_managed_network("172.18.0.0/16");
    mock_state.helper_apply_results = vec![json!({
        "backend": "nft", "ok": true, "changed": true, "present": true, "matches": true, "counters": {"host": 0}
    })];
    mock_state.helper_read_results = vec![json!({
        "backend": "nft", "ok": true, "present": true, "matches": true, "counters": {"host": 0}
    })];
    let mock = Arc::new(Mutex::new(mock_state));
    let addr = spawn_mock_docker(mock.clone()).await;

    // 1. CASHPILOT_ISOLATION=off -> refuses Mysterium deploy before creating anything.
    let mut off_st = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new(TEST_KEY)),
            fleet_key: None,
            key_pending: false,
            worker_name: "box-off".to_owned(),
            worker_url: "http://127.0.0.1:8081".to_owned(),
        },
        DockerClient::new(DockerEndpoint::Tcp {
            host: addr.ip().to_string(),
            port: addr.port(),
        }),
    );
    off_st.data_dir = tmp.path().to_path_buf();
    off_st.isolation_env = "off".to_owned();
    let off_router = build_worker_router_with_state(Arc::new(off_st));
    let myst_data = cashpilot_worker::catalog::load(None)
        .get("mysterium")
        .unwrap()
        .data()
        .clone();
    let pinned_img = myst_data
        .pointer("/docker/image")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    let cmd_str = myst_data
        .pointer("/docker/command")
        .and_then(Value::as_str)
        .unwrap()
        .replace("${UDP_PORTS}", "23000:23001");
    let deploy_body = json!({
        "image": pinned_img,
        "network_mode": "bridge",
        "env": {"UI_ADDRESS": "127.0.0.1", "UDP_PORTS": "23000:23001"},
        "command": cmd_str,
        "volumes": {"mysterium-data": {"bind": "/var/lib/mysterium-node", "mode": "rw"}},
        "cap_add": ["NET_ADMIN", "SETUID", "SETGID"],
        "ports": {
            "4449/tcp": ["127.0.0.1", 4449],
            "23000/udp": 23000,
            "23001/udp": 23001,
        },
    });
    let (st_refused, body_refused) = send_authed(
        &off_router,
        "POST",
        "/api/containers/mysterium/deploy",
        Some(deploy_body.clone()),
    )
    .await;
    assert_eq!(st_refused, StatusCode::CONFLICT, "body={body_refused}");
    assert!(
        !mock
            .lock()
            .unwrap()
            .create_calls
            .iter()
            .any(|(n, _)| n == "cashpilot-mysterium"),
        "refused deploy must not create container"
    );

    // 2. CASHPILOT_ISOLATION=on with confirmed fence -> deploys Mysterium with RestartPolicy=no on cashpilot-isolated!
    let mut on_st = WorkerState::new(
        WorkerAuthConfig {
            worker_key: Some(Secret::new(TEST_KEY)),
            fleet_key: None,
            key_pending: false,
            worker_name: "box-on".to_owned(),
            worker_url: "http://127.0.0.1:8081".to_owned(),
        },
        DockerClient::new(DockerEndpoint::Tcp {
            host: addr.ip().to_string(),
            port: addr.port(),
        }),
    );
    on_st.data_dir = tmp.path().to_path_buf();
    on_st.hostname = "cashpilot-worker".to_owned();
    on_st.helper_image = Some("drumsergio/cashpilot-worker:test".to_owned());
    on_st.isolation_env = "on".to_owned();
    let on_router = build_worker_router_with_state(Arc::new(on_st));
    // The image of an earlier release may keep running, but a deploy does not take it.
    let mut earlier_body = deploy_body.clone();
    earlier_body["image"] = json!(MYST_3_7_5);
    let (st_earlier, body_earlier) = send_authed(
        &on_router,
        "POST",
        "/api/containers/mysterium/deploy",
        Some(earlier_body),
    )
    .await;
    assert_eq!(st_earlier, StatusCode::FORBIDDEN, "body={body_earlier}");
    let (st_ok, body_ok) = send_authed(
        &on_router,
        "POST",
        "/api/containers/mysterium/deploy",
        Some(deploy_body),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "body={body_ok}");
    let st = mock.lock().unwrap();
    let (_, created_body) = st
        .create_calls
        .iter()
        .find(|(n, _)| n == "cashpilot-mysterium")
        .expect("mysterium container must be created");
    assert_eq!(created_body["HostConfig"]["RestartPolicy"]["Name"], "no");
    assert_eq!(created_body["HostConfig"]["NetworkMode"], NETWORK_NAME);
}

/// The image that 3.7.5 pinned for Mysterium.
const MYST_3_7_5: &str = "mysteriumnetwork/myst:1.39.9-alpine@sha256:f89347d244efeeaf29555e876404cf8aebcd41561c5cbed06c365ba64beb8564";

/// A Docker with a confirmed fence and one Mysterium node that runs `image`.
fn docker_with_node_on(image: &str, running: bool) -> Arc<Mutex<MockDockerState>> {
    let mut mock = MockDockerState::with_managed_network("172.18.0.0/16");
    mock.add_mysterium(running, NETWORK_NAME);
    for id in ["cashpilot-mysterium", "myst-id-1"] {
        let node = mock.containers.get_mut(id).unwrap();
        node["Image"] = json!(image);
        node["Config"]["Image"] = json!(image);
    }
    mock.helper_read_results = vec![json!({
        "backend": "nft", "ok": true, "present": true, "matches": true, "counters": {"host": 0}
    })];
    Arc::new(Mutex::new(mock))
}

#[tokio::test]
async fn a_node_of_3_7_5_keeps_running_and_starts_again_after_a_reboot() {
    // The upgrade: the node runs, and the new worker leaves it alone.
    let tmp = tempfile::tempdir().unwrap();
    let mock = docker_with_node_on(MYST_3_7_5, true);
    let state = make_worker_state(spawn_mock_docker(mock.clone()).await, tmp.path());
    let held = lan_fence::guard(&state).await;
    assert!(held.is_empty(), "the node must not be held: {held:?}");
    assert_eq!(mock.lock().unwrap().stop_calls, [""; 0]);

    // A reboot: Docker does not start the node (restart policy "no"), so the guard does.
    let tmp = tempfile::tempdir().unwrap();
    let mock = docker_with_node_on(MYST_3_7_5, false);
    let state = make_worker_state(spawn_mock_docker(mock.clone()).await, tmp.path());
    let held = lan_fence::guard(&state).await;
    assert!(held.is_empty(), "the node must not be held: {held:?}");
    assert!(
        mock.lock()
            .unwrap()
            .start_calls
            .contains(&"myst-id-1".to_owned())
    );

    // The retry loop and the Start button take the same rule.
    let tmp = tempfile::tempdir().unwrap();
    let mock = docker_with_node_on(MYST_3_7_5, false);
    let state = make_worker_state(spawn_mock_docker(mock.clone()).await, tmp.path());
    let node = mock.lock().unwrap().containers["cashpilot-mysterium"].clone();
    let blocked = lan_fence::gated_start_block_reason(&state, &node, "mysterium").await;
    assert_eq!(blocked, None);
    let router = build_worker_router_with_state(state);
    let (status, body) =
        send_authed(&router, "POST", "/api/containers/mysterium/start", None).await;
    assert_eq!(status, StatusCode::OK, "body={body}");
    assert!(
        mock.lock()
            .unwrap()
            .start_calls
            .contains(&"myst-id-1".to_owned())
    );
}

#[tokio::test]
async fn an_image_no_release_pinned_is_still_stopped_and_not_started() {
    let (tag, digest) = MYST_3_7_5.split_once('@').unwrap();
    let other_digest = format!("{tag}@sha256:{}", "0".repeat(64));
    let other_repo = MYST_3_7_5.replace("mysteriumnetwork/", "someone/");
    let no_tag = format!("mysteriumnetwork/myst@{digest}");
    for image in [other_digest.as_str(), &other_repo, tag, &no_tag] {
        let tmp = tempfile::tempdir().unwrap();
        let mock = docker_with_node_on(image, true);
        let state = make_worker_state(spawn_mock_docker(mock.clone()).await, tmp.path());
        let held = lan_fence::guard(&state).await;
        assert!(held.contains_key("cashpilot-mysterium"), "{image}");
        assert_eq!(mock.lock().unwrap().stop_calls, ["myst-id-1"], "{image}");

        let tmp = tempfile::tempdir().unwrap();
        let mock = docker_with_node_on(image, false);
        let state = make_worker_state(spawn_mock_docker(mock.clone()).await, tmp.path());
        let node = mock.lock().unwrap().containers["cashpilot-mysterium"].clone();
        let blocked = lan_fence::gated_start_block_reason(&state, &node, "mysterium").await;
        assert!(blocked.is_some_and(|why| why.contains(image)), "{image}");
        let held = lan_fence::guard(&state).await;
        assert!(held.contains_key("cashpilot-mysterium"), "{image}");
        let started = mock.lock().unwrap().start_calls.clone();
        assert!(!started.contains(&"myst-id-1".to_owned()), "{image}");
    }
}

#[tokio::test]
async fn a_deploy_does_not_take_an_earlier_image() {
    let tmp = tempfile::tempdir().unwrap();
    let state = make_worker_state(
        spawn_mock_docker(docker_with_node_on(MYST_3_7_5, true)).await,
        tmp.path(),
    );
    let current = state.catalog.get("mysterium").unwrap().data()["docker"]["image"].clone();
    let current = current.as_str().unwrap();
    use cashpilot_worker::deploy::catalog_image_matches;
    assert!(catalog_image_matches(&state, "mysterium", current));
    assert!(!catalog_image_matches(&state, "mysterium", MYST_3_7_5));
}

/// The full shape of a node that 3.7.5 deploys, on the fenced network of the worker and on
/// one that the operator made: every check after the image passes too.
#[tokio::test]
async fn the_whole_shape_of_a_3_7_5_node_passes() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = spawn_mock_docker(docker_with_node_on(MYST_3_7_5, true)).await;
    for (mode, network) in [("on", NETWORK_NAME), ("operator", "my-earners")] {
        let mut state = WorkerState::new(
            WorkerAuthConfig {
                worker_key: Some(Secret::new(TEST_KEY)),
                fleet_key: None,
                key_pending: false,
                worker_name: "box".to_owned(),
                worker_url: "http://127.0.0.1:8081".to_owned(),
            },
            DockerClient::new(DockerEndpoint::Tcp {
                host: addr.ip().to_string(),
                port: addr.port(),
            }),
        );
        state.data_dir = tmp.path().to_path_buf();
        state.container_network = Some(network.to_owned());
        let mut bindings = json!({"4449/tcp": [{"HostIp": "127.0.0.1", "HostPort": "4449"}]});
        for p in 23000..=23029 {
            bindings[format!("{p}/udp")] = json!([{"HostIp": "", "HostPort": p.to_string()}]);
        }
        let node = json!({
            "Id": "myst-id-1",
            "Name": "/cashpilot-mysterium",
            "State": {"Status": "running", "Running": true},
            "Config": {
                "Image": MYST_3_7_5,
                "Env": ["UI_ADDRESS=127.0.0.1", "UDP_PORTS=23000:23029", "NVIDIA_VISIBLE_DEVICES=void"],
                "Labels": {
                    "cashpilot.category": "bandwidth",
                    "cashpilot.deployed-by": "worker",
                    "cashpilot.managed": "true",
                    "cashpilot.service": "mysterium",
                    "cashpilot.version": "1",
                },
            },
            "HostConfig": {
                "NetworkMode": network,
                "Privileged": false,
                "CapAdd": ["NET_ADMIN", "SETUID", "SETGID"],
                "RestartPolicy": {"Name": "no", "MaximumRetryCount": 0},
                "Runtime": "runc",
                "Binds": ["mysterium-data:/var/lib/mysterium-node:rw"],
                "PortBindings": bindings,
            },
            "NetworkSettings": {"Networks": {network: {"IPAddress": "172.18.0.10"}}},
        });
        let problem = lan_fence::gated_spec_problem(&state, &node, Some(mode));
        assert_eq!(problem, None, "{mode}");
    }
}

#[tokio::test]
async fn gated_spec_checks_mysterium_multi_address_webui_ports_and_udp_range() {
    let tmp = tempfile::tempdir().unwrap();
    let mock = Arc::new(Mutex::new(MockDockerState::with_managed_network(
        "172.18.0.0/16",
    )));
    let addr = spawn_mock_docker(mock).await;
    let state = make_worker_state(addr, tmp.path());
    let pinned_img = state
        .catalog
        .get("mysterium")
        .and_then(|s| s.data().pointer("/docker/image").and_then(Value::as_str))
        .unwrap_or("mysteriumnetwork/myst:latest")
        .to_owned();

    // Multi-address port binding list on 4449/tcp plus full UDP range 50000:50001 -> accepted.
    let mut c = json!({
        "Id": "myst-multi",
        "Name": "/cashpilot-mysterium",
        "Config": {
            "Image": pinned_img,
            "Env": ["UDP_PORTS=50000:50001"],
            "Labels": { "cashpilot.managed": "true", "cashpilot.service": "mysterium" },
        },
        "HostConfig": {
            "NetworkMode": NETWORK_NAME,
            "Privileged": false,
            "CapAdd": ["NET_ADMIN"],
            "RestartPolicy": { "Name": "no" },
            "PortBindings": {
                "4449/tcp": [
                    { "HostIp": "127.0.0.1", "HostPort": "4449" },
                    { "HostIp": "192.168.1.10", "HostPort": "4449" },
                ],
                "50000/udp": [{ "HostPort": "50000" }],
                "50001/udp": [{ "HostPort": "50001" }],
            },
        },
        "NetworkSettings": {
            "Networks": { NETWORK_NAME: { "NetworkID": "net-cp-iso-1", "IPAddress": "172.18.0.10" } },
        },
    });
    assert!(
        lan_fence::gated_spec_problem(&state, &c, Some("on")).is_none(),
        "valid multi-address WebUI + UDP range must pass"
    );

    // Missing one UDP port from the range -> refused.
    c["HostConfig"]["PortBindings"]
        .as_object_mut()
        .unwrap()
        .remove("50001/udp");
    assert!(
        lan_fence::gated_spec_problem(&state, &c, Some("on")).is_some(),
        "missing UDP port in range must be refused"
    );

    // Restore 50001/udp so the missing-UI-port check isolates UI-port validation.
    c["HostConfig"]["PortBindings"]
        .as_object_mut()
        .unwrap()
        .insert("50001/udp".into(), json!([{ "HostPort": "50001" }]));
    c["HostConfig"]["PortBindings"]
        .as_object_mut()
        .unwrap()
        .remove("4449/tcp");
    let no_ui = lan_fence::gated_spec_problem_reason(&state, &c, Some("on"))
        .expect("missing UI port must be refused");
    assert_eq!(
        no_ui.wire.as_ref().and_then(|w| w.get("code")),
        Some(&json!("reason.spec.no_ui_port")),
        "missing UI port must report reason.spec.no_ui_port, got {no_ui:?}"
    );
}

// ---------------------------------------------------------------------------
// Targets the earner had no way to send to
// ---------------------------------------------------------------------------

const FENCE_RULES: [&str; 6] = [
    "rfc1918-10",
    "rfc1918-172",
    "rfc1918-192",
    "cgnat",
    "link-local",
    "host",
];

/// One isolation check with a fence that holds an IPv6 drop for the host. Every
/// counter rises, the IPv6 one too: another earner's packet can move it.
async fn check_with_results(candidates: Value, resolvers: Value, results: Value) -> Value {
    let tmp = tempfile::tempdir().unwrap();
    let mut mock_state = MockDockerState::with_managed_network("172.18.0.0/16");
    let read = |count: i64| {
        let mut counters: serde_json::Map<String, Value> = FENCE_RULES
            .iter()
            .map(|rule| ((*rule).to_owned(), json!(count)))
            .collect();
        counters.insert(cashpilot_lan_fence::IPV6_HOST_RULE.into(), json!(count));
        json!({"backend": "nft", "ok": true, "present": true, "matches": true,
            "counters": counters, "bridge_ipv6": "fe80::a8c1:abff:fe01:203"})
    };
    mock_state.helper_read_results = vec![read(0), read(1)];
    mock_state.probe_discover_result = Some(json!({
        "candidates": candidates, "resolvers": resolvers, "addresses_left_out": [],
    }));
    mock_state.probe_test_results = Some(json!({"results": results}));
    let addr = spawn_mock_docker(Arc::new(Mutex::new(mock_state))).await;
    let router = build_worker_router_with_state(make_worker_state(addr, tmp.path()));
    let (status, report) = send_authed(&router, "POST", "/api/isolation-check", None).await;
    assert_eq!(status, StatusCode::OK, "report={report}");
    report
}

fn addresses(rows: &Value) -> Vec<&str> {
    rows.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["address"].as_str())
        .collect()
}

fn ipv6_candidates() -> Value {
    json!([
        {"group": "lan", "host": "192.168.1.1", "port": 80, "label": "default gateway", "ok": true},
        {"group": "lan", "host": "fd00::53", "port": 53, "label": "IPv6 ULA DNS resolver", "ok": true},
        {"group": "host", "host": "fd77::1", "port": 22, "label": "this host (IPv6 ULA)", "ok": true},
    ])
}

#[tokio::test]
async fn an_earner_with_no_ipv6_leaves_its_ipv6_targets_untested() {
    // 3 targets, 6 IPv4 fence addresses, the IPv6 one, the internet.
    let report = check_with_results(
        ipv6_candidates(),
        json!(["fd00::53"]),
        json!([
            false, null, null, false, false, false, false, false, false, null, true
        ]),
    )
    .await;
    assert_eq!(report["status"], "isolated", "{report}");
    assert_eq!(report["findings"], json!([]), "{report}");

    // An older dashboard reads only `targets` and `ranges`, so neither may hold
    // a row it would show as "blocked", "dropped" or "not caught".
    let (lan, host) = (&report["groups"][0], &report["groups"][1]);
    assert_eq!(addresses(&lan["targets"]), ["192.168.1.1:80"]);
    assert_eq!(addresses(&lan["not_tested"]), ["[fd00::53]:53"]);
    assert_eq!(host["targets"], json!([]));
    assert_eq!(addresses(&host["not_tested"]), ["[fd77::1]:22"]);
    let ranges = report["fence"]["ranges"].as_array().unwrap();
    assert_eq!(ranges.len(), FENCE_RULES.len());
    assert!(ranges.iter().all(|r| r["proven"] == true), "{report}");
    assert_eq!(
        addresses(&report["fence"]["not_tested"]),
        ["[fe80::a8c1:abff:fe01:203%eth0]:9"]
    );
}

#[tokio::test]
async fn an_ipv6_connect_that_was_sent_is_still_judged() {
    let report = check_with_results(
        ipv6_candidates(),
        json!([]),
        json!([
            false, false, false, false, false, false, false, false, false, false, true
        ]),
    )
    .await;
    assert_eq!(report["status"], "isolated", "{report}");
    assert_eq!(
        addresses(&report["groups"][0]["targets"]),
        ["192.168.1.1:80", "[fd00::53]:53"]
    );
    assert_eq!(addresses(&report["groups"][1]["targets"]), ["[fd77::1]:22"]);
    let ranges = report["fence"]["ranges"].as_array().unwrap();
    assert_eq!(ranges.len(), FENCE_RULES.len() + 1);
    assert!(ranges.iter().all(|r| r["proven"] == true), "{report}");
    assert_eq!(report["fence"]["not_tested"], json!([]));
}

#[tokio::test]
async fn a_required_fence_address_that_was_not_sent_is_its_own_finding() {
    let report = check_with_results(
        json!([]),
        json!([]),
        json!([null, false, false, false, false, false, null, true]),
    )
    .await;
    assert_eq!(report["status"], "exposed", "{report}");
    let findings = report["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 1, "{report}");
    assert_eq!(findings[0]["kind"], "fence_not_sent");
    let detail = findings[0]["detail"].as_str().unwrap();
    assert!(
        detail.contains("could not send") && detail.contains("10.0.0.0/8"),
        "{detail}"
    );
}

#[tokio::test]
async fn an_unfenced_earner_that_could_send_to_nothing_is_not_isolated() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mock_state = MockDockerState::with_managed_network("172.18.0.0/16");
    mock_state.probe_discover_result = Some(json!({
        "candidates": [{"group": "host", "host": "fd77::1", "port": 22, "label": "host", "ok": true}],
        "resolvers": [], "addresses_left_out": [],
    }));
    mock_state.probe_test_results = Some(json!({"results": [null, true]}));
    let addr = spawn_mock_docker(Arc::new(Mutex::new(mock_state))).await;
    let mut state = Arc::into_inner(make_worker_state(addr, tmp.path())).unwrap();
    // The operator's own bridge: no fence of ours, so no counters to read.
    state.container_network = Some(NETWORK_NAME.to_owned());
    let router = build_worker_router_with_state(Arc::new(state));
    let (status, report) = send_authed(&router, "POST", "/api/isolation-check", None).await;
    assert_eq!(status, StatusCode::OK, "report={report}");
    assert_eq!(report["status"], "could_not_test", "{report}");
    assert!(
        report["reason"]
            .as_str()
            .unwrap()
            .contains("could not send to any address"),
        "{report}"
    );
}

#[path = "worker_lan_fence_live/helper.rs"]
mod helper;
