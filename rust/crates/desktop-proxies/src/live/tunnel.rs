//! What a tunnel is made of: its settings, the container and the wait for its proof. The
//! login goes into a root-only archive, never into Docker's create request, environment,
//! command or a text.
use super::{engine, gate, read};
use crate::{
    bindings::{ProxyTestResult, Values},
    ledger::Definition,
    probe::{Clean, ProbeHost},
    tunnel_image,
};
use cashpilot_desktop_native::{
    i18n::{Arg, t, ts},
    tar,
};
use cashpilot_docker_engine::{EngineSession, FENCE_DNS, FENCE_NETWORK, api};
use http::Method;
use percent_encoding::utf8_percent_encode;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::Duration,
};
use tokio::time::{sleep, timeout};

pub const SECRET_DIR: &str = "/run/cashpilot-secret";
pub(crate) const READY_FILE: &str = "/run/ready";
/// A container that a deploy has made and not yet put in place.
pub const STAGED: &str = "-next";
/// How long a tunnel gets to prove its exit.
pub const READY: Duration = Duration::from_secs(45);
pub(crate) const CHANGED: &str = "the network isolation was changed meanwhile, try again";
/// Every file that a tunnel reads. A rewrite writes them all, those that the new settings do
/// not use as empty files, so nothing of the old ones is left.
const FILES: [&str; 12] = [
    "kind",
    "own_ip",
    "auth_key",
    "exit_node",
    "hostname",
    "login_server",
    "proxy_host",
    "proxy_ip",
    "proxy_port",
    "proxy_scheme",
    "proxy_auth",
    "settings",
];

fn auth(d: &Definition) -> String {
    if d.username.is_empty() && d.password.is_empty() {
        return String::new();
    }
    let safe = |s| utf8_percent_encode(s, engine::UNRESERVED);
    format!("{}:{}@", safe(&d.username), safe(&d.password))
}

/// The name that a tunnel has in its owner's tailnet.
fn tailnet_name(label: &str) -> String {
    let raw = format!("cashpilot-{label}").to_ascii_lowercase();
    let safe = |c: char| {
        let keep = c.is_ascii_lowercase() || c.is_ascii_digit();
        if keep { c } else { '-' }
    };
    raw.chars().map(safe).take(63).collect()
}

/// The settings of a tunnel through `d`, one value per file.
pub async fn files(d: &Definition, own: &str, label: &str) -> Result<Values, String> {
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
            files.insert("hostname".into(), tailnet_name(label));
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
    files.insert("settings".into(), digest(&files));
    Ok(files)
}

/// Says whether a tunnel runs on these settings. It must be what Go writes: with another one
/// every tunnel of a 2.x app would be restarted once. Go's encoder also escapes what HTML and
/// JavaScript could take for markup.
pub(crate) fn digest(files: &Values) -> String {
    let stable = files
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "own_ip" | "proxy_ip" | "settings"))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut raw = json!(stable).to_string();
    for c in ['<', '>', '&', '\u{2028}', '\u{2029}'] {
        raw = raw.replace(c, &format!("\\u{:04x}", u32::from(c)));
    }
    hex::encode(Sha256::digest(raw.as_bytes()))
}

/// The files as root's own, readable by root only: root in a tunnel may not read others.
pub fn archive(files: &Values) -> Vec<u8> {
    let mut archive = tar::Writer::new();
    for (k, v) in files {
        archive.file(k, v.as_bytes(), 0o400, 0, 0)
    }
    archive.finish()
}

/// [`archive`] over the settings that a tunnel had before.
pub fn rewrite(files: &Values) -> Vec<u8> {
    let of = |k: &str| files.get(k).cloned().unwrap_or_default();
    archive(&FILES.into_iter().map(|k| (k.into(), of(k))).collect())
}

/// Who a tunnel is for.
pub struct Role<'a> {
    pub name: &'a str,
    pub service: &'a str,
    pub proxy: Option<i64>,
}

