//! Compose YAML export routes (`GET /api/compose/{slug}`, `GET /api/compose`,
//! `POST /api/compose`), ported from `app/main.py:11323-11394` and `app/compose_generator.py`.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, OnceLock},
};

use axum::{
    Extension, Json, Router,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use cashpilot_server_auth::GuardDeferred;
use cashpilot_store_server::ServerStore;
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use serde_norway::{Mapping, Value as YamlValue};

use crate::{
    live_routes::{load_catalog, resolve_locale},
    worker_proxy::{ApiError, load_worker, tr},
};

const CONTAINER_PREFIX: &str = "cashpilot-";
const DEFAULT_STOP_GRACE: i64 = 30;
const LABEL_MANAGED: &str = "cashpilot.managed";
const LABEL_SERVICE: &str = "cashpilot.service";
const LABEL_VERSION: &str = "cashpilot.version";
const LABEL_CATEGORY: &str = "cashpilot.category";
const LABEL_DEPLOYED_BY: &str = "cashpilot.deployed-by";

#[derive(Clone)]
struct ComposeState {
    store: Arc<ServerStore>,
}

pub(crate) fn routes(store: Arc<ServerStore>) -> Router {
    Router::new()
        .route("/api/compose", get(api_compose_all).post(api_compose_multi))
        .route("/api/compose/{slug}", get(api_compose_single))
        .with_state(ComposeState { store })
}

struct ComposeQuery {
    arch: Option<String>,
    worker_id: Option<i64>,
}

fn parse_compose_query(raw_query: Option<&str>) -> Result<ComposeQuery, Response> {
    let worker_id = crate::s6a_support::query_int(raw_query, "worker_id", true)?;
    let arch = crate::s6a_support::query_last(raw_query, "arch");
    Ok(ComposeQuery { arch, worker_id })
}

#[derive(Deserialize)]
struct ComposeMultiRequest {
    slugs: Vec<String>,
    arch: Option<String>,
    worker_id: Option<i64>,
}

fn plain_text(body: String) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body,
    )
        .into_response()
}

fn is_undeployable(status: Option<&str>) -> bool {
    matches!(status, Some("broken" | "dead" | "dropped"))
}

fn fence_gated(svc: &Value) -> bool {
    svc.get("docker")
        .and_then(|d| d.get("fence_gated"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// Port of `app/main.py:_compose_arch` (lines 11357-11367).
fn compose_arch(value: Option<&str>, lang: &str) -> Result<Option<&'static str>, ApiError> {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "amd64" | "x86_64" => Ok(Some("amd64")),
        "aarch64" | "arm64" | "arm64-v8a" | "armv8l" => Ok(Some("arm64")),
        "arm" | "armv7l" | "armv6l" | "armhf" | "armeabi-v7a" => Ok(Some("arm")),
        _ => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                lang,
                "api.unknown_architecture_use_one",
                serde_json::json!({"value": raw, "families": "amd64, arm, arm64"}),
            ),
        )),
    }
}

/// Port of `app/main.py:_compose_gpu_host` (lines 11346-11354).
fn compose_gpu_host(
    store: &ServerStore,
    worker_id: Option<i64>,
    lang: &str,
) -> Result<Option<Value>, ApiError> {
    let Some(wid) = worker_id else {
        return Ok(None);
    };
    let Some(worker) = load_worker(store, wid) else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            tr(lang, "api.worker_not_found", Value::Null),
        ));
    };
    Ok(Some(worker.system_info["gpu"].clone()))
}

fn escape_value(value: &str) -> String {
    value.replace('$', "$$")
}

