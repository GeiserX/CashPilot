//! Live port of app/gvisor_check.py. A runtime registration only selects
//! a target. The kernel and DNS verdicts come from that target's stdout.
use crate::state::{ISOLATION_NETWORK, WorkerState};
use axum::http::Method;
use cashpilot_worker_runtime::{DockerError, DockerResponse, MANAGED_LABEL};
use chrono::{SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, net::IpAddr, path::Path, time::Duration};

type Result<T> = std::result::Result<T, DockerError>;

fn invalid() -> DockerError {
    DockerError::Protocol("invalid gVisor check response".into())
}

/// The convenience methods accept any 2xx. Here a status is part of the
/// observation (in particular, a 304 start is not a fresh probe).
async fn request(
    state: &WorkerState,
    method: Method,
    path: &str,
    body: Option<&Value>,
    expected: u16,
) -> Result<DockerResponse> {
    let timeout = Duration::from_secs(if path.ends_with("/wait") { 60 } else { 30 });
    let result = state
        .docker
        .request_with_timeout(method, path, body, timeout)
        .await;
    state.record_docker_result(&result);
    let reply = result?;
    match reply.status {
        code if code == expected => Ok(reply),
        404 if reply
            .json()
            .ok()
            .and_then(|v| v["message"].as_str().map(|s| !s.is_empty()))
            == Some(true) =>
        {
            Err(DockerError::NotFound(path.into()))
        }
        403 => Err(DockerError::Api {
            status: 403,
            message: path.into(),
        }),
        _ => Err(invalid()),
    }
}

async fn get(state: &WorkerState, path: &str) -> Result<Value> {
    request(state, Method::GET, path, None, 200).await?.json()
}

#[derive(Deserialize)]
struct Info {
    #[serde(rename = "Runtimes")]
    runtimes: BTreeMap<String, Runtime>,
}

#[derive(Deserialize)]
struct Runtime {
    #[serde(default)]
    path: String,
    #[serde(rename = "runtimeArgs")]
    runtime_args: Option<Vec<String>>,
    args: Option<Vec<String>>,
}

impl Runtime {
    fn hostnet(&self) -> bool {
        let args = self
            .runtime_args
            .as_deref()
            .filter(|a| !a.is_empty())
            .or(self.args.as_deref())
            .unwrap_or_default();
        for (i, arg) in args.iter().enumerate() {
            if arg == "--network" {
                return args.get(i + 1).is_some_and(|v| v == "host");
            }
            if let Some(value) = arg.strip_prefix("--network=") {
                return value == "host";
            }
        }
        false
    }
}

async fn targets(state: &WorkerState) -> Result<(bool, Vec<String>)> {
    let ping = state.docker.ping().await;
    state.record_ping_result(&ping);
    ping.map_err(|_| invalid())?;
    let reply = request(state, Method::GET, "/info", None, 200).await?;
    let info: Info = serde_json::from_slice(&reply.body).map_err(|_| invalid())?;
    let mut installed = false;
    let mut targets = Vec::new();
    for (name, spec) in info.runtimes {
        if name.trim().is_empty() {
            return Err(invalid());
        }
        let binary = if spec.path.is_empty() {
            name.as_str()
        } else {
            Path::new(&spec.path)
                .file_name()
                .and_then(|p| p.to_str())
                .ok_or_else(invalid)?
        };
        if !binary.starts_with("runsc") {
            continue;
        }
        installed = true;
        if spec.hostnet()
            && (!state.docker_proxied
                || matches!(
                    name.as_str(),
                    "runc" | "runsc" | "runsc-hostnet" | "runsc-hostnet-raw"
                ))
        {
            targets.push(name);
        }
    }
    Ok((installed, targets))
}

