//! Throwaway Docker tunnel for S37. Go internal/runtime/proxied.go:421-575,
//! 898-969, 1022-1072, 1961-1981. Credentials go into a root-only archive,
//! never Docker's create request, environment, command or diagnostic text.
use crate::{
    bindings::{ProxyTestResult, Values, mask},
    ledger::{Definition, public_ip},
    tunnel_image,
};
use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_native::{
    i18n::{Arg, t, ts},
    tar,
};
use cashpilot_docker_engine::{DockerEngine, EngineSession, FENCE_DNS, FENCE_NETWORK, api};
use http::Method;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::Duration,
};
use tokio::time::{Instant, sleep, timeout};

pub trait ProbeHost: Send + Sync {
    fn engine(&self) -> &DockerEngine;
    /// Run the deployment fence check on this engine, both before create
    /// and after the tunnel has a network address. Empty means default bridge.
    fn sidecar_network<'a>(
        &'a self,
        session: &'a EngineSession,
    ) -> BoxFuture<'a, Result<String, String>>;
}

const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');
const SECRET_DIR: &str = "/run/cashpilot-secret";
fn auth(d: &Definition) -> String {
    if d.username.is_empty() && d.password.is_empty() {
        return String::new();
    }
    format!(
        "{}:{}@",
        utf8_percent_encode(&d.username, UNRESERVED),
        utf8_percent_encode(&d.password, UNRESERVED)
    )
}

async fn settings(d: &Definition, own: &str) -> Result<Vec<u8>, String> {
    let mut files = Values::from([
        ("kind".into(), d.kind.clone()),
        ("own_ip".into(), own.into()),
    ]);
    match d.kind.as_str() {
        "tailscale" => {
            if d.auth_key.is_empty() || d.exit_node.is_empty() {
                return Err(ts("go.runtime.proxy.tailscaleNeeds", &[]));
            }
            files.insert("auth_key".into(), d.auth_key.clone());
            files.insert("exit_node".into(), d.exit_node.clone());
            files.insert("hostname".into(), "cashpilot-proxy-test".into());
            if !d.login_server.is_empty() {
                files.insert("login_server".into(), d.login_server.clone());
            }
        }
        "http" | "socks5" => {
            let host = d.host.trim();
            if host.is_empty() || !(1..=65535).contains(&d.port) {
                return Err(ts("go.runtime.proxy.needsHostPort", &[]));
            }
            let ip = if let Ok(addr) = host.parse::<Ipv4Addr>() {
                addr
            } else {
                let quoted = format!("{host:?}");
                tokio::net::lookup_host((host, d.port as u16))
                    .await
                    .map_err(|e| {
                        ts(
                            "go.runtime.proxy.hostUnresolved",
                            &[("host", &quoted), ("error", &e.to_string())],
                        )
                    })?
                    .find_map(|addr| match addr.ip() {
                        IpAddr::V4(v) => Some(v),
                        _ => None,
                    })
                    .ok_or_else(|| ts("go.runtime.proxy.hostNoIPv4", &[("host", &quoted)]))?
            };
            files.insert("proxy_host".into(), host.into());
            files.insert("proxy_ip".into(), ip.to_string());
            files.insert("proxy_port".into(), d.port.to_string());
            files.insert("proxy_scheme".into(), d.kind.clone());
            files.insert("proxy_auth".into(), auth(d));
        }
        _ => {
            return Err(ts(
                "go.runtime.proxy.unknownType",
                &[("kind", &format!("{:?}", d.kind))],
            ));
        }
    }
    let stable = files
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "own_ip" | "proxy_ip"))
        .collect::<std::collections::BTreeMap<_, _>>();
    let raw = serde_json::to_string(&stable).map_err(|e| e.to_string())?;
    files.insert(
        "settings".into(),
        hex::encode(Sha256::digest(raw.as_bytes())),
    );
    let mut archive = tar::Writer::new();
    for (k, v) in files {
        archive.file(&k, v.as_bytes(), 0o400, 0, 0)
    }
    Ok(archive.finish())
}