fn escape_interpolation(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'{'
            && (i == 0 || bytes[i - 1] != b'$')
        {
            out.push_str("$${");
            i += 2;
        } else {
            let ch = value[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn var_placeholder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\$\{(\w+)\}").unwrap())
}

fn serial_device_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/dev/tty(?:USB|ACM)[0-9]$").unwrap())
}

fn volume_mapping(
    volume: &str,
    env: &HashMap<String, String>,
    unfilled: &HashMap<String, String>,
) -> String {
    var_placeholder_re()
        .replace_all(volume, |caps: &regex::Captures<'_>| {
            let key = &caps[1];
            if let Some(label) = unfilled.get(key) {
                let clean: String = label.chars().filter(|&c| c != '}' && c != '$').collect();
                format!(
                    "${{{key}:?set {key} to the host directory for {clean}, in .env or the shell}}"
                )
            } else if let Some(val) = env.get(key) {
                escape_value(val)
            } else {
                format!("$${}", &caps[0][1..])
            }
        })
        .into_owned()
}

fn is_named_volume(volume_str: &str) -> Option<&str> {
    let source = volume_str.split(':').next().unwrap_or("");
    if !source.is_empty()
        && !source.starts_with('/')
        && !source.starts_with('.')
        && !source.starts_with('~')
        && !source.starts_with('$')
    {
        Some(source)
    } else {
        None
    }
}

pub(crate) fn gpu_grant(svc: &Value) -> Option<Value> {
    let gpu = &svc["docker"]["gpu"];
    let vendor = gpu["vendor"].as_str()?;
    let count = gpu.get("count").cloned().unwrap_or(serde_json::json!(1));
    if !matches!(vendor, "nvidia" | "amd" | "intel") || (count != 1 && count != "all") {
        return None;
    }
    Some(serde_json::json!({"vendor":vendor,"count":count,"rocm":gpu["rocm"]==true}))
}