// lan_fence.effective_network, resolved afresh. No fence or network is created.
async fn network(state: &WorkerState) -> Result<&str> {
    if let Some(net) = state.container_network.as_deref().filter(|s| !s.is_empty()) {
        return Ok(net);
    }
    if state.isolation_env.eq_ignore_ascii_case("off") {
        return Ok("");
    }
    let version = get(state, "/version").await?;
    let mut names = Vec::new();
    if let Some(platform) = version.get("Platform") {
        names.push(platform["Name"].as_str().ok_or_else(invalid)?);
    }
    if let Some(components) = version.get("Components") {
        for component in components.as_array().ok_or_else(invalid)? {
            names.push(component["Name"].as_str().ok_or_else(invalid)?);
        }
    }
    if names.is_empty() || names.iter().any(|name| name.trim().is_empty()) {
        return Err(invalid());
    }
    if names
        .iter()
        .any(|s| s.to_ascii_lowercase().contains("podman"))
    {
        return Ok("");
    }
    if state.isolation_env.eq_ignore_ascii_case("on")
        || state.data_dir.join(".isolation_on").is_file()
    {
        return Ok(ISOLATION_NETWORK);
    }
    let missing = match get(state, &format!("/networks/{ISOLATION_NETWORK}")).await {
        Ok(net) => {
            if net["Name"] != ISOLATION_NETWORK {
                return Err(invalid());
            }
            if net["Labels"]["cashpilot.isolation"] == "managed" {
                return Ok(ISOLATION_NETWORK);
            }
            false
        }
        Err(DockerError::NotFound(_)) => true,
        Err(e) => return Err(e),
    };
    let mut bridge = false;
    let filters = json!({"label":[format!("{MANAGED_LABEL}=true")]});
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("all", "1")
        .append_pair("filters", &filters.to_string())
        .finish();
    let list = get(state, &format!("/containers/json?{query}")).await?;
    for item in list.as_array().ok_or_else(invalid)? {
        let id = container_id(item)?;
        let container = get(state, &format!("/containers/{id}/json")).await?;
        if container_id(&container)? != id
            || crate::guards::label(&container, MANAGED_LABEL) != Some("true")
        {
            return Err(invalid());
        }
        let nets = container["NetworkSettings"]["Networks"]
            .as_object()
            .ok_or_else(invalid)?;
        let mode = container["HostConfig"]["NetworkMode"]
            .as_str()
            .ok_or_else(invalid)?;
        if missing && nets.contains_key(ISOLATION_NETWORK) {
            return Ok(ISOLATION_NETWORK);
        }
        bridge |= nets.contains_key("bridge") || matches!(mode, "bridge" | "default");
    }
    Ok(if bridge { "" } else { ISOLATION_NETWORK })
}

fn full_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn container_id(container: &Value) -> Result<&str> {
    container["Id"]
        .as_str()
        .filter(|id| full_id(id))
        .ok_or_else(invalid)
}

async fn image(state: &WorkerState) -> Result<Option<String>> {
    for name in [state.hostname.as_str(), "cashpilot-worker"] {
        if name.is_empty() {
            continue;
        }
        if !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || name.starts_with('.')
        {
            return Err(invalid());
        }
        match get(state, &format!("/containers/{name}/json")).await {
            Ok(me) => {
                let image = me["Image"]
                    .as_str()
                    .filter(|s| s.strip_prefix("sha256:").is_some_and(full_id))
                    .ok_or_else(invalid)?;
                return Ok(Some(image.to_owned()));
            }
            // The socket proxy answers 403 for a container without the worker's owner label,
            // such as the worker itself as a Home Assistant add-on. Like 3.x
            // `self_update._self_container`, go on to the named image.
            Err(DockerError::NotFound(_) | DockerError::Api { status: 403, .. }) => (),
            Err(e) => return Err(e),
        }
    }
    Ok(state.helper_image.clone())
}