fn create(image: &str, hostname: &str, network: &str) -> Result<Value, String> {
    if !matches!(network, "" | FENCE_NETWORK) {
        return Err("unexpected tunnel network".into());
    }
    let mut body = json!({
        "Image":image,"Hostname":hostname,"Volumes":{(SECRET_DIR):{}},
        "Labels":{"cashpilot.managed":"true","cashpilot.role":"tunnel","cashpilot.service":"proxy-test","cashpilot.version":"1","cashpilot.runtime":"existing-docker"},
        "HostConfig":{
            "NetworkMode":"bridge","CapDrop":["ALL"],"CapAdd":["NET_ADMIN"],"Privileged":false,
            "SecurityOpt":["no-new-privileges:true"],"ReadonlyRootfs":true,"Tmpfs":{"/run":"size=8m,mode=0755"},"Init":true,
            "Sysctls":{"net.ipv6.conf.all.disable_ipv6":"1","net.ipv6.conf.default.disable_ipv6":"1","net.ipv4.conf.all.route_localnet":"1"},
            "RestartPolicy":{"Name":"no"},"LogConfig":{"Type":"json-file","Config":{"max-size":"1m","max-file":"2"}},
            "PidsLimit":64,"Devices":[{"PathOnHost":"/dev/net/tun","PathInContainer":"/dev/net/tun","CgroupPermissions":"rwm"}]
        }
    });
    if !network.is_empty() {
        body["HostConfig"]["NetworkMode"] = json!(network);
        body["HostConfig"]["Dns"] = json!(FENCE_DNS);
    }
    Ok(body)
}

async fn request(
    session: &EngineSession,
    method: Method,
    path: &str,
    body: Option<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let mime = if method == Method::PUT {
        "application/x-tar"
    } else {
        "application/json"
    };
    let response = session
        .request(
            method,
            path,
            body.map(Into::into),
            Some(mime),
            Duration::from_secs(15),
        )
        .await
        .map_err(|e| e.to_string())?;
    if !response.status.is_success() {
        return Err(format!("Docker HTTP {}", response.status.as_u16()));
    }
    Ok(response.body.to_vec())
}

struct Temporary {
    session: Arc<EngineSession>,
    id: String,
}
async fn remove(session: &EngineSession, id: &str) {
    let _ = request(
        session,
        Method::POST,
        &format!("/containers/{id}/stop?t=2"),
        None,
    )
    .await;
    let _ = request(
        session,
        Method::DELETE,
        &format!("/containers/{id}?force=1&v=1"),
        None,
    )
    .await;
}
impl Drop for Temporary {
    fn drop(&mut self) {
        // A dropped timer future must not strand the secret volume.
        if !self.id.is_empty()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let id = std::mem::take(&mut self.id);
            let session = self.session.clone();
            rt.spawn(async move { remove(&session, &id).await });
        }
    }
}

fn ready(archive: &[u8]) -> Option<ProxyTestResult> {
    let (_, bytes) = tar::Reader::new(archive).next_entry().ok()??;
    let line = std::str::from_utf8(bytes)
        .ok()?
        .trim()
        .lines()
        .next_back()?;
    let data: Value = serde_json::from_str(line).ok()?;
    let ip = data["ip"].as_str()?;
    ip.parse::<IpAddr>().ok()?;
    Some(ProxyTestResult {
        exit_ip: ip.into(),
        country: data["country"].as_str().unwrap_or_default().into(),
        ms: 0,
    })
}

