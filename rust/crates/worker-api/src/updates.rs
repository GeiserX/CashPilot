//! Parameterless worker update simulation. Only synthetic observations reach this module.
//! The operator guidance in the JSON contract is text. There is no execution path.
use std::collections::BTreeSet;

use axum::{
    Extension, Json, Router,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};

use crate::Fixture;

pub fn routes() -> Router {
    Router::new()
        .route("/api/update/info", get(info))
        .route("/api/update/self", post(update))
}

const MANUAL: &str = "docker compose pull && docker compose up -d";
const BUSY: &str = "An update is already running.";
const START_FAILED: &str = "Docker refused to start the update helper.";
const LAST_WITHOUT_RECORDS: &[u32] = &[3, 4, 0];

#[derive(Debug)]
enum Failure {
    Refused(String),
    Outage(String),
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(message) => (
                StatusCode::CONFLICT,
                Json(json!({
                    "detail": {"error":"self_update_unavailable", "message":message}
                })),
            )
                .into_response(),
            Self::Outage(detail) => (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"detail": detail})),
            )
                .into_response(),
        }
    }
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn locked(f: &Value) -> bool {
    let raw = string(&f["upgrade_mode"]);
    !raw.is_empty() && !raw.trim().eq_ignore_ascii_case("managed")
}

fn available(f: &Value) -> Result<(), Failure> {
    match f["runtime_error"].as_str() {
        Some(message) => Err(Failure::Outage(message.into())),
        None => Ok(()),
    }
}

