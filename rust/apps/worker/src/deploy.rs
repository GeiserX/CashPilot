//! Direct container deployment (`POST /api/containers/{slug}/deploy` and `/deploy-checked`),
//! matching `app/worker_api.py` and `app/orchestrator.py`.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    net::IpAddr,
    path::Path,
    sync::{Arc, LazyLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    body::Bytes,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cashpilot_worker_runtime::{DockerClient, DockerError, MANAGED_LABEL};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::{
    gpu,
    guards::{
        self, LABEL_INSTANCE, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE, LABEL_VERSION, Work,
        claim_slug, detail, name_of, py_repr, refuse_mid_restore, route_check, route_lock,
        route_release, stop_timeout,
    },
    i18n::t,
    identity, layers, lenient, lifecycle,
    read_routes::container_name,
    secret_env,
    state::{LABEL_CATEGORY, LABEL_DEPLOYED_BY, WorkerState},
    step_up,
    wallet_seed::{self, WalletSeedRefused},
};

pub const REPLACED_SUFFIX: &str = "-replaced";
const EPHEMERAL_PORT_MIN: u16 = 32768;
const EPHEMERAL_PORT_MAX: u16 = 60999;
const SIGNALS_ALREADY_SECONDS: i64 = 3600;
const SIGNALS_ALREADY_LINES: usize = 5000;
const RESTART_LOOKS: usize = 4;
const START_POLL_INTERVAL: Duration = Duration::from_millis(50);

const INIT_SYSTEMS: &[&str] = &[
    "/sbin/init",
    "/usr/sbin/init",
    "/lib/systemd/systemd",
    "/usr/lib/systemd/systemd",
    "systemd",
];

const OWN_INITS: &[&str] = &["tini", "tini-static", "dumb-init", "s6-svscan"];

const DEFAULT_REGISTRIES: &[&str] = &["docker.io/", "index.docker.io/", "registry-1.docker.io/"];

/// Redact credentials, tokens, and signed query strings from URLs in error messages
/// (`app/log_redaction.py:redact_urls`).
pub fn redact_urls(text: &str) -> String {
    static USERINFO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)(\b[a-z][a-z0-9+.-]*://)[^/?#\s@"]+@"#).unwrap());
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d{6,12}:[A-Za-z0-9_-]{30,}").unwrap());
    static PARAM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)((?:token|api[_-]?key|key|secret|password|passwd|pwd|auth|session|sess|cookie|sig|signature)=)[^&\s"']+"#).unwrap()
    });
    static QUERY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)(https?://[^\s?#'"]+)\?[^\s'"]*"#).unwrap());
    let clean = USERINFO.replace_all(text, "${1}<redacted>@");
    let clean = TOKEN.replace_all(&clean, "<redacted>");
    let clean = PARAM.replace_all(&clean, "${1}<redacted>");
    let clean = QUERY.replace_all(&clean, "${1}?<redacted>");
    clean.into_owned()
}

/// Extract a sockguard proxy refusal reason from a 403 `DockerError::Api` (`orchestrator.proxy_refusal`).
pub fn proxy_refusal(err: &DockerError) -> Option<String> {
    let DockerError::Api {
        status: 403,
        message,
    } = err
    else {
        return None;
    };
    let reason = if let Some(r) = message.strip_prefix("sockguard:") {
        r
    } else if message.contains("sockguard") || message.contains("policy denied") {
        message.as_str()
    } else {
        return None;
    };
    let collapsed: String = reason
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect();
    let mut text = t("worker.socket_proxy_refused", json!({"reason": collapsed}));
    let lower = collapsed.to_ascii_lowercase();
    if lower.contains("bind") || lower.contains("mount") {
        text.push(' ');
        text.push_str(&t(
            "worker.socket_proxy_bind_hint",
            json!({"env": "CASHPILOT_PROXY_BIND_MOUNTS"}),
        ));
    }
    Some(text)
}

#[derive(Debug)]
pub(crate) enum DeployError {
    TargetChanged {
        actual: String,
    },
    Network(String),
    CriticalMount(String),
    Wallet(WalletSeedRefused),
    ImageUpdateFailed {
        message: String,
        verified: bool,
        restored: bool,
    },
    Runtime {
        status: StatusCode,
        message: String,
    },
    Docker(DockerError),
    Response(Response),
}

impl DeployError {
    fn into_response(
        self,
        slug: &str,
        replace_existing: bool,
        expected_container: Option<&str>,
        legacy_route: bool,
        expected_container_explicit: bool,
        worker_version: &str,
    ) -> Response {
        match self {
            DeployError::Response(r) => r,
            DeployError::TargetChanged { actual } => {
                if replace_existing && expected_container == Some("none") {
                    return detail(
                        StatusCode::CONFLICT,
                        json!({
                            "error": "replace_existing",
                            "message": t("worker.update_cashpilot_desktop_confirm_exact", json!({})),
                            "current_container": actual,
                        }),
                    );
                }
                if legacy_route && !expected_container_explicit {
                    let shown = if worker_version.is_empty()
                        || worker_version == "dev"
                        || worker_version == "latest"
                    {
                        "none"
                    } else {
                        worker_version
                    };
                    return detail(
                        StatusCode::CONFLICT,
                        t(
                            "worker.worker_runs_replaces_existing_container",
                            json!({"version": shown, "then": "redeploy"}),
                        ),
                    );
                }
                let msg = "The container on this worker no longer matches the deploy request. Review the current container and use Redeploy to confirm a replacement.";
                detail(
                    StatusCode::CONFLICT,
                    json!({
                        "error": "deploy_target_changed",
                        "message": msg,
                        "current_container": actual,
                    }),
                )
            }
            DeployError::Network(msg) => detail(StatusCode::CONFLICT, msg),
            DeployError::CriticalMount(msg) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Deploy of {slug} refused: {msg}"
                );
                detail(
                    StatusCode::FORBIDDEN,
                    json!({"error": "critical_volume_mount", "message": msg}),
                )
            }
            DeployError::Wallet(w) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Deploy of {slug} refused: {}",
                    w.code
                );
                detail(w.status, json!({"error": w.code, "message": w.message}))
            }
            DeployError::ImageUpdateFailed {
                message,
                verified,
                restored,
            } => {
                let error = if !restored {
                    if verified {
                        "image_update_restore_failed"
                    } else {
                        "image_update_restore_failed_unverified"
                    }
                } else if !verified {
                    "image_update_unverified"
                } else {
                    "image_update_rolled_back"
                };
                detail(
                    StatusCode::CONFLICT,
                    json!({"error": error, "message": redact_urls(&message)}),
                )
            }
            DeployError::Runtime { status, message } => detail(status, redact_urls(&message)),
            DeployError::Docker(err) => {
                if let Some(refusal) = proxy_refusal(&err) {
                    let _ = writeln!(
                        std::io::stderr(),
                        "WARNING: Deploy of {slug} refused by the Docker socket proxy: {refusal}"
                    );
                    return detail(StatusCode::FORBIDDEN, refusal);
                }
                let raw = match &err {
                    DockerError::Api { message, .. } => message.as_str(),
                    _ => "",
                };
                let fallback = err.to_string();
                let source = if raw.is_empty() {
                    fallback.as_str()
                } else {
                    raw
                };
                let reason: String = redact_urls(source)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(300)
                    .collect();
                detail(
                    StatusCode::CONFLICT,
                    t("worker.docker_refused_container", json!({"reason": reason})),
                )
            }
        }
    }
}

/// Parsed direct deploy request (`CheckedDeploySpec`).
#[derive(Clone)]
pub struct DeploySpec {
    pub image: String,
    pub env: BTreeMap<String, String>,
    pub ports: BTreeMap<String, Vec<PortSpec>>,
    pub volumes: BTreeMap<String, BTreeMap<String, String>>,
    pub network_mode: Option<String>,
    pub cap_add: Vec<String>,
    pub devices: Vec<String>,
    pub command: Option<String>,
    pub hostname: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub resources: ResourcesSpec,
    pub category: String,
    pub runtime: Option<String>,
    pub runtime_choice: Option<String>,
    pub moved_mounts: Vec<String>,
    pub instance: i64,
    pub expected_container: Option<String>,
    pub expected_container_explicit: bool,
    pub replace_existing: bool,
    pub approval: Option<String>,
    pub route_approval: Option<String>,
    pub wallet_seed: Option<Value>,
    pub settle_seconds: f64,
    pub expect_image: String,
    pub only_if_running: bool,
}

impl std::fmt::Debug for DeploySpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeploySpec")
            .field("image", &self.image)
            .field("env", &"[REDACTED]")
            .field("ports", &self.ports)
            .field("volumes", &self.volumes)
            .field("network_mode", &self.network_mode)
            .field("cap_add", &self.cap_add)
            .field("devices", &self.devices)
            .field("command", &self.command.as_ref().map(|_| "[REDACTED]"))
            .field("hostname", &self.hostname)
            .field("labels", &self.labels)
            .field("resources", &self.resources)
            .field("category", &self.category)
            .field("runtime", &self.runtime)
            .field("runtime_choice", &self.runtime_choice)
            .field("moved_mounts", &self.moved_mounts)
            .field("instance", &self.instance)
            .field("expected_container", &self.expected_container)
            .field(
                "expected_container_explicit",
                &self.expected_container_explicit,
            )
            .field("replace_existing", &self.replace_existing)
            .field("approval", &self.approval.as_ref().map(|_| "[REDACTED]"))
            .field(
                "route_approval",
                &self.route_approval.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "wallet_seed",
                &self.wallet_seed.as_ref().map(|_| "[REDACTED]"),
            )
            .field("settle_seconds", &self.settle_seconds)
            .field("expect_image", &self.expect_image)
            .field("only_if_running", &self.only_if_running)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub enum PortSpec {
    Port(u16),
    HostPort(String, u16),
}

#[derive(Debug, Clone, Default)]
pub struct ResourcesSpec {
    pub mem_limit: Option<String>,
    pub mem_reservation: Option<String>,
    pub oom_score_adj: Option<i64>,
    pub cpu_shares: Option<i64>,
}

fn parse_valid_port(v: &Value) -> Result<u16, String> {
    let raw = match v {
        Value::Number(n) => n
            .as_i64()
            .ok_or_else(|| format!("Invalid port value: {n}"))?,
        Value::String(s) => s
            .trim()
            .parse::<i64>()
            .map_err(|_| format!("Invalid port value: {s}"))?,
        other => return Err(format!("Invalid port value: {other}")),
    };
    if !(1..=65535).contains(&raw) {
        return Err(format!("Port out of range (1..=65535): {raw}"));
    }
    Ok(raw as u16)
}

fn parse_port_spec_list(v: &Value) -> Result<Vec<PortSpec>, String> {
    match v {
        Value::Null => Ok(Vec::new()),
        Value::Number(_) | Value::String(_) => Ok(vec![PortSpec::Port(parse_valid_port(v)?)]),
        Value::Array(arr) => {
            if arr.len() == 2 && arr[0].is_string() && (arr[1].is_number() || arr[1].is_string()) {
                let ip = arr[0].as_str().unwrap().to_owned();
                let port = parse_valid_port(&arr[1])?;
                return Ok(vec![PortSpec::HostPort(ip, port)]);
            }
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.extend(parse_port_spec_list(item)?);
            }
            Ok(out)
        }
        other => Err(format!("Invalid port binding: {other}")),
    }
}

fn parse_mem_bytes(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (digits, mult): (&str, i64) = match trimmed.as_bytes().last().copied() {
        Some(b'b' | b'B') => (&trimmed[..trimmed.len() - 1], 1),
        Some(b'k' | b'K') => (&trimmed[..trimmed.len() - 1], 1024),
        Some(b'm' | b'M') => (&trimmed[..trimmed.len() - 1], 1024 * 1024),
        Some(b'g' | b'G') => (&trimmed[..trimmed.len() - 1], 1024 * 1024 * 1024),
        _ => (trimmed, 1),
    };
    digits.parse::<i64>().ok()?.checked_mul(mult)
}

pub(crate) fn extract_deploy_spec(
    obj: &Map<String, Value>,
    expected_explicit: bool,
) -> Result<DeploySpec, String> {
    let image = obj
        .get("image")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut env = BTreeMap::new();
    if let Some(map) = obj.get("env").and_then(Value::as_object) {
        for (k, v) in map {
            env.insert(k.clone(), guards::py_str(v));
        }
    }
    let mut ports = BTreeMap::new();
    if let Some(map) = obj.get("ports").and_then(Value::as_object) {
        for (k, v) in map {
            let parsed = parse_port_spec_list(v)?;
            if !parsed.is_empty() {
                ports.insert(k.clone(), parsed);
            }
        }
    }
    let mut volumes = BTreeMap::new();
    if let Some(map) = obj.get("volumes").and_then(Value::as_object) {
        for (src, spec) in map {
            let mut inner = BTreeMap::new();
            if let Some(m) = spec.as_object() {
                for (k, v) in m {
                    inner.insert(k.clone(), guards::py_str(v));
                }
            }
            volumes.insert(src.clone(), inner);
        }
    }
    let str_opt = |key: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    };
    let str_vec = |key: &str| {
        obj.get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().map(guards::py_str).collect())
            .unwrap_or_default()
    };
    let mut labels = BTreeMap::new();
    if let Some(map) = obj.get("labels").and_then(Value::as_object) {
        for (k, v) in map {
            labels.insert(k.clone(), guards::py_str(v));
        }
    }
    let mut resources = ResourcesSpec::default();
    if let Some(res) = obj.get("resources").and_then(Value::as_object) {
        resources.mem_limit = res
            .get("mem_limit")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        resources.mem_reservation = res
            .get("mem_reservation")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        resources.oom_score_adj = res.get("oom_score_adj").and_then(Value::as_i64);
        resources.cpu_shares = res.get("cpu_shares").and_then(Value::as_i64);
    }
    let instance = obj
        .get("instance")
        .and_then(|v| match v {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        })
        .unwrap_or(1);
    let replace_existing = obj
        .get("replace_existing")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // CheckedDeploySpec defaults expected_container to "none" when omitted.
    let expected_container = match obj.get("expected_container") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Null) => None,
        None => Some("none".to_owned()),
        _ => Some("none".to_owned()),
    };
    let settle_seconds = obj
        .get("settle_seconds")
        .and_then(|v| match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        })
        .unwrap_or(0.0);
    let expect_image = if settle_seconds > 0.0 {
        obj.get("expect_image")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    } else {
        String::new()
    };

    let only_if_running = obj
        .get("only_if_running")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Ok(DeploySpec {
        image,
        env,
        ports,
        volumes,
        network_mode: str_opt("network_mode"),
        cap_add: str_vec("cap_add"),
        devices: str_vec("devices"),
        command: str_opt("command"),
        hostname: str_opt("hostname"),
        labels,
        resources,
        category: str_opt("category").unwrap_or_else(|| "bandwidth".to_owned()),
        runtime: str_opt("runtime"),
        runtime_choice: str_opt("runtime_choice"),
        moved_mounts: str_vec("moved_mounts"),
        instance,
        expected_container,
        expected_container_explicit: expected_explicit,
        replace_existing,
        approval: str_opt("approval"),
        route_approval: str_opt("route_approval"),
        wallet_seed: obj.get("wallet_seed").filter(|v| v.is_object()).cloned(),
        settle_seconds,
        expect_image,
        only_if_running,
    })
}

/// Entrypoint for `POST /api/containers/{slug}/deploy` (`legacy_route = true`)
/// and `POST /api/containers/{slug}/deploy-checked` (`legacy_route = false`).
pub async fn handle_deploy(
    state: Arc<WorkerState>,
    slug: String,
    body: Bytes,
    legacy_route: bool,
) -> Response {
    if body.is_empty() || body.trim_ascii() == b"null" {
        return lenient::validation_error(json!(["body"]), "missing", "Field required")
            .into_response();
    }
    let parsed = match lenient::parse_body(&body) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let expected_explicit = match &parsed {
        cashpilot_worker_api::lenient_json::PyJson::Object(entries) => entries.iter().any(|(k, _)| {
            matches!(
                k,
                cashpilot_worker_api::lenient_json::PyString::Utf8(s) if s == "expected_container"
            )
        }),
        _ => false,
    };
    let val = match lenient::pyjson_to_value_for_shape(&parsed, &lenient::CHECKED_DEPLOY_SHAPE) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    let Some(spec_obj) = val.as_object() else {
        return lenient::validation_error(
            json!(["body"]),
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        )
        .into_response();
    };
    if !spec_obj.get("image").is_some_and(Value::is_string) {
        return lenient::validation_error(json!(["body", "image"]), "missing", "Field required")
            .into_response();
    }

    let deadline = Instant::now() + state.deploy_deadline;
    if let Err(resp) = lifecycle::validate_deploy_spec(&state, &slug, spec_obj).await {
        return resp;
    }

    let spec = match extract_deploy_spec(spec_obj, expected_explicit) {
        Ok(s) => s,
        Err(msg) => return detail(StatusCode::BAD_REQUEST, msg),
    };
    if let Some(cmd) = spec.command.as_deref().filter(|c| !c.is_empty())
        && secret_env::shlex_split(cmd).is_none()
    {
        return detail(
            StatusCode::BAD_REQUEST,
            t(
                "worker.docker_refused_container",
                json!({"reason": "Command has an unclosed quote or trailing escape."}),
            ),
        );
    }
    let worker_version = state.version.clone();
    let replace_existing = spec.replace_existing;
    let expected_container_copy = spec.expected_container.clone();
    let slug_for_err = slug.clone();

    // Run validation + mutating deploy in a spawned task so a client disconnect
    // mid-request never cancels the deploy half-way and leaves a stopped `-replaced` container.
    let state_task = state.clone();
    let locale = crate::i18n::current_locale();
    let handle = tokio::spawn(crate::i18n::with_locale(locale, async move {
        let _cleanup_guard = state_task.register_cleanup_task(format!("deploy:{slug}"));
        run_deploy_container(state_task, slug, spec, deadline).await
    }));

    match handle.await {
        Ok(Ok(response_json)) => Json(response_json).into_response(),
        Ok(Err(err)) => err.into_response(
            &slug_for_err,
            replace_existing,
            expected_container_copy.as_deref(),
            legacy_route,
            expected_explicit,
            &worker_version,
        ),
        Err(_) => detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            t("worker.container_deployment_failed", json!({})),
        ),
    }
}