async fn run_sidecar(
    host: &dyn ProbeHost,
    tmp: &Temporary,
    archive: Vec<u8>,
    definition: &Definition,
) -> Result<ProxyTestResult, String> {
    let base = format!("/containers/{}", tmp.id);
    let session = &tmp.session;
    let start = async {
        request(
            session,
            Method::PUT,
            &format!("{base}/archive?path={SECRET_DIR}"),
            Some(archive),
        )
        .await
        .map_err(|e| format!("{}: {e}", ts("go.runtime.proxy.handSettingsFailed", &[])))?;
        request(session, Method::POST, &format!("{base}/start"), None).await
    }
    .await;
    start.map_err(|e| ts("go.runtime.proxy.tunnelStartFailed", &[("error", &e)]))?;
    let mut fence_err = None;
    let result = timeout(Duration::from_secs(45), async {
        let mut fenced_at = None;
        loop {
            let raw = request(session, Method::GET, &format!("{base}/json"), None)
                .await
                .ok()?;
            let ins: Value = serde_json::from_slice(&raw).ok()?;
            match ins["State"]["Status"].as_str()? {
                "running" => {
                    let at = ins["State"]["StartedAt"].as_str().unwrap_or_default();
                    if fenced_at.as_deref() != Some(at) {
                        fence_err = host.sidecar_network(session).await.err();
                        fenced_at = fence_err.is_none().then(|| at.to_owned());
                    }
                    if fenced_at.is_some()
                        && let Ok(raw) = request(
                            session,
                            Method::GET,
                            &format!("{base}/archive?path=/run/ready"),
                            None,
                        )
                        .await
                        && let Some(result) = ready(&raw)
                    {
                        return Some(result);
                    }
                }
                "created" | "restarting" => {}
                _ => return None,
            }
            sleep(Duration::from_secs(1)).await;
        }
    })
    .await;
    if let Ok(Some(out)) = result {
        return Ok(out);
    }
    if let Some(e) = fence_err {
        return Err(ts("go.runtime.proxy.fenceFailed", &[("error", &e)]));
    }
    let mut msg = t("go.runtime.proxy.tunnelTimeout", &[("seconds", Arg::N(45))]);
    if let Ok(raw) = request(
        session,
        Method::GET,
        &format!("{base}/logs?stdout=1&stderr=1&tail=5"),
        None,
    )
    .await
    {
        // Redact before truncation so even a value spanning the cutoff is hidden.
        let mut text = api::demux_docker_logs(&raw);
        let mut values = definition.secret_values();
        values.sort_by_key(|v| std::cmp::Reverse(v.len()));
        for secret in values {
            let encoded = utf8_percent_encode(&secret, UNRESERVED).to_string();
            text = text.replace(&encoded, "***");
        }
        let tail = mask(definition, &text)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !tail.is_empty() {
            let start = tail.ceil_char_boundary(tail.len().saturating_sub(300));
            msg.push(' ');
            msg.push_str(&ts(
                "go.runtime.proxy.tunnelLog",
                &[("log", &tail[start..])],
            ));
        }
    }
    Err(msg)
}

