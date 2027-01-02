//! The gate of an isolated tunnel: a tunnel of its own on the outside, and the only thing on
//! the network that the isolated one has. It is made new each time that one starts.
use super::{engine, tunnel};
use crate::{
    bindings::Values,
    probe::{Clean, ProbeHost},
};
use cashpilot_desktop_native::i18n::ts;
use cashpilot_docker_engine::{EngineSession, api};
use http::Method;
use serde_json::{Value, json};
use std::net::Ipv4Addr;

const SERVICE: &str = "proxy-gate";
/// How the watchdog in a tunnel ends it.
pub(crate) const TRIPPED: i64 = 86;

/// The name of gate `tag`, and of its network.
pub fn name(tag: &str) -> String {
    format!("cashpilot-tunnel-gate-{tag}")
}

/// A name for a new gate. Podman is refused before anything is made: it cannot make the
/// network of one.
pub(crate) async fn new_tag(session: &EngineSession) -> Result<String, String> {
    let raw = engine::request(session, Method::GET, "/version", None).await?;
    let version: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let podman = |v: &Value| {
        let name = v["Name"].as_str().unwrap_or_default();
        name.to_ascii_lowercase().contains("podman")
    };
    let parts = version["Components"].as_array();
    if podman(&version["Platform"]) || parts.is_some_and(|all| all.iter().any(podman)) {
        return Err(ts("go.runtime.proxy.isolatedNeedsDocker", &[]));
    }
    let mut tag = [0; 6];
    getrandom::fill(&mut tag).map_err(|e| e.to_string())?;
    Ok(hex::encode(tag))
}

/// Whether this is a tag as [`new_tag`] makes them. Any other one is not put into a path.
fn valid(tag: &str) -> bool {
    !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether these are the labels of something that this app has made, 2.x included.
pub(crate) fn ours(labels: &Value) -> bool {
    labels[api::LABEL_MANAGED] == "true" && labels[api::LABEL_RUNTIME] == api::DESKTOP_RUNTIME_LABEL
}

/// Whether these are the labels of gate `tag`, or of its network.
fn mine(labels: &Value, tag: &str) -> bool {
    ours(labels) && labels[api::LABEL_GATE_OF] == tag
}

fn failed(e: &str) -> String {
    ts("go.runtime.proxy.gateFailed", &[("error", e)])
}

/// Make the network of gate `tag`, if it is not there. Without a parent Docker gives it one
/// that drops what it is sent, so whoever is on it reaches the gate and nothing else.
pub(crate) async fn network(session: &EngineSession, tag: &str) -> Result<(), String> {
    let name = name(tag);
    let path = format!("/networks/{name}");
    let found = engine::send(session, Method::GET, &path, None).await;
    let found = found.map_err(|e| failed(&e))?;
    if found.status.is_success() {
        let net: Value = serde_json::from_slice(&found.body).map_err(|e| failed(&e.to_string()))?;
        if net["Name"] == name {
            if mine(&net["Labels"], tag) && net["Internal"] == true {
                return Ok(());
            }
            let taken = ts("go.runtime.proxy.gateNetworkTaken", &[("name", &name)]);
            return Err(failed(&taken));
        }
    } else if found.status.as_u16() != 404 {
        return Err(failed(&engine::refused(&found)));
    }
    let body = json!({
        "Name":name,"Driver":"macvlan","Internal":true,"EnableIPv6":false,
        "Labels":{(api::LABEL_MANAGED):"true",(api::LABEL_RUNTIME):api::DESKTOP_RUNTIME_LABEL,(api::LABEL_GATE_OF):tag}
    });
    let body = Some(body.to_string().into_bytes());
    engine::request(session, Method::POST, "/networks/create", body)
        .await
        .map(drop)
        .map_err(|e| failed(&e))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Missing,
    /// Down, and not by its watchdog.
    Down,
    Tripped,
    Runs,
}

/// Whether container `ins` was ended by its watchdog.
pub(crate) fn tripped(ins: &Value) -> bool {
    ins["State"]["Status"] == "exited" && ins["State"]["ExitCode"].as_i64() == Some(TRIPPED)
}

/// Gate `tag` itself, or none when the name is free or someone else's.
async fn find(session: &EngineSession, tag: &str) -> Result<Option<Value>, String> {
    if !valid(tag) {
        return Ok(None);
    }
    let found = engine::inspect(session, &name(tag)).await?;
    Ok(found.filter(|ins| mine(&ins["Config"]["Labels"], tag)))
}

pub async fn state(session: &EngineSession, tag: &str) -> Result<State, String> {
    let Some(ins) = find(session, tag).await? else {
        return Ok(State::Missing);
    };
    Ok(match ins["State"]["Status"].as_str() {
        Some("running" | "restarting") => State::Runs,
        _ if tripped(&ins) => State::Tripped,
        _ => State::Down,
    })
}

/// Stop gate `tag`, if it is there.
pub(crate) async fn stop(session: &EngineSession, tag: &str, secs: u32) -> Result<(), String> {
    if tag.is_empty() {
        return Ok(());
    }
    match find(session, tag).await?.as_ref().and_then(engine::hex_id) {
        Some(id) => engine::stop(session, id, secs).await,
        None => Ok(()),
    }
}

/// Remove gate `tag` with its login, and its network. Nothing for a tunnel that has none.
pub(crate) async fn remove(session: &EngineSession, tag: &str) -> Result<(), String> {
    if !valid(tag) {
        return Ok(());
    }
    if let Some(id) = find(session, tag).await?.as_ref().and_then(engine::hex_id) {
        let _ = engine::stop(session, id, engine::TUNNEL_STOP).await;
        engine::delete(session, id, true).await?;
    }
    let net = engine::send(
        session,
        Method::GET,
        &format!("/networks/{}", name(tag)),
        None,
    )
    .await?;
    let net = serde_json::from_slice::<Value>(&net.body).unwrap_or_default();
    // One that could not be read is asked for again there.
    if net["Labels"].is_object() && !ours(&net["Labels"]) {
        return Ok(());
    }
    api::remove_network(session, &name(tag), tag)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) struct Up<'a> {
    /// The isolated tunnel. It must be down: it reads the address of its gate as it starts.
    pub inner: &'a str,
    pub tag: &'a str,
    pub network: &'a str,
    pub image: &'a str,
    pub files: &'a Values,
}