/// The request that makes a tunnel. No secret is in it. `network` is the fenced one, or
/// nothing for Docker's default bridge. It has no restart policy: the watchdog in it stops
/// one that is not to be trusted, and Docker would start it again.
pub fn body(role: &Role<'_>, image: &str, network: &str) -> Result<Value, String> {
    if !matches!(network, "" | FENCE_NETWORK) {
        return Err("unexpected tunnel network".into());
    }
    let host = role.name.strip_prefix("cashpilot-").unwrap_or(role.name);
    let host = host.strip_suffix(STAGED).unwrap_or(host);
    let host = host.chars().take(63).collect::<String>();
    let mut body = json!({
        "Image":image,"Hostname":host,
        "Labels":{
            (api::LABEL_MANAGED):"true",(api::LABEL_ROLE):api::ROLE_TUNNEL,(api::LABEL_SERVICE):role.service,
            (api::LABEL_VERSION):"1",(api::LABEL_RUNTIME):api::DESKTOP_RUNTIME_LABEL
        },
        "HostConfig":{
            // Not the short form under `Volumes`: Docker 29 does not start that one again.
            "Mounts":[{"Type":"volume","Target":SECRET_DIR}],
            "NetworkMode":"bridge","CapDrop":["ALL"],"CapAdd":["NET_ADMIN"],"Privileged":false,
            "SecurityOpt":["no-new-privileges:true"],"ReadonlyRootfs":true,"Tmpfs":{"/run":"size=8m,mode=0755"},"Init":true,
            "Sysctls":{"net.ipv6.conf.all.disable_ipv6":"1","net.ipv6.conf.default.disable_ipv6":"1","net.ipv4.conf.all.route_localnet":"1"},
            "RestartPolicy":{"Name":"no"},"LogConfig":{"Type":"json-file","Config":{"max-size":"1m","max-file":"2"}},
            "PidsLimit":64,"Devices":[{"PathOnHost":"/dev/net/tun","PathInContainer":"/dev/net/tun","CgroupPermissions":"rwm"}]
        }
    });
    if let Some(id) = role.proxy {
        body["Labels"][api::LABEL_PROXY] = json!(id.to_string());
    }
    if !network.is_empty() {
        body["HostConfig"]["NetworkMode"] = json!(network);
        body["HostConfig"]["Dns"] = json!(FENCE_DNS);
    }
    Ok(body)
}

/// Make `body` that of an isolated tunnel, on the network of gate `tag` and nothing else. It
/// needs no tunnel device, which only the gate has. With a resolver of its own, an engine
/// before 25.0.5 does not ask the host's for it (CVE-2024-29018).
pub fn isolate(body: &mut Value, tag: &str) {
    body["Labels"][api::LABEL_GATE] = json!(tag);
    body["HostConfig"]["NetworkMode"] = json!(gate::name(tag));
    body["HostConfig"]["Dns"] = json!(["1.1.1.1"]);
    body["HostConfig"]["Devices"] = json!([]);
}

/// The exit that a tunnel proved, from its ready file.
pub(crate) fn ready(out: &str) -> Option<ProxyTestResult> {
    let line = out.trim().lines().next_back()?;
    let data: Value = serde_json::from_str(line).ok()?;
    let ip = data["ip"].as_str()?;
    ip.parse::<IpAddr>().ok()?;
    Some(ProxyTestResult {
        exit_ip: ip.into(),
        country: data["country"].as_str().unwrap_or_default().into(),
        ms: 0,
    })
}

/// The end of a tunnel's log on one line. A login that is cut is not recognised any more,
/// so all are taken out first.
pub(crate) fn log_tail(clean: Clean<'_>, log: &str) -> String {
    let log = clean(log);
    let line = log.split_whitespace().collect::<Vec<_>>().join(" ");
    line[line.ceil_char_boundary(line.len().saturating_sub(300))..].into()
}

/// Why a tunnel may not run now, on `network` if one is given. The last field says whether
/// that can pass.
pub(crate) async fn fenced_off(
    host: &dyn ProbeHost,
    session: &EngineSession,
    network: Option<&str>,
) -> Option<(String, bool)> {
    match host.sidecar_network(session).await {
        Ok(now) if network.is_none_or(|n| n == now) => None,
        Ok(_) => Some((CHANGED.into(), false)),
        Err(e) => Some((e, true)),
    }
}

pub(crate) fn fence_failed(e: &str) -> String {
    ts("go.runtime.proxy.fenceFailed", &[("error", e)])
}

