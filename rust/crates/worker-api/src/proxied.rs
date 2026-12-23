//! Synthetic per-copy worker operations. See proxied.md for the observation schema.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{Method, StatusCode, Uri},
    routing::{delete, get, post},
};
use regex::Regex;
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::Fixture;

type Failure = (StatusCode, Json<Value>);
type Result<T> = std::result::Result<T, Failure>;
type Targets = BTreeMap<String, String>;
type Store = Arc<Mutex<Option<Inventory>>>;

pub fn routes() -> Router {
    Router::new()
        .route(
            "/api/proxied/{slug}/{proxy_id}/deploy",
            get(handle).post(handle),
        )
        .route("/api/proxied/{slug}/{proxy_id}/stop", post(handle))
        .route("/api/proxied/{slug}/{proxy_id}/start", post(handle))
        .route("/api/proxied/{slug}/{proxy_id}/start-checked", post(handle))
        .route("/api/proxied/{slug}/{proxy_id}/restart", post(handle))
        .route("/api/proxied/{slug}/{proxy_id}/logs", get(handle))
        .route("/api/proxied/{slug}/{proxy_id}", delete(handle))
        .with_state(Store::default())
}

fn error(status: StatusCode, detail: impl Into<Value>) -> Failure {
    let detail: Value = detail.into();
    (status, Json(json!({"detail": detail})))
}

fn bad(detail: impl Into<Value>) -> Failure {
    error(StatusCode::BAD_REQUEST, detail)
}

fn conflict(detail: impl Into<Value>) -> Failure {
    error(StatusCode::CONFLICT, detail)
}

fn unavailable(detail: impl Into<Value>) -> Failure {
    error(StatusCode::SERVICE_UNAVAILABLE, detail)
}

fn invalid(loc: Value, kind: &str, msg: &str) -> Failure {
    error(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!([{"loc":loc, "type":kind, "msg":msg}]),
    )
}

// Never put the rejected input, serde diagnostic, or validation context on the wire.
fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|err| {
        if body.is_empty() {
            return invalid(json!(["body"]), "missing", "Field required");
        }
        if err.is_syntax() || err.is_eof() {
            return invalid(
                json!(["body", err.column().saturating_sub(1)]),
                "json_invalid",
                "JSON decode error",
            );
        }
        for (field, loc) in [
            ("proxy", json!(["body", "proxy"])),
            ("earner", json!(["body", "earner"])),
            ("kind", json!(["body", "proxy", "kind"])),
            ("image", json!(["body", "earner", "image"])),
        ] {
            if err
                .to_string()
                .starts_with(&format!("missing field `{field}`"))
            {
                return invalid(loc, "missing", "Field required");
            }
        }
        invalid(json!(["body"]), "value_error", "Invalid request body")
    })
}

fn optional<T: DeserializeOwned>(body: &[u8]) -> Result<Option<T>> {
    if body.is_empty() {
        Ok(None)
    } else {
        parse(body)
    }
}

fn number_error(part: &str, name: &str) -> Failure {
    invalid(
        json!([part, name]),
        "int_parsing",
        "Input should be a valid integer, unable to parse string as an integer",
    )
}

#[derive(Clone, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
struct Key {
    slug: String,
    proxy_id: i64,
}

impl Key {
    fn name(&self) -> String {
        format!("cashpilot-{}-p{}", self.slug, self.proxy_id)
    }

    fn missing(&self) -> Failure {
        error(
            StatusCode::NOT_FOUND,
            format!(
                "No proxied copy of {} through proxy {} on this worker",
                self.slug, self.proxy_id
            ),
        )
    }

    fn recovery(&self) -> Failure {
        conflict(
            json!({"error":"proxy_recovery_conflict","message":format!("Recovery skipped for {}. The deploy record cannot identify the current container", self.name())}),
        )
    }
}

#[derive(Deserialize)]
struct Log {
    text: String,
    #[serde(default)]
    age_hours: f64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Copy {
    container_id: String,
    status: Option<String>,
    held: bool,
    tripped: bool,
    unfinished: bool,
    recovery_conflict: bool,
    routed: bool,
    isolated: bool,
    legacy: bool,
    legacy_live: bool,
    tunnel_missing: bool,
    not_ready: bool,
    replace_on_start: bool,
    recorded_id: Option<String>,
    logs: Vec<Log>,
}

impl Copy {
    fn status(&self) -> &str {
        self.status.as_deref().unwrap_or("running")
    }

    fn live(&self) -> bool {
        matches!(self.status(), "running" | "restarting")
    }