fn gpu_render_devices(
    grant: &Value,
    report: Option<&Value>,
    name: &str,
) -> Result<Vec<String>, String> {
    let vendor = grant["vendor"].as_str().unwrap_or_default();
    let label = if vendor == "amd" { "AMD" } else { "Intel" };
    let Some(report) = report else {
        return Err(crate::worker_proxy::tr(
            "en",
            "err.compose_generator.needs_gpu_which_compose_file",
            serde_json::json!({"name":name,"vendor":label}),
        ));
    };
    let refuse = |why: String| {
        crate::worker_proxy::tr(
            "en",
            "err.compose_generator.needs_gpu_cashpilot_cannot_tell",
            serde_json::json!({"name":name,"vendor":label,"exc":why}),
        )
    };
    let Some(vendors) = report["vendors"].as_object().filter(|all| {
        report["available"].is_boolean()
            && all
                .values()
                .all(|v| v.is_object() && v.get("render_nodes").is_none_or(Value::is_array))
    }) else {
        let reason = report["reason"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("the worker's heartbeat does not list its GPUs");
        return Err(refuse(crate::worker_proxy::tr(
            "en",
            "err.gpu.cashpilot_could_not_read_machine",
            serde_json::json!({"reason":reason,"vendor_names":label}),
        )));
    };
    if !vendors.contains_key(vendor) {
        let found = [("nvidia", "NVIDIA"), ("amd", "AMD"), ("intel", "Intel")]
            .into_iter()
            .filter_map(|(v, l)| vendors.contains_key(v).then_some(l))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(refuse(format!(
            "This machine has no {label} GPU CashPilotClub can pass in (it sees: {}).",
            if found.is_empty() { "no GPU" } else { &found }
        )));
    }
    let mut paths = vendors[vendor]["render_nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|p| (128..=135).any(|n| *p == format!("/dev/dri/renderD{n}")))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if paths.is_empty() {
        return Err(refuse(format!(
            "This machine's {label} GPU has no render node CashPilotClub can pass in (/dev/dri/renderD128 to renderD135): its driver is not loaded, or the machine has more GPUs than CashPilotClub passes in."
        )));
    }
    if grant["count"] != "all" {
        paths.truncate(1)
    }
    if grant["rocm"] == true {
        if report["vendors"]["amd"]["kfd"] != true {
            return Err(refuse(format!(
                "This machine's {label} GPU has no /dev/kfd: the ROCm driver (amdgpu with KFD) is not loaded."
            )));
        }
        paths.push("/dev/kfd".into());
    }
    Ok(paths)
}

fn image_for_arch(docker_conf: &Value, arch: Option<&str>) -> Option<String> {
    if let Some(family) = arch
        && let Some(by_arch) = docker_conf.get("image_by_arch").and_then(Value::as_object)
        && let Some(img) = by_arch
            .get(family)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return Some(img.to_owned());
    }
    docker_conf
        .get("image")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn ystr(s: impl Into<String>) -> YamlValue {
    YamlValue::String(s.into())
}

fn json_to_yaml(v: &Value) -> YamlValue {
    serde_norway::to_value(v).unwrap_or(YamlValue::Null)
}

fn service_to_compose(
    svc: &Value,
    arch: Option<&str>,
    gpu_host: Option<&Value>,
) -> Result<Option<(String, Mapping, Vec<String>)>, String> {
    let Some(docker_conf) = svc.get("docker") else {
        return Ok(None);
    };
    let Some(image) = image_for_arch(docker_conf, arch) else {
        return Ok(None);
    };
    let slug = svc
        .get("slug")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let name = svc
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&slug);
    let service_name = format!("{CONTAINER_PREFIX}{slug}");
    let category = svc
        .get("category")
        .and_then(Value::as_str)
        .unwrap_or("bandwidth");

    let mut compose_svc = Mapping::new();
    compose_svc.insert(ystr("image"), ystr(image));
    compose_svc.insert(ystr("container_name"), ystr(&service_name));
    compose_svc.insert(ystr("restart"), ystr("unless-stopped"));

    let mut labels = Mapping::new();
    labels.insert(ystr(LABEL_MANAGED), ystr("true"));
    labels.insert(ystr(LABEL_SERVICE), ystr(&slug));
    labels.insert(ystr(LABEL_VERSION), ystr("1"));
    labels.insert(ystr(LABEL_CATEGORY), ystr(category));
    labels.insert(ystr(LABEL_DEPLOYED_BY), ystr("compose"));
    compose_svc.insert(ystr("labels"), YamlValue::Mapping(labels));

    let mut log_opts = Mapping::new();
    log_opts.insert(ystr("max-size"), ystr("10m"));
    log_opts.insert(ystr("max-file"), ystr("3"));
    let mut logging = Mapping::new();
    logging.insert(ystr("driver"), ystr("json-file"));
    logging.insert(ystr("options"), YamlValue::Mapping(log_opts));
    compose_svc.insert(ystr("logging"), YamlValue::Mapping(logging));

    let default_hostname = format!("{CONTAINER_PREFIX}{slug}");
    compose_svc.insert(ystr("hostname"), ystr(&default_hostname));

    // Environment variables
    let mut env_order: Vec<String> = Vec::new();
    let mut env_map: HashMap<String, String> = HashMap::new();
    let mut unfilled: HashMap<String, String> = HashMap::new();
    if let Some(vars) = docker_conf.get("env").and_then(Value::as_array) {
        for var in vars {
            let Some(key) = var.get("key").and_then(Value::as_str) else {
                continue;
            };
            let default = var
                .get("default")
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                })
                .unwrap_or_default()
                .replace("{hostname}", &gethostname::gethostname().to_string_lossy());
            let required = var
                .get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let label = var.get("label").and_then(Value::as_str).unwrap_or(key);
            if !default.is_empty() {
                env_order.push(key.to_owned());
                env_map.insert(key.to_owned(), default);
            } else if required {
                env_order.push(key.to_owned());
                env_map.insert(key.to_owned(), format!("<{label}>"));
                unfilled.insert(key.to_owned(), label.to_owned());
            }
        }
    }
    if !env_order.is_empty() {
        let mut yaml_env = Mapping::new();
        for key in &env_order {
            if let Some(val) = env_map.get(key) {
                yaml_env.insert(ystr(key), ystr(escape_value(val)));
            }
        }
        compose_svc.insert(ystr("environment"), YamlValue::Mapping(yaml_env));
    }

    // Ports
    let mut ports: Vec<String> = docker_conf
        .get("ports")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if let Some(ui) = docker_conf.get("ui_port").and_then(Value::as_object)
        && let Some(port) = ui.get("port").and_then(Value::as_i64)
    {
        let raw_addr = ui
            .get("env")
            .and_then(Value::as_str)
            .and_then(|k| env_map.get(k))
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("127.0.0.1");
        for part in raw_addr.split(',') {
            let trimmed = part.trim();
            let addr = if trimmed == "localhost" {
                "127.0.0.1"
            } else {
                trimmed
            };
            if !addr.is_empty() {
                ports.push(format!("{addr}:{port}:{port}"));
            }
        }
    }
    if let Some(rng) = docker_conf.get("udp_port_range").and_then(Value::as_object)
        && let Some(env_key) = rng.get("env").and_then(Value::as_str)
        && let Some(span_raw) = env_map.get(env_key).filter(|s| !s.is_empty())
    {
        let span = span_raw.replace(':', "-");
        ports.push(format!("{span}:{span}/udp"));
    }
    if !ports.is_empty() {
        compose_svc.insert(
            ystr("ports"),
            YamlValue::Sequence(ports.into_iter().map(ystr).collect()),
        );
    }

    // Volumes
    let mut named_vols = Vec::new();
    if let Some(vols) = docker_conf.get("volumes").and_then(Value::as_array)
        && !vols.is_empty()
    {
        let mapped: Vec<String> = vols
            .iter()
            .filter_map(|v| v.as_str())
            .map(|v| volume_mapping(v, &env_map, &unfilled))
            .collect();
        for v in &mapped {
            if let Some(vol_name) = is_named_volume(v) {
                named_vols.push(vol_name.to_owned());
            }
        }
        compose_svc.insert(
            ystr("volumes"),
            YamlValue::Sequence(mapped.into_iter().map(ystr).collect()),
        );
    }

    if let Some(net) = docker_conf
        .get("network_mode")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        compose_svc.insert(ystr("network_mode"), ystr(net));
    }
    if let Some(caps) = docker_conf.get("cap_add").and_then(Value::as_array)
        && !caps.is_empty()
    {
        compose_svc.insert(
            ystr("cap_add"),
            YamlValue::Sequence(caps.iter().filter_map(|c| c.as_str().map(ystr)).collect()),
        );
    }

    // GPU & serial devices
    let mut devices: Vec<String> = Vec::new();
    if let Some(grant) = gpu_grant(svc) {
        if grant["vendor"] == "nvidia" {
            let mut dev = Mapping::new();
            dev.insert(ystr("driver"), ystr("nvidia"));
            dev.insert(ystr("count"), json_to_yaml(&grant["count"]));
            dev.insert(ystr("capabilities"), YamlValue::Sequence(vec![ystr("gpu")]));
            let mut resv = Mapping::new();
            resv.insert(
                ystr("devices"),
                YamlValue::Sequence(vec![YamlValue::Mapping(dev)]),
            );
            let mut res = Mapping::new();
            res.insert(ystr("reservations"), YamlValue::Mapping(resv));
            let mut deploy = Mapping::new();
            deploy.insert(ystr("resources"), YamlValue::Mapping(res));
            compose_svc.insert(ystr("deploy"), YamlValue::Mapping(deploy));
        } else {
            let paths = gpu_render_devices(&grant, gpu_host, name)?;
            for p in paths {
                devices.push(format!("{p}:{p}"));
            }
        }
    }
    if docker_conf.get("serial_devices").and_then(Value::as_bool) == Some(true)
        && let Some(serial) = env_map.get("SERIAL_DEVICE").map(|s| s.trim())
        && serial_device_re().is_match(serial)
    {
        devices.push(format!("{serial}:{serial}:rw"));
    }
    if !devices.is_empty() {
        compose_svc.insert(
            ystr("devices"),
            YamlValue::Sequence(devices.into_iter().map(ystr).collect()),
        );
    }

    if let Some(ep) = docker_conf.get("entrypoint").and_then(Value::as_array)
        && !ep.is_empty()
    {
        compose_svc.insert(
            ystr("entrypoint"),
            YamlValue::Sequence(
                ep.iter()
                    .map(|p| ystr(escape_value(p.as_str().unwrap_or(""))))
                    .collect(),
            ),
        );
    }

    if docker_conf.get("init").and_then(Value::as_bool) == Some(false) {
        compose_svc.insert(ystr("init"), YamlValue::Bool(false));
    } else {
        let program = docker_conf["entrypoint"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .or_else(|| docker_conf["command"].as_str()?.split_whitespace().next())
            .unwrap_or_default();
        if program != "/init"
            && !matches!(
                program.rsplit('/').next(),
                Some("tini" | "tini-static" | "dumb-init" | "s6-svscan")
            )
        {
            compose_svc.insert(ystr("init"), YamlValue::Bool(true));
        }
    }

    let grace = match docker_conf.get("stop_timeout") {
        Some(Value::Number(n)) => n.as_i64().filter(|&v| v > 0).unwrap_or(DEFAULT_STOP_GRACE),
        Some(Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_STOP_GRACE),
        _ => DEFAULT_STOP_GRACE,
    };
    compose_svc.insert(ystr("stop_grace_period"), ystr(format!("{grace}s")));

    if let Some(cmd) = docker_conf
        .get("command")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if cmd.contains("${") {
            let escaped_env: HashMap<String, String> = env_map
                .iter()
                .map(|(k, v)| (k.clone(), escape_value(v)))
                .collect();
            let split_words = cashpilot_deployment_api::drift::shlex_split(cmd)
                .unwrap_or_else(|_| cmd.split_whitespace().map(str::to_owned).collect());
            let tokens: Vec<_> = split_words
                .iter()
                .map(|word| {
                    let filled =
                        var_placeholder_re().replace_all(word, |caps: &regex::Captures<'_>| {
                            escaped_env
                                .get(&caps[1])
                                .cloned()
                                .unwrap_or_else(|| caps[0].to_owned())
                        });
                    ystr(escape_interpolation(&filled))
                })
                .collect();
            compose_svc.insert(ystr("command"), YamlValue::Sequence(tokens));
        } else {
            compose_svc.insert(ystr("command"), ystr(cmd));
        }
    }

    if let Some(res) = docker_conf.get("resources").and_then(Value::as_object) {
        for key in [
            "mem_limit",
            "mem_reservation",
            "cpu_shares",
            "oom_score_adj",
        ] {
            if let Some(v) = res.get(key)
                && !v.is_null()
            {
                compose_svc.insert(ystr(key), json_to_yaml(v));
            }
        }
    }

    Ok(Some((service_name, compose_svc, named_vols)))
}