/// Wait until tunnel `id`, which was started, proves its exit. The fence is applied once it
/// runs: only then does it have the address that its exception is for. `network` is the one
/// that the fence must still name, if that matters.
pub(crate) async fn wait_ready(
    host: &dyn ProbeHost,
    session: &EngineSession,
    id: &str,
    network: Option<&str>,
    clean: Clean<'_>,
) -> Result<ProxyTestResult, String> {
    let mut fence_err = None;
    let result = timeout(READY, async {
        let mut fenced_at = None;
        loop {
            let ins = engine::inspect(session, id).await.ok()??;
            match ins["State"]["Status"].as_str()? {
                "running" => {
                    let at = ins["State"]["StartedAt"].as_str().unwrap_or_default();
                    if fenced_at.as_deref() != Some(at) {
                        fence_err = fenced_off(host, session, network).await;
                        if fence_err.as_ref().is_some_and(|(_, passes)| !passes) {
                            return None;
                        }
                        fenced_at = fence_err.is_none().then(|| at.to_owned());
                    }
                    if fenced_at.is_some()
                        && let Ok(out) = engine::read_file(session, id, READY_FILE).await
                        && let Some(result) = ready(&out)
                    {
                        // Reading it took a while, and a new connection.
                        fence_err = fenced_off(host, session, network).await;
                        match &fence_err {
                            None => return Some(result),
                            Some((_, false)) => return None,
                            Some(_) => fenced_at = None,
                        }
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
    if let Some((e, _)) = fence_err {
        return Err(fence_failed(&e));
    }
    let mut msg = not_ready();
    let path = format!("/containers/{id}/logs?stdout=1&stderr=1&tail=5");
    if let Ok(raw) = engine::request(session, Method::GET, &path, None).await {
        let tail = log_tail(clean, &api::demux_docker_logs(&raw));
        if !tail.is_empty() {
            msg.push(' ');
            msg.push_str(&ts("go.runtime.proxy.tunnelLog", &[("log", &tail)]));
        }
    }
    Err(msg)
}

fn not_ready() -> String {
    let seconds = Arg::N(READY.as_secs() as i64);
    t("go.runtime.proxy.tunnelTimeout", &[("seconds", seconds)])
}

/// [`wait_ready`] for a tunnel that can have a gate: the ready file of an isolated one stays
/// when its gate goes down, and it has no way out then.
pub(crate) async fn wait_gated(
    host: &dyn ProbeHost,
    session: &EngineSession,
    id: &str,
    network: Option<&str>,
    tag: &str,
    clean: Clean<'_>,
) -> Result<ProxyTestResult, String> {
    let exit = wait_ready(host, session, id, network, clean).await?;
    if !tag.is_empty() && gate::state(session, tag).await? != gate::State::Runs {
        return Err(not_ready());
    }
    Ok(exit)
}

/// Which attempt made a tunnel: two can have the same name.
const LABEL_ATTEMPT: &str = "cashpilot.attempt";

/// A tunnel to make for a copy.
pub struct Make<'a> {
    pub role: Role<'a>,
    pub definition: &'a Definition,
    pub own_ip: &'a str,
    /// What [`ProbeHost::sidecar_network`] answered.
    pub network: &'a str,
    /// Behind a gate of its own.
    pub isolated: bool,
}

/// Why there is no tunnel.
#[derive(Debug)]
pub struct Failed {
    pub text: String,
    /// No tunnel of this attempt exists, and none can still come. A gate whose create was not
    /// answered can: the clean-up takes it.
    pub gone: bool,
}

/// What an attempt has made so far. It goes unless the attempt ends well, also when the
/// caller stops waiting.
struct Attempt {
    session: Arc<EngineSession>,
    id: String,
    /// The label that only the tunnel of this attempt has.
    mark: String,
    tag: String,
    open: bool,
}
impl Attempt {
    /// Whether all of it is confirmed as gone.
    fn undo(&mut self) -> impl Future<Output = bool> + Send + 'static {
        self.open = false;
        let session = self.session.clone();
        let (id, mark, tag) = (self.id.clone(), self.mark.clone(), self.tag.clone());
        async move {
            let undo = async {
                let mut gone = true;
                if !id.is_empty() {
                    let _ = engine::stop(&session, &id, engine::TUNNEL_STOP).await;
                    gone = engine::delete(&session, &id, true).await.is_ok();
                } else {
                    // The answer to its create can be what was lost. It never ran.
                    match read::list(&session, &[&mark]).await {
                        Ok(rows) => {
                            for id in rows.iter().filter_map(engine::hex_id) {
                                gone &= engine::delete(&session, id, true).await.is_ok()
                            }
                        }
                        Err(_) => gone = false,
                    }
                }
                gone & gate::remove(&session, &tag).await.is_ok()
            };
            timeout(Duration::from_secs(60), undo)
                .await
                .unwrap_or(false)
        }
    }
}
impl Drop for Attempt {
    fn drop(&mut self) {
        if self.open
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(self.undo());
        }
    }
}

/// Make and start a tunnel, and wait for its exit. After any failure what was made of it is
/// removed again. Texts can hold a login.
pub async fn make(
    host: &dyn ProbeHost,
    session: Arc<EngineSession>,
    want: Make<'_>,
    clean: Clean<'_>,
) -> Result<(String, ProxyTestResult), Failed> {
    let nothing = |text| Failed { text, gone: true };
    let role = &want.role;
    let label = role
        .proxy
        .map_or(role.service.into(), |id| format!("{}-p{id}", role.service));
    let mut own = files(want.definition, want.own_ip, &label)
        .await
        .map_err(nothing)?;
    let image = tunnel_image(&std::env::var("CASHPILOT_TUNNEL_IMAGE").unwrap_or_default())
        .map_err(nothing)?;
    let mut body = body(role, &image, want.network).map_err(nothing)?;
    let mut tag = String::new();
    if want.isolated {
        tag = gate::new_tag(&session).await.map_err(nothing)?;
        isolate(&mut body, &tag);
    }
    let mut mark = [0; 6];
    getrandom::fill(&mut mark).map_err(|e| nothing(e.to_string()))?;
    let mark = hex::encode(mark);
    body["Labels"][LABEL_ATTEMPT] = json!(mark);
    // One that fails leaves a copy of the exact image that is there already.
    let _ = api::pull_image(&session, &image).await;
    let mut attempt = Attempt {
        session: session.clone(),
        id: String::new(),
        mark: format!("{LABEL_ATTEMPT}={mark}"),
        tag: tag.clone(),
        open: true,
    };
    let mut lost = false;
    let made = async {
        if want.isolated {
            gate::network(&session, &tag).await?;
        }
        let made = engine::create(&session, role.name, &body).await;
        attempt.id = made.map_err(|e| {
            lost = matches!(e, engine::NotMade::Unknown(_));
            ts(
                "go.runtime.proxy.tunnelCreateFailed",
                &[("error", e.text())],
            )
        })?;
        let id = attempt.id.as_str();
        let failed = |e: String| ts("go.runtime.proxy.tunnelStartFailed", &[("error", &e)]);
        let gate_files = own.clone();
        if want.isolated {
            own.insert("role".into(), "inner".into());
        }
        engine::hand(&session, id, archive(&own))
            .await
            .map_err(|e| {
                failed(format!(
                    "{}: {e}",
                    ts("go.runtime.proxy.handSettingsFailed", &[])
                ))
            })?;
        if want.isolated {
            let up = gate::Up {
                inner: id,
                tag: &tag,
                network: want.network,
                image: &image,
                files: &gate_files,
            };
            gate::up(host, &session, up, clean).await?;
        }
        let network = Some(want.network);
        if let Some((e, _)) = fenced_off(host, &session, network).await {
            return Err(fence_failed(&e));
        }
        engine::start(&session, id).await.map_err(failed)?;
        wait_gated(host, &session, id, network, &tag, clean).await
    }
    .await;
    match made {
        Ok(exit) => {
            attempt.open = false;
            Ok((std::mem::take(&mut attempt.id), exit))
        }
        Err(text) => {
            let gone = engine::to_its_end(attempt.undo()).await == Some(true) && !lost;
            Err(Failed { text, gone })
        }
    }
}