    fn tunnel(&self, key: &Key) -> String {
        let Key { slug, proxy_id } = key;
        if self.legacy {
            format!("cashpilot-tunnel-{slug}-p{proxy_id}")
        } else if self.routed {
            format!("cashpilot-tunnel-p{proxy_id}-{slug}")
        } else if self.isolated {
            format!("cashpilot-tunnel-p{proxy_id}-{slug}.own")
        } else {
            format!("cashpilot-tunnel-p{proxy_id}")
        }
    }
}

#[derive(Default)]
struct Inventory {
    copies: BTreeMap<Key, Copy>,
    revision: u64,
    // Local synthetic offers bind only to observed inventory. No signing or keys.
    offers: BTreeMap<Key, (Targets, String)>,
}

impl Inventory {
    fn seed(fixture: &Value) -> Result<Self> {
        let mut inventory = Self::default();
        for row in items(&fixture["copies"]) {
            let key: Key = serde_json::from_value(row.clone())
                .map_err(|_| unavailable("Invalid synthetic copy"))?;
            let copy: Copy = serde_json::from_value(row.clone())
                .map_err(|_| unavailable("Invalid synthetic copy"))?;
            // "none" is the GET deploy answer for an absent copy, never a Docker ID.
            if matches!(copy.container_id.as_str(), "" | "none")
                || inventory.copies.insert(key, copy).is_some()
            {
                return Err(unavailable("Invalid synthetic copy"));
            }
        }
        Ok(inventory)
    }

    fn target(&self, key: &Key) -> &str {
        self.copies
            .get(key)
            .map_or("none", |copy| &copy.container_id)
    }