fn dump_compose(services: Mapping, named_volumes: BTreeSet<String>, name: &str) -> String {
    let mut root = Mapping::new();
    root.insert(ystr("services"), YamlValue::Mapping(services));
    if !named_volumes.is_empty() {
        let mut vols = Mapping::new();
        for v in named_volumes {
            vols.insert(ystr(v), YamlValue::Mapping(Mapping::new()));
        }
        root.insert(ystr("volumes"), YamlValue::Mapping(vols));
    }
    let header = format!(
        "# Generated by CashPilotClub for: {name}\n\
         # https://github.com/GeiserX/CashPilot\n\
         #\n\
         # Replace <placeholder> values with your actual credentials.\n\
         # Deploy with: docker compose up -d\n\
         #\n\
         # CashPilotClub labels are included so the dashboard can discover\n\
         # and monitor these containers even without Docker socket access.\n\n"
    );
    let yaml_body = serde_norway::to_string(&YamlValue::Mapping(root)).unwrap_or_default();
    format!("{header}{yaml_body}")
}

/// Port of `app/main.py:api_compose_single` (`GET /api/compose/{slug}`, lines 11323-11334).
async fn api_compose_single(
    State(state): State<ComposeState>,
    Path(slug): Path<String>,
    RawQuery(raw_query): RawQuery,
    deferred: Option<Extension<GuardDeferred>>,
    headers: HeaderMap,
) -> Response {
    let query = match parse_compose_query(raw_query.as_deref()) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let lang = resolve_locale(&headers);
    let cat = load_catalog();
    let Some(svc) = cat.get(&slug) else {
        return ApiError::new(
            StatusCode::NOT_FOUND,
            tr(
                lang,
                "api.service_not_found",
                serde_json::json!({"slug": slug}),
            ),
        )
        .into_response();
    };
    let arch = match compose_arch(query.arch.as_deref(), lang) {
        Ok(a) => a,
        Err(e) => return e.into_response(),
    };
    let gpu_host = match compose_gpu_host(&state.store, query.worker_id, lang) {
        Ok(g) => g,
        Err(e) => return e.into_response(),
    };
    let data = svc.data();
    if is_undeployable(Some(svc.status())) {
        return ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                lang,
                "err.compose_generator.service_no_longer_available",
                serde_json::json!({"slug": slug, "status": svc.status()}),
            ),
        )
        .into_response();
    }
    if fence_gated(data) {
        let name = data.get("name").and_then(Value::as_str).unwrap_or(&slug);
        return ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                lang,
                "err.compose_generator.runs_only_behind_cashpilot_worker",
                serde_json::json!({"name": name}),
            ),
        )
        .into_response();
    }
    match service_to_compose(data, arch, gpu_host.as_ref()) {
        Ok(Some((svc_name, mapping, vols))) => {
            let mut services = Mapping::new();
            services.insert(ystr(svc_name), YamlValue::Mapping(mapping));
            let named: BTreeSet<String> = vols.into_iter().collect();
            plain_text(dump_compose(services, named, &slug))
        }
        Ok(None) => ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                lang,
                "err.compose_generator.service_has_no_docker_image",
                serde_json::json!({"slug": slug}),
            ),
        )
        .into_response(),
        Err(msg) => ApiError::new(StatusCode::BAD_REQUEST, msg).into_response(),
    }
}