async fn run_deploy_container(
    state: Arc<WorkerState>,
    slug: String,
    spec: DeploySpec,
    deadline: Instant,
) -> Result<Value, DeployError> {
    validate_gpu(&state, &slug, &spec).await?;
    validate_critical_spec(&state, &slug, &spec)?;
    let leave_route = validate_route_approval(&state, &slug, &spec)?;

    let route_mutex = route_lock(&state, &slug);
    let _route_guard = route_mutex.lock().await;

    if leave_route {
        refuse_beside_routed_copy(&state, &slug).await?;
    }

    let outcome = deploy_raw(&state, &slug, spec, leave_route, deadline).await?;
    if leave_route {
        route_release(&state.data_dir, &slug);
    }
    state.refresh_outside_earners().await;

    let mut resp = Map::new();
    resp.insert("status".into(), json!("deployed"));
    resp.insert("container_id".into(), json!(outcome.container_id));
    if let Some(iu) = outcome.image_update {
        resp.insert("image_update".into(), iu);
    }
    if let Some(w) = outcome.wallet {
        resp.insert("wallet".into(), w);
    }
    if !outcome.kept_mounts.is_empty() {
        resp.insert("kept_mounts".into(), json!(outcome.kept_mounts));
    }
    if let Some(digest) = outcome.replaced_identity_digest {
        resp.insert("replaced_identity_digest".into(), json!(digest));
    }
    Ok(Value::Object(resp))
}

// ---------------------------------------------------------------------------
// Pre-deploy validations (_validate_gpu, _validate_critical_spec, _validate_route_approval)
// ---------------------------------------------------------------------------

fn split_image(reference: &str) -> (String, String, String) {
    let mut r = reference.trim();
    let mut digest = String::new();
    if let Some((head, dig)) = r.split_once('@') {
        r = head;
        digest = dig.to_ascii_lowercase();
    }
    let mut tag = String::new();
    let slash = r.rfind('/');
    if let Some(colon) = r.rfind(':')
        && Some(colon) > slash
    {
        tag = r[colon + 1..].to_owned();
        r = &r[..colon];
    }
    let mut repo = r.to_ascii_lowercase();
    for prefix in DEFAULT_REGISTRIES {
        if let Some(stripped) = repo.strip_prefix(prefix) {
            repo = stripped.to_owned();
            break;
        }
    }
    if let Some(stripped) = repo.strip_prefix("library/") {
        repo = stripped.to_owned();
    }
    (repo, tag, digest)
}

pub fn catalog_image_matches(state: &WorkerState, slug: &str, image: &str) -> bool {
    let Some(docker_conf) = guards::docker_conf(state, slug) else {
        return false;
    };
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(img) = docker_conf.get("image").and_then(Value::as_str) {
        candidates.push(img);
    }
    if let Some(by_arch) = docker_conf.get("image_by_arch").and_then(Value::as_object) {
        for v in by_arch.values() {
            if let Some(img) = v.as_str() {
                candidates.push(img);
            }
        }
    }
    let (repo, tag, digest) = split_image(image);
    let before_at = image.split('@').next().unwrap_or("");
    for cand in candidates {
        if cand.trim().is_empty() {
            continue;
        }
        let (c_repo, c_tag, c_digest) = split_image(cand);
        if repo != c_repo || (!c_digest.is_empty() && digest != c_digest) {
            continue;
        }
        if c_tag.is_empty()
            || tag == c_tag
            || (tag.is_empty() && !c_digest.is_empty() && !before_at.ends_with(':'))
        {
            return true;
        }
    }
    false
}

fn gpu_grant_for_deploy(
    state: &WorkerState,
    slug: &str,
    image: &str,
    instance: i64,
) -> Result<Option<gpu::GpuGrant>, DeployError> {
    let Some(grant) = gpu::grant(state, slug) else {
        return Ok(None);
    };
    if instance != 1 {
        return Err(DeployError::Runtime {
            status: StatusCode::BAD_REQUEST,
            message: t(
                "err.orchestrator.uses_machine_s_gpu_can",
                json!({"slug": guards::service_name(state, slug)}),
            ),
        });
    }
    if !catalog_image_matches(state, slug, image) {
        return Err(DeployError::Runtime {
            status: StatusCode::FORBIDDEN,
            message: t(
                "err.orchestrator.uses_machine_s_gpu_runs",
                json!({"slug": guards::service_name(state, slug)}),
            ),
        });
    }
    Ok(Some(grant))
}

async fn proxy_policy_outdated_fix_text(state: &WorkerState) -> Option<String> {
    if !state.docker_proxied {
        return None;
    }
    let expected = cashpilot_socket_policy::digest().ok();
    let actual = std::fs::read_to_string(&state.proxy_digest_path)
        .ok()
        .map(|s| s.trim().to_owned());
    let current = matches!(
        (expected, actual),
        (Some(exp), Some(act)) if !act.is_empty() && act == exp
    );
    if current {
        return None;
    }
    let ver = state.version.trim();
    let parts: Vec<&str> = ver.split('.').collect();
    let release = parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let tag = if release { ver } else { "latest" };
    let reference = if release {
        format!("v{ver}")
    } else {
        "main".to_owned()
    };
    let display = crate::read_routes::release_display_of(ver);
    let compose_managed = {
        let mut candidates: Vec<&str> = Vec::new();
        let host = state.hostname.trim();
        if !host.is_empty() {
            candidates.push(host);
        }
        if host != "cashpilot-worker" {
            candidates.push("cashpilot-worker");
        }
        let mut found = None;
        for cand in candidates {
            if let Ok(c) = state.docker.inspect_container(cand).await {
                found = Some(c);
                break;
            }
        }
        found.is_none_or(|c| guards::label(&c, "com.docker.compose.project").is_some())
    };
    if !compose_managed {
        let url = format!(
            "https://github.com/GeiserX/CashPilot/blob/{reference}/docs/app-stores.md#unraid-community-applications"
        );
        return Some(format!(
            "its policy is not the one this worker image ({display}) expects, so some calls may be refused. Set the socket-proxy Repository to `drumsergio/cashpilot-socket-proxy:{tag}`, clear any 3.x Post Arguments, and apply. Steps: {url}"
        ));
    }
    let url = format!("https://github.com/GeiserX/CashPilot/blob/{reference}/docker-compose.yml");
    Some(format!(
        "its policy is not the one this worker image ({display}) expects, so some calls may be refused. Replace the whole cashpilot-socket-proxy service in your compose file with the one in {url}: a 3.x definition (codeswhat/sockguard image, configs: policy, SOCKGUARD_* bind-mount line) cannot start on the new image; UPGRADING.md has the steps. Then run `docker compose pull cashpilot-socket-proxy cashpilot-worker` and `docker compose up -d --force-recreate cashpilot-socket-proxy cashpilot-worker` (with your -f if you use one)."
    ))
}

async fn validate_gpu(
    state: &WorkerState,
    slug: &str,
    spec: &DeploySpec,
) -> Result<(), DeployError> {
    let Some(grant) = gpu_grant_for_deploy(state, slug, &spec.image, spec.instance)? else {
        return Ok(());
    };
    if let Some(fix) = proxy_policy_outdated_fix_text(state).await {
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: t(
                "worker.needs_machine_s_gpu_docker",
                json!({"name": guards::service_name(state, slug), "fix": fix}),
            ),
        });
    }
    let host = gpu::host_gpus_with_osrelease(
        &state.gpu_sysfs_root,
        &state.docker_host,
        &state.gpu_osrelease_path,
    );
    if let Some(problem) = gpu::missing(&grant, &host) {
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: t("worker.nothing_deployed", json!({"problem": problem})),
        });
    }
    Ok(())
}

fn catalog_command_tokens(template: &str, env: &BTreeMap<String, String>) -> Option<Vec<String>> {
    static VAR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{(\w+)\}").unwrap());
    let tokens = secret_env::shlex_split(template)?;
    Some(
        tokens
            .into_iter()
            .map(|tok| {
                VAR_RE
                    .replace_all(&tok, |caps: &regex::Captures<'_>| {
                        let key = &caps[1];
                        env.get(key).cloned().unwrap_or_else(|| caps[0].to_owned())
                    })
                    .into_owned()
            })
            .collect(),
    )
}