/// Never delete or start a name supplied by Docker. Inspect the deterministic
/// probe name, require both ownership labels, then operate only by full ID.
async fn owned(state: &WorkerState, name: &str) -> Result<Option<String>> {
    match get(state, &format!("/containers/{name}/json")).await {
        Ok(container) => {
            let labels = &container["Config"]["Labels"];
            if container["Name"] != format!("/{name}")
                || labels["cashpilot.probe"] != "gvisor-check"
                || labels["cashpilot.probe.worker"] != state.client_id
            {
                return Err(invalid());
            }
            Ok(Some(container_id(&container)?.to_owned()))
        }
        Err(DockerError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The probe a create answered for, by the full ID that create returned: used only when the
/// name no longer finds it, and accepted only with both ownership labels.
async fn owned_id(state: &WorkerState, id: &str) -> Result<Option<String>> {
    if !full_id(id) {
        return Err(invalid());
    }
    match get(state, &format!("/containers/{id}/json")).await {
        Ok(container) => {
            let labels = &container["Config"]["Labels"];
            if container_id(&container)? != id
                || labels["cashpilot.probe"] != "gvisor-check"
                || labels["cashpilot.probe.worker"] != state.client_id
            {
                return Err(invalid());
            }
            Ok(Some(id.to_owned()))
        }
        Err(DockerError::NotFound(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

async fn remove(state: &WorkerState, id: &str) -> Result<()> {
    match request(
        state,
        Method::DELETE,
        &format!("/containers/{id}?force=1&v=1"),
        None,
        204,
    )
    .await
    {
        // A probe that disappeared between inspect and removal is already gone.
        Ok(_) | Err(DockerError::NotFound(_)) => Ok(()),
        Err(err) => Err(err),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    release: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    dns: Vec<IpAddr>,
    #[serde(default)]
    dns_error: String,
}

fn judge(raw: &[u8]) -> Result<Value> {
    // Non-TTY logs are multiplexed. Do not accept stderr, truncated frames,
    // invalid UTF-8, multiple JSON documents, or contradictory DNS results.
    let mut remaining = raw;
    let mut stdout = Vec::new();
    while !remaining.is_empty() {
        let (header, rest) = remaining.split_at_checked(8).ok_or_else(invalid)?;
        if header[..4] != [1, 0, 0, 0] {
            return Err(invalid());
        }
        let length = u32::from_be_bytes(header[4..].try_into().map_err(|_| invalid())?) as usize;
        let (chunk, tail) = rest.split_at_checked(length).ok_or_else(invalid)?;
        stdout.extend_from_slice(chunk);
        remaining = tail;
    }
    let observed: Observation = serde_json::from_slice(&stdout).map_err(|_| invalid())?;
    let release = observed.release;
    if release.trim().is_empty()
        || observed.dns.len() > 4
        || (!observed.dns.is_empty() && !observed.dns_error.is_empty())
    {
        return Err(invalid());
    }
    let kernel = format!("{release} {}", observed.version)
        .to_ascii_lowercase()
        .contains("gvisor");
    let kernel_why = if kernel {
        format!("gVisor's kernel answered ({release})")
    } else {
        format!("the probe ran on a real Linux kernel ({release}), so this runtime is not gVisor")
    };
    let dns = !observed.dns.is_empty();
    let dns_why = if dns {
        "cloudflare.com resolved".to_owned()
    } else {
        let reason = if observed.dns_error.is_empty() {
            "no answer"
        } else {
            &observed.dns_error
        };
        format!(
            "cloudflare.com did not resolve ({reason}); gVisor needs the --network=host passthrough for Docker's DNS on this network"
        )
    };
    Ok(json!({"kernel":kernel,"kernel_why":kernel_why,"dns":dns,"dns_why":dns_why}))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Wait {
    status_code: i64,
    error: Option<Value>,
}

async fn observe(state: &WorkerState, id: &str) -> Result<Value> {
    let path = format!("/containers/{id}");
    request(state, Method::POST, &format!("{path}/start"), None, 204).await?;
    let wait = request(state, Method::POST, &format!("{path}/wait"), None, 200).await?;
    let status: Wait = serde_json::from_slice(&wait.body).map_err(|_| invalid())?;
    if status.error.is_some() {
        return Err(invalid());
    }
    let logs = request(
        state,
        Method::GET,
        &format!("{path}/logs?stdout=1&stderr=0"),
        None,
        200,
    )
    .await?;
    if status.status_code != 0 {
        return Ok(
            json!({"kernel":false,"dns":false,"error":format!("the probe exited with status {}",status.status_code)}),
        );
    }
    judge(&logs.body)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
struct Created {
    id: String,
    #[allow(dead_code)]
    warnings: Option<Vec<String>>,
}

/// Probes Docker may not have removed. `names` is 3.x's `leftovers`, which also holds a name that
/// another container has. `removable` holds only probes whose labels said they are ours, by ID, so
/// that the Fleet page never tells the owner to remove somebody else's container.
#[derive(Default)]
struct Leftovers {
    names: Vec<String>,
    removable: Vec<Value>,
}

impl Leftovers {
    fn unconfirmed(&mut self, name: &str) {
        self.names.push(name.to_owned());
    }

    fn ours(&mut self, name: &str, id: &str) {
        self.names.push(name.to_owned());
        let row = json!({"name": name, "id": id});
        if !self.removable.contains(&row) {
            self.removable.push(row);
        }
    }
}

async fn probe(
    state: &WorkerState,
    name: &str,
    spec: &Value,
    leftovers: &mut Leftovers,
) -> Result<Value> {
    // 3.x `gvisor_check._probe`: `_remove(client, [])` discards pre-cleanup warnings
    // and never removes a container this worker does not own.
    match owned(state, name).await {
        Ok(None) => (),
        Ok(Some(id)) => {
            if let Err(err) = remove(state, &id).await {
                eprintln!("Could not remove stale gVisor probe {name}: {err}");
            }
        }
        Err(err) => {
            eprintln!("Pre-cleanup skipped for gVisor probe {name}: {err}");
        }
    }
    let creation = request(
        state,
        Method::POST,
        &format!("/containers/create?name={name}"),
        Some(spec),
        201,
    )
    .await
    .and_then(|response| serde_json::from_slice::<Created>(&response.body).map_err(|_| invalid()));
    // Docker can finish creating even if its answer was lost. Recover only
    // the labelled probe at our name, never an arbitrary ID from a bad reply.
    let id = match owned(state, name).await {
        Ok(Some(id)) => id,
        Ok(None) => {
            // A failed create and no probe at our name: nothing is left over
            // (`gvisor_check._remove`: `except NotFound: pass`).
            let Ok(created) = creation else {
                return Err(invalid());
            };
            // Docker created a probe the name no longer finds. 3.x keeps the handle the create
            // gave and removes by it, so look the probe up by that ID and remove it only once
            // its labels say it is ours; one that cannot be confirmed gone is a leftover.
            match owned_id(state, &created.id).await {
                Ok(None) => (),
                Ok(Some(id)) => {
                    if remove(state, &id).await.is_err() {
                        leftovers.ours(name, &id);
                    }
                }
                Err(_) => leftovers.unconfirmed(name),
            }
            return Err(invalid());
        }
        Err(e) => {
            leftovers.unconfirmed(name);
            return Err(e);
        }
    };
    let result = match creation {
        Ok(created) if created.id == id => observe(state, &id).await,
        _ => Err(invalid()),
    };
    // 3.x `gvisor_check._probe`: post-cleanup removal failure records a leftover without
    // vetoing the kernel and DNS results already observed.
    if let Err(err) = remove(state, &id).await {
        eprintln!("Could not remove the gVisor probe {name}: {err}");
        leftovers.ours(name, &id);
    }
    result
}

pub(crate) async fn run(state: &WorkerState) -> Result<Value> {
    let (installed, targets) = targets(state).await?;
    let net = network(state).await?;
    let mut result = json!({
        "checked_at":Utc::now().to_rfc3339_opts(SecondsFormat::Secs,false),
        "network":if net.is_empty(){"bridge"}else{net},
        "runtimes":[],
        "state":"red"
    });
    if targets.is_empty() {
        result["state"] = json!("not_installed");
        result["message"] = json!(if installed {
            "Docker has gVisor registered, but not with --network=host, which Docker's DNS needs on this network."
        } else {
            "Docker on this host has no gVisor runtime registered."
        });
        return Ok(result);
    }
    let Some(image) = image(state).await? else {
        result["message"] = json!("The worker could not find its own image to run the probe from.");
        return Ok(result);
    };
    let mut spec = json!({
        "Image":image,"Entrypoint":["/app/cashpilot-worker","gvisor-probe"],
        "User":"65534:65534","Healthcheck":{"Test":["NONE"]},
        "Labels":{"cashpilot.probe":"gvisor-check","cashpilot.probe.worker":state.client_id},
        "HostConfig":{"CapDrop":["ALL"],"SecurityOpt":["no-new-privileges:true"],
            "ReadonlyRootfs":true,"Privileged":false,"PidsLimit":64,"Memory":134217728}
    });
    if !net.is_empty() {
        spec["HostConfig"]["NetworkMode"] = json!(net);
        match &state.container_dns {
            Ok(Some(dns)) => spec["HostConfig"]["Dns"] = json!(dns),
            Ok(None) => (),
            Err(()) => {
                result["message"] = json!(
                    "CASHPILOT_CONTAINER_DNS is not a list of IP addresses, so no earner can start on this network."
                );
                return Ok(result);
            }
        }
    }
    let tag = hex::encode(Sha256::digest(state.client_id.as_bytes()));
    let name = format!("cashpilot-gvisor-probe-{}", &tag[..8]);
    let mut leftovers = Leftovers::default();
    let mut rows = Vec::new();
    for runtime in targets {
        spec["HostConfig"]["Runtime"] = json!(runtime);
        let mut row = probe(state, &name, &spec, &mut leftovers).await.unwrap_or_else(|_| {
            json!({
                "kernel": false, "dns": false,
                "error": format!("Docker could not run the probe under {runtime}: invalid or unavailable probe response")
            })
        });
        row["name"] = json!(runtime);
        rows.push(row);
    }
    let green = rows.iter().all(|r| r["kernel"] == true && r["dns"] == true);
    result["runtimes"] = Value::Array(rows);
    if green {
        result["state"] = json!("green");
        result["message"] = json!(
            "Every earner that runs under gVisor here gets gVisor's kernel, and its name lookups work."
        );
    } else {
        result["message"] = json!(
            "gVisor is not protecting the earners correctly on this host; see each runtime below."
        );
    }
    if !leftovers.names.is_empty() {
        result["leftovers"] = json!(leftovers.names);
    }
    if !leftovers.removable.is_empty() {
        result["removable_leftovers"] = json!(leftovers.removable);
    }
    Ok(result)
}