fn generate_multi(
    slugs: &[String],
    arch: Option<&str>,
    gpu_host: Option<&Value>,
    skip_unknown_gpu: bool,
    lang: &str,
) -> Result<String, ApiError> {
    let cat = load_catalog();
    let mut services = Mapping::new();
    let mut named_vols = BTreeSet::new();
    let mut seen = BTreeMap::new();

    for slug in slugs {
        let Some(svc) = cat.get(slug) else {
            continue;
        };
        let data = svc.data();
        if is_undeployable(Some(svc.status())) || fence_gated(data) {
            continue;
        }
        match service_to_compose(data, arch, gpu_host) {
            Ok(Some((svc_name, mapping, vols))) => {
                if seen.insert(svc_name.clone(), ()).is_none() {
                    services.insert(ystr(svc_name), YamlValue::Mapping(mapping));
                    named_vols.extend(vols);
                }
            }
            Ok(None) => {}
            Err(msg) => {
                if skip_unknown_gpu {
                    continue;
                }
                return Err(ApiError::new(StatusCode::BAD_REQUEST, msg));
            }
        }
    }
    if services.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                lang,
                "err.compose_generator.no_deployable_services_found",
                Value::Null,
            ),
        ));
    }
    Ok(dump_compose(services, named_vols, "cashpilot-services"))
}