fn norm_mount(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() && path.starts_with('/') {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn critical_spec_deviations(
    state: &WorkerState,
    slug: &str,
    spec: &DeploySpec,
) -> Vec<String> {
    let Some(docker_conf) = guards::docker_conf(state, slug) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    if !catalog_image_matches(state, slug, &spec.image) {
        let pinned = docker_conf
            .get("image")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if split_image(pinned).0 == split_image(&spec.image).0 {
            found.push(format!(
                "the image {} is not the {pinned} this worker's catalog pins. If the UI was updated and this worker was not, update the worker",
                spec.image
            ));
        } else {
            found.push(format!("the image {} is not the catalog's", spec.image));
        }
    }
    let template = docker_conf
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let expected = if template.is_empty() {
        Some(Vec::new())
    } else {
        catalog_command_tokens(template, &spec.env)
    };
    let sent = match spec.command.as_deref().filter(|c| !c.is_empty()) {
        Some(cmd) => secret_env::shlex_split(cmd),
        None => Some(Vec::new()),
    };
    if expected != sent {
        found.push("the command is not the catalog's".to_owned());
    }
    let declared: BTreeSet<String> = docker_conf
        .get("env")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter_map(|v| v.get("key").and_then(Value::as_str))
        .map(ToOwned::to_owned)
        .collect();
    let extra: Vec<&str> = spec
        .env
        .keys()
        .filter(|k| !declared.contains(k.as_str()))
        .map(String::as_str)
        .collect();
    if !extra.is_empty() {
        found.push(format!(
            "the env sets {}, which the catalog does not declare",
            extra.join(", ")
        ));
    }
    let targets: BTreeSet<String> = guards::catalog_volumes(state, slug)
        .into_iter()
        .map(|(_, target)| norm_mount(&target))
        .collect();
    let mut strange: BTreeSet<String> = BTreeSet::new();
    for mount in spec.volumes.values() {
        let target = norm_mount(mount.get("bind").map(String::as_str).unwrap_or(""));
        if !targets.contains(&target) {
            strange.insert(target);
        }
    }
    if !strange.is_empty() {
        found.push(format!(
            "it mounts {}, which the catalog does not",
            strange.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    found
}

pub(crate) fn validate_critical_spec(
    state: &WorkerState,
    slug: &str,
    spec: &DeploySpec,
) -> Result<(), DeployError> {
    let has_critical = guards::critical_volume_targets(state, slug).is_some_and(|m| !m.is_empty());
    if !has_critical {
        return Ok(());
    }
    let found = critical_spec_deviations(state, slug, spec);
    if found.is_empty() {
        return Ok(());
    }
    let Some(approval) = spec.approval.as_deref().filter(|s| !s.is_empty()) else {
        return Err(DeployError::Response(detail(
            StatusCode::FORBIDDEN,
            json!({
                "error": "step_up_required",
                "message": t(
                    "worker.keeps_wallet_node_identity_deploy",
                    json!({"slug": slug, "found": found.join("; ")}),
                ),
            }),
        )));
    };
    let target = step_up::deploy_target(
        slug,
        &spec.image,
        spec.command.as_deref(),
        &spec.env,
        &spec.volumes,
    );
    let wk = state.own_worker_key();
    let wk = wk.as_ref().map(|s| s.expose());
    if let Err(exc) = step_up::check(
        &state.step_up_nonces,
        wk,
        Some(approval),
        step_up::ACTION_CUSTOM_IMAGE,
        &target,
        None,
    ) {
        return Err(DeployError::Response(detail(
            StatusCode::FORBIDDEN,
            json!({
                "error": "step_up_rejected",
                "message": t("worker.nothing_deployed_2", json!({"exc": exc.to_string()})),
            }),
        )));
    }
    Ok(())
}

fn validate_route_approval(
    state: &WorkerState,
    slug: &str,
    spec: &DeploySpec,
) -> Result<bool, DeployError> {
    let Some(approval) = spec.route_approval.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    let wk = state.own_worker_key();
    let wk = wk.as_ref().map(|s| s.expose());
    if let Err(exc) = step_up::check(
        &state.step_up_nonces,
        wk,
        Some(approval),
        step_up::ACTION_LEAVE_ROUTE,
        slug,
        None,
    ) {
        return Err(DeployError::Response(detail(
            StatusCode::FORBIDDEN,
            json!({
                "error": "step_up_rejected",
                "message": t("worker.nothing_deployed_2", json!({"exc": exc.to_string()})),
            }),
        )));
    }
    Ok(true)
}

async fn refuse_beside_routed_copy(state: &WorkerState, slug: &str) -> Result<(), DeployError> {
    let filters = json!({
        "label": [
            format!("{LABEL_SERVICE}={slug}"),
            format!("{MANAGED_LABEL}=true"),
            LABEL_PROXY,
        ]
    });
    let res = state
        .docker
        .list_containers_with_filters(true, Some(&filters))
        .await;
    state.record_docker_result(&res);
    let list = res.map_err(|_| DeployError::Runtime {
        status: StatusCode::SERVICE_UNAVAILABLE,
        message: guards::docker_unreachable_text(state),
    })?;
    if let Some(routed) = list.iter().find(|c| {
        guards::is_managed(c)
            && guards::label(c, LABEL_PROXY).is_some()
            && guards::label(c, LABEL_ROLE) != Some(guards::ROLE_TUNNEL)
            && guards::label(c, LABEL_SERVICE) == Some(slug)
    }) {
        let pid = guards::label(routed, LABEL_PROXY).unwrap_or("");
        let cname = name_of(routed);
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: t(
                "worker.still_runs_through_proxy_worker",
                json!({"slug": slug, "pid": pid, "name": cname}),
            ),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// deploy_raw and helpers
// ---------------------------------------------------------------------------

pub(crate) struct DeployOutcome {
    pub(crate) container_id: String,
    #[allow(dead_code)]
    pub(crate) kept_mounts: Vec<Value>,
    #[allow(dead_code)]
    pub(crate) replaced_identity_digest: Option<String>,
    #[allow(dead_code)]
    pub(crate) wallet: Option<Value>,
    #[allow(dead_code)]
    pub(crate) image_update: Option<Value>,
}

async fn deploy_target(state: &WorkerState, name: &str) -> Result<Option<Value>, DeployError> {
    let res = state.docker.inspect_container(name).await;
    state.record_docker_result(&res);
    match res {
        Ok(c) => Ok(Some(c)),
        Err(DockerError::NotFound(_)) => Ok(None),
        Err(_) => Err(DeployError::Runtime {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: t("err.orchestrator.could_not_look_up_deploy", json!({})),
        }),
    }
}

fn require_deploy_target(
    expected: Option<&str>,
    container: Option<&Value>,
) -> Result<(), DeployError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let actual = match container {
        Some(c) => guards::id_of(c),
        None => "none",
    };
    if actual != expected {
        return Err(DeployError::TargetChanged {
            actual: actual.to_owned(),
        });
    }
    Ok(())
}

fn past_deadline(deadline: Instant, image: &str, state: &WorkerState) -> Result<(), DeployError> {
    if Instant::now() >= deadline {
        let minutes = (state.deploy_deadline.as_secs() / 60).max(1);
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: t(
                "err.orchestrator.deploy_past_deadline",
                json!({"image": image, "minutes": minutes}),
            ),
        });
    }
    Ok(())
}

async fn resolve_container_network(
    state: &WorkerState,
    network_mode: Option<&str>,
) -> Result<Option<String>, DeployError> {
    let mode = network_mode.filter(|m| !m.is_empty()).unwrap_or("bridge");
    if !matches!(mode, "bridge" | "default") {
        return Ok(None);
    }
    let Some(op_net) = state
        .container_network
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return crate::lan_fence::network_for_deploy(state)
            .await
            .map_err(DeployError::Network);
    };
    let res = state.docker.inspect_network(op_net).await;
    state.record_docker_result(&res);
    let net = match res {
        Ok(n) => n,
        Err(DockerError::NotFound(_)) => {
            return Err(DeployError::Network(t(
                "err.orchestrator.cashpilot_container_network_no_network",
                json!({
                    "container_network": py_repr(op_net),
                    "container_network2": op_net,
                }),
            )));
        }
        Err(err) => return Err(DeployError::Docker(err)),
    };
    let name = net.get("Name").and_then(Value::as_str).unwrap_or("");
    let default_bridge = net
        .pointer("/Options/com.docker.network.bridge.default_bridge")
        .and_then(Value::as_str)
        == Some("true");
    if name == "bridge" || default_bridge {
        return Err(DeployError::Network(t(
            "err.orchestrator.cashpilot_container_network_names_docker",
            json!({}),
        )));
    }
    let driver = net.get("Driver").and_then(Value::as_str).unwrap_or("");
    if driver != "bridge" {
        return Err(DeployError::Network(t(
            "err.orchestrator.cashpilot_container_network_network_only",
            json!({
                "container_network": py_repr(op_net),
                "driver": py_repr(driver),
            }),
        )));
    }
    Ok(Some(op_net.to_owned()))
}

/// Resolvers for a container on `network` (`orchestrator.container_dns`), shared by
/// direct earners, tunnels and gates.
pub(crate) fn resolve_container_dns(
    state: &WorkerState,
    network: Option<&str>,
) -> Result<Option<Vec<String>>, DeployError> {
    if network.is_none() {
        return Ok(None);
    }
    match &state.container_dns {
        Ok(Some(servers)) => {
            for s in servers {
                if s.parse::<IpAddr>().is_err() {
                    return Err(DeployError::Network(t(
                        "err.orchestrator.cashpilot_container_dns_has_takes",
                        json!({"server": py_repr(s)}),
                    )));
                }
            }
            Ok((!servers.is_empty()).then(|| servers.clone()))
        }
        Ok(None) => Ok(None),
        Err(()) => Err(DeployError::Network(t(
            "err.orchestrator.cashpilot_container_dns_has_takes",
            json!({"server": "'invalid'"}),
        ))),
    }
}

fn catalog_runtime(state: &WorkerState, slug: &str) -> Option<String> {
    guards::docker_conf(state, slug)
        .and_then(|d| d.get("runtime"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn catalog_entrypoint(state: &WorkerState, slug: &str) -> Option<Vec<String>> {
    let arr = guards::docker_conf(state, slug)?
        .get("entrypoint")?
        .as_array()?;
    if arr.is_empty() || !arr.iter().all(Value::is_string) {
        return None;
    }
    Some(
        arr.iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect(),
    )
}

fn catalog_init(state: &WorkerState, slug: &str) -> bool {
    guards::docker_conf(state, slug)
        .and_then(|d| d.get("init"))
        .and_then(Value::as_bool)
        != Some(false)
}

fn service_name<'a>(state: &'a WorkerState, slug: &'a str) -> &'a str {
    state
        .catalog
        .get(slug)
        .and_then(|svc| svc.data().get("name"))
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or(slug)
}

fn catalog_caps(state: &WorkerState, slug: &str) -> BTreeSet<String> {
    guards::docker_conf(state, slug)
        .and_then(|d| d.get("cap_add"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| s.to_ascii_uppercase())
        .collect()
}

fn proxy_allows_runtime(state: &WorkerState, slug: &str, rt: &str) -> Result<(), DeployError> {
    if state.docker_proxied && !layers::PROXY_ALLOWED_RUNTIMES.contains(&rt) {
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: t(
                "err.orchestrator.would_run_under_runtime_docker",
                json!({
                    "slug": slug,
                    "runtime": py_repr(rt),
                    "allowed_runtimes": layers::PROXY_ALLOWED_RUNTIMES.join(", "),
                }),
            ),
        });
    }
    Ok(())
}

fn parse_runtime_overrides(raw: &str) -> Result<BTreeMap<String, String>, DeployError> {
    let mut out = BTreeMap::new();
    for entry in raw.split(',') {
        if entry.trim().is_empty() {
            continue;
        }
        let Some((k, v)) = entry.split_once('=') else {
            return Err(DeployError::Runtime {
                status: StatusCode::CONFLICT,
                message: t(
                    "err.orchestrator.cashpilot_container_runtime_overrides_has",
                    json!({"entry": py_repr(entry.trim())}),
                ),
            });
        };
        let k = k.trim();
        let v = v.trim();
        if k.is_empty() || v.is_empty() {
            return Err(DeployError::Runtime {
                status: StatusCode::CONFLICT,
                message: t(
                    "err.orchestrator.cashpilot_container_runtime_overrides_has",
                    json!({"entry": py_repr(entry.trim())}),
                ),
            });
        }
        out.insert(k.to_owned(), v.to_owned());
    }
    Ok(out)
}

fn check_choice(
    state: &WorkerState,
    slug: &str,
    choice: Option<&str>,
    runtime: &str,
    why: &str,
    facts: Option<&[Value]>,
) -> Result<(), DeployError> {
    if let Some(c) = choice
        && layers::kind(runtime, facts) != c
    {
        let choice_name = match c {
            "runc" => "the standard runtime (runc)",
            "gvisor" => "gVisor",
            other => other,
        };
        let svc = service_name(state, slug);
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: format!(
                "{svc} cannot run under {choice_name} here: {why} The running container was not touched."
            ),
        });
    }
    Ok(())
}

async fn resolve_container_runtime(
    state: &WorkerState,
    slug: &str,
    network_mode: Option<&str>,
    requested: Option<&str>,
    choice: Option<&str>,
) -> Result<Option<String>, DeployError> {
    if let Some(c) = choice
        && !matches!(c, "runc" | "gvisor")
    {
        return Err(DeployError::Runtime {
            status: StatusCode::BAD_REQUEST,
            message: t(
                "err.layers.not_a_choice",
                json!({"choice": py_repr(c), "choices": "runc, gvisor"}),
            ),
        });
    }
    let facts = if choice.is_some() {
        let info = state.layers.docker_info(&state.docker, true).await;
        info.as_ref()
            .and_then(|i| i.get("Runtimes"))
            .and_then(layers::runtime_facts)
    } else {
        None
    };
    if let Some(required) = catalog_runtime(state, slug) {
        check_choice(
            state,
            slug,
            choice,
            &required,
            &format!(
                "its catalog entry requires the {} runtime.",
                py_repr(&required)
            ),
            facts.as_deref(),
        )?;
        proxy_allows_runtime(state, slug, &required)?;
        return Ok(Some(required));
    }
    if let Some(req) = requested.filter(|s| !s.is_empty()) {
        check_choice(
            state,
            slug,
            choice,
            req,
            &format!("the deploy names the {} runtime.", py_repr(req)),
            facts.as_deref(),
        )?;
        proxy_allows_runtime(state, slug, req)?;
        return Ok(Some(req.to_owned()));
    }
    let bridge = matches!(
        network_mode.filter(|m| !m.is_empty()).unwrap_or("bridge"),
        "bridge" | "default"
    );
    let env_runtime: Option<(String, String)> = if bridge {
        let parsed_overrides = if !state.container_runtime_overrides_raw.trim().is_empty() {
            parse_runtime_overrides(&state.container_runtime_overrides_raw)?
        } else {
            BTreeMap::new()
        };
        if let Some(rt) = parsed_overrides
            .get(slug)
            .cloned()
            .or_else(|| state.container_runtime_overrides.get(slug).cloned())
            .filter(|s| !s.is_empty())
        {
            Some((
                rt.clone(),
                format!(
                    "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES on this worker sets {slug}={rt}. Change or remove it to choose here."
                ),
            ))
        } else {
            state
                .container_runtime
                .clone()
                .filter(|s| !s.is_empty())
                .map(|rt| {
                    let why = format!(
                        "CASHPILOT_CONTAINER_RUNTIME on this worker is {rt}. Change or remove it to choose here."
                    );
                    (rt, why)
                })
        }
    } else {
        None
    };
    if let Some((rt, why)) = env_runtime {
        check_choice(state, slug, choice, &rt, &why, facts.as_deref())?;
        proxy_allows_runtime(state, slug, &rt)?;
        let info = state
            .docker
            .info()
            .await
            .map_err(|_| DeployError::Runtime {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: t(
                    "err.orchestrator.cannot_check_runtime_docker_daemon",
                    json!({"runtime": py_repr(&rt)}),
                ),
            })?;
        let available: BTreeSet<String> = info
            .get("Runtimes")
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        if !available.contains(&rt) {
            let listed = if available.is_empty() {
                t("worker.none_reported", json!({}))
            } else {
                format!(
                    "[{}]",
                    available
                        .iter()
                        .map(|r| py_repr(r))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            return Err(DeployError::Runtime {
                status: StatusCode::CONFLICT,
                message: t(
                    "err.orchestrator.runtime_settings_give_runtime_which",
                    json!({
                        "slug": slug,
                        "runtime": py_repr(&rt),
                        "available": listed,
                    }),
                ),
            });
        }
        return Ok(Some(rt));
    }
    let Some(c) = choice else {
        return Ok(None);
    };
    if c == "runc" {
        return Ok(Some("runc".to_owned()));
    }
    let Some(facts) = facts else {
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: t(
                "err.layers.not_touched",
                json!({"reason": t("err.layers.no_daemon", json!({}))}),
            ),
        });
    };
    let needs_raw = catalog_caps(state, slug).contains("NET_RAW");
    let mut usable: Vec<(&str, bool)> = facts
        .iter()
        .filter_map(|f| {
            let name = f.get("name").and_then(Value::as_str)?;
            let is_gvisor = f.get("gvisor").and_then(Value::as_bool) == Some(true);
            let has_hostnet = f.get("hostnet").and_then(Value::as_bool) == Some(true);
            let has_raw = f.get("net_raw").and_then(Value::as_bool) == Some(true);
            if !is_gvisor || !has_hostnet {
                return None;
            }
            if state.docker_proxied && !layers::PROXY_ALLOWED_RUNTIMES.contains(&name) {
                return None;
            }
            if needs_raw && !has_raw {
                return None;
            }
            Some((name, has_raw))
        })
        .collect();
    if !needs_raw {
        // A runtime without --net-raw first: an earner that never asked for raw
        // sockets does not get them back (`app/layers.py:pick`).
        usable.sort_by_key(|&(_, has_raw)| has_raw);
    }
    match usable.first() {
        Some(&(rt, _)) => Ok(Some(rt.to_owned())),
        None => {
            let key = if needs_raw {
                "err.layers.no_gvisor_raw"
            } else {
                "err.layers.no_gvisor"
            };
            let reason = t(key, json!({"service": service_name(state, slug)}));
            Err(DeployError::Runtime {
                status: StatusCode::CONFLICT,
                message: t("err.layers.not_touched", json!({"reason": reason})),
            })
        }
    }
}

fn host_path_key(path: &str) -> String {
    let trimmed = format!("/{}", path.trim_start_matches('/'));
    let mut parts: Vec<&str> = Vec::new();
    for part in trimmed.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/")).to_lowercase()
}

async fn refuse_critical_mounts(
    state: &WorkerState,
    slug: &str,
    volumes: &[(String, String, String)],
) -> Result<(), DeployError> {
    if volumes.is_empty() {
        return Ok(());
    }
    let mut critical_by_slug: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut named_owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for svc in state.catalog.services() {
        let s = svc.slug();
        if let Some(targets) = guards::critical_volume_targets(state, s)
            && !targets.is_empty()
        {
            let norm_targets: BTreeSet<String> = targets.keys().map(|t| norm_mount(t)).collect();
            for (src, tgt) in guards::catalog_volumes(state, s) {
                if norm_targets.contains(&norm_mount(&tgt))
                    && !src.is_empty()
                    && !src.starts_with(['/', '$', '.', '~'])
                {
                    named_owners.entry(src).or_default().insert(s.to_owned());
                }
            }
            critical_by_slug.insert(s.to_owned(), norm_targets);
        }
    }
    let mut bind_owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    if !critical_by_slug.is_empty() {
        let filters = json!({"label": [format!("{MANAGED_LABEL}=true")]});
        let listed = state
            .docker
            .list_containers_with_filters(true, Some(&filters))
            .await;
        state.record_docker_result(&listed);
        let containers = listed.map_err(|_| DeployError::Runtime {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: guards::docker_unreachable_text(state),
        })?;
        for c in containers {
            let Some(owner_slug) = guards::label(&c, LABEL_SERVICE) else {
                continue;
            };
            let Some(crit_targets) = critical_by_slug.get(owner_slug) else {
                continue;
            };
            for m in c
                .get("Mounts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let dest = norm_mount(m.get("Destination").and_then(Value::as_str).unwrap_or(""));
                if !crit_targets.contains(&dest) {
                    continue;
                }
                let kind = m.get("Type").and_then(Value::as_str).unwrap_or("");
                if kind == "volume" {
                    if let Some(name) = m
                        .get("Name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        named_owners
                            .entry(name.to_owned())
                            .or_default()
                            .insert(owner_slug.to_owned());
                    }
                } else if kind == "bind"
                    && let Some(src) = m
                        .get("Source")
                        .and_then(Value::as_str)
                        .filter(|s| s.starts_with('/'))
                {
                    bind_owners
                        .entry(host_path_key(src))
                        .or_default()
                        .insert(owner_slug.to_owned());
                }
            }
        }
    }

    static COPY_VOL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.+)-p[0-9]+$").unwrap());
    let mut conflicts: Vec<(String, String)> = Vec::new();
    for (source, _, _) in volumes {
        if !source.starts_with('/') {
            let base_owners = named_owners.get(source).or_else(|| {
                COPY_VOL_RE
                    .captures(source)
                    .and_then(|c| named_owners.get(&c[1]))
            });
            if let Some(owners) = base_owners
                && let Some(other) = owners.iter().find(|o| o.as_str() != slug)
            {
                conflicts.push((source.clone(), other.clone()));
            }
            continue;
        }
        let path = host_path_key(source);
        for (folder, owners) in &bind_owners {
            let Some(other) = owners.iter().find(|o| o.as_str() != slug) else {
                continue;
            };
            let folder_prefix = format!("{}/", folder.trim_end_matches('/'));
            let path_prefix = format!("{}/", path.trim_end_matches('/'));
            if path == *folder
                || path.starts_with(&folder_prefix)
                || folder.starts_with(&path_prefix)
            {
                conflicts.push((source.clone(), other.clone()));
                break;
            }
        }
    }
    if !conflicts.is_empty() {
        let what = conflicts
            .iter()
            .map(|(s, o)| format!("{s} ({o})"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(DeployError::CriticalMount(t(
            "err.orchestrator.cannot_mount_holds_another_service",
            json!({"slug": slug, "what": what}),
        )));
    }
    Ok(())
}

fn main_program(
    image_config: &Value,
    entrypoint: Option<&[String]>,
    command: Option<&str>,
) -> String {
    if let Some(ep) = entrypoint
        && let Some(first) = ep.first()
    {
        return first.clone();
    }
    if let Some(first) = image_config
        .get("Entrypoint")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
    {
        return first.to_owned();
    }
    if let Some(cmd) = command
        && let Some(first) = cmd.split_whitespace().next()
    {
        return first.to_owned();
    }
    image_config
        .get("Cmd")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn brings_own_init(
    image_config: &Value,
    entrypoint: Option<&[String]>,
    command: Option<&str>,
) -> bool {
    let first = main_program(image_config, entrypoint, command);
    if first == "/init" {
        return true;
    }
    let base = first.rsplit('/').next().unwrap_or("");
    OWN_INITS.contains(&base)
}

fn refuse_init_image(
    image: &str,
    image_config: &Value,
    entrypoint: Option<&[String]>,
    command: Option<&str>,
) -> Result<(), DeployError> {
    let first = main_program(image_config, entrypoint, command);
    if INIT_SYSTEMS.contains(&first.as_str()) {
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: t(
                "err.orchestrator.runs_init_system_main_process",
                json!({"image": image}),
            ),
        });
    }
    Ok(())
}

fn keep_live_mounts(
    old: &Value,
    volumes: &[(String, String, String)],
    moved_mounts: &[String],
    keep_targets: Option<&BTreeSet<String>>,
) -> (Vec<(String, String, String)>, Vec<Value>) {
    if volumes.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let moved: BTreeSet<String> = moved_mounts.iter().map(|t| norm_mount(t)).collect();
    let mut live: BTreeMap<String, (String, bool)> = BTreeMap::new();
    for m in old
        .get("Mounts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let src = if m.get("Type").and_then(Value::as_str) == Some("volume") {
            m.get("Name").and_then(Value::as_str)
        } else {
            m.get("Source").and_then(Value::as_str)
        };
        let dest = m.get("Destination").and_then(Value::as_str);
        if let (Some(src), Some(dest)) = (
            src.filter(|s| !s.is_empty()),
            dest.filter(|d| !d.is_empty()),
        ) {
            let read_only = m.get("RW").and_then(Value::as_bool) == Some(false);
            live.insert(norm_mount(dest), (src.to_owned(), read_only));
        }
    }

    let mut out = Vec::with_capacity(volumes.len());
    let mut kept = Vec::new();
    for (host, bind, mode) in volumes {
        let target = norm_mount(bind);
        if let Some((live_src, read_only)) = live.get(&target) {
            let keepable = !moved.contains(&target)
                && keep_targets.is_none_or(|allowed| allowed.contains(&target));
            let src_changed = if live_src.starts_with('/') && host.starts_with('/') {
                crate::lifecycle::bind_source_plain(live_src)
                    != crate::lifecycle::bind_source_plain(host)
            } else {
                live_src != host
            };
            if keepable && (src_changed || (*read_only && mode != "ro")) {
                let final_mode = if *read_only { "ro" } else { mode.as_str() };
                out.push((live_src.clone(), bind.clone(), final_mode.to_owned()));
                let kept_label = if src_changed {
                    live_src.clone()
                } else {
                    format!("{live_src} (read-only)")
                };
                kept.push(json!({
                    "target": target,
                    "kept": kept_label,
                    "requested": host,
                }));
                continue;
            }
        }
        out.push((host.clone(), bind.clone(), mode.clone()));
    }
    (out, kept)
}

fn refuse_outside_proxy_roots(
    state: &WorkerState,
    name: &str,
    volumes: &[(String, String, String)],
) -> Result<(), DeployError> {
    if !state.docker_proxied || volumes.is_empty() {
        return Ok(());
    }
    let entries = crate::lifecycle::proxy_bind_mounts(&state.proxy_bind_mounts_env);
    let refused: Vec<(&str, String)> = volumes
        .iter()
        .filter(|(src, _, _)| src.starts_with('/'))
        .filter_map(|(src, _, _)| {
            crate::lifecycle::proxy_bind_refusal(src, &entries).map(|why| (src.as_str(), why))
        })
        .collect();
    if !refused.is_empty() {
        let refused_list = refused
            .iter()
            .map(|(src, _)| *src)
            .collect::<Vec<_>>()
            .join(", ");
        let reasons = refused
            .iter()
            .map(|(src, why)| {
                t(
                    "err.orchestrator.bind_refused_source_why",
                    json!({"source": src, "why": why}),
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: t(
                "err.orchestrator.keeps_data_worker_does_not_bind",
                json!({"name": name, "refused": refused_list, "reasons": reasons}),
            ),
        });
    }
    Ok(())
}

async fn ensure_volumes(
    state: &WorkerState,
    volumes: &[(String, String, String)],
) -> Result<(), DeployError> {
    for (src, _, _) in volumes {
        if src.is_empty() || src.starts_with('/') {
            continue;
        }
        let res = state.docker.inspect_volume(src).await;
        state.record_docker_result(&res);
        match res {
            Ok(_) => {}
            Err(DockerError::NotFound(_)) => {
                let created = state.docker.create_volume(src, &json!({})).await;
                state.record_docker_result(&created);
                if let Err(err) = created
                    && proxy_refusal(&err).is_none()
                {
                    return Err(DeployError::Docker(err));
                }
            }
            Err(err) => {
                if let Some(refusal) = proxy_refusal(&err) {
                    return Err(DeployError::Runtime {
                        status: StatusCode::CONFLICT,
                        message: t(
                            "err.orchestrator.volume_not_made_worker_docker",
                            json!({"vol": src, "refusal": refusal}),
                        ),
                    });
                }
                return Err(DeployError::Docker(err));
            }
        }
    }
    Ok(())
}

async fn leftover_aside(
    state: &WorkerState,
    old: &Value,
    name: &str,
) -> Result<Option<Value>, DeployError> {
    let aside = format!("{name}{REPLACED_SUFFIX}");
    let res = state.docker.inspect_container(&aside).await;
    state.record_docker_result(&res);
    let leftover = match res {
        Ok(c) => c,
        Err(DockerError::NotFound(_)) => return Ok(None),
        Err(err) => return Err(DeployError::Docker(err)),
    };
    if guards::id_of(&leftover) == guards::id_of(old) {
        return Ok(None);
    }
    Ok(Some(leftover))
}

async fn aside_taken(
    state: &WorkerState,
    old: &Value,
    name: &str,
    slug: &str,
) -> Result<Option<String>, DeployError> {
    let aside = format!("{name}{REPLACED_SUFFIX}");
    let Some(leftover) = leftover_aside(state, old, name).await? else {
        return Ok(None);
    };
    let leftover_slug = guards::label(&leftover, LABEL_SERVICE);
    if leftover_slug == Some(slug) && guards::instance_of(&leftover) == guards::instance_of(old) {
        return Ok(None);
    }
    let owner = leftover_slug.unwrap_or("a container CashPilotClub did not deploy");
    Ok(Some(format!(
        "{name} was not replaced: {aside}, the name it is moved aside to while its replacement starts, belongs to {owner}. The running container was not touched; remove or rename that container, then redeploy."
    )))
}

const RECOVERED_ASIDES_FILE: &str = ".recovered_asides";

// Serializes `.recovered_asides` I/O and holds any consumed aside IDs whose journal
// write failed so a later fresh deploy in this worker process still refuses to reuse them.
static RECOVERED_ASIDES_LOCK: LazyLock<
    std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, BTreeSet<String>>>,
> = LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
static RECOVERED_ASIDES_TMP_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn aside_already_recovered(data_dir: &Path, id: &str) -> std::io::Result<bool> {
    if id.is_empty() {
        return Ok(false);
    }
    let guard = RECOVERED_ASIDES_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard
        .get(data_dir)
        .is_some_and(|pending| pending.contains(id))
    {
        return Ok(true);
    }
    let raw = match std::fs::read_to_string(data_dir.join(RECOVERED_ASIDES_FILE)) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    Ok(raw.lines().any(|line| line.trim() == id))
}

fn write_recovered_asides_atomic(data_dir: &Path, ids: &BTreeSet<String>) -> std::io::Result<()> {
    let path = data_dir.join(RECOVERED_ASIDES_FILE);
    let seq = RECOVERED_ASIDES_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = data_dir.join(format!("{RECOVERED_ASIDES_FILE}.tmp.{seq}"));
    let content = if ids.is_empty() {
        String::new()
    } else {
        let mut body = ids.iter().cloned().collect::<Vec<_>>().join("\n");
        body.push('\n');
        body
    };
    let res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn update_recovered_asides(data_dir: &Path, id: &str, add: bool) -> std::io::Result<()> {
    if id.is_empty() {
        return Ok(());
    }
    let mut pending_map = RECOVERED_ASIDES_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let path = data_dir.join(RECOVERED_ASIDES_FILE);
    let mut ids: BTreeSet<String> = match std::fs::read_to_string(&path) {
        Ok(s) => s
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not read {RECOVERED_ASIDES_FILE} for {id}: {err}"
            );
            if add {
                pending_map
                    .entry(data_dir.to_path_buf())
                    .or_default()
                    .insert(id.to_owned());
            } else if let Some(pending) = pending_map.get_mut(data_dir) {
                pending.remove(id);
            }
            // Writing a new list now would drop the marks of the other containers.
            return Err(err);
        }
    };
    let had_pending = pending_map.get(data_dir).is_some_and(|p| !p.is_empty());
    if let Some(pending) = pending_map.get(data_dir) {
        ids.extend(pending.iter().cloned());
    }
    let changed = if add {
        ids.insert(id.to_owned()) || had_pending
    } else {
        let removed_file = ids.remove(id);
        let removed_pending = pending_map.get_mut(data_dir).is_some_and(|p| p.remove(id));
        removed_file || removed_pending || had_pending
    };
    if !changed {
        return Ok(());
    }
    match write_recovered_asides_atomic(data_dir, &ids) {
        Ok(()) => {
            pending_map.remove(data_dir);
            Ok(())
        }
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Could not update {RECOVERED_ASIDES_FILE} for {id}: {err}"
            );
            if add {
                pending_map
                    .entry(data_dir.to_path_buf())
                    .or_default()
                    .insert(id.to_owned());
            }
            Err(err)
        }
    }
}