/// Give an isolated tunnel a new gate: the old one goes, a new one starts, proves its exit
/// and its address goes into the tunnel. One that fails is removed again, so the tunnel
/// stays without a way out.
pub(crate) async fn up(
    host: &dyn ProbeHost,
    session: &EngineSession,
    want: Up<'_>,
    clean: Clean<'_>,
) -> Result<(), String> {
    if !valid(want.tag) {
        return Err(failed("invalid gate tag"));
    }
    let name = name(want.tag);
    if let Some(old) = engine::inspect(session, &name).await? {
        if !mine(&old["Config"]["Labels"], want.tag) {
            return Err(ts("go.runtime.proxy.stagedInTheWay", &[("name", &name)]));
        }
        let id = engine::hex_id(&old).ok_or("invalid Docker container ID")?;
        let _ = engine::stop(session, id, engine::TUNNEL_STOP).await;
        engine::delete(session, id, true)
            .await
            .map_err(|e| failed(&e))?;
    }
    network(session, want.tag).await?;
    let role = tunnel::Role {
        name: &name,
        service: SERVICE,
        proxy: None,
    };
    let mut body = tunnel::body(&role, want.image, want.network)?;
    body["Labels"][api::LABEL_GATE_OF] = json!(want.tag);
    body["HostConfig"]["Sysctls"]["net.ipv4.ip_forward"] = json!("1");
    let mut files = want.files.clone();
    files.insert("gate".into(), "1".into());
    let id = engine::create(session, &name, &body)
        .await
        .map_err(|e| failed(e.text()))?;
    let run = async {
        let join = json!({"Container":id}).to_string().into_bytes();
        let path = format!("/networks/{name}/connect");
        engine::request(session, Method::POST, &path, Some(join))
            .await
            .map_err(|e| failed(&e))?;
        engine::hand(session, &id, tunnel::archive(&files))
            .await
            .map_err(|e| failed(&e))?;
        engine::start(session, &id).await.map_err(|e| failed(&e))?;
        tunnel::wait_ready(host, session, &id, Some(want.network), clean).await?;
        let ins = engine::inspect(session, &id).await?;
        let address = ins
            .as_ref()
            .and_then(|ins| ins["NetworkSettings"]["Networks"][&name]["IPAddress"].as_str())
            .and_then(|ip| ip.parse::<Ipv4Addr>().ok())
            .ok_or_else(|| ts("go.runtime.proxy.gateNoAddress", &[]))?;
        let address = Values::from([("gate_ip".into(), address.to_string())]);
        engine::hand(session, want.inner, tunnel::archive(&address))
            .await
            .map_err(|e| failed(&e))
    };
    let done = run.await;
    if done.is_err() {
        let _ = engine::stop(session, &id, engine::TUNNEL_STOP).await;
        let _ = engine::delete(session, &id, true).await;
    }
    done
}