/// Port of `app/main.py:api_compose_multi` (`POST /api/compose`, lines 11370-11382).
async fn api_compose_multi(
    State(state): State<ComposeState>,
    headers: HeaderMap,
    Json(body): Json<ComposeMultiRequest>,
) -> Response {
    let lang = resolve_locale(&headers);
    let arch = match compose_arch(body.arch.as_deref(), lang) {
        Ok(a) => a,
        Err(e) => return e.into_response(),
    };
    let gpu_host = match compose_gpu_host(&state.store, body.worker_id, lang) {
        Ok(g) => g,
        Err(e) => return e.into_response(),
    };
    match generate_multi(&body.slugs, arch, gpu_host.as_ref(), false, lang) {
        Ok(yaml) => plain_text(yaml),
        Err(e) => e.into_response(),
    }
}

/// Port of `app/main.py:api_compose_all` (`GET /api/compose`, lines 11385-11393).
async fn api_compose_all(
    State(state): State<ComposeState>,
    RawQuery(raw_query): RawQuery,
    deferred: Option<Extension<GuardDeferred>>,
    headers: HeaderMap,
) -> Response {
    let query = match parse_compose_query(raw_query.as_deref()) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let lang = resolve_locale(&headers);
    let arch = match compose_arch(query.arch.as_deref(), lang) {
        Ok(a) => a,
        Err(e) => return e.into_response(),
    };
    let gpu_host = match compose_gpu_host(&state.store, query.worker_id, lang) {
        Ok(g) => g,
        Err(e) => return e.into_response(),
    };
    let cat = load_catalog();
    let slugs: Vec<String> = cat
        .services()
        .iter()
        .filter(|s| {
            s.data()
                .get("docker")
                .and_then(|d| d.get("image"))
                .and_then(Value::as_str)
                .is_some_and(|img| !img.trim().is_empty())
        })
        .map(|s| s.slug().to_owned())
        .collect();
    match generate_multi(&slugs, arch, gpu_host.as_ref(), true, lang) {
        Ok(yaml) => plain_text(yaml),
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod gpu_render_node_tests {
    use super::*;
    #[test]
    fn srbminer_uses_nvidia_and_only_one_init() {
        let mut svc = load_catalog().get("srbminer-multi").unwrap().data().clone();
        let render = |s| {
            service_to_compose(s, Some("amd64"), None)
                .unwrap()
                .unwrap()
                .1
        };
        let mapping = render(&svc);
        assert_eq!(mapping[&ystr("init")], YamlValue::Bool(true));
        assert_eq!(
            mapping[&ystr("deploy")]["resources"]["reservations"]["devices"][0]["driver"],
            ystr("nvidia")
        );
        svc["docker"]["entrypoint"] =
            serde_json::json!(["/usr/bin/tini", "--", "/usr/local/bin/srbminer-entrypoint"]);
        assert!(!render(&svc).iter().any(|(k, _)| k == &ystr("init")));
    }

    #[test]
    fn nested_render_node() {
        let svc = serde_json::json!({"slug":"gpu","docker":{"image":"gpu:1","gpu":{"vendor":"amd","count":1,"rocm":true}}});
        let gpu = serde_json::json!({"available":true,"vendors":{"amd":{"kfd":true,"render_nodes":["/dev/dri/renderD129","/dev/dri/renderD130"]}}});
        let (_, mapping, _) = service_to_compose(&svc, None, Some(&gpu)).unwrap().unwrap();
        assert_eq!(
            mapping[&ystr("devices")],
            YamlValue::Sequence(vec![
                ystr("/dev/dri/renderD129:/dev/dri/renderD129"),
                ystr("/dev/kfd:/dev/kfd")
            ])
        );
    }

    #[test]
    fn compose_command_preserves_unquoted_hash_before_token() {
        let svc = serde_json::json!({
            "slug": "hash-svc",
            "docker": {
                "image": "img:1",
                "command": "run --tag #1 --token ${TOKEN}",
                "env": [{"key": "TOKEN", "default": "abc"}]
            }
        });
        let (_, mapping, _) = service_to_compose(&svc, None, None).unwrap().unwrap();
        assert_eq!(
            mapping[&ystr("command")],
            YamlValue::Sequence(vec![
                ystr("run"),
                ystr("--tag"),
                ystr("#1"),
                ystr("--token"),
                ystr("abc"),
            ])
        );
        let quoted_svc = serde_json::json!({
            "slug": "quoted-svc",
            "docker": {
                "image": "img:1",
                "command": "--name \"two words\" --token ${TOKEN}",
                "env": [{"key": "TOKEN", "default": "abc"}]
            }
        });
        let (_, qmap, _) = service_to_compose(&quoted_svc, None, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            qmap[&ystr("command")],
            YamlValue::Sequence(vec![
                ystr("--name"),
                ystr("two words"),
                ystr("--token"),
                ystr("abc"),
            ])
        );
    }
}