    fn next_id(&mut self, name: &str) -> String {
        self.revision += 1;
        format!(
            "{:x}",
            Sha256::digest(format!("fixture:{}:{name}", self.revision))
        )
    }
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

struct Context<'a> {
    key: Key,
    catalog: &'a Value,
    facts: &'a Value,
    version: &'a str,
}

async fn handle(
    State(store): State<Store>,
    Extension(Fixture(fixture)): Extension<Fixture>,
    Path((slug, raw_id)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Result<Json<Value>> {
    let proxy_id = raw_id
        .trim()
        .parse()
        .map_err(|_| number_error("path", "proxy_id"))?;
    let fixture = &fixture["proxied"];
    let ctx = Context {
        facts: &fixture["observations"][format!("{slug}/{proxy_id}")],
        catalog: &fixture["catalog"][&slug],
        version: fixture["version"].as_str().unwrap_or_default(),
        key: Key { slug, proxy_id },
    };
    // No await while holding inventory. Only a harness opting into a sequence
    // reuses mutations across requests to this router.
    let mut local;
    let mut guard;
    let inv = if fixture["persist"] == true {
        guard = store
            .lock()
            .map_err(|_| unavailable("Inventory unavailable"))?;
        if guard.is_none() {
            *guard = Some(Inventory::seed(fixture)?);
        }
        guard.as_mut().expect("inventory initialized above")
    } else {
        local = Inventory::seed(fixture)?;
        &mut local
    };
    let action = uri.path().rsplit('/').next().unwrap_or_default();
    let answer = match (method, action) {
        (Method::DELETE, _) => ctx.remove(inv),
        (Method::GET, "deploy") if ctx.facts["lookup_failed"] == true => Err(unavailable(
            "Could not look up the deploy container in Docker.",
        )),
        (Method::GET, "deploy") => Ok(json!({"expected_container":inv.target(&ctx.key)})),
        (Method::GET, "logs") => ctx.logs(inv, &uri),
        (Method::POST, "deploy") => ctx.deploy(inv, parse(&body)?),
        (Method::POST, "stop") => ctx.stop(inv),
        (Method::POST, "start" | "start-checked") => {
            ctx.start(inv, optional(&body)?, action == "start")
        }
        (Method::POST, "restart") => ctx.restart(inv, optional(&body)?),
        _ => Err(error(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")),
    }?;
    Ok(Json(answer))
}

#[derive(Deserialize)]
struct Proxy {
    kind: String,
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: i64,
    #[serde(default)]
    exit_node: String,
    #[serde(default)]
    login_server: String,
}

impl Proxy {
    fn validate(&self, facts: &Value) -> Result<()> {
        match self.kind.as_str() {
            "http" | "socks5" => {
                if !(1..=65535).contains(&self.port)
                    || !matches(r"^[A-Za-z0-9.-]{1,253}$", &self.host)
                {
                    return Err(bad("A proxy needs a host name or IPv4 address and a port"));
                }
            }
            "tailscale" => {
                if facts["tailscale_ready"] != true
                    || !matches(r"^[A-Za-z0-9._:-]{1,253}$", &self.exit_node)
                {
                    return Err(bad(
                        "A Tailscale proxy needs an auth key and the exit node's 100.x address",
                    ));
                }
                if !self.login_server.is_empty()
                    && !matches(
                        r"^https://[A-Za-z0-9.-]{1,253}(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]*)?$",
                        &self.login_server,
                    )
                {
                    return Err(bad("The Tailscale login server must be an https:// URL"));
                }
            }
            "wireguard" => {
                if facts["wireguard_valid"] != true {
                    return Err(bad(
                        "Paste the WireGuard file, or pick it under \"Or pick the .conf file\".",
                    ));
                }
            }
            other => return Err(bad(format!("Unknown proxy type '{other}'"))),
        }
        Ok(())
    }
}

fn matches(pattern: &str, value: &str) -> bool {
    Regex::new(pattern)
        .expect("fixed validation pattern")
        .is_match(value)
}

#[derive(Deserialize)]
struct Deploy {
    earner: Earner,
    proxy: Proxy,
    #[serde(default, deserialize_with = "provided")]
    expected_container: Option<String>,
    #[serde(default)]
    only_if_running: bool,
    #[serde(default)]
    routed: bool,
    #[serde(default)]
    acknowledged: BTreeSet<String>,
}

// Python distinguishes omission from a supplied field (even null on Start).
fn provided<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct Earner {
    image: String,
    runtime_choice: Option<String>,
    runtime: Option<String>,
    network_mode: Option<String>,
    cap_add: Option<Vec<String>>,
    devices: Option<Vec<String>>,
    resources: Option<Resources>,
    #[serde(default)]
    privileged: bool,
    #[serde(default = "one")]
    instance: i64,
    #[serde(default)]
    ports: BTreeMap<String, Value>,
    #[serde(default)]
    volumes: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    env: BTreeMap<String, serde::de::IgnoredAny>,
    #[serde(default)]
    settle_seconds: i64,
    #[serde(default)]
    expect_image: String,
}

fn one() -> i64 {
    1
}

#[derive(Deserialize)]
struct Resources {
    mem_limit: Option<String>,
    mem_reservation: Option<String>,
    oom_score_adj: Option<i64>,
    cpu_shares: Option<i64>,
}

impl Resources {
    fn validate(&self) -> Result<()> {
        for (field, value) in [
            ("mem_limit", &self.mem_limit),
            ("mem_reservation", &self.mem_reservation),
        ] {
            if let Some(value) = value
                .as_deref()
                .filter(|v| !matches(r"^\d+[bkmgBKMG]?$", v))
            {
                return Err(bad(format!(
                    "Invalid {field} '{value}': expected a size like '768m' or '2g'"
                )));
            }
        }
        if let Some(n) = self.oom_score_adj.filter(|n| !(-1000..=1000).contains(n)) {
            return Err(bad(format!(
                "Invalid oom_score_adj '{n}': must be between -1000 and 1000"
            )));
        }
        if let Some(n) = self.cpu_shares.filter(|n| !(2..=262144).contains(n)) {
            return Err(bad(format!(
                "Invalid cpu_shares '{n}': must be between 2 and 262144 (Docker's default is 1024)"
            )));
        }
        Ok(())
    }
}

fn acknowledge(needs: &[&str], message: impl Into<String>) -> Failure {
    let message: String = message.into();
    bad(json!({"error":"acknowledge_reduced_isolation","needs":needs,"message":message}))
}

impl Context<'_> {
    // Observed failure classes are mapped here, after HTTP validation. Diagnostics
    // supplied by the replay harness must already be safe synthetic text.
    fn check_operation(&self) -> Result<()> {
        let failure = &self.facts["failure"];
        let Some(kind) = failure["kind"].as_str() else {
            return Ok(());
        };
        let message = failure["message"].as_str().unwrap_or("Synthetic failure");
        Err(match kind {
            "missing" => self.key.missing(),
            "network" => conflict(message),
            "unavailable" => unavailable(message),
            "refusal" => error(StatusCode::FORBIDDEN, message),
            "tunnel" | "runtime" => {
                let code = failure["status_code"]
                    .as_u64()
                    .filter(|n| (400..=599).contains(n))
                    .unwrap_or(409);
                error(
                    StatusCode::from_u16(code as u16).unwrap_or(StatusCode::CONFLICT),
                    message,
                )
            }
            "api_error" => {
                let reason: String = message
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(300)
                    .collect();
                conflict(format!("Docker refused the container: {reason}"))
            }
            _ => error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The proxied copy operation failed",
            ),
        })
    }

    fn validate_deploy(&self, spec: &Deploy) -> Result<bool> {
        let Key { slug, proxy_id } = &self.key;
        let e = &spec.earner;
        if !(0..=600).contains(&e.settle_seconds) {
            let (kind, message) = if e.settle_seconds < 0 {
                (
                    "greater_than_equal",
                    "Input should be greater than or equal to 0",
                )
            } else {
                (
                    "less_than_equal",
                    "Input should be less than or equal to 600",
                )
            };
            return Err(invalid(
                json!(["body", "earner", "settle_seconds"]),
                kind,
                message,
            ));
        }
        if !e.expect_image.is_empty() && !matches(r"^sha256:[0-9a-f]{64}$", &e.expect_image) {
            return Err(invalid(
                json!(["body", "earner", "expect_image"]),
                "string_pattern_mismatch",
                "String should match pattern '^(sha256:[0-9a-f]{64})?$'",
            ));
        }
        if e.runtime_choice.is_some() {
            return Err(bad(
                "A copy routed through a proxy runs under Docker's default runtime. Choosing gVisor for it is not supported yet; deploy it without a runtime choice.",
            ));
        }
        if self.facts["removing"] == true {
            return Err(conflict(format!(
                "A removal of {slug} through proxy {proxy_id} is running on this worker; deploy it again once it ends"
            )));
        }
        if !e.ports.is_empty() || e.network_mode.as_deref().is_some_and(|s| !s.is_empty()) {
            return Err(bad(
                "A proxied copy cannot publish ports or choose its network: it lives inside its tunnel",
            ));
        }
        if !spec.routed {
            for source in e.volumes.keys() {
                if !matches(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,254}$", source) {
                    return Err(bad(
                        "A proxied copy keeps data in named volumes only, never a host folder",
                    ));
                }
                if !source.ends_with(&format!("-p{proxy_id}")) {
                    return Err(bad(format!(
                        "A proxied copy's volume must be its own (named …-p{proxy_id}), never the direct service's"
                    )));
                }
            }
        }
        if e.instance != 1 {
            return Err(bad("A proxied copy has no instance number"));
        }
        let requested: BTreeSet<_> = e
            .cap_add
            .iter()
            .flatten()
            .map(|c| c.to_uppercase())
            .collect();
        let caps: BTreeSet<_> = requested
            .iter()
            .map(|s| s.strip_prefix("CAP_").unwrap_or(s))
            .collect();
        let risky: Vec<_> = ["ALL", "SYS_ADMIN"]
            .into_iter()
            .filter(|cap| caps.contains(cap))
            .collect();
        if !risky.is_empty() {
            return Err(bad(format!(
                "A proxied copy cannot hold {}: it reaches past any network namespace",
                risky.join(", ")
            )));
        }
        let mut missing = Vec::new();
        for (cap, ack) in [("NET_ADMIN", "net_admin"), ("NET_RAW", "net_raw")] {
            if caps.contains(cap) && !spec.acknowledged.contains(ack) {
                missing.push(ack);
            }
        }
        if !missing.is_empty() {
            return Err(acknowledge(
                &missing,
                format!(
                    "A proxied copy holds {} only when its owner acknowledges it",
                    missing.join(", ").to_uppercase()
                ),
            ));
        }
        let devices = e.devices.as_deref().unwrap_or_default();
        if devices.iter().any(|dev| {
            dev.split(':')
                .next()
                .unwrap_or_default()
                .trim_end_matches('/')
                != "/dev/net/tun"
        }) {
            return Err(bad("A proxied copy gets no host devices but /dev/net/tun"));
        }
        if !devices.is_empty() && !spec.acknowledged.contains("tun_device") {
            return Err(acknowledge(
                &["tun_device"],
                "A proxied copy gets /dev/net/tun only when its owner acknowledges it",
            ));
        }
        if self.catalog["gpu"] == true {
            return Err(bad("A proxied copy gets no GPU"));
        }
        if self.catalog["udp"] == true {
            if !matches!(spec.proxy.kind.as_str(), "tailscale" | "wireguard") {
                return Err(bad(
                    "This service carries its traffic over UDP, which a SOCKS5 or HTTP proxy does not pass. Use a Tailscale exit node or a WireGuard VPN instead.",
                ));
            }
            if !spec.acknowledged.contains("no_inbound") {
                return Err(acknowledge(
                    &["no_inbound"],
                    "Behind a proxy nobody reaches this service's inbound ports; its owner must acknowledge that first",
                ));
            }
        }
        if self.catalog["proxy_risk"] == true && !spec.acknowledged.contains("account_risk") {
            return Err(acknowledge(
                &["account_risk"],
                format!(
                    "{slug}'s terms restrict or forbid a proxy or VPN and can suspend its account; its owner must acknowledge that first. A dashboard older than this worker cannot ask for that tick: update the dashboard, then tick it there."
                ),
            ));
        }
        self.validate_earner(e, &requested, devices)?;
        spec.proxy.validate(self.facts)?;
        let deviations = items(&self.facts["critical_deviations"])
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        if !deviations.is_empty() && self.facts["critical_approved"] != true {
            return Err(error(
                StatusCode::FORBIDDEN,
                json!({"error":"step_up_required","message":format!("{slug} keeps a wallet or node identity, and this deploy differs from the catalog: {}. That needs the owner's password. Nothing was deployed.",deviations.join("; "))}),
            ));
        }
        Ok(!devices.is_empty() || caps.contains("NET_ADMIN") || caps.contains("NET_RAW"))
    }

    fn validate_earner(
        &self,
        e: &Earner,
        caps: &BTreeSet<String>,
        devices: &[String],
    ) -> Result<()> {
        if let Some(runtime) = e.runtime.as_deref().filter(|s| !s.is_empty()) {
            if self.facts["runtime_lookup_failed"] == true {
                return Err(unavailable(format!(
                    "Cannot verify the '{runtime}' runtime — the Docker daemon is not answering."
                )));
            }
            let runtimes: BTreeSet<_> = items(&self.facts["runtimes"])
                .iter()
                .filter_map(Value::as_str)
                .collect();
            if !runtimes.contains(runtime) {
                let available = if runtimes.is_empty() {
                    "none reported".to_string()
                } else {
                    format!(
                        "['{}']",
                        runtimes.into_iter().collect::<Vec<_>>().join("', '")
                    )
                };
                return Err(bad(format!(
                    "This host's Docker daemon does not provide a '{runtime}' runtime. Available: {available}."
                )));
            }
        }
        let blocked: Vec<_> = e
            .env
            .keys()
            .filter(|key| key.to_ascii_uppercase().starts_with("NVIDIA_"))
            .map(String::as_str)
            .collect();
        if !blocked.is_empty() {
            return Err(error(
                StatusCode::FORBIDDEN,
                format!(
                    "CashPilot sets the NVIDIA_ variables itself; refused: {}",
                    blocked.join(", ")
                ),
            ));
        }
        if e.privileged {
            return Err(error(
                StatusCode::FORBIDDEN,
                "Privileged containers are not allowed",
            ));
        }
        let blocked: Vec<_> = caps
            .iter()
            .map(String::as_str)
            .filter(|cap| {
                !items(&self.catalog["cap_add"])
                    .iter()
                    .any(|v| v.as_str() == Some(*cap))
            })
            .collect();
        if !blocked.is_empty() {
            return Err(error(
                StatusCode::FORBIDDEN,
                format!("Blocked capabilities: {}", blocked.join(", ")),
            ));
        }
        let mut blocked = BTreeSet::new();
        for dev in devices {
            let parts: Vec<_> = dev.split(':').collect();
            if parts.len() > 3 || dev.contains('\0') || dev.chars().any(char::is_whitespace) {
                blocked.insert(dev.as_str());
            } else if self.catalog["tun_device"] != true {
                blocked.insert("/dev/net/tun");
            } else if parts
                .get(1)
                .is_some_and(|s| s.trim_end_matches('/') != "/dev/net/tun")
            {
                blocked.insert(dev.as_str());
            }
        }
        if !blocked.is_empty() {
            return Err(error(
                StatusCode::FORBIDDEN,
                format!(
                    "Blocked devices: {}",
                    blocked.into_iter().collect::<Vec<_>>().join(", ")
                ),
            ));
        }
        for source in e.volumes.keys() {
            if items(&self.facts["blocked_volumes"])
                .iter()
                .any(|v| v.as_str() == Some(source.as_str()))
            {
                return Err(error(
                    StatusCode::FORBIDDEN,
                    format!("Volume mount '{source}' is blocked"),
                ));
            }
        }
        if let Some(resources) = &e.resources {
            resources.validate()?;
        }
        Ok(())
    }

    fn old_ui(&self, then: &str) -> Failure {
        let build = self.version.trim().trim_start_matches('v');
        let version = if matches(r"^[0-9]+\.[0-9]+", build) {
            format!("CashPilotClub v{build}")
        } else {
            "a newer CashPilotClub".to_owned()
        };
        conflict(format!(
            "This worker runs {version} and replaces an existing container only when the UI confirms which container it replaces, and this UI is too old to do that. Update the UI, then {then}. Nothing was changed."
        ))
    }

    fn changed(&self, actual: &str) -> Failure {
        conflict(
            json!({"error":"deploy_target_changed","message":"The container on this worker no longer matches the deploy request. Review the current container and use Redeploy to confirm a replacement.","current_container":actual}),
        )
    }

    fn exit(&self) -> Value {
        match self.facts["exit_ip"].as_str() {
            Some(ip) => {
                json!({"ip":ip,"country":self.facts["country"].as_str().unwrap_or_default()})
            }
            None => json!({}),
        }
    }

    fn deploy(&self, inv: &mut Inventory, spec: Deploy) -> Result<Value> {
        let isolated = self.validate_deploy(&spec)?;
        let Key { slug, proxy_id } = &self.key;
        let name = self.key.name();
        if self.facts["deadline_elapsed"] == true {
            let image = if spec.earner.image.is_empty() {
                slug
            } else {
                &spec.earner.image
            };
            return Err(conflict(format!(
                "The deploy of {image} ran past its 60-minute limit, so it was abandoned before its container was created. Try again."
            )));
        }
        if spec.routed {
            let elsewhere: Vec<_> = inv
                .copies
                .iter()
                .filter(|(key, c)| key.slug == *slug && key.proxy_id != *proxy_id && c.routed)
                .map(|(key, _)| key.name())
                .collect();
            if !elsewhere.is_empty() {
                return Err(conflict(format!(
                    "{slug} already runs through another proxy on this worker ({}). Remove it first, then deploy it through this one; nothing changed",
                    elsewhere.join(", ")
                )));
            }
            let direct: Vec<_> = items(&self.catalog["direct"])
                .iter()
                .filter_map(Value::as_str)
                .collect();
            if !direct.is_empty() {
                return Err(conflict(format!(
                    "{slug} already runs from this worker's own IP ({}). Remove it first, then deploy it with a route; nothing changed",
                    direct.join(", ")
                )));
            }
        }
        self.check_operation()?;
        let old = inv.copies.get(&self.key);
        if spec.only_if_running && !old.is_some_and(|c| c.live() && !c.held) {
            return Err(conflict(format!(
                "{name} is not running, so it was left as it was"
            )));
        }
        if old.is_some_and(|c| c.recovery_conflict) {
            return Err(self.key.recovery());
        }
        let actual = inv.target(&self.key);
        if spec.expected_container.as_deref().unwrap_or("none") != actual {
            return Err(if spec.expected_container.is_none() {
                self.old_ui("redeploy")
            } else {
                self.changed(actual)
            });
        }
        let routed = spec.routed || old.is_some_and(|c| c.routed);
        let mut id = inv.next_id(&name);
        if id == inv.target(&self.key) {
            id = inv.next_id(&name);
        }
        let mut copy = Copy {
            container_id: id.clone(),
            recorded_id: Some(id.clone()),
            routed,
            isolated,
            ..Copy::default()
        };
        if self.facts["lost_deploy_reply"] == true {
            copy.unfinished = true;
            // A start Docker did not answer is reported only when it was not seen running.
            copy.status = Some(
                self.facts["lost_deploy_status"]
                    .as_str()
                    .unwrap_or("exited")
                    .to_owned(),
            );
            inv.copies.insert(self.key.clone(), copy);
            let detail = "The start's answer was lost";
            if spec.routed {
                return Err(unavailable(
                    json!({"error":"routed_copy_may_exist","message":format!("{detail}. {slug} stays routed through proxy {proxy_id} on this worker, because its routed copy may still exist: {name}")}),
                ));
            }
            return Err(unavailable(detail));
        }
        let tunnel_id = format!("{:x}", Sha256::digest(copy.tunnel(&self.key)));
        inv.copies.insert(self.key.clone(), copy);
        Ok(json!({"status":"deployed","container_id":id,"tunnel_id":tunnel_id,"exit":self.exit()}))
    }
}

#[derive(Deserialize)]
struct Start {
    proxy: Proxy,
    #[serde(default, deserialize_with = "provided")]
    expected_container: Option<Option<String>>,
    expected_containers: Option<Targets>,
    group_approval: Option<String>,
    #[serde(default)]
    unless_tripped: bool,
}

#[derive(Deserialize)]
struct Restart {
    #[serde(default)]
    report_stopped: bool,
}

impl Context<'_> {
    fn durability(&self, response: &mut Value, action: &str) {
        if let Some(reason) = self.facts["flush_error"].as_str() {
            let name = self.key.name();
            let (verb, past) = if action == "stop" {
                ("Stop", "stopped")
            } else {
                ("Start", "started")
            };
            response["durable"] = json!(false);
            response["warning"] = json!(format!(
                "{name} was {past}, but the {action} may not survive a power cut. {reason}. {verb} it again once the disk is healthy."
            ));
            response["warning_wire"] = json!({"code":format!("reason.tunnel.{action}_not_durable"),"params":{"name":name,"error":reason}});
        }
    }

    fn stop(&self, inv: &mut Inventory) -> Result<Value> {
        self.check_operation()?;
        let c = inv
            .copies
            .get_mut(&self.key)
            .ok_or_else(|| self.key.missing())?;
        let wanted = if c.legacy || c.tunnel_missing {
            c.legacy_live && !c.tunnel_missing
        } else {
            true
        };
        let was_running = c.live() || (!c.held && wanted);
        c.status = Some("exited".into());
        c.held = true;
        c.legacy_live = false;
        let mut answer = json!({"status":"stopped","was_running":was_running});
        self.durability(&mut answer, "stop");
        Ok(answer)
    }

    fn start(&self, inv: &mut Inventory, spec: Option<Start>, legacy: bool) -> Result<Value> {
        let spec = spec.as_ref();
        let group = spec.and_then(|s| s.expected_containers.as_ref());
        if let Some(targets) = group {
            let proof = spec.and_then(|s| s.group_approval.as_ref());
            if !inv
                .offers
                .get(&self.key)
                .is_some_and(|(offered, id)| offered == targets && Some(id) == proof)
            {
                return Err(conflict(
                    json!({"error":"invalid_proxy_start_approval","message":"This approval does not match the requested copies. Click Start again to review them."}),
                ));
            }
        }
        if let Some(s) = spec {
            s.proxy.validate(self.facts)?;
        }
        self.check_operation()?;
        let old_ui = legacy && spec.is_none_or(|s| s.expected_container.is_none());
        let expected = if let Some(targets) = group {
            if !targets.contains_key(&self.key.slug)
                || targets.iter().any(|(slug, id)| {
                    !matches(r"^[a-z0-9][a-z0-9_-]*$", slug) || !matches(r"^[0-9a-f]{64}$", id)
                })
            {
                return Err(error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Expected full Docker IDs for all copies in the Start approval.",
                ));
            }
            targets.get(&self.key.slug)
        } else {
            spec.and_then(|s| s.expected_container.as_ref()?.as_ref())
                .filter(|id| !id.is_empty() && *id != "none")
        };
        let current = inv.copies.get(&self.key);
        if current.is_some_and(|c| c.recovery_conflict) {
            return Err(self.key.recovery());
        }
        if expected.is_some_and(|id| id != inv.target(&self.key)) {
            return Err(if old_ui {
                self.old_ui("Start the copy again")
            } else {
                self.changed(inv.target(&self.key))
            });
        }
        let copy = current.ok_or_else(|| self.key.missing())?;
        let name = self.key.name();
        if copy.unfinished {
            return Err(conflict(format!(
                "{name} was not started: a deploy that did not finish left it, so it is not the copy. The next heartbeat removes it; deploy the service again."
            )));
        }
        if spec.is_some_and(|s| s.unless_tripped) && copy.tripped {
            return Err(conflict(
                json!({"error":"tunnel_tripped","message":format!("{name}: The watchdog of its tunnel stopped it: the tunnel's firewall changed, or traffic left from this box's own IP. It stays stopped until you start it.")}),
            ));
        }
        if copy.tunnel_missing && spec.is_none() {
            return Err(conflict(format!(
                "The tunnel of {name} is gone. Start it from the dashboard of a current UI, or remove the copy and add it again."
            )));
        }
        let moved =
            if copy.replace_on_start || copy.tunnel_missing || (copy.legacy && spec.is_some()) {
                self.check_members(inv, expected, group, old_ui)?
            } else {
                Vec::new()
            };
        let c = inv.copies.get_mut(&self.key).expect("selected copy");
        c.tripped = false;
        c.held = false;
        if c.not_ready {
            return Err(conflict(format!(
                "{name} was not started: its tunnel was not ready, restarted or could not be read just as it started, or an older worker made it and it is replaced first. It stays marked to run, so the heartbeat starts it once its tunnel is ready."
            )));
        }
        c.status = Some("running".into());
        c.tunnel_missing = false;
        c.legacy &= spec.is_none();
        c.replace_on_start = false;
        // Each moved member is recreated in the new tunnel; an in-place Start keeps its ID.
        for key in moved {
            let id = inv.next_id(&key.name());
            let member = inv.copies.get_mut(&key).expect("moved member");
            member.container_id = id.clone();
            member.recorded_id = Some(id);
        }
        let mut answer = json!({"status":"started","exit":self.exit()});
        self.durability(&mut answer, "start");
        Ok(answer)
    }