fn release_part(part: &str) -> Option<u32> {
    if part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

fn release_tuple(value: &str) -> Option<Vec<u32>> {
    let text = value.trim();
    text.strip_prefix('v')
        .unwrap_or(text)
        .split('.')
        .map(release_part)
        .collect()
}

fn is_newer(candidate: &[u32], current: &[u32]) -> bool {
    fn padded(parts: &[u32], width: usize) -> impl Iterator<Item = u32> {
        parts
            .iter()
            .copied()
            .chain(std::iter::repeat(0))
            .take(width)
    }
    let width = candidate.len().max(current.len());
    padded(candidate, width).gt(padded(current, width))
}

// A short tag can resolve to a newer patch. The running version proves that
// only when it belongs to the requested series.
fn may_predate_records(image: &str, current: &str) -> bool {
    let reference = image.trim().split('@').next().unwrap_or_default();
    let tag = reference
        .rsplit('/')
        .next()
        .and_then(|s| s.rsplit_once(':'));
    let Some(wanted) = tag.and_then(|(_, tag)| release_tuple(tag)) else {
        return false;
    };
    let last = LAST_WITHOUT_RECORDS;
    if wanted.len() >= last.len() {
        return !is_newer(&wanted, last);
    }
    let series = &last[..wanted.len()];
    if wanted.as_slice() != series {
        return wanted.as_slice() < series;
    }
    !release_tuple(current).is_some_and(|own| own.starts_with(&wanted) && is_newer(&own, last))
}

fn policy_fix(f: &Value) -> Value {
    let version = string(&f["version"]).trim();
    let version = if version.is_empty() { "dev" } else { version };
    let published = version.split('.').count() == 3
        && version
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let tag = if published { version } else { "latest" };
    let branch = if published {
        format!("v{version}")
    } else {
        "main".into()
    };
    let base = format!("https://github.com/GeiserX/CashPilot/blob/{branch}");
    let plain = version.strip_prefix('v').unwrap_or(version);
    let mut parts = plain.split('.');
    let release = if parts.next().and_then(release_part).is_some()
        && parts.next().and_then(release_part).is_some()
    {
        format!("v{plain}")
    } else {
        version.to_owned()
    };
    if f["worker"].is_object() && string(&f["worker"]["project"]).is_empty() {
        let live = "/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml";
        return json!({
            "kind": "unraid", "release": release,
            "command": format!(r#"(rm -f '{live}.new' && tmp=$(mktemp '{live}.tmp.XXXXXX') && trap 'rm -f "$tmp"' EXIT && docker run --rm --pull always --network none --entrypoint python drumsergio/cashpilot-worker:{tag} -c "import sys; from app.socket_policy import policy, digest; sys.stdout.write(policy()); print('Proxy policy fingerprint:', digest(), file=sys.stderr)" > "$tmp" && [ -s "$tmp" ] && mv -f "$tmp" '{live}.new')"#),
            "recreate": format!("diff '{live}' '{live}.new'"),
            "promote": format!("[ -f '{live}.new' ] && [ -s '{live}.new' ] && mv -f '{live}.new' '{live}' && docker restart cashpilot-socket-proxy"),
            "url": format!("{base}/docs/app-stores.md#unraid-community-applications"),
        });
    }
    json!({
        "kind": "compose", "release": release,
        "command": format!("docker run --rm -i --network none drumsergio/cashpilot-worker:{tag} python -m app.socket_policy < docker-compose.yml > docker-compose.new.yml"),
        "url": format!("{base}/docker-compose.worker.yml"),
        "recreate": "docker compose up -d --force-recreate cashpilot-socket-proxy cashpilot-worker",
    })
}

const DEFAULT_PROXY_DIGEST_PATH: &str = "/run/cashpilot-docker/policy.digest";

async fn info(Extension(Fixture(fixture)): Extension<Fixture>) -> Result<Json<Value>, Failure> {
    let f = &fixture["updates"];
    available(f)?;
    let worker = &f["worker"];
    let dir = string(&worker["working_dir"]);
    let proxy = &f["proxy"];
    let access = if !proxy.is_object() {
        "socket"
    } else if proxy["raw_socket_usable"] == true {
        "proxy_and_socket"
    } else {
        "proxy"
    };
    let current = proxy.is_object().then(|| {
        let Some(expected) = proxy["expected_policy"].as_str() else {
            return false;
        };
        let actual = if let Some(path) = proxy["digest_path"].as_str() {
            std::fs::read_to_string(path)
                .ok()
                .map(|s| s.trim().to_owned())
                .unwrap_or_default()
        } else if let Some(policy) = proxy["policy"].as_str() {
            policy.trim().to_owned()
        } else {
            let path = std::env::var("CASHPILOT_PROXY_DIGEST_PATH")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DEFAULT_PROXY_DIGEST_PATH.to_owned());
            std::fs::read_to_string(path)
                .ok()
                .map(|s| s.trim().to_owned())
                .unwrap_or_default()
        };
        !actual.is_empty() && actual == expected.trim()
    });
    let mut body = json!({
        "compose_managed": !dir.is_empty(),
        "working_dir": dir,
        "project": string(&worker["project"]),
        "worker_image": string(&worker["image"]),
        "ui_image": string(&f["ui"]["image"]),
        "updater_running": f["updater_status"] == "running",
        "docker_access": access,
        "proxy_policy_current": current,
        "proxy_policy_fix": (current == Some(false)).then(|| policy_fix(f)),
        "upgrade_lock": locked(f),
    });
    if let Some(error) = f["ui_error"].as_str() {
        body["ui_image"] = json!("");
        if error != "missing" {
            body["ui_by_hand"] = json!(error == "proxy");
        }
    }
    Ok(Json(body))
}

// Live and resolved observations share a row format. Normalize both before
// comparing sets, including random ports and bracketed IPv6 addresses.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Binding(String, String, u64, String);

fn bindings(service: &Value) -> BTreeSet<Binding> {
    items(&service["ports"])
        .filter(|p| p.is_object())
        .map(|p| {
            let ip = string(&p["host_ip"]).trim().trim_matches(['[', ']']);
            let published = &p["published"];
            let port = if published.is_number() {
                published.to_string()
            } else {
                string(published).trim().to_owned()
            };
            let target = p["target"]
                .as_u64()
                .or_else(|| string(&p["target"]).parse().ok())
                .unwrap_or_default();
            let protocol = string(&p["protocol"]);
            Binding(
                if ip.is_empty() {
                    "0.0.0.0".into()
                } else {
                    ip.into()
                },
                if port == "0" { String::new() } else { port },
                target,
                if protocol.is_empty() {
                    "tcp".into()
                } else {
                    protocol.to_ascii_lowercase()
                },
            )
        })
        .collect()
}

fn describe(ports: &BTreeSet<Binding>) -> String {
    if ports.is_empty() {
        return "no host port".into();
    }
    ports
        .iter()
        .map(|Binding(ip, port, target, proto)| {
            let host = if ip.contains(':') {
                format!("[{ip}]")
            } else {
                ip.clone()
            };
            let port = if port.is_empty() { "(random)" } else { port };
            format!("{host}:{port}->{target}/{proto}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn check_ports(live: &[(&str, &Value)], resolved: &Value, files: &[&str]) -> Result<(), Failure> {
    let mut drift = Vec::new();
    for &(name, service) in live {
        let wanted = &resolved[name];
        if !wanted.is_object() {
            drift.push(format!(
                "{name} is missing from your compose file as the update reads it"
            ));
        } else {
            let (before, after) = (bindings(service), bindings(wanted));
            if before != after {
                drift.push(format!("{name} is published on {}, but your compose file as the update reads it would publish {}", describe(&before), describe(&after)));
            }
        }
    }
    if drift.is_empty() {
        return Ok(());
    }
    let settings = match files.len() {
        0 => "the .env file next to your compose file".to_owned(),
        1 => format!("the env file {} you started it with", files[0]),
        _ => format!("the env files {} you started it with", files.join(", ")),
    };
    Err(Failure::Refused(format!(
        "Not updating: {}. This happens when a port or address was set on the command line (for example CASHPILOT_UI_PORT=8088 docker compose up -d). The update cannot see your shell, only {settings}. Put the values there, or update by hand: {MANUAL}",
        drift.join("; ")
    )))
}

fn bind_roots(proxy: &Value) -> BTreeSet<&str> {
    std::iter::once(string(&proxy["compose_dir"]))
        .chain(string(&proxy["bind_mounts"]).split(','))
        .filter(|s| s.starts_with('/') && s.trim() == *s)
        .map(|s| match s.trim_end_matches('/') {
            "" => "/",
            path => path,
        })
        .collect()
}

fn check_project(proxy: &Value, dir: &str, files: &[&str]) -> Result<(), Failure> {
    if !proxy.is_object() {
        return Ok(());
    }
    if string(&proxy["compose_dir"]).trim().trim_end_matches('/') != dir.trim_end_matches('/') {
        return Err(Failure::Refused(format!(
            "The update helper needs your compose folder, which Docker Compose recorded as {dir}, and the Docker socket proxy lets containers bind only the folders it was told about. If Compose runs inside another container for you (a webhook, Portainer or another deployer), that path is inside it, not on this host: update the stack from your deployer instead. Otherwise either update with {MANUAL}, or add this line to the .env next to your compose file and run docker compose up -d once (it lets containers bind that folder through the proxy, which weakens it): CASHPILOT_COMPOSE_DIR={dir}"
        )));
    }
    let roots = bind_roots(proxy);
    let prefix = format!("{}/", dir.trim_end_matches('/'));
    let mut outside = Vec::new();
    for &file in files {
        if file.starts_with(&prefix) || roots.contains(file) {
            continue;
        }
        let folder = file
            .rsplit_once('/')
            .map_or("/", |(p, _)| if p.is_empty() { "/" } else { p });
        if !roots.iter().any(|&root| {
            root == folder
                || (root != "/" && file.strip_prefix(root).is_some_and(|s| s.starts_with('/')))
        }) && !outside.contains(&folder)
        {
            outside.push(folder);
        }
    }
    if !outside.is_empty() {
        return Err(Failure::Refused(format!(
            "This install reads its settings from {}, outside your compose folder, and the Docker socket proxy will not let the update helper read it. Add the file's folder to CASHPILOT_PROXY_BIND_MOUNTS in that settings file, then run docker compose up -d once, or update by hand: {MANUAL}",
            outside.join(", ")
        )));
    }
    Ok(())
}

fn allowed_device(path: &str) -> bool {
    matches!(path, "/dev/net/tun" | "/dev/kfd")
        || ["/dev/ttyUSB", "/dev/ttyACM"].iter().any(|prefix| {
            path.strip_prefix(*prefix)
                .is_some_and(|v| v.len() == 1 && v.as_bytes()[0].is_ascii_digit())
        })
        || path.strip_prefix("/dev/dri/renderD").is_some_and(|v| {
            v.len() == 3 && v.parse::<u16>().is_ok_and(|n| (128..136).contains(&n))
        })
}

fn proxy_reasons(service: &Value, roots: &BTreeSet<&str>) -> Vec<String> {
    let mut reasons = Vec::new();
    for volume in items(&service["volumes"]) {
        let source = string(&volume["source"]);
        if volume["type"] == "bind" && source.starts_with('/') && !roots.contains(source) {
            reasons.push(format!("the host folder {source}"));
        }
    }
    for device in items(&service["devices"]) {
        let path = device
            .as_str()
            .map(|d| d.split(':').next().unwrap_or_default())
            .unwrap_or_else(|| string(&device["source"]));
        if !allowed_device(path) {
            reasons.push(format!("the device {path}"));
        }
    }
    let gpus = &service["gpus"];
    if !string(gpus).is_empty()
        || items(gpus).next().is_some()
        || items(&service["deploy"]["resources"]["reservations"]["devices"])
            .next()
            .is_some()
    {
        reasons.push("a GPU request".into());
    }
    if service["privileged"] == true {
        reasons.push("privileged mode".into());
    }
    let caps: BTreeSet<_> = items(&service["cap_add"])
        .map(|cap| {
            let name = string(cap).to_ascii_uppercase();
            name.strip_prefix("CAP_").unwrap_or(&name).to_string()
        })
        .filter(|cap| !matches!(cap.as_str(), "NET_ADMIN" | "NET_RAW" | "SETUID" | "SETGID"))
        .collect();
    if !caps.is_empty() {
        reasons.push(format!(
            "the capabilities {}",
            caps.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    for (key, label) in [
        ("pid", "PID"),
        ("ipc", "IPC"),
        ("userns_mode", "user"),
        ("cgroup", "cgroup"),
    ] {
        if string(&service[key]).starts_with("host") {
            reasons.push(format!("the {label} namespace of the host"));
        }
    }
    let opts: Vec<_> = items(&service["security_opt"])
        .map(|o| string(o).replace('=', ":").replace(' ', ""))
        .collect();
    if !opts
        .iter()
        .any(|o| matches!(o.as_str(), "no-new-privileges" | "no-new-privileges:true"))
    {
        reasons.push("running without no-new-privileges".into());
    }
    reasons.extend(opts.into_iter().filter(|o| {
        matches!(
            o.as_str(),
            "seccomp:unconfined" | "apparmor:unconfined" | "systempaths:unconfined"
        )
    }));
    let runtime = string(&service["runtime"]);
    if !matches!(
        runtime,
        "" | "runc" | "runsc" | "runsc-hostnet" | "runsc-hostnet-raw"
    ) {
        reasons.push(format!("the {runtime} runtime"));
    }
    reasons
}

fn preflight(f: &Value, services: &[(&str, &Value)]) -> Result<(), Failure> {
    use Failure::*;
    let check = &f["preflight"];
    if let Some(reason) = check["proxy_refusal"].as_str() {
        return Err(Refused(format!("Not updating. {reason}")));
    }
    match string(&check["error"]) {
        "pull" => return Err(Outage("Docker could not pull the update helper image docker:27.5.1-cli@sha256:851f91d241214e7c6db86513b270d58776379aacc5eb9c4a87e5b47115e3065c.".into())),
        "start" => return Err(Outage(START_FAILED.into())),
        "timeout" => return Err(Outage("The update check did not finish; try again.".into())),
        _ => {}
    }
    let code = check["exit_code"].as_i64().unwrap_or(0);
    if code != 0 {
        let stderr = string(&check["stderr"]).trim();
        let detail = if stderr.is_empty() {
            format!("exit {code}")
        } else {
            stderr
                .chars()
                .skip(stderr.chars().count().saturating_sub(600))
                .collect()
        };
        return Err(Refused(format!(
            "Not updating: docker compose rejected the configuration: {detail}"
        )));
    }
    if check["error"] == "unreadable" {
        return Err(Outage(
            "The update check returned unreadable output.".into(),
        ));
    }
    if f["proxy"].is_object() {
        let roots = bind_roots(&f["proxy"]);
        let mut refused = Vec::new();
        for &(name, _) in services {
            let config = &f["resolved"][name];
            if config.is_object() {
                let why = proxy_reasons(config, &roots);
                if !why.is_empty() {
                    refused.push(format!("{name}, which asks for {}", why.join(", ")));
                }
            }
        }
        if !refused.is_empty() {
            return Err(Refused(format!(
                "Not updating: the Docker socket proxy would refuse to recreate {}. Compose would stop halfway. A host folder can be allowed by adding it to CASHPILOT_PROXY_BIND_MOUNTS in the .env next to your compose file; anything else has to go from the CashPilot services in that file, or update by hand: {MANUAL}",
                refused.join("; ")
            )));
        }
    }
    Ok(())
}

#[derive(Debug)]
struct Intent<'a> {
    working_dir: &'a str,
    services: Vec<&'a str>,
    #[cfg(test)]
    downgrade: bool,
}

fn intent(f: &Value) -> Result<Intent<'_>, Failure> {
    use Failure::*;
    if locked(f) {
        return Err(Refused("This server refuses updates from the dashboard because CASHPILOT_UPGRADE_MODE is set on its worker. Update it with your own pipeline. To update it from here, set CASHPILOT_UPGRADE_MODE=managed (or remove it) and recreate the worker.".into()));
    }
    if f["busy"] == true {
        return Err(Refused(BUSY.into()));
    }
    available(f)?;
    let worker = &f["worker"];
    if !worker.is_object() {
        return Err(Refused(format!(
            "The worker cannot identify its own container, so it cannot locate your compose project. Update manually: {MANUAL}"
        )));
    }
    let dir = string(&worker["working_dir"]);
    if dir.is_empty() {
        return Err(Refused("This install is not managed by Docker Compose (no compose labels on the worker container). Update manually with the commands you used to install — for docker run, pull the new image and recreate the cashpilot-ui and cashpilot-worker containers.".into()));
    }
    if !dir.starts_with('/') {
        return Err(Refused(format!(
            "The compose project lives at {dir}, a Windows path the update helper cannot mount (Docker Desktop on Windows). Update from that folder instead: {MANUAL}"
        )));
    }
    let mut live = Vec::new();
    let mine = string(&worker["service"]);
    if !mine.is_empty() {
        live.push((mine, worker));
    }
    let ui = &f["ui"];
    let other = string(&ui["service"]);
    if f["ui_error"].is_null()
        && ui["project"].as_str() == Some(string(&worker["project"]))
        && !other.is_empty()
        && other != mine
    {
        live.push((other, ui));
    }
    if live.is_empty() {
        return Err(Refused(format!(
            "The worker container carries a compose project but no service name label, so the update cannot be scoped safely. Update manually: {MANUAL}"
        )));
    }
    let files: Vec<_> = string(&worker["env_files"])
        .split(',')
        .filter(|s| !s.is_empty())
        .collect();
    if files.iter().any(|path| !path.starts_with('/')) {
        return Err(Refused(format!(
            "This install reads its settings from {}, a path the update helper cannot mount. Update from your compose folder instead: {MANUAL}",
            files.join(", ")
        )));
    }
    check_project(&f["proxy"], dir, &files)?;
    match string(&f["updater_status"]) {
        "running" => return Err(Refused(BUSY.into())),
        "error" => return Err(Outage(START_FAILED.into())),
        _ => {}
    }
    preflight(f, &live)?;
    check_ports(&live, &f["resolved"], &files)?;
    let image = string(&f["resolved"][mine]["image"]);
    let downgrade = !mine.is_empty() && may_predate_records(image, string(&f["version"]));
    if downgrade {
        let pending = if f["records_unreadable"] == true {
            vec![".proxied_moves", ".proxied_tunnel_promotions"]
        } else {
            items(&f["pending"]).filter_map(Value::as_str).collect()
        };
        if !pending.is_empty() {
            return Err(Refused(format!(
                "Not updating to {image}: that version cannot finish the copy moves and tunnel changes this worker has half done ({}). Wait until they finish, or retry the Start or deploy that began them, then update again.",
                pending.join(", ")
            )));
        }
    }
    Ok(Intent {
        working_dir: dir,
        services: live.into_iter().map(|(name, _)| name).collect(),
        #[cfg(test)]
        downgrade,
    })
}

async fn update(Extension(Fixture(fixture)): Extension<Fixture>) -> Result<Json<Value>, Failure> {
    let f = &fixture["updates"];
    let plan = intent(f)?;
    let helper = &f["helper"];
    if helper["status_code"] == 409 {
        return Err(Failure::Refused(
            "An update is already running (the helper name is in use).".into(),
        ));
    }
    if let Some(reason) = helper["proxy_refusal"].as_str() {
        return Err(Failure::Refused(format!("Not updating. {reason}")));
    }
    if helper["status_code"]
        .as_u64()
        .is_some_and(|code| code >= 400)
    {
        return Err(Failure::Outage(START_FAILED.into()));
    }
    let id: String = helper["id"]
        .as_str()
        .unwrap_or("000000000000")
        .chars()
        .take(12)
        .collect();
    Ok(Json(
        json!({"status": "updating", "updater_id": id, "working_dir": plan.working_dir, "services": plan.services}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_allow_one_prefix_and_up_to_nine_ascii_digits_per_part() {
        assert_eq!(
            release_tuple(" v01.999999999.0 "),
            Some(vec![1, 999_999_999, 0])
        );
        for invalid in [
            "",
            "dev",
            "latest",
            "vv1.2",
            "V1",
            ".1",
            "1.",
            "1..2",
            "1.2-rc1",
            "3.4.²",
            "٣",
            "+1",
            "1000000000",
        ] {
            assert_eq!(release_tuple(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn comparison_pads_with_zero_and_compares_numbers() {
        assert!(is_newer(&[1, 10], &[1, 9, 9]));
        assert!(is_newer(&[1, 35, 2], &[1, 35]));
        assert!(!is_newer(&[1, 35], &[1, 35, 0]));
        assert!(!is_newer(&[1, 35, 0], &[1, 35]));
        assert!(!is_newer(&[1, 34, 9], &[1, 35]));
    }

    #[test]
    fn version_aliases_observe_running_release_and_ignore_registry_port_and_digest() {
        for (tag, current, risk) in [
            ("3", "3.5.0", false),
            ("3.4", "3.4.2", false),
            ("4", "3.4.0", false),
            ("3.5", "dev", false),
            ("3", "3.4.0", true),
            ("3.4", "3.5.0", true),
            ("3", "unknown", true),
            ("2", "3.5.0", true),
            ("3.3", "3.5.0", true),
            ("3.4.0.0", "3.5.0", true),
            ("3.4.0.1", "3.5.0", false),
            ("dev", "3.5.0", false),
            ("3.4.0-rc1", "3.5.0", false),
        ] {
            assert_eq!(
                may_predate_records(&format!("registry:5000/worker:{tag}@sha256:abc"), current),
                risk,
                "{tag} with {current}"
            );
        }
        assert!(!may_predate_records("registry:3/worker@sha256:2", "dev"));
    }

    #[test]
    fn only_a_scoped_eligible_intent_can_carry_the_downgrade_flag() {
        let mut f = json!({
            "worker":{"service":"w","working_dir":"/fake","project":"p"},
            "ui":{"service":"other","project":"q"},
            "resolved":{"w":{"image":"worker:3.4.0"}}
        });
        let plan = intent(&f).unwrap();
        assert!(plan.downgrade);
        assert_eq!(plan.services, ["w"]);
        f["pending"] = json!(["move"]);
        assert!(matches!(intent(&f), Err(Failure::Refused(_))));
        f["resolved"]["w"]["image"] = json!("worker:3.4.1");
        assert!(!intent(&f).unwrap().downgrade);
    }
}