pub async fn run(
    host: &dyn ProbeHost,
    d: &Definition,
    own: &str,
) -> Result<ProxyTestResult, String> {
    let session = Arc::new(
        host.engine()
            .open_engine_session()
            .await
            .map_err(|e| e.to_string())?,
    );
    let start = Instant::now();
    let network = host.sidecar_network(&session).await?;
    let archive = settings(d, own).await.map_err(|e| mask(d, &e))?;
    let image = tunnel_image(&std::env::var("CASHPILOT_TUNNEL_IMAGE").unwrap_or_default())?;
    let mut suffix = [0; 5];
    getrandom::fill(&mut suffix).map_err(|e| e.to_string())?;
    let hostname = format!("tunnel-test-{}", hex::encode(suffix));
    let body = create(&image, &hostname, &network)?;
    let _ = api::pull_image(&session, &image).await;
    let raw = request(
        &session,
        Method::POST,
        &format!("/containers/create?name=cashpilot-{hostname}"),
        Some(body.to_string().into_bytes()),
    )
    .await
    .map_err(|e| ts("go.runtime.proxy.tunnelCreateFailed", &[("error", &e)]))?;
    let data: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let id = data["Id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("invalid Docker container ID")?;
    let mut tmp = Temporary {
        session,
        id: id.into(),
    };
    let result = run_sidecar(host, &tmp, archive, d).await;
    remove(&tmp.session, &tmp.id).await;
    tmp.id.clear();
    let mut exit = result.map_err(|e| mask(d, &e))?;
    exit.ms = start.elapsed().as_millis() as i64;
    if public_ip(&exit.exit_ip).is_empty() {
        return Err(ts("go.runtime.proxy.exitNotPublic", &[]));
    }
    Ok(exit)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn s37_go_sidecar_files_config_and_ready_line() {
        let d = Definition {
            kind: "http".into(),
            host: "192.0.2.7".into(),
            port: 1080,
            username: format!("user-{}", std::process::id()),
            password: ['/', ':', '@', ' '].into_iter().collect(),
            ..Default::default()
        };
        let entries = tar::read_all(&settings(&d, "203.0.113.1").await.unwrap()).unwrap();
        assert!(
            entries
                .iter()
                .all(|e| e.mode == 0o400 && e.uid == 0 && e.gid == 0)
        );
        let auth = entries.iter().find(|e| e.name == "proxy_auth").unwrap();
        assert_eq!(
            auth.data,
            format!("{}:%2F%3A%40%20@", d.username).as_bytes()
        );
        let config = create("local:1", "test", FENCE_NETWORK).unwrap();
        assert!(!config.to_string().contains(&d.username));
        assert_eq!(config["HostConfig"]["RestartPolicy"]["Name"], "no");
        assert_eq!(config["HostConfig"]["Dns"], json!(["1.1.1.1", "9.9.9.9"]));
        let mut archive = tar::Writer::new();
        archive.file(
            "ready",
            b"probe\n{\"ip\":\"203.0.113.7\",\"country\":\"DE\"}\n",
            0o400,
            0,
            0,
        );
        assert_eq!(ready(&archive.finish()).unwrap().exit_ip, "203.0.113.7");
    }
}

#[cfg(test)]
mod engine_test {
    use super::*;
    use cashpilot_docker_engine::{EndpointTarget, ResolveEnv, ResolvedEndpoint};
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::atomic::{AtomicUsize, Ordering},
    };

    struct Host(DockerEngine, AtomicUsize);
    impl ProbeHost for Host {
        fn engine(&self) -> &DockerEngine {
            &self.0
        }
        fn sidecar_network<'a>(
            &'a self,
            _: &'a EngineSession,
        ) -> BoxFuture<'a, Result<String, String>> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(FENCE_NETWORK.into()) })
        }
    }

    #[tokio::test]
    async fn s37_go_checked_engine_probes_then_removes_by_id() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            base_path: String::new(),
            tls: None,
        };
        let engine = DockerEngine::with_endpoint(
            ResolvedEndpoint {
                target,
                context: String::new(),
                api_version: String::new(),
                named: false,
                given: String::new(),
            },
            ResolveEnv::default(),
        );
        let host = Host(engine, AtomicUsize::new(0));
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let mut socket = BufReader::new(stream);
            let mut actions = vec![];
            loop {
                let mut first = String::new();
                if socket.read_line(&mut first).unwrap() == 0 {
                    break;
                }
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    assert_ne!(socket.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap()
                    }
                }
                let mut body = vec![0; len];
                socket.read_exact(&mut body).unwrap();
                let mut response = b"{}".to_vec();
                if first.contains("/containers/create?") {
                    actions.push("create");
                    let config: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(config["Labels"]["cashpilot.service"], "proxy-test");
                    response = br#"{"Id":"abcd"}"#.to_vec();
                } else if first.starts_with("PUT /containers/abcd/archive") {
                    assert!(
                        tar::read_all(&body)
                            .unwrap()
                            .iter()
                            .any(|e| e.name == "settings")
                    );
                    actions.push("settings");
                } else if first.contains("/abcd/start") {
                    actions.push("start")
                } else if first.contains("/abcd/json") {
                    actions.push("inspect");
                    response = br#"{"State":{"Status":"running","StartedAt":"time"}}"#.to_vec();
                } else if first.starts_with("GET /containers/abcd/archive") {
                    actions.push("ready");
                    let mut tar = tar::Writer::new();
                    tar.file(
                        "ready",
                        br#"{"ip":"203.0.113.7","country":"DE"}"#,
                        0o400,
                        0,
                        0,
                    );
                    response = tar.finish();
                } else if first.contains("/abcd/stop?t=2") {
                    actions.push("stop")
                } else if first.starts_with("DELETE /containers/abcd?force=1&v=1") {
                    actions.push("remove")
                }
                let out = socket.get_mut();
                write!(
                    out,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                    response.len()
                )
                .unwrap();
                out.write_all(&response).unwrap();
                if actions.last() == Some(&"remove") {
                    break;
                }
            }
            actions
        });
        let d = Definition {
            host: "192.0.2.27".into(),
            port: 1080,
            kind: "socks5".into(),
            ..Default::default()
        };
        let exit = run(&host, &d, "").await.unwrap();
        assert_eq!(exit.exit_ip, "203.0.113.7");
        assert_eq!(host.1.load(Ordering::SeqCst), 2);
        assert_eq!(
            server.join().unwrap(),
            [
                "create", "settings", "start", "inspect", "ready", "stop", "remove"
            ]
        );
    }
}