    fn check_members(
        &self,
        inv: &mut Inventory,
        expected: Option<&String>,
        group: Option<&Targets>,
        old_ui: bool,
    ) -> Result<Vec<Key>> {
        let selected = &inv.copies[&self.key];
        let tunnel = selected.tunnel(&self.key);
        let mut targets = Targets::new();
        let mut members = Vec::new();
        let mut mismatch = false;
        for (key, c) in &inv.copies {
            // A held peer stays where it is, so it is neither checked nor offered.
            if *key != self.key
                && (c.held
                    || selected.tunnel_missing
                    || c.tunnel_missing
                    || c.tunnel(key) != tunnel)
            {
                continue;
            }
            if c.recovery_conflict {
                return Err(key.recovery());
            }
            if c.unfinished {
                return Err(conflict(
                    json!({"error":"proxy_recovery_conflict","message":format!("Recovery skipped for {}. Its previous deploy has not been settled.",key.name())}),
                ));
            }
            let saved = match group {
                Some(ids) => ids.get(&key.slug),
                None if *key == self.key => expected.or(c.recorded_id.as_ref()),
                None => c.recorded_id.as_ref(),
            };
            mismatch |= saved != Some(&c.container_id);
            targets.insert(key.slug.clone(), c.container_id.clone());
            members.push(key.clone());
        }
        if !mismatch {
            return Ok(members);
        }
        if old_ui {
            return Err(self.old_ui("Start the copy again"));
        }
        if targets.len() == 1 {
            return Err(self.changed(&selected.container_id));
        }
        let offer = inv.next_id(&self.key.name());
        inv.offers
            .insert(self.key.clone(), (targets.clone(), offer.clone()));
        Err(conflict(
            json!({"error":"confirm_proxy_start_targets","message":"Starting this copy requires replacing the listed containers in its shared tunnel.","expected_containers":targets,"group_approval":offer}),
        ))
    }