pub fn mark_aside_recovered(data_dir: &Path, id: &str) -> std::io::Result<()> {
    update_recovered_asides(data_dir, id, true)
}

pub fn unmark_aside_recovered(data_dir: &Path, id: &str) -> std::io::Result<()> {
    update_recovered_asides(data_dir, id, false)
}

async fn remove_container_for_slug(
    state: &WorkerState,
    container: &Value,
    slug: &str,
) -> Result<(), DockerError> {
    let id = guards::id_of(container);
    if id.is_empty() {
        return Ok(());
    }
    let secret_vol = container
        .get("Mounts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|m| {
            m.get("Destination").and_then(Value::as_str) == Some(secret_env::SECRET_DIR)
                && m.get("Name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.starts_with(secret_env::VOLUME_PREFIX))
        })
        .and_then(|m| m.get("Name").and_then(Value::as_str))
        .map(ToOwned::to_owned);
    let rm_res = if slug.starts_with("custom-") {
        state
            .docker
            .remove_container_and_anonymous_volumes(id)
            .await
    } else {
        state.docker.remove_container(id, true).await
    };
    secret_env::remove_volume(&state.docker, secret_vol.as_deref()).await;
    match rm_res {
        Ok(()) | Err(DockerError::NotFound(_)) => Ok(()),
        Err(err) => Err(err),
    }
}

async fn move_aside(
    state: &WorkerState,
    old: &Value,
    name: &str,
    slug: &str,
) -> Result<(), DockerError> {
    let aside = format!("{name}{REPLACED_SUFFIX}");
    let leftover = match leftover_aside(state, old, name).await {
        Ok(v) => v,
        Err(DeployError::Docker(err)) => return Err(err),
        Err(_) => None,
    };
    if let Some(leftover) = leftover {
        let _ = remove_container_for_slug(state, &leftover, slug).await;
    }
    state
        .docker
        .rename_container(guards::id_of(old), &aside)
        .await?;
    Ok(())
}

async fn still_running(state: &WorkerState, id: &str) -> bool {
    match state.docker.inspect_container(id).await {
        Ok(c) => guards::status_of(&c) == "running",
        Err(DockerError::NotFound(_)) => false,
        Err(_) => true,
    }
}

pub(crate) fn outcome_unknown(err: &DockerError) -> bool {
    match err {
        DockerError::Timeout | DockerError::Connect(_) | DockerError::Protocol(_) => true,
        DockerError::Api { status, .. } => matches!(*status, 502 | 504),
        _ => false,
    }
}

pub(crate) async fn await_start(
    state: &WorkerState,
    name: &str,
    created_id: Option<&str>,
    began: Instant,
    orig_err: &DockerError,
) -> Result<Value, DeployError> {
    let deadline = began + state.start_settle_timeout;
    let target = created_id.unwrap_or(name);
    loop {
        match state.docker.inspect_container(target).await {
            Ok(c) => {
                let status = guards::status_of(&c);
                if status == "running" {
                    return Ok(c);
                }
                let err_text = c
                    .pointer("/State/Error")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if matches!(status, "exited" | "dead")
                    || (status == "created" && !err_text.is_empty())
                {
                    let why = if !err_text.is_empty() {
                        err_text.to_owned()
                    } else {
                        format!("it is {status}")
                    };
                    return Err(DeployError::Runtime {
                        status: StatusCode::INTERNAL_SERVER_ERROR,
                        message: t(
                            "err.orchestrator.did_not_start",
                            json!({"name": name, "why": why}),
                        ),
                    });
                }
            }
            Err(DockerError::NotFound(_)) => {
                return Err(DeployError::Runtime {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    message: t(
                        "err.orchestrator.gone_docker_did_not_start",
                        json!({"name": name, "exc": orig_err.to_string()}),
                    ),
                });
            }
            Err(_) => {}
        }
        if Instant::now() >= deadline {
            return Err(DeployError::Runtime {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                message: t(
                    "err.orchestrator.not_running_s_after_docker",
                    json!({
                        "name": name,
                        "start_settle_seconds": state.start_settle_timeout.as_secs(),
                        "exc": orig_err.to_string(),
                    }),
                ),
            });
        }
        tokio::time::sleep(START_POLL_INTERVAL).await;
    }
}

async fn stays_running(state: &WorkerState, id: &str) -> Option<String> {
    let stopped = |c: &Value| -> Option<String> {
        let status = guards::status_of(c);
        let restarting = c.pointer("/State/Restarting").and_then(Value::as_bool) == Some(true);
        if status != "running" || restarting {
            let shown = if status.is_empty() {
                "state unknown"
            } else {
                status
            };
            Some(format!("stopped again ({shown})"))
        } else {
            None
        }
    };
    let restarts =
        |c: &Value| -> i64 { c.get("RestartCount").and_then(Value::as_i64).unwrap_or(0) };
    let mut base = 0i64;
    match state.docker.inspect_container(id).await {
        Ok(c) => {
            if let Some(why) = stopped(&c) {
                return Some(why);
            }
            base = restarts(&c);
        }
        Err(DockerError::NotFound(_)) => return Some("is gone".to_owned()),
        Err(_) => {}
    }
    let mut answered = false;
    for _ in 0..RESTART_LOOKS {
        tokio::time::sleep(state.restart_look_step).await;
        match state.docker.inspect_container(id).await {
            Ok(c) => {
                answered = true;
                if let Some(why) = stopped(&c) {
                    return Some(why);
                }
                if restarts(&c) > base {
                    return Some("Docker restarted it, so it does not stay up".to_owned());
                }
            }
            Err(DockerError::NotFound(_)) => return Some("is gone".to_owned()),
            Err(_) => continue,
        }
    }
    if answered {
        None
    } else {
        Some("Docker did not show it running".to_owned())
    }
}

#[allow(clippy::too_many_arguments)]
async fn start_again(
    state: &WorkerState,
    old: &Value,
    was_running: bool,
    gated: bool,
    joined: bool,
    name: &str,
    slug: &str,
    watch: bool,
) -> (String, bool) {
    if !was_running {
        return ("is stopped as it was.".to_owned(), true);
    }
    if joined {
        return (
            "is stopped until its proxy tunnel is ready; the worker starts it then.".to_owned(),
            true,
        );
    }
    if gated
        && !guards::predates_fence(old)
        && let Some(fence) =
            crate::lan_fence::fence_problem(state, &guards::service_name(state, slug)).await
    {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Not starting {name} again yet: {fence}"
        );
        return (
            format!(
                "is kept stopped until the LAN fence is complete again ({fence}); the worker starts it then."
            ),
            true,
        );
    }
    let old_id = guards::id_of(old);
    if let Err(exc) = state.docker.start_container(old_id).await {
        return (format!("could not be started again ({exc})."), false);
    }
    if watch && let Some(problem) = stays_running(state, old_id).await {
        return (format!("was started again but {problem}."), false);
    }
    ("is running again.".to_owned(), true)
}

#[allow(clippy::too_many_arguments)]
async fn roll_back(
    state: &WorkerState,
    name: &str,
    slug: &str,
    replaced: Option<&Value>,
    was_running: bool,
    identity_before: Option<&str>,
    held_before: Option<crate::state::HeldReason>,
    stopped_before: bool,
    created_id: Option<&str>,
    conflict: bool,
    gated: bool,
    joined: bool,
    watch: bool,
) -> (String, bool) {
    let mut leftover_gone = true;
    let mut taken = false;
    match state.docker.inspect_container(name).await {
        Ok(current) => {
            let cur_id = guards::id_of(&current);
            let ours = match created_id {
                Some(cid) => cur_id == cid,
                None => !conflict && guards::status_of(&current) != "running",
            };
            if ours {
                if guards::status_of(&current) == "running" {
                    let _ = state
                        .docker
                        .stop_container(cur_id, Some(stop_timeout(state, slug)))
                        .await;
                }
                let _ = remove_container_for_slug(state, &current, slug).await;
                if state.docker.inspect_container(name).await.is_ok() {
                    leftover_gone = false;
                }
            } else {
                leftover_gone = false;
                taken = true;
            }
        }
        Err(DockerError::NotFound(_)) => {}
        Err(_) => {
            leftover_gone = false;
        }
    }
    crate::lan_fence::restore_identity(state, name, identity_before, held_before);
    if let Err(err) = guards::mark_stopped(&state.data_dir, name, stopped_before) {
        let _ = writeln!(
            std::io::stderr(),
            "WARNING: Could not restore stopped mark for {name}: {err}"
        );
    }
    if gated && !leftover_gone && !taken {
        crate::lan_fence::mark_failed(state, name, true);
    }
    let Some(old) = replaced else {
        return (
            "No container ran under that name before, so nothing was put back.".to_owned(),
            true,
        );
    };
    if taken {
        return (
            format!(
                "Another deploy took the name meanwhile, so the previous container is kept, stopped, as {name}{REPLACED_SUFFIX}."
            ),
            false,
        );
    }
    if !leftover_gone {
        return (
            format!(
                "The previous container is kept, stopped, as {name}{REPLACED_SUFFIX}: the failed one still holds the name. Remove it, then redeploy."
            ),
            false,
        );
    }
    let old_id = guards::id_of(old);
    if let Err(exc) = state.docker.rename_container(old_id, name).await {
        return (
            format!(
                "The previous container could not be put back ({exc}); it is kept as {name}{REPLACED_SUFFIX}."
            ),
            false,
        );
    }
    let (msg, restored) =
        start_again(state, old, was_running, gated, joined, name, slug, watch).await;
    (
        format!("The previous container was put back and {msg}"),
        restored,
    )
}