    fn restart(&self, inv: &Inventory, spec: Option<Restart>) -> Result<Value> {
        self.check_operation()?;
        let c = inv
            .copies
            .get(&self.key)
            .ok_or_else(|| self.key.missing())?;
        let name = self.key.name();
        if c.unfinished {
            return Err(conflict(format!(
                "{name} was left by a deploy that did not finish, so it was left as it was"
            )));
        }
        if c.held || c.status() != "running" {
            let msg = if c.held {
                format!(
                    "{name} was stopped by its owner or by the traffic cap, so it was left stopped"
                )
            } else {
                format!("{name} is not running, so it was left as it was")
            };
            if spec.is_some_and(|s| s.report_stopped)
                && (c.held || matches!(c.status(), "created" | "exited"))
            {
                return Err(conflict(
                    json!({"error":"proxied_copy_stopped","message":msg}),
                ));
            }
            return Err(conflict(msg));
        }
        if c.not_ready || c.tunnel_missing {
            return Err(unavailable(format!(
                "{name} was not restarted: its tunnel is gone, not ready or restarted at the same moment, or an older worker made it. If the restart stopped the copy, the heartbeat starts it once the tunnel is ready."
            )));
        }
        Ok(json!({"status":"restarted","restarted":name}))
    }

    fn remove(&self, inv: &mut Inventory) -> Result<Value> {
        let Key { slug, proxy_id } = &self.key;
        if self.facts["deploying"] == true {
            return Err(unavailable(format!(
                "A deploy of {slug} through proxy {proxy_id} is still running on this worker; the removal waits for it"
            )));
        }
        self.check_operation()?;
        let mut removed = Vec::new();
        if let Some(c) = inv.copies.remove(&self.key) {
            removed.push(self.key.name());
            let tunnel = c.tunnel(&self.key);
            if !c.tunnel_missing
                && !inv
                    .copies
                    .iter()
                    .any(|(k, other)| !other.tunnel_missing && other.tunnel(k) == tunnel)
            {
                removed.push(tunnel);
            }
        }
        inv.offers.remove(&self.key);
        Ok(json!({"status":"removed","containers":removed}))
    }

    fn logs(&self, inv: &Inventory, uri: &Uri) -> Result<Value> {
        let Query(params) = Query::<BTreeMap<String, String>>::try_from_uri(uri)
            .map_err(|_| invalid(json!(["query"]), "value_error", "Invalid query"))?;
        let lines = params
            .get("lines")
            .map_or("50", String::as_str)
            .trim()
            .parse::<i64>()
            .map_err(|_| number_error("query", "lines"))?
            .clamp(1, 1000) as usize;
        let hours = params
            .get("since_hours")
            .map_or("0", String::as_str)
            .trim()
            .parse::<f64>()
            .map_err(|_| {
                invalid(
                    json!(["query", "since_hours"]),
                    "float_parsing",
                    "Input should be a valid number, unable to parse string as a number",
                )
            })?;
        let pattern = params.get("match").map_or("", String::as_str);
        let filter = if hours > 0.0 && !pattern.is_empty() {
            if pattern.chars().count() > 200 {
                return Err(bad("match is too long"));
            }
            Some(Regex::new(pattern).map_err(|_| bad("match is not a valid regular expression"))?)
        } else {
            None
        };
        self.check_operation()?;
        let logs = &inv
            .copies
            .get(&self.key)
            .ok_or_else(|| self.key.missing())?
            .logs;
        if let Some(filter) = filter {
            let mut kept: Vec<_> = logs
                .iter()
                .rev()
                .filter(|line| line.age_hours <= hours.min(24.0))
                .map(|line| line.text.strip_suffix('\n').unwrap_or(&line.text))
                .filter(|line| filter.is_match(line))
                .take(lines)
                .collect();
            kept.reverse();
            Ok(json!({"logs":kept.join("\n"),"filtered":true}))
        } else {
            let tail: String = logs[logs.len().saturating_sub(lines)..]
                .iter()
                .map(|l| l.text.as_str())
                .collect();
            Ok(json!({"logs":tail}))
        }
    }
}