fn ephemeral_hint(state: &WorkerState, reason: &str, slug: &str) -> String {
    if !reason.contains("already") {
        return String::new();
    }
    static UDP_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":(\d+)/udp").unwrap());
    for caps in UDP_RE.captures_iter(reason) {
        if let Ok(port) = caps[1].parse::<u16>()
            && (EPHEMERAL_PORT_MIN..=EPHEMERAL_PORT_MAX).contains(&port)
        {
            let why = format!(
                " UDP port {port} is in Linux's ephemeral range ({EPHEMERAL_PORT_MIN}-{EPHEMERAL_PORT_MAX}), where any program on the host can hold a port for a moment, and one taken port fails the whole start."
            );
            let key = guards::docker_conf(state, slug)
                .and_then(|d| d.pointer("/udp_port_range/env"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if key.is_empty() {
                return format!("{why} Publish it on a port below {EPHEMERAL_PORT_MIN} instead.");
            }
            return format!(
                "{why} Set {key} to a range below {EPHEMERAL_PORT_MIN} and forward that range on your router instead."
            );
        }
    }
    String::new()
}

fn format_deploy_failure(
    state: &WorkerState,
    err: DeployError,
    restored_text: &str,
    slug: &str,
) -> DeployError {
    match err {
        DeployError::ImageUpdateFailed {
            message,
            verified,
            restored,
        } => DeployError::ImageUpdateFailed {
            message: format!("{message} {restored_text}"),
            verified,
            restored,
        },
        DeployError::Runtime { status, message } => DeployError::Runtime {
            status,
            message: format!("{message} {restored_text}"),
        },
        DeployError::Network(message) => DeployError::Network(format!("{message} {restored_text}")),
        DeployError::Docker(derr) => {
            if let Some(refusal) = proxy_refusal(&derr) {
                return DeployError::Runtime {
                    status: StatusCode::FORBIDDEN,
                    message: format!("{refusal} {restored_text}"),
                };
            }
            if let DockerError::Api { message, .. } = &derr {
                let reason: String = message
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(300)
                    .collect();
                let hint = format!(
                    "{}{}",
                    ephemeral_hint(state, &reason, slug),
                    gpu::failure_hint(&reason)
                );
                return DeployError::Runtime {
                    status: StatusCode::CONFLICT,
                    message: format!(
                        "Docker refused the container: {reason}{hint} {restored_text}"
                    ),
                };
            }
            DeployError::Runtime {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                message: format!("The container could not be created: {derr}. {restored_text}"),
            }
        }
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Image update settle (_signals_already, _settle_state, _settle, _remove_old_image)
// ---------------------------------------------------------------------------

fn signal_hit(logs: &str, signal: &Value) -> bool {
    let pattern = signal
        .get("pattern")
        .and_then(Value::as_str)
        .unwrap_or("(?!)");
    let Ok(re) = Regex::new(&format!("(?i){pattern}")) else {
        return false;
    };
    if !re.is_match(logs) {
        return false;
    }
    if let Some(unless) = signal
        .get("unless")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        // An excuse nobody can read: the signal cannot tell, so it does not fire.
        return Regex::new(&format!("(?i){unless}")).is_ok_and(|re| !re.is_match(logs));
    }
    true
}

async fn signals_already(
    state: &WorkerState,
    container_id: &str,
    slug: &str,
) -> Option<BTreeSet<String>> {
    let signals = guards::docker_conf(state, slug)
        .and_then(|d| d.get("health_signals"))
        .and_then(Value::as_array);
    let Some(signals) = signals.filter(|s| !s.is_empty()) else {
        return Some(BTreeSet::new());
    };
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64 - SIGNALS_ALREADY_SECONDS)
        .unwrap_or(0);
    let Ok(text) = state
        .docker
        .container_logs_text(
            container_id,
            Some(SIGNALS_ALREADY_LINES),
            Some(since),
            false,
        )
        .await
    else {
        return None;
    };
    let mut hits = BTreeSet::new();
    for sig in signals {
        let sig_state = sig
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("failing");
        if sig_state.eq_ignore_ascii_case("idle") {
            continue;
        }
        if signal_hit(&text, sig)
            && let Some(p) = sig.get("pattern").and_then(Value::as_str)
        {
            hits.insert(p.to_owned());
        }
    }
    Some(hits)
}

enum SettleUnreadable {
    Other,
    Starting,
}

async fn settle_state(
    docker: &DockerClient,
    container_id: &str,
    final_look: bool,
) -> Result<Option<String>, SettleUnreadable> {
    let c = match docker.inspect_container(container_id).await {
        Ok(c) => c,
        Err(DockerError::NotFound(_)) => return Ok(Some("is gone".to_owned())),
        Err(_) => return Err(SettleUnreadable::Other),
    };
    let status = guards::status_of(&c);
    let paused = c.pointer("/State/Paused").and_then(Value::as_bool) == Some(true);
    if status == "paused" || paused {
        return Err(SettleUnreadable::Other);
    }
    if status != "running" {
        let err = c
            .pointer("/State/Error")
            .and_then(Value::as_str)
            .unwrap_or("");
        let why = if !err.is_empty() {
            err.to_owned()
        } else if let Some(code) = c.pointer("/State/ExitCode").and_then(Value::as_i64) {
            format!("exit code {code}")
        } else {
            String::new()
        };
        return Ok(Some(if !why.is_empty() {
            format!("stopped ({why})")
        } else if !status.is_empty() {
            format!("is {status}")
        } else {
            "is not running".to_owned()
        }));
    }
    let restarts = c.get("RestartCount").and_then(Value::as_i64).unwrap_or(0);
    if restarts > 0 {
        return Ok(Some(format!(
            "crashed and was restarted by Docker ({restarts}x)"
        )));
    }
    let health = c
        .pointer("/State/Health/Status")
        .and_then(Value::as_str)
        .unwrap_or("");
    if health == "unhealthy" {
        return Ok(Some(
            "is reported unhealthy by its image's own health check".to_owned(),
        ));
    }
    if final_look && health == "starting" {
        return Err(SettleUnreadable::Starting);
    }
    Ok(None)
}

async fn fence_broken(
    state: &WorkerState,
    slug: &str,
    container_id: &str,
    since_wall: f64,
) -> Option<String> {
    if !guards::fence_gated(state, slug) {
        return None;
    }
    if crate::lan_fence::guard_stopped_since(state, container_id, since_wall) {
        return Some("its guard stopped the container".to_owned());
    }
    crate::lan_fence::fence_problem(state, &guards::service_name(state, slug)).await
}

async fn settle(
    state: &WorkerState,
    container_id: &str,
    slug: &str,
    seconds: f64,
    since_wall: i64,
    name: &str,
    already: Option<&BTreeSet<String>>,
) -> Result<(), DeployError> {
    let end = Instant::now() + Duration::from_secs_f64(seconds.max(0.0));
    let cutoff = end + state.settle_grace;
    let slack = Duration::from_millis(500);
    let mut last_unreadable: Option<SettleUnreadable>;

    loop {
        let started = Instant::now();
        let late = started > cutoff + slack;
        let final_look = started >= end;

        let check = async {
            if let Some(problem) = settle_state(&state.docker, container_id, final_look).await? {
                return Ok(Some(problem));
            }
            let signals = guards::docker_conf(state, slug)
                .and_then(|d| d.get("health_signals"))
                .and_then(Value::as_array);
            if !final_look || signals.is_none_or(Vec::is_empty) {
                return Ok(None);
            }
            let text = state
                .docker
                .container_logs_text(container_id, None, Some(since_wall), false)
                .await
                .map_err(|_| SettleUnreadable::Other)?;
            for sig in signals.unwrap() {
                if sig
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("failing")
                    .eq_ignore_ascii_case("idle")
                {
                    continue;
                }
                let pat = sig.get("pattern").and_then(Value::as_str).unwrap_or("");
                if already.is_some_and(|set| set.contains(pat)) {
                    continue;
                }
                if signal_hit(&text, sig) {
                    let means = sig
                        .get("means")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    let msg = if means.is_empty() {
                        "logged a known failure".to_owned()
                    } else {
                        format!("logged a known failure ({means})")
                    };
                    return Ok(Some(msg));
                }
            }
            settle_state(&state.docker, container_id, true).await
        }
        .await;

        let (problem, seen) = match check {
            Ok(p) => {
                last_unreadable = None;
                (p, true)
            }
            Err(u) => {
                last_unreadable = Some(u);
                (None, false)
            }
        };

        if let Some(problem) = problem {
            if let Some(fence) = fence_broken(state, slug, container_id, since_wall as f64).await {
                return Err(DeployError::ImageUpdateFailed {
                    message: format!(
                        "The new {name} {problem} within its {} s check while the LAN fence was not complete ({fence}), so it was undone.",
                        seconds as i64
                    ),
                    verified: false,
                    restored: true,
                });
            }
            if already.is_none() && problem.starts_with("logged a known failure") {
                return Err(DeployError::ImageUpdateFailed {
                    message: format!(
                        "The new {name} {problem} within its {} s check, so it was undone. The log of the build it replaced could not be read to compare, so it is tried again.",
                        seconds as i64
                    ),
                    verified: false,
                    restored: true,
                });
            }
            return Err(DeployError::ImageUpdateFailed {
                message: format!(
                    "The new {name} {problem} within its {} s check, so it was undone.",
                    seconds as i64
                ),
                verified: true,
                restored: true,
            });
        }
        let now = Instant::now();
        if final_look && seen && !late && now <= cutoff {
            return Ok(());
        }
        if late || now >= cutoff {
            if matches!(last_unreadable, Some(SettleUnreadable::Starting)) {
                return Err(DeployError::ImageUpdateFailed {
                    message: format!(
                        "The new {name} had not passed its own health check by the end of its {} s check, so it was undone.",
                        seconds as i64
                    ),
                    verified: true,
                    restored: true,
                });
            }
            return Err(DeployError::ImageUpdateFailed {
                message: format!(
                    "Docker did not describe the new {name} in time at the end of its {} s check, so it was undone.",
                    seconds as i64
                ),
                verified: false,
                restored: true,
            });
        }
        let remaining = cutoff.saturating_duration_since(now);
        tokio::time::sleep(state.settle_poll_interval.min(remaining)).await;
    }
}

async fn remove_old_image(state: &WorkerState, image_id: &str) -> String {
    match state.docker.remove_image(image_id).await {
        Ok(()) | Err(DockerError::NotFound(_)) => String::new(),
        Err(err) => {
            if proxy_refusal(&err).is_some() || matches!(err, DockerError::Api { status: 403, .. })
            {
                return "the Docker socket proxy does not let CashPilotClub delete images"
                    .to_owned();
            }
            let text = match &err {
                DockerError::Api { message, .. } => message.as_str(),
                _ => "",
            };
            let fallback = err.to_string();
            let src = if text.is_empty() {
                fallback.as_str()
            } else {
                text
            };
            src.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(200)
                .collect()
        }
    }
}

/// Build the Docker Engine `POST /containers/create` JSON payload matching 3.x `deploy_raw`
/// (`app/orchestrator.py`).
#[allow(clippy::too_many_arguments)]
pub fn build_create_payload(
    image: &str,
    name: &str,
    env: &BTreeMap<String, String>,
    ports: &BTreeMap<String, Vec<PortSpec>>,
    volumes: &[(String, String, String)],
    network_mode: Option<&str>,
    network: Option<&str>,
    dns: Option<&[String]>,
    cap_add: &[String],
    devices: &[String],
    device_requests: &[Value],
    entrypoint: Option<&[String]>,
    command: Option<&[String]>,
    hostname: Option<&str>,
    labels: &BTreeMap<String, String>,
    resources: &ResourcesSpec,
    runtime: Option<&str>,
    init: bool,
    stop_timeout_secs: u64,
    pids_limit: i64,
    secret_mount: Option<Value>,
) -> Value {
    let mut env_list: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    env_list.sort();

    let mut host_config = Map::new();
    host_config.insert("CapDrop".into(), json!(["ALL"]));
    if !cap_add.is_empty() {
        host_config.insert("CapAdd".into(), json!(cap_add));
    }
    host_config.insert("SecurityOpt".into(), json!(["no-new-privileges:true"]));
    host_config.insert("Privileged".into(), json!(false));
    host_config.insert("PidsLimit".into(), json!(pids_limit));
    host_config.insert("Init".into(), json!(init));
    host_config.insert("RestartPolicy".into(), json!({"Name": "unless-stopped"}));

    if !volumes.is_empty() {
        let binds: Vec<String> = volumes
            .iter()
            .map(|(src, tgt, mode)| {
                let plain = if src.starts_with('/') {
                    crate::lifecycle::bind_source_plain(src)
                } else {
                    src.clone()
                };
                format!("{plain}:{tgt}:{mode}")
            })
            .collect();
        host_config.insert("Binds".into(), json!(binds));
    }
    if let Some(mount) = secret_mount {
        host_config.insert("Mounts".into(), json!([mount]));
    }
    if let Some(net) = network {
        host_config.insert("NetworkMode".into(), json!(net));
    } else if let Some(nm) = network_mode.filter(|m| !m.is_empty()) {
        host_config.insert("NetworkMode".into(), json!(nm));
    }
    if let Some(servers) = dns
        && !servers.is_empty()
    {
        host_config.insert("Dns".into(), json!(servers));
    }
    if let Some(rt) = runtime.filter(|r| !r.is_empty()) {
        host_config.insert("Runtime".into(), json!(rt));
    }
    if !devices.is_empty() {
        let devs: Vec<Value> = devices
            .iter()
            .map(|raw| {
                let mut parts = raw.splitn(3, ':');
                let host = parts.next().unwrap_or(raw);
                let cont = parts.next().unwrap_or(host);
                let perms = parts.next().unwrap_or("rwm");
                json!({
                    "PathOnHost": host,
                    "PathInContainer": cont,
                    "CgroupPermissions": perms,
                })
            })
            .collect();
        host_config.insert("Devices".into(), json!(devs));
    }
    if !device_requests.is_empty() {
        host_config.insert("DeviceRequests".into(), json!(device_requests));
    }
    if let Some(ref mem) = resources.mem_limit
        && let Some(bytes) = parse_mem_bytes(mem)
    {
        host_config.insert("Memory".into(), json!(bytes));
    }
    if let Some(ref res) = resources.mem_reservation
        && let Some(bytes) = parse_mem_bytes(res)
    {
        host_config.insert("MemoryReservation".into(), json!(bytes));
    }
    if let Some(oom) = resources.oom_score_adj {
        host_config.insert("OomScoreAdj".into(), json!(oom));
    }
    if let Some(shares) = resources.cpu_shares {
        host_config.insert("CpuShares".into(), json!(shares));
    }

    let mut exposed_ports = Map::new();
    let mut port_bindings = Map::new();
    if !ports.is_empty() && network_mode != Some("host") {
        for (cport, bindings) in ports {
            let key = if cport.contains('/') {
                cport.clone()
            } else {
                format!("{cport}/tcp")
            };
            exposed_ports.insert(key.clone(), json!({}));
            let entries: Vec<Value> = bindings
                .iter()
                .map(|binding| match binding {
                    PortSpec::Port(p) => json!({"HostIp": "", "HostPort": p.to_string()}),
                    PortSpec::HostPort(ip, p) => json!({"HostIp": ip, "HostPort": p.to_string()}),
                })
                .collect();
            port_bindings.insert(key, Value::Array(entries));
        }
        host_config.insert("PortBindings".into(), Value::Object(port_bindings));
    }

    let is_joined = network_mode.is_some_and(|m| m.starts_with("container:"));
    let mut body = Map::new();
    body.insert("Image".into(), json!(image));
    if !is_joined {
        body.insert("Hostname".into(), json!(hostname.unwrap_or(name)));
    }
    body.insert("Env".into(), json!(env_list));
    body.insert("Labels".into(), json!(labels));
    body.insert("StopTimeout".into(), json!(stop_timeout_secs));
    if !exposed_ports.is_empty() {
        body.insert("ExposedPorts".into(), Value::Object(exposed_ports));
    }
    if let Some(ep) = entrypoint {
        body.insert("Entrypoint".into(), json!(ep));
    }
    if let Some(cmd) = command
        && !cmd.is_empty()
    {
        body.insert("Cmd".into(), json!(cmd));
    }
    body.insert("HostConfig".into(), Value::Object(host_config));
    if let Some(net) = network {
        body.insert(
            "NetworkingConfig".into(),
            json!({"EndpointsConfig": { net: {} }}),
        );
    }
    Value::Object(body)
}

/// Error returned by [`deploy_raw_create_only`] when creating a container for a restore fails.
pub(crate) struct CreateOnlyError {
    pub status: StatusCode,
    pub message: String,
    pub proxy_refusal: Option<String>,
}

/// Create a container for `slug` without starting or replacing anything
/// (`inspect.unwrap(deploy_raw)(..., start=False)`). Caller holds `_restoring`,
/// `route_lock`, and `gated_lock`.
pub(crate) async fn deploy_raw_create_only(
    state: &Arc<WorkerState>,
    slug: &str,
    spec: DeploySpec,
    deadline: Instant,
) -> Result<String, CreateOnlyError> {
    deploy_raw_inner(state, slug, spec, false, deadline, false, None)
        .await
        .map(|out| out.container_id)
        .map_err(|err| match err {
            DeployError::Runtime { status, message } => CreateOnlyError {
                status,
                message,
                proxy_refusal: None,
            },
            DeployError::Network(message) => CreateOnlyError {
                status: StatusCode::CONFLICT,
                message,
                proxy_refusal: None,
            },
            DeployError::Docker(exc) => {
                let proxy_refusal = proxy_refusal(&exc);
                CreateOnlyError {
                    status: match proxy_refusal {
                        Some(_) => StatusCode::FORBIDDEN,
                        None => StatusCode::CONFLICT,
                    },
                    proxy_refusal,
                    message: exc.to_string(),
                }
            }
            DeployError::Wallet(err) => CreateOnlyError {
                status: err.status,
                message: err.message,
                proxy_refusal: None,
            },
            DeployError::TargetChanged { actual } => CreateOnlyError {
                status: StatusCode::CONFLICT,
                message: format!("container target changed ({actual})"),
                proxy_refusal: None,
            },
            DeployError::ImageUpdateFailed { message, .. } => CreateOnlyError {
                status: StatusCode::CONFLICT,
                message,
                proxy_refusal: None,
            },
            DeployError::CriticalMount(message) => CreateOnlyError {
                status: StatusCode::FORBIDDEN,
                message,
                proxy_refusal: None,
            },
            DeployError::Response(resp) => CreateOnlyError {
                status: resp.status(),
                message: format!("deploy refused with HTTP {}", resp.status().as_u16()),
                proxy_refusal: None,
            },
        })
}

pub(crate) type ProxiedFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), DeployError>> + Send>>;
pub(crate) type OnCreatedFn = Box<dyn FnOnce(&str) -> Result<(), DeployError> + Send>;
pub(crate) type StartCreatedFn = Box<dyn FnOnce(Value) -> ProxiedFuture + Send>;
/// Removes the replaced copy. `Ok(false)` means it is still there and stays marked as used.
pub(crate) type RetireReplacedFn = Box<
    dyn FnOnce(
            Value,
            Value,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<bool, DeployError>> + Send>,
        > + Send,
>;

/// Callbacks and overrides supplied by `proxy_tunnel::ops::deploy` when sending a proxied
/// copy through `deploy_raw`.
pub(crate) struct ProxiedDeployOpts {
    pub name: String,
    pub proxy_id: i64,
    pub pulled: bool,
    pub keep_targets: Option<BTreeSet<String>>,
    pub on_created: OnCreatedFn,
    pub start_created: StartCreatedFn,
    pub retire_replaced: RetireReplacedFn,
}

/// Entry point for `proxy_tunnel::ops::deploy` to deploy a proxied copy through `deploy_raw`.
/// Lock order: see [`WorkerState::gated_lock`].
pub(crate) async fn deploy_raw_proxied(
    state: &Arc<WorkerState>,
    slug: &str,
    spec: DeploySpec,
    deadline: Instant,
    opts: ProxiedDeployOpts,
) -> Result<DeployOutcome, DeployError> {
    deploy_raw_inner(state, slug, spec, false, deadline, true, Some(opts)).await
}

async fn deploy_raw(
    state: &Arc<WorkerState>,
    slug: &str,
    spec: DeploySpec,
    leave_route: bool,
    deadline: Instant,
) -> Result<DeployOutcome, DeployError> {
    deploy_raw_inner(state, slug, spec, leave_route, deadline, true, None).await
}

async fn deploy_raw_inner(
    state: &Arc<WorkerState>,
    slug: &str,
    spec: DeploySpec,
    leave_route: bool,
    deadline: Instant,
    start: bool,
    mut proxied_opts: Option<ProxiedDeployOpts>,
) -> Result<DeployOutcome, DeployError> {
    let _claim = if start {
        Some(claim_slug(state, slug, Work::Deploying, "deploy").map_err(DeployError::Response)?)
    } else {
        None
    };
    if start {
        refuse_mid_restore(state, slug, "deploy")
            .await
            .map_err(DeployError::Response)?;
    }
    let joined = spec
        .network_mode
        .as_deref()
        .is_some_and(|m| m.starts_with("container:"));
    let gated = guards::fence_gated(state, slug) && !joined;
    // Lock order: see `WorkerState::gated_lock`.
    // On create-only restore (`!start`), `restore_locked` holds `gated_lock` for the entire gated restore.
    let _gated_lock = if start && gated {
        Some(state.gated_lock.lock().await)
    } else {
        None
    };

    let name = proxied_opts
        .as_ref()
        .map(|o| o.name.clone())
        .unwrap_or_else(|| container_name(slug, spec.instance));
    if name.starts_with(guards::TUNNEL_PREFIX) {
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: t(
                "err.orchestrator.proxy_tunnel_s_name_cannot",
                json!({"name": name, "slug": slug}),
            ),
        });
    }

    // Validate command splitting before touching Docker so direct callers of deploy_raw
    // never stop a running earner or start without a command on an unclosed quote.
    let parsed_command: Option<Vec<String>> =
        match spec.command.as_deref().filter(|c| !c.is_empty()) {
            Some(cmd) => match secret_env::shlex_split(cmd) {
                Some(tokens) => Some(tokens),
                None => {
                    return Err(DeployError::Runtime {
                        status: StatusCode::BAD_REQUEST,
                        message: t(
                            "worker.docker_refused_container",
                            json!({"reason": "Command has an unclosed quote or trailing escape."}),
                        ),
                    });
                }
            },
            None => None,
        };

    let initial_target = deploy_target(state, &name).await?;
    require_deploy_target(spec.expected_container.as_deref(), initial_target.as_ref())?;

    if !joined {
        let nm_str = spec.network_mode.as_deref().unwrap_or("");
        route_check(state, slug, nm_str, leave_route)
            .await
            .map_err(DeployError::Response)?;
    }

    let network = if joined {
        None
    } else {
        resolve_container_network(state, spec.network_mode.as_deref()).await?
    };
    let gated_mode = if gated {
        let mode = crate::lan_fence::resolve_mode(state)
            .await
            .map_err(DeployError::Network)?;
        if let Some(problem) =
            crate::lan_fence::mode_problem(mode, &guards::service_name(state, slug))
        {
            return Err(DeployError::Network(t(
                "err.orchestrator.not_deployed_running_container_not",
                json!({
                    "slug": slug,
                    "problem": problem,
                }),
            )));
        }
        Some(mode)
    } else {
        None
    };
    let runtime = resolve_container_runtime(
        state,
        slug,
        spec.network_mode.as_deref(),
        spec.runtime.as_deref(),
        spec.runtime_choice.as_deref(),
    )
    .await?;
    let dns = if joined {
        None
    } else {
        resolve_container_dns(state, network.as_deref())?
    };

    let gpu_grant = if joined {
        None
    } else {
        gpu_grant_for_deploy(state, slug, &spec.image, spec.instance)?
    };
    let host_gpus = gpu::host_gpus_with_osrelease(
        &state.gpu_sysfs_root,
        &state.docker_host,
        &state.gpu_osrelease_path,
    );
    let gpu_kwargs =
        gpu::docker_kwargs(gpu_grant.as_ref(), &host_gpus).map_err(|exc| DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: t(
                "err.orchestrator.nothing_deployed_running_container_not",
                json!({"exc": exc}),
            ),
        })?;
    let mut devices = spec.devices.clone();
    devices.extend(gpu_kwargs.devices);

    let mut env = spec.env.clone();
    if joined {
        env.retain(|k, _| !k.to_ascii_uppercase().starts_with("NVIDIA_"));
    }
    if let Some((k, v)) = gpu::env_for(gpu_grant.as_ref()) {
        env.insert(k.to_owned(), v.to_owned());
    }

    let mut volumes: Vec<(String, String, String)> = spec
        .volumes
        .iter()
        .map(|(src, m)| {
            let bind = m.get("bind").cloned().unwrap_or_default();
            let mode = m.get("mode").cloned().unwrap_or_else(|| "rw".to_owned());
            (src.clone(), bind, mode)
        })
        .collect();

    refuse_critical_mounts(state, slug, &volumes).await?;

    // Pull image under deadline unless caller already pulled it (`pulled=True`).
    let already_pulled = proxied_opts.as_ref().is_some_and(|o| o.pulled);
    let pull_err = if already_pulled {
        None
    } else {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            past_deadline(deadline, &spec.image, state)?;
            None
        } else {
            match state.pull_image_shared(&spec.image, remaining).await {
                Ok(()) => None,
                Err(DockerError::Timeout) => {
                    past_deadline(deadline, &spec.image, state)?;
                    Some("pull timed out".to_owned())
                }
                Err(err) => Some(err.to_string()),
            }
        }
    };
    if state.is_shutting_down() {
        return Err(DeployError::Runtime {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: t(
                "err.orchestrator.not_deployed_running_container_not",
                json!({"slug": slug, "problem": "worker is shutting down."}),
            ),
        });
    }
    let inspect_img = state.docker.inspect_image(&spec.image).await;
    state.record_docker_result(&inspect_img);
    let pulled_image = match inspect_img {
        Ok(img) => img,
        Err(err) => {
            let reason = pull_err.unwrap_or_else(|| err.to_string());
            return Err(DeployError::Runtime {
                status: StatusCode::CONFLICT,
                message: t(
                    "err.orchestrator.not_available_worker_running_container",
                    json!({"image": spec.image, "pull_error": reason}),
                ),
            });
        }
    };
    let pulled_id = pulled_image.get("Id").and_then(Value::as_str).unwrap_or("");
    if !spec.expect_image.is_empty() && pulled_id != spec.expect_image {
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: format!(
                "The tag {} moved to another build after the check. Nothing changed; the next check tries it.",
                spec.image
            ),
        });
    }
    let image_config = pulled_image.get("Config").cloned().unwrap_or(Value::Null);
    let catalog_ep = catalog_entrypoint(state, slug);
    refuse_init_image(
        &spec.image,
        &image_config,
        catalog_ep.as_deref(),
        spec.command.as_deref(),
    )?;
    past_deadline(deadline, &spec.image, state)?;

    let (identity_before, held_before) = crate::lan_fence::identity_snapshot(state, &name);
    let stopped_before = crate::lan_fence::user_stopped(&state.data_dir).contains(&name);

    // Inspect target again right before stopping/replacing (create-only restore never replaces).
    let old = if start {
        let found = deploy_target(state, &name).await?;
        require_deploy_target(spec.expected_container.as_deref(), found.as_ref())?;
        found
    } else {
        None
    };
    if spec.settle_seconds > 0.0
        && let Some(ref c) = old
        && guards::status_of(c) != "running"
    {
        return Err(DeployError::Runtime {
            status: StatusCode::CONFLICT,
            message: format!(
                "{name} was stopped after the check, and an update would start it. Nothing changed."
            ),
        });
    }
    if start
        && spec.only_if_running
        && old
            .as_ref()
            .is_none_or(|c| guards::status_of(c) != "running")
    {
        return Err(DeployError::Response(detail(
            StatusCode::CONFLICT,
            json!({
                "error": "container_stopped",
                "message": format!(
                    "{name} was stopped after the check, and an update would start it. Nothing changed."
                ),
            }),
        )));
    }

    let mut replaced: Option<Value> = None;
    let mut recovered_aside: Option<Value> = None;
    let mut replaced_running = false;
    let mut kept_mounts: Vec<Value> = Vec::new();
    let mut replaced_identity_digest: Option<String> = None;
    let mut already_signals: Option<BTreeSet<String>> = Some(BTreeSet::new());
    let mut wallet_result: Option<Value> = None;

    if let Some(old_c) = old {
        let old_slug = guards::label(&old_c, LABEL_SERVICE);
        if (old_slug.is_some() && old_slug != Some(slug))
            || (old_slug == Some(slug) && guards::instance_of(&old_c) != spec.instance)
        {
            return Err(DeployError::Runtime {
                status: StatusCode::CONFLICT,
                message: t(
                    "err.orchestrator.already_belongs_copy_not_copy",
                    json!({
                        "name": name,
                        "old_slug": old_slug.unwrap_or(""),
                        "old": guards::instance_of(&old_c),
                        "instance": spec.instance,
                        "slug": slug,
                    }),
                ),
            });
        }
        if let Some(problem) = aside_taken(state, &old_c, &name, slug).await? {
            return Err(DeployError::Runtime {
                status: StatusCode::CONFLICT,
                message: problem,
            });
        }
        replaced_identity_digest =
            identity::container_identity_digest(state, guards::id_of(&old_c), slug).await;

        let keep_targets: BTreeSet<String> = proxied_opts
            .as_ref()
            .and_then(|o| o.keep_targets.clone())
            .unwrap_or_else(|| {
                guards::catalog_volumes(state, slug)
                    .into_iter()
                    .map(|(_, tgt)| norm_mount(&tgt))
                    .collect()
            });
        let (merged_vols, kept) =
            keep_live_mounts(&old_c, &volumes, &spec.moved_mounts, Some(&keep_targets));
        volumes = merged_vols;
        if !kept.is_empty() {
            refuse_critical_mounts(state, slug, &volumes).await?;
            kept_mounts = kept;
        }
        refuse_outside_proxy_roots(state, &name, &volumes)?;

        ensure_volumes(state, &volumes).await?;
        if start && !joined {
            wallet_result = wallet_seed::prepare(
                &state.docker,
                guards::service_data(state, slug),
                &name,
                &spec.image,
                &image_config,
                &mut env,
                &volumes,
                spec.wallet_seed.as_ref(),
            )
            .await
            .map_err(DeployError::Wallet)?;
        }

        replaced_running = guards::status_of(&old_c) == "running";
        if gated {
            crate::lan_fence::clear_mismatch_held(state, &name);
        }
        if gated && crate::lan_fence::pending_identity(state, &name).is_none() {
            let running = guards::status_of(&old_c) == "running";
            let identity = if running {
                crate::lan_fence::read_node_identity(state, &old_c, slug).await
            } else {
                None
            };
            if running && identity.is_none() && crate::lan_fence::reads_identity(state, slug) {
                crate::lan_fence::restore_mismatch_held_if_absent(state, &name, held_before);
                return Err(DeployError::Runtime {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    message: t(
                        "err.orchestrator.not_replaced_identity_could_not",
                        json!({"name": name}),
                    ),
                });
            }
            crate::lan_fence::remember_identity(state, &name, identity.as_deref());
        }
        if spec.settle_seconds > 0.0 && replaced_running {
            already_signals = signals_already(state, guards::id_of(&old_c), slug).await;
        }

        if state.is_shutting_down() {
            crate::lan_fence::restore_identity(
                state,
                &name,
                identity_before.as_deref(),
                held_before,
            );
            return Err(DeployError::Runtime {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: t(
                    "err.orchestrator.not_deployed_running_container_not",
                    json!({"slug": slug, "problem": "worker is shutting down."}),
                ),
            });
        }
        let old_id = guards::id_of(&old_c).to_owned();
        let stop_res = state
            .docker
            .stop_container(&old_id, Some(stop_timeout(state, slug)))
            .await;
        state.record_docker_result(&stop_res);
        match stop_res {
            Ok(()) => {}
            Err(DockerError::NotFound(_)) => {
                return Err(DeployError::TargetChanged {
                    actual: "none".to_owned(),
                });
            }
            Err(exc) => {
                if still_running(state, &old_id).await {
                    crate::lan_fence::restore_identity(
                        state,
                        &name,
                        identity_before.as_deref(),
                        held_before,
                    );
                    return Err(DeployError::Runtime {
                        status: StatusCode::CONFLICT,
                        message: t(
                            "err.orchestrator.could_not_stopped_not_replaced",
                            json!({"name": name, "exc": exc.to_string()}),
                        ),
                    });
                }
            }
        }

        if let Err(exc) = move_aside(state, &old_c, &name, slug).await {
            if matches!(exc, DockerError::NotFound(_)) {
                return Err(DeployError::TargetChanged {
                    actual: "none".to_owned(),
                });
            }
            // A timed-out rename may have succeeded: give it its name back.
            if let Ok(reloaded) = state.docker.inspect_container(&old_id).await
                && name_of(&reloaded) != name
            {
                let _ = state.docker.rename_container(&old_id, &name).await;
            }
            crate::lan_fence::restore_identity(
                state,
                &name,
                identity_before.as_deref(),
                held_before,
            );
            let (again_msg, mut ok_restored) = start_again(
                state,
                &old_c,
                replaced_running,
                gated,
                joined,
                &name,
                slug,
                spec.settle_seconds > 0.0,
            )
            .await;
            let mut restored_text =
                format!("The previous container was not replaced and {again_msg}");
            let current_name = state
                .docker
                .inspect_container(&old_id)
                .await
                .map(|c| name_of(&c))
                .unwrap_or_default();
            if current_name != name {
                ok_restored = false;
                restored_text.push_str(&format!(" It could not be given back its name {name}."));
            }
            let base = format_deploy_failure(state, DeployError::Docker(exc), &restored_text, slug);
            if spec.settle_seconds > 0.0 && !ok_restored {
                let msg = match base {
                    DeployError::Runtime { message, .. } => message,
                    _ => restored_text,
                };
                return Err(DeployError::ImageUpdateFailed {
                    message: msg,
                    verified: false,
                    restored: false,
                });
            }
            return Err(base);
        }
        replaced = Some(old_c);
    } else {
        // Recover kept data mounts from a same-service set-aside container if the
        // worker crashed between renaming the old container aside and creating its replacement.
        if start {
            let aside_name = format!("{name}{REPLACED_SUFFIX}");
            let aside_res = state.docker.inspect_container(&aside_name).await;
            state.record_docker_result(&aside_res);
            match aside_res {
                Ok(aside_c) => {
                    let proxy_matches = match proxied_opts.as_ref() {
                        Some(o) => {
                            guards::label(&aside_c, LABEL_PROXY)
                                == Some(o.proxy_id.to_string().as_str())
                        }
                        None => guards::label(&aside_c, LABEL_PROXY).is_none(),
                    };
                    let own_aside = guards::is_managed(&aside_c)
                        && guards::label(&aside_c, LABEL_SERVICE) == Some(slug)
                        && guards::instance_of(&aside_c) == spec.instance
                        && proxy_matches
                        && guards::label(&aside_c, LABEL_ROLE) != Some(guards::ROLE_TUNNEL);
                    if own_aside {
                        let aside_status = guards::status_of(&aside_c);
                        let aside_restarting = aside_c
                            .pointer("/State/Restarting")
                            .and_then(Value::as_bool)
                            == Some(true);
                        let aside_paused =
                            aside_c.pointer("/State/Paused").and_then(Value::as_bool) == Some(true);
                        if aside_status.is_empty()
                            || matches!(aside_status, "running" | "paused" | "restarting")
                            || aside_restarting
                            || aside_paused
                        {
                            let shown = if aside_status.is_empty() {
                                "unknown"
                            } else {
                                aside_status
                            };
                            return Err(DeployError::Runtime {
                                status: StatusCode::CONFLICT,
                                message: t(
                                    "err.orchestrator.not_deployed_running_container_not",
                                    json!({
                                        "slug": slug,
                                        "problem": format!(
                                            "{aside_name} is still active ({shown}) and may still be using this service's data volume. Stop or remove {aside_name}, then deploy again."
                                        ),
                                    }),
                                ),
                            });
                        }
                        let already_recovered = aside_already_recovered(
                            &state.data_dir,
                            guards::id_of(&aside_c),
                        )
                        .map_err(|err| DeployError::Runtime {
                            status: StatusCode::CONFLICT,
                            message: t(
                                "err.orchestrator.not_deployed_running_container_not",
                                json!({
                                    "slug": slug,
                                    "problem": format!(
                                        "{aside_name} could not be checked against {RECOVERED_ASIDES_FILE} ({err}), so its mounts were not recovered. Fix {RECOVERED_ASIDES_FILE} or remove {aside_name}, then deploy again."
                                    ),
                                }),
                            ),
                        })?;
                        if !already_recovered {
                            let keep_targets: BTreeSet<String> =
                                guards::catalog_volumes(state, slug)
                                    .into_iter()
                                    .map(|(_, tgt)| norm_mount(&tgt))
                                    .collect();
                            let (merged_vols, kept) = keep_live_mounts(
                                &aside_c,
                                &volumes,
                                &spec.moved_mounts,
                                Some(&keep_targets),
                            );
                            volumes = merged_vols;
                            if !kept.is_empty() {
                                refuse_critical_mounts(state, slug, &volumes).await?;
                                kept_mounts = kept;
                            }
                            refuse_outside_proxy_roots(state, &name, &volumes)?;
                            recovered_aside = Some(aside_c);
                        }
                    }
                }
                Err(DockerError::NotFound(_)) => {}
                Err(err) => return Err(DeployError::Docker(err)),
            }
        }
        ensure_volumes(state, &volumes).await?;
        if start && !joined {
            wallet_result = wallet_seed::prepare(
                &state.docker,
                guards::service_data(state, slug),
                &name,
                &spec.image,
                &image_config,
                &mut env,
                &volumes,
                spec.wallet_seed.as_ref(),
            )
            .await
            .map_err(DeployError::Wallet)?;
        }
    }

    // Build labels (caller can never override managed/service or inject proxy/role).
    let mut all_labels = spec.labels.clone();
    all_labels.insert(LABEL_SERVICE.into(), slug.to_owned());
    all_labels.insert(MANAGED_LABEL.into(), "true".to_owned());
    all_labels.insert(LABEL_VERSION.into(), "1".to_owned());
    all_labels.insert(LABEL_CATEGORY.into(), spec.category.clone());
    all_labels.insert(LABEL_DEPLOYED_BY.into(), "worker".to_owned());
    all_labels.remove(LABEL_PROXY);
    if let Some(ref o) = proxied_opts {
        all_labels.insert(LABEL_PROXY.into(), o.proxy_id.to_string());
    }
    all_labels.remove(LABEL_ROLE);
    all_labels.remove(cashpilot_browser_runtime::LABEL_BROWSER);
    if spec.instance > 1 {
        all_labels.insert(LABEL_INSTANCE.into(), spec.instance.to_string());
    }

    let earner_mode = secret_env::resolve_for_state(state).await;
    let secrets_plan = secret_env::plan(
        earner_mode,
        &state.shim_binary,
        slug,
        guards::service_data(state, slug),
        &env,
        spec.command.as_deref(),
        catalog_ep.as_deref(),
        &image_config,
        None,
    );
    if let Some(ref sp) = secrets_plan {
        env = sp.env.clone();
        for (k, v) in sp.labels() {
            all_labels.insert(k, v);
        }
    }

    let eff_entrypoint: Option<Vec<String>> = match &secrets_plan {
        Some(sp) => Some(sp.entrypoint.clone()),
        None => catalog_ep.clone(),
    };
    // spec.command was already validated by shlex_split before touching Docker.
    let eff_command: Option<Vec<String>> = match &secrets_plan {
        Some(sp) => Some(sp.command.clone()),
        None => parsed_command,
    };
    let use_init = catalog_init(state, slug)
        && !brings_own_init(
            &image_config,
            catalog_ep.as_deref(),
            spec.command.as_deref(),
        );
    let mut create_payload = build_create_payload(
        &spec.image,
        &name,
        &env,
        &spec.ports,
        &volumes,
        spec.network_mode.as_deref(),
        network.as_deref(),
        dns.as_deref(),
        &spec.cap_add,
        &devices,
        &gpu_kwargs.device_requests,
        eff_entrypoint.as_deref(),
        eff_command.as_deref(),
        spec.hostname.as_deref(),
        &all_labels,
        &spec.resources,
        runtime.as_deref(),
        use_init,
        stop_timeout(state, slug),
        state.pids_limit,
        secrets_plan.as_ref().map(secret_env::Plan::mount_json),
    );
    if (gated || joined)
        && let Some(hc) = create_payload
            .get_mut("HostConfig")
            .and_then(Value::as_object_mut)
    {
        hc.insert("RestartPolicy".into(), json!({"Name": "no"}));
    }

    let began = Instant::now();
    let began_wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64 - 1)
        .unwrap_or(0);

    let (on_created_cb, start_created_cb, retire_replaced_cb) = match proxied_opts.take() {
        Some(o) => (
            Some(o.on_created),
            Some(o.start_created),
            Some(o.retire_replaced),
        ),
        None => (None, None, None),
    };

    let mut created_id: Option<String> = None;
    let create_and_start: Result<Value, DeployError> = async {
        past_deadline(deadline, &spec.image, state)?;
        if let Some(ref sp) = secrets_plan {
            secret_env::create_volume(&state.docker, sp, &name)
                .await
                .map_err(DeployError::Docker)?;
        }
        let inspected = match state.docker.create_container(&name, &create_payload).await {
            Ok(cid) => {
                created_id = Some(cid.clone());
                if let Some(cb) = on_created_cb {
                    cb(&cid)?;
                }
                let ins = state
                    .docker
                    .inspect_container(&cid)
                    .await
                    .map_err(DeployError::Docker)?;
                if !spec.expect_image.is_empty()
                    && ins.get("Image").and_then(Value::as_str).unwrap_or("") != spec.expect_image
                {
                    return Err(DeployError::Runtime {
                        status: StatusCode::CONFLICT,
                        message: format!(
                            "The tag {} moved to another build after the check. The previous container was put back; the next check tries the new build.",
                            spec.image
                        ),
                    });
                }
                if let Some(ref sp) = secrets_plan {
                    secret_env::provision(&state.docker, &cid, sp)
                        .await
                        .map_err(|msg| DeployError::Runtime {
                            status: StatusCode::INTERNAL_SERVER_ERROR,
                            message: msg,
                        })?;
                }
                if start {
                    if gated {
                        if let Err(err) = guards::mark_stopped(&state.data_dir, &name, false) {
                            let _ = writeln!(
                                std::io::stderr(),
                                "WARNING: Could not clear stopped mark for {name}: {err}"
                            );
                        }
                        crate::lan_fence::require_fence(state, slug)
                            .await
                            .map_err(DeployError::Network)?;
                    }
                    let started = if let Some(start_cb) = start_created_cb {
                        start_cb(ins.clone()).await?;
                        state
                            .docker
                            .inspect_container(&cid)
                            .await
                            .unwrap_or(ins)
                    } else {
                        match state.docker.start_container(&cid).await {
                            Ok(()) => ins,
                            Err(err) if outcome_unknown(&err) => {
                                await_start(state, &name, Some(&cid), began, &err).await?
                            }
                            Err(err) => return Err(DeployError::Docker(err)),
                        }
                    };
                    if gated
                        && let Some(problem) =
                            crate::lan_fence::started_unattached(state, &cid, gated_mode).await
                    {
                        return Err(DeployError::Runtime {
                            status: StatusCode::INTERNAL_SERVER_ERROR,
                            message: t(
                                "err.orchestrator.did_not_come_up_network",
                                json!({"name": name, "problem": problem}),
                            ),
                        });
                    }
                    started
                } else {
                    ins
                }
            }
            Err(err)
                if start
                    && outcome_unknown(&err)
                    && !gated
                    && spec.expect_image.is_empty()
                    && spec.settle_seconds <= 0.0
                    && secrets_plan.is_none() =>
            {
                let ins = await_start(state, &name, None, began, &err).await?;
                let cid = guards::id_of(&ins).to_owned();
                if !cid.is_empty() {
                    created_id = Some(cid);
                }
                ins
            }
            Err(err) => return Err(DeployError::Docker(err)),
        };
        if spec.settle_seconds > 0.0 && replaced.is_some() {
            let cid = guards::id_of(&inspected);
            settle(
                state,
                cid,
                slug,
                spec.settle_seconds,
                began_wall,
                &name,
                already_signals.as_ref(),
            )
            .await?;
        }
        Ok(inspected)
    }
    .await;

    let started_container = match create_and_start {
        Ok(c) => c,
        Err(DeployError::Network(msg)) if !(spec.settle_seconds > 0.0 && replaced.is_some()) => {
            if gated && start {
                crate::lan_fence::mark_failed(state, &name, false);
            }
            if let Some(ref old_c) = replaced
                && let Err(err) = remove_container_for_slug(state, old_c, slug).await
            {
                let _ = writeln!(
                    std::io::stderr(),
                    "WARNING: Could not remove replaced {name}: {err}"
                );
            }
            return Err(DeployError::Network(msg));
        }
        Err(mut err) => {
            let create_conflict = created_id.is_none()
                && matches!(
                    err,
                    DeployError::Docker(DockerError::Api { status: 409, .. })
                );
            let conflict = spec.expected_container.is_some() && create_conflict;
            let (restored_text, ok_restored) = roll_back(
                state,
                &name,
                slug,
                replaced.as_ref(),
                replaced_running,
                identity_before.as_deref(),
                held_before,
                stopped_before,
                created_id.as_deref(),
                create_conflict || !start,
                gated,
                joined,
                spec.settle_seconds > 0.0,
            )
            .await;
            if let DeployError::ImageUpdateFailed {
                ref mut restored, ..
            } = err
                && !ok_restored
            {
                *restored = false;
            }
            if let Some(ref sp) = secrets_plan {
                secret_env::remove_volume(&state.docker, Some(&sp.volume)).await;
            }
            if !matches!(err, DeployError::ImageUpdateFailed { .. })
                && spec.settle_seconds > 0.0
                && replaced.is_some()
                && !ok_restored
            {
                let formatted = format_deploy_failure(state, err, &restored_text, slug);
                let msg = match formatted {
                    DeployError::Runtime { message, .. } => message,
                    _ => restored_text,
                };
                return Err(DeployError::ImageUpdateFailed {
                    message: msg,
                    verified: false,
                    restored: false,
                });
            }
            if conflict
                && let Ok(Some(cur)) = deploy_target(state, &name).await
                && Some(guards::id_of(&cur)) != spec.expected_container.as_deref()
            {
                return Err(DeployError::TargetChanged {
                    actual: guards::id_of(&cur).to_owned(),
                });
            }
            // A restore shows the socket proxy's reason itself.
            if !start && matches!(&err, DeployError::Docker(exc) if proxy_refusal(exc).is_some()) {
                return Err(err);
            }
            return Err(format_deploy_failure(state, err, &restored_text, slug));
        }
    };

    if gated && start {
        crate::lan_fence::mark_failed(state, &name, false);
    }
    let old_image = replaced
        .as_ref()
        .and_then(|r| r.get("Image"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if let Some(aside_c) = replaced.as_ref().or(recovered_aside.as_ref()) {
        let aside_id = guards::id_of(aside_c);
        // Mark before removal on both normal-replace and recovery paths so a kill
        // or failed removal never lets a later fresh deploy reuse this container's mounts.
        let mark_res = mark_aside_recovered(&state.data_dir, aside_id);
        if let Some(retire_cb) = retire_replaced_cb {
            if retire_cb(aside_c.clone(), started_container.clone()).await? {
                let _ = unmark_aside_recovered(&state.data_dir, aside_id);
            } else if let Err(mark_err) = mark_res {
                let _ = writeln!(
                    std::io::stderr(),
                    "ERROR: Could not remove {name}{REPLACED_SUFFIX} or persist {RECOVERED_ASIDES_FILE} ({mark_err}); holding {aside_id} blocked in memory"
                );
            }
        } else {
            match remove_container_for_slug(state, aside_c, slug).await {
                Ok(()) => {
                    let _ = unmark_aside_recovered(&state.data_dir, aside_id);
                }
                Err(exc) => {
                    if let Err(mark_err) = mark_res {
                        let _ = writeln!(
                            std::io::stderr(),
                            "ERROR: Could not remove {name}{REPLACED_SUFFIX} ({exc}) or persist {RECOVERED_ASIDES_FILE} ({mark_err}); holding {aside_id} blocked in memory"
                        );
                    } else {
                        let _ = writeln!(
                            std::io::stderr(),
                            "WARNING: Could not remove {name}{REPLACED_SUFFIX} after its replacement started: {exc}"
                        );
                    }
                }
            }
        }
    }

    let image_update = if spec.settle_seconds > 0.0 && replaced.is_some() {
        let new_image = started_container
            .get("Image")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let old_kept = if !old_image.is_empty() && !new_image.is_empty() && old_image != new_image {
            remove_old_image(state, &old_image).await
        } else {
            String::new()
        };
        Some(json!({
            "old_image": old_image,
            "new_image": new_image,
            "old_kept": old_kept,
        }))
    } else {
        None
    };

    Ok(DeployOutcome {
        container_id: guards::id_of(&started_container).to_owned(),
        kept_mounts,
        replaced_identity_digest,
        wallet: wallet_result,
        image_update,
    })
}

#[cfg(test)]
mod create_only_tests {
    use super::*;
    use axum::{
        Router,
        extract::Path as AxumPath,
        http::StatusCode,
        routing::{get, post},
    };
    use cashpilot_config::secrets::Secret;
    use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
    use std::sync::Mutex;

    #[tokio::test]
    async fn create_only_deploy_does_not_recover_stopped_replaced_aside() {
        let inspected_aside = Arc::new(Mutex::new(false));
        let flag = inspected_aside.clone();
        let app = Router::new()
            .route(
                "/images/create",
                post(|| async { (StatusCode::OK, "{}\n") }),
            )
            .route(
                "/images/{*rest}",
                get(|| async {
                    (
                        StatusCode::OK,
                        axum::Json(
                            json!({"Id": "sha256:img1", "Config": {"Entrypoint": ["/bin/app"]}}),
                        ),
                    )
                }),
            )
            .route(
                "/containers/json",
                get(|| async { (StatusCode::OK, axum::Json(json!([]))) }),
            )
            .route(
                "/containers/{id}/json",
                get(move |AxumPath(id): AxumPath<String>| {
                    let flag = flag.clone();
                    async move {
                        if id == "cashpilot-proxybase-xyz-replaced" {
                            *flag.lock().unwrap() = true;
                            return (
                                StatusCode::OK,
                                axum::Json(json!({
                                    "Id": "aside-1",
                                    "Name": "/cashpilot-proxybase-xyz-replaced",
                                    "State": {"Status": "exited", "Running": false},
                                    "Config": {
                                        "Labels": {
                                            "cashpilot.managed": "true",
                                            "cashpilot.service": "proxybase-xyz"
                                        }
                                    },
                                    "Mounts": [{
                                        "Type": "volume",
                                        "Name": "aside-extra-vol",
                                        "Destination": "/extra",
                                        "RW": true
                                    }]
                                })),
                            );
                        }
                        if id == "cid-new" {
                            return (
                                StatusCode::OK,
                                axum::Json(json!({
                                    "Id": "cid-new",
                                    "Name": "/cashpilot-proxybase-xyz",
                                    "Image": "sha256:img1",
                                    "State": {"Status": "created", "Running": false},
                                    "Config": {"Labels": {}},
                                    "Mounts": []
                                })),
                            );
                        }
                        (
                            StatusCode::NOT_FOUND,
                            axum::Json(json!({"message": "not found"})),
                        )
                    }
                }),
            )
            .route(
                "/volumes/{name}",
                get(|AxumPath(name): AxumPath<String>| async move {
                    (
                        StatusCode::OK,
                        axum::Json(json!({"Name": name, "Labels": {}})),
                    )
                }),
            )
            .route(
                "/containers/create",
                post(|| async { (StatusCode::CREATED, axum::Json(json!({"Id": "cid-new"}))) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = format!("tcp://{addr}");
        let dir = tempfile::tempdir().unwrap();
        let auth = crate::WorkerAuthConfig {
            worker_key: Some(Secret::new("k")),
            fleet_key: None,
            key_pending: false,
            worker_name: "w".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        };
        let docker = DockerClient::new(DockerEndpoint::parse(&host).unwrap());
        let mut state = WorkerState::new(auth, docker);
        state.docker_host = host;
        state.data_dir = dir.path().to_path_buf();
        state.isolation_env = "off".into();
        let state = Arc::new(state);
        let dc = guards::docker_conf(&state, "proxybase-xyz").unwrap();
        let val = json!({
            "image": dc["image"],
            "command": dc["command"],
            "volumes": {
                "proxybase-data": {"bind": "/home/proxybase/.proxybase", "mode": "rw"}
            }
        });
        let spec = extract_deploy_spec(val.as_object().unwrap(), false).unwrap();
        let cid = deploy_raw_create_only(
            &state,
            "proxybase-xyz",
            spec,
            Instant::now() + Duration::from_secs(30),
        )
        .await
        .unwrap_or_else(|e| panic!("create_only failed: {}", e.message));
        assert_eq!(cid, "cid-new");
        assert!(
            !*inspected_aside.lock().unwrap(),
            "create-only deploy must never inspect or recover a set-aside container"
        );
    }
}

/// The start script that the catalog gives onocoy, run with a stand-in for the image's program.
#[cfg(all(test, unix))]
mod onocoy_start_tests {
    use super::*;
    use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};

    const PASSWORD: &str = "ONOCOY_PASSWORD";

    /// Everything the container would write to its log, on both streams.
    fn log_of(program: &str, value: &str) -> String {
        let auth = crate::WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "box".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        };
        let docker = DockerClient::new(DockerEndpoint::parse("tcp://127.0.0.1:1").unwrap());
        let start = catalog_entrypoint(&WorkerState::new(auth, docker), "onocoy").unwrap();
        assert_eq!(&start[..2], ["/bin/sh", "-c"]);
        let mut script = start[2].clone();
        for (path, stand_in) in [
            ("/app/docker-init.sh", "/bin/sh ./program.sh"),
            ("/tmp/onocoy-log", "./log"),
        ] {
            assert!(script.contains(path), "{path}");
            script = script.replace(path, stand_in);
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("program.sh"), program).unwrap();
        // `output` reads both streams to their end, so it waits for the filter too.
        let output = std::process::Command::new(&start[0])
            .args(["-c", &script])
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("SERIAL_DEVICE", "/dev/ttyUSB0")
            .env(PASSWORD, value)
            .output()
            .unwrap();
        String::from_utf8([output.stdout, output.stderr].concat()).unwrap()
    }

    #[test]
    fn the_log_of_onocoy_shows_no_station_password() {
        // What the program of the image prints.
        let program = r#"echo "ONOCOY_PASSWORD: $ONOCOY_PASSWORD"
echo "ntrips://:${ONOCOY_PASSWORD}@servers.onocoy.com:2101/user#rtcm3 -c $ONOCOY_PASSWORD" >&2
echo done
"#;
        for (n, value) in ["opaque42", "a", r"x|y.z*w&v\u[t]s$", "redacted"]
            .into_iter()
            .enumerate()
        {
            let log = log_of(program, value);
            assert!(log.contains("done"), "case {n}");
            assert_eq!(log.matches("[redacted]").count(), 3, "case {n}");
            let rest = log.replace("[redacted]", "");
            assert!(!rest.contains(value), "case {n}");
        }
    }

    #[test]
    fn onocoy_does_not_start_with_a_password_on_two_lines() {
        let program = "echo \"$ONOCOY_PASSWORD\"\necho started\n";
        for (n, value) in ["first\nsecond", "first\rsecond", "one\n"]
            .into_iter()
            .enumerate()
        {
            let log = log_of(program, value);
            assert!(log == "ONOCOY_PASSWORD must be on one line.\n", "case {n}");
        }
    }
}

#[cfg(test)]
mod critical_volume_tests {
    use super::*;
    use axum::{Router, routing::get};
    use cashpilot_config::secrets::Secret;
    use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};

    /// A worker whose Docker lists `containers`. `worker_key` is its own key, if it has one.
    async fn worker(containers: Value, worker_key: Option<&str>) -> WorkerState {
        let app = Router::new().route(
            "/containers/json",
            get(move || {
                let containers = containers.clone();
                async move { axum::Json(containers) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("tcp://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let auth = crate::WorkerAuthConfig {
            worker_key: worker_key.map(Secret::new),
            fleet_key: Some(Secret::new("fleet")),
            key_pending: false,
            worker_name: "w".into(),
            worker_url: "http://127.0.0.1:8081".into(),
        };
        WorkerState::new(
            auth,
            DockerClient::new(DockerEndpoint::parse(&host).unwrap()),
        )
    }

    fn node(slug: &str, mount: Value) -> Value {
        json!({
            "Id": format!("id-{slug}"),
            "Names": [format!("/cashpilot-{slug}")],
            "Labels": {"cashpilot.managed": "true", "cashpilot.service": slug},
            "Mounts": [mount],
        })
    }

    fn folder(source: &str, target: &str) -> Value {
        json!({"Type": "bind", "Source": source, "Destination": target})
    }

    /// The text of the refusal, or `None` when `slug` may mount `source`.
    async fn refused(state: &WorkerState, slug: &str, source: &str) -> Option<String> {
        let volumes = [(source.to_owned(), "/id".to_owned(), "rw".to_owned())];
        match refuse_critical_mounts(state, slug, &volumes).await {
            Ok(()) => None,
            Err(DeployError::CriticalMount(text)) => Some(text),
            Err(other) => panic!("{source}: {other:?}"),
        }
    }

    #[tokio::test]
    async fn no_spelling_of_a_critical_folder_gets_past_the_rule() {
        let identity = "/mnt/user/storj/identity";
        let state = worker(
            json!([node("storj", folder(identity, "/app/identity"))]),
            None,
        )
        .await;
        for source in [
            identity,
            "/mnt/user/storj/identity/",
            "//mnt/user/storj/identity",
            "///mnt/user/storj/identity",
            "//mnt/user/storj/identity/",
            "/mnt//user/storj/identity",
            "/mnt/user/./storj/identity",
            "/mnt/user/other/../storj/identity",
            "/MNT/User/Storj/Identity",
            "/mnt/user/storj/identity/sub",
            "//mnt/user/storj/identity/sub",
            "/mnt/user/storj",
            "//mnt/user",
            "//mnt",
            "/",
            "//",
        ] {
            let text = refused(&state, "honeygain", source).await;
            assert!(
                text.as_deref().is_some_and(|t| t.contains("(storj)")),
                "{source}: {text:?}"
            );
            assert_eq!(refused(&state, "storj", source).await, None, "{source}");
        }
        for source in ["/mnt/user/storjx", "/mnt/user/other", "honeygain-data"] {
            assert_eq!(refused(&state, "honeygain", source).await, None, "{source}");
        }

        // The same when the node itself was given an untidy path.
        for live in [
            "//mnt/user/storj/identity",
            "/mnt/user/storj/identity/",
            "/mnt/user/./storj/identity",
        ] {
            let state = worker(json!([node("storj", folder(live, "/app/identity"))]), None).await;
            assert!(
                refused(&state, "honeygain", identity).await.is_some(),
                "{live}"
            );
        }
    }

    #[tokio::test]
    async fn two_folders_that_differ_in_letter_case_keep_both_owners() {
        let storj = node("storj", folder("/mnt/user/Wallet", "/app/identity"));
        let myst = node(
            "mysterium",
            folder("/mnt/user/wallet", "/var/lib/mysterium-node"),
        );
        for listed in [json!([storj, myst]), json!([myst, storj])] {
            let state = worker(listed, None).await;
            let text = refused(&state, "storj", "/mnt/user/wallet").await.unwrap();
            assert!(text.contains("(mysterium)"), "{text}");
            let text = refused(&state, "mysterium", "/mnt/user/Wallet")
                .await
                .unwrap();
            assert!(text.contains("(storj)"), "{text}");
        }
    }

    #[tokio::test]
    async fn the_volume_of_a_proxied_copy_stays_with_its_service() {
        // Its container is gone: the name says whose it is.
        let state = worker(json!([]), None).await;
        for source in ["proxybase-data", "proxybase-data-p1", "proxybase-data-p12"] {
            let text = refused(&state, "honeygain", source).await.unwrap();
            assert!(text.contains("(proxybase-xyz)"), "{text}");
            assert_eq!(refused(&state, "proxybase-xyz", source).await, None);
        }

        // A node that mounts a volume of that name is its owner.
        let mount = json!({
            "Type": "volume",
            "Name": "proxybase-data-p12",
            "Destination": "/var/lib/mysterium-node",
        });
        let state = worker(json!([node("mysterium", mount)]), None).await;
        assert_eq!(
            refused(&state, "mysterium", "proxybase-data-p12").await,
            None
        );
        let text = refused(&state, "proxybase-xyz", "proxybase-data-p12")
            .await
            .unwrap();
        assert!(text.contains("(mysterium)"), "{text}");
    }

    fn spec(value: Value) -> DeploySpec {
        extract_deploy_spec(value.as_object().unwrap(), false).unwrap()
    }

    /// The status, error code and text of a refused spec.
    async fn refusal(state: &WorkerState, slug: &str, spec: &DeploySpec) -> (String, String) {
        let Err(DeployError::Response(response)) = validate_critical_spec(state, slug, spec) else {
            panic!("{slug}: {spec:?} was not refused");
        };
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let text = |key: &str| body["detail"][key].as_str().unwrap().to_owned();
        (text("error"), text("message"))
    }

    #[tokio::test]
    async fn the_catalog_image_doing_something_else_needs_the_password() {
        let state = worker(json!([]), Some("own")).await;
        let docker = guards::docker_conf(&state, "proxybase-xyz").unwrap();
        let normal = json!({
            "image": docker["image"],
            "command": docker["command"],
            "volumes": {"proxybase-data": {"bind": "/home/proxybase/.proxybase"}},
        });
        assert!(validate_critical_spec(&state, "proxybase-xyz", &spec(normal.clone())).is_ok());

        let image = docker["image"].as_str().unwrap();
        let old_digest = format!("{}@sha256:{}", split_image(image).0, "0".repeat(64));
        for (key, value, says) in [
            ("env", json!({"LD_PRELOAD": "/x.so"}), "LD_PRELOAD"),
            (
                "volumes",
                json!({"evil-bin": {"bind": "/usr/local/bin"}}),
                "/usr/local/bin",
            ),
            ("command", Value::Null, "the command is not the catalog's"),
            (
                "command",
                json!("sh -c 'id'"),
                "the command is not the catalog's",
            ),
            ("image", json!("attacker/x:1"), "attacker/x:1"),
            ("image", json!(old_digest), "update the worker"),
        ] {
            let mut changed = normal.clone();
            changed[key] = value;
            let (error, text) = refusal(&state, "proxybase-xyz", &spec(changed.clone())).await;
            assert_eq!(error, "step_up_required", "{changed}");
            assert!(text.contains(says), "{changed}: {text}");
        }

        // A space in a value must not add an argument to the command.
        let docker = guards::docker_conf(&state, "mysterium").unwrap();
        let ports = "10000:10100 --tequilapi.address=0.0.0.0";
        let found = critical_spec_deviations(
            &state,
            "mysterium",
            &spec(json!({
                "image": docker["image"],
                "env": {"UDP_PORTS": ports},
                "command": docker["command"].as_str().unwrap().replace("${UDP_PORTS}", ports),
            })),
        );
        assert_eq!(found, ["the command is not the catalog's"]);
    }

    #[tokio::test]
    async fn an_approval_signed_with_the_shared_key_is_refused() {
        let custom = json!({"image": "mirror/proxybase:1"});
        let plain = spec(custom.clone());
        let target = step_up::deploy_target(
            "proxybase-xyz",
            &plain.image,
            None,
            &plain.env,
            &plain.volumes,
        );
        let approved = |key: &str| {
            let action = step_up::ACTION_CUSTOM_IMAGE;
            let mut body = custom.clone();
            body["approval"] = json!(
                step_up::sign(
                    key,
                    action,
                    &target,
                    300,
                    None,
                    &uuid::Uuid::new_v4().to_string()
                )
                .unwrap()
            );
            spec(body)
        };

        // The worker has no key of its own yet, so nothing can confirm a password to it.
        let state = worker(json!([]), None).await;
        let (error, text) = refusal(&state, "proxybase-xyz", &approved("fleet")).await;
        assert_eq!(error, "step_up_rejected");
        assert!(text.contains("shared fleet key"), "{text}");

        let state = worker(json!([]), Some("own")).await;
        let (error, _) = refusal(&state, "proxybase-xyz", &approved("fleet")).await;
        assert_eq!(error, "step_up_rejected");
        assert!(validate_critical_spec(&state, "proxybase-xyz", &approved("own")).is_ok());
    }

    #[tokio::test]
    async fn every_catalog_service_deploys_without_the_password() {
        let state = worker(json!([]), Some("own")).await;
        let mut critical = Vec::new();
        for svc in state.catalog.services() {
            let slug = svc.slug();
            let docker = &svc.data()["docker"];
            let Some(image) = docker["image"].as_str().filter(|i| !i.is_empty()) else {
                continue;
            };
            let mut env = Map::new();
            let mut command = docker["command"].as_str().unwrap_or("").to_owned();
            for var in docker["env"].as_array().into_iter().flatten() {
                let key = var["key"].as_str().unwrap();
                let value = match &var["default"] {
                    _ if key == "UDP_PORTS" => "10000:10100".to_owned(),
                    Value::Null => "x".to_owned(),
                    Value::String(s) if s.is_empty() => "x".to_owned(),
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                command = command.replace(&format!("${{{key}}}"), &value);
                env.insert(key.to_owned(), Value::String(value));
            }
            let mut volumes = Map::new();
            for (source, target) in guards::catalog_volumes(&state, slug) {
                let source = if source.starts_with('$') {
                    format!("/srv/{slug}{target}")
                } else {
                    source
                };
                volumes.insert(source, json!({"bind": target, "mode": "rw"}));
            }
            let builds = docker["image_by_arch"].as_object();
            for image in std::iter::once(image).chain(
                builds
                    .into_iter()
                    .flat_map(|b| b.values())
                    .filter_map(Value::as_str),
            ) {
                let sent = spec(json!({
                    "image": image, "env": env, "command": command, "volumes": volumes,
                }));
                let checked = validate_critical_spec(&state, slug, &sent);
                assert!(
                    checked.is_ok(),
                    "{slug} on {image}: {:?}",
                    critical_spec_deviations(&state, slug, &sent)
                );
            }
            for source in volumes.keys().filter(|s| !s.starts_with('/')) {
                assert_eq!(
                    refused(&state, slug, source).await,
                    None,
                    "{slug}: {source}"
                );
            }
            if guards::critical_volume_targets(&state, slug).is_some_and(|t| !t.is_empty()) {
                critical.push(slug.to_owned());
            }
        }
        for slug in ["mysterium", "proxybase-xyz", "sia-hostd", "storj"] {
            assert!(critical.iter().any(|s| s == slug), "{slug}: {critical:?}");
        }
    }
}
