//! HTTP envelopes for synthetic worker observations only. See isolation.md.
use std::collections::BTreeSet;

use axum::{
    Extension, Json, Router,
    body::Bytes,
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::Fixture;

pub fn routes() -> Router {
    Router::new()
        .route("/api/runtimes", get(runtimes))
        .route("/api/secure-vm/selftest", post(selftest))
        .route("/api/isolation-check", post(isolation_check))
        .route("/api/layers/gvisor-check", post(gvisor_check))
        .route("/api/isolation", post(enable))
        .route("/api/proxy-test", post(proxy_test))
}

type Reply = (StatusCode, Json<Value>);

fn error(status: StatusCode, detail: impl Into<Value>) -> Reply {
    let detail: Value = detail.into();
    (status, Json(json!({"detail": detail})))
}

const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const DAEMON: &str = "The Docker daemon is not answering.";
const NETWORK: &str = "cashpilot-isolated";

async fn runtimes(Extension(Fixture(fixture)): Extension<Fixture>) -> Reply {
    let input = &fixture["isolation"];
    let Ok(available) = BTreeSet::<String>::deserialize(&input["runtimes"]) else {
        return error(UNAVAILABLE, DAEMON);
    };
    let default = input["default_runtime"].as_str().filter(|s| !s.is_empty());
    (
        StatusCode::OK,
        Json(json!({
            "available": available, "default": default, "supported": false,
            "note": "Selecting a non-default runtime is an advanced, unsupported choice. It is not a hardening recommendation — see the docs for why."
        })),
    )
}

async fn selftest(Extension(Fixture(fixture)): Extension<Fixture>) -> Reply {
    let vm = &fixture["isolation"]["selftest"];
    // The harness supplies the additional eligibility decision, never key material.
    if vm["confirmed_worker"] != true {
        return error(
            StatusCode::UNAUTHORIZED,
            "Only this worker's own key can ask for a self-test",
        );
    }
    if vm["secure_vm"] != true {
        return error(StatusCode::NOT_FOUND, "This worker is not a Secure VM");
    }
    if vm["accepted"] != true {
        let reason = vm["strerror"].as_str().unwrap_or("Input/output error");
        return error(UNAVAILABLE, format!("Could not ask the host: {reason}"));
    }
    (StatusCode::OK, Json(json!({"status":"asked"})))
}

fn check_error(name: &str, busy: bool) -> Reply {
    let (status, suffix, message) = match (name, busy) {
        ("isolation", true) => (
            StatusCode::CONFLICT,
            "busy",
            "An isolation check is already running on this worker.",
        ),
        ("gvisor", true) => (
            StatusCode::CONFLICT,
            "busy",
            "A gVisor check is already running on this worker.",
        ),
        ("isolation", false) => (
            UNAVAILABLE,
            "unavailable",
            "The worker's Docker daemon did not answer, so it cannot run the check.",
        ),
        _ => (
            UNAVAILABLE,
            "unavailable",
            "The worker's Docker daemon did not answer, so it cannot run the gVisor check.",
        ),
    };
    error(
        status,
        json!({"error":format!("{name}_check_{suffix}"), "message":message}),
    )
}

#[derive(Deserialize, serde::Serialize)]
struct Finding {
    kind: String,
    exposure: bool,
    detail: String,
    docs: String,
}

async fn isolation_check(Extension(Fixture(fixture)): Extension<Fixture>) -> Reply {
    let check = &fixture["isolation"]["check"];
    if check["busy"] == true {
        return check_error("isolation", true);
    }
    let Ok(findings) = Vec::<Finding>::deserialize(&check["findings"]) else {
        return check_error("isolation", false);
    };
    let reason = check["reason"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(if check["complete"] == true {
            ""
        } else {
            "The probe on the earner side returned an incomplete answer."
        });
    // Positive evidence of exposure still counts when the rest was inconclusive.
    let status = if findings.iter().any(|finding| finding.exposure) {
        "exposed"
    } else if reason.is_empty() {
        "isolated"
    } else {
        "could_not_test"
    };
    (
        StatusCode::OK,
        Json(json!({
            "status":status, "tested_from":null, "groups":[], "internet":null,
            "not_answering_from_host":[], "addresses_left_out":[], "findings":findings,
            "mode":check["mode"].as_str().unwrap_or("legacy"), "fence":null,
            "node_firewall":null, "leftover_probes":[], "reason":reason
        })),
    )
}

#[derive(Deserialize)]
struct RuntimeObservation {
    name: String,
    kernel: Option<bool>,
    dns: Option<bool>,
    kernel_why: Option<String>,
    dns_why: Option<String>,
    error: Option<String>,
}

async fn gvisor_check(Extension(Fixture(fixture)): Extension<Fixture>) -> Reply {
    let check = &fixture["isolation"]["gvisor"];
    if check["busy"] == true {
        return check_error("gvisor", true);
    }
    let Ok(observations) = Vec::<RuntimeObservation>::deserialize(&check["observations"]) else {
        return check_error("gvisor", false);
    };
    let mut rows = Vec::new();
    let mut passed = true;
    for observation in observations {
        let name = observation.name;
        match (observation.error, observation.kernel, observation.dns) {
            (None, Some(kernel), Some(dns)) => {
                passed &= kernel && dns;
                rows.push(json!({"name":name,"kernel":kernel,"dns":dns,
                    "kernel_why":observation.kernel_why.unwrap_or_default(),
                    "dns_why":observation.dns_why.unwrap_or_default()}));
            }
            (failure, _, _) => {
                passed = false;
                rows.push(json!({"name":name,"kernel":false,"dns":false,
                    "error":failure.as_deref().unwrap_or("Incomplete observation")}));
            }
        }
    }
    let (state, message) = if rows.is_empty() {
        (
            "not_installed",
            "Docker on this host has no gVisor runtime registered.",
        )
    } else if passed {
        (
            "green",
            "Every earner that runs under gVisor here gets gVisor's kernel, and its name lookups work.",
        )
    } else {
        (
            "red",
            "gVisor is not protecting the earners correctly on this host; see each runtime below.",
        )
    };
    (
        StatusCode::OK,
        Json(json!({
            "state":state,"message":message,"runtimes":rows,
            "checked_at":check["checked_at"].as_str().unwrap_or("1970-01-01T00:00:00+00:00"),
            "network":check["network"].as_str().filter(|n| !n.is_empty()).unwrap_or("bridge")
        })),
    )
}

#[derive(Deserialize)]
struct Outside {
    name: String,
    #[serde(default)]
    running: bool,
    #[serde(default)]
    restarting: bool,
    #[serde(default)]
    status: Option<String>,
}

/// Combined operator name list: restarting earners first, then stopped earners (#1414).
pub fn operator_outside_names(restarting: &[String], stopped: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(restarting.len() + stopped.len());
    out.extend(restarting.iter().cloned());
    out.extend(stopped.iter().cloned());
    out
}

async fn enable(Extension(Fixture(fixture)): Extension<Fixture>, body: Bytes) -> Reply {
    let request = serde_json::from_slice::<Value>(&body).unwrap_or_default();
    if request["enable"] != true {
        return error(
            StatusCode::BAD_REQUEST,
            "Isolation is turned off with CASHPILOT_ISOLATION=off on the worker, not from the dashboard.",
        );
    }
    let enable = &fixture["isolation"]["enable"];
    if let Some(detail) = enable["conflict"]
        .as_str()
        .or_else(|| enable["runtime_error"].as_str())
    {
        return error(StatusCode::CONFLICT, detail);
    }
    let unavailable = || error(UNAVAILABLE, "The worker's Docker daemon did not answer.");
    if enable["applied"] != true {
        return unavailable();
    }
    let Ok(outside) = Vec::<Outside>::deserialize(&enable["outside"]) else {
        return unavailable();
    };
    let (mut running, mut restarting, mut stopped) =
        (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for earner in outside {
        // Match `app/lan_fence.py:1732-1734`: check container `status` first,
        // falling back to boolean flags only when `status` is absent.
        match earner.status.as_deref().filter(|s| !s.is_empty()) {
            Some(status) if status.eq_ignore_ascii_case("running") => {
                running.insert(earner.name);
            }
            Some(status) if status.eq_ignore_ascii_case("restarting") => {
                restarting.insert(earner.name);
            }
            Some(_) => {
                // `paused` and all other non-running states count as stopped (Python never pauses earners).
                stopped.insert(earner.name);
            }
            None => {
                if earner.restarting {
                    restarting.insert(earner.name);
                } else if earner.running {
                    running.insert(earner.name);
                } else {
                    stopped.insert(earner.name);
                }
            }
        }
    }
    restarting.retain(|name| !running.contains(name));
    stopped.retain(|name| !running.contains(name) && !restarting.contains(name));
    (
        StatusCode::OK,
        Json(json!({
            "mode":"on", "network":NETWORK, "earners_outside":running,
            "earners_outside_restarting":restarting, "earners_outside_stopped":stopped,
            "fence":{"state":"applied","backend":enable["backend"].as_str(),"error":"",
                     "applied_at":enable["applied_at"].as_f64()},
            "guard":{}, "unfenced":[]
        })),
    )
}

// Where Python 3.13's json decoder reports the first syntax error, in
// characters from the start of the body, or None for a document it accepts.
// FastAPI uses that offset in its json_invalid location.
fn json_error(text: &[char]) -> Option<usize> {
    fn ws(s: &[char], mut i: usize) -> usize {
        while matches!(s.get(i), Some(' ' | '\t' | '\n' | '\r')) {
            i += 1;
        }
        i
    }
    fn digits(s: &[char], mut i: usize) -> usize {
        while s.get(i).is_some_and(char::is_ascii_digit) {
            i += 1;
        }
        i
    }
    // The end of the string whose opening quote is at `quote`.
    fn string(s: &[char], quote: usize) -> Result<usize, usize> {
        let mut i = quote + 1;
        loop {
            match s.get(i) {
                None => return Err(quote),
                Some('"') => return Ok(i + 1),
                Some(c) if (*c as u32) < 0x20 => return Err(i),
                Some('\\') => match s.get(i + 1) {
                    None => return Err(quote),
                    Some('"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') => i += 2,
                    Some('u') => {
                        let hex = |at: usize| s[at..at + 4].iter().all(char::is_ascii_hexdigit);
                        if i + 6 > s.len() {
                            return Err(i + 1);
                        }
                        if !hex(i + 2) {
                            return Err(i + 1);
                        }
                        let unit = s[i + 2..i + 6].iter().collect::<String>();
                        let high = u16::from_str_radix(&unit, 16)
                            .is_ok_and(|u| (0xD800..0xDC00).contains(&u));
                        i += 6;
                        if high && i + 6 < s.len() && s[i] == '\\' && s[i + 1] == 'u' {
                            if !hex(i + 2) {
                                return Err(i + 1);
                            }
                            let unit = s[i + 2..i + 6].iter().collect::<String>();
                            if u16::from_str_radix(&unit, 16)
                                .is_ok_and(|u| (0xDC00..0xE000).contains(&u))
                            {
                                i += 6;
                            }
                        }
                    }
                    Some(_) => return Err(i),
                },
                Some(_) => i += 1,
            }
        }
    }
    fn value(s: &[char], i: usize, depth: usize) -> Result<usize, usize> {
        let word = |w: &str| s[i..].iter().take(w.chars().count()).copied().eq(w.chars());
        match s.get(i) {
            Some('"') => string(s, i),
            Some('{') if depth < 128 => object(s, i + 1, depth + 1),
            Some('[') if depth < 128 => array(s, i + 1, depth + 1),
            // Deeper than serde_json reads: the caller defers to it.
            Some('{' | '[') => Err(usize::MAX),
            Some('n') if word("null") => Ok(i + 4),
            Some('t') if word("true") => Ok(i + 4),
            Some('f') if word("false") => Ok(i + 5),
            Some('N') if word("NaN") => Ok(i + 3),
            Some('I') if word("Infinity") => Ok(i + 8),
            Some('-') if word("-Infinity") => Ok(i + 9),
            _ => {
                let mut end = if s.get(i) == Some(&'-') { i + 1 } else { i };
                end = match s.get(end) {
                    Some('0') => end + 1,
                    Some('1'..='9') => digits(s, end + 1),
                    _ => return Err(i),
                };
                if s.get(end) == Some(&'.') && s.get(end + 1).is_some_and(char::is_ascii_digit) {
                    end = digits(s, end + 1);
                }
                if matches!(s.get(end), Some('e' | 'E')) {
                    let sign = usize::from(matches!(s.get(end + 1), Some('+' | '-')));
                    let after = digits(s, end + 1 + sign);
                    if after > end + 1 + sign {
                        end = after;
                    }
                }
                Ok(end)
            }
        }
    }
    fn object(s: &[char], i: usize, depth: usize) -> Result<usize, usize> {
        let mut i = ws(s, i);
        if s.get(i) == Some(&'}') {
            return Ok(i + 1);
        }
        loop {
            if s.get(i) != Some(&'"') {
                return Err(i);
            }
            i = ws(s, string(s, i)?);
            if s.get(i) != Some(&':') {
                return Err(i);
            }
            i = ws(s, value(s, ws(s, i + 1), depth)?);
            match s.get(i) {
                Some('}') => return Ok(i + 1),
                Some(',') => {}
                _ => return Err(i),
            }
            let comma = i;
            i = ws(s, i + 1);
            if s.get(i) == Some(&'}') {
                return Err(comma);
            }
        }
    }
    fn array(s: &[char], i: usize, depth: usize) -> Result<usize, usize> {
        let mut i = ws(s, i);
        if s.get(i) == Some(&']') {
            return Ok(i + 1);
        }
        loop {
            i = ws(s, value(s, i, depth)?);
            match s.get(i) {
                Some(']') => return Ok(i + 1),
                Some(',') => {}
                _ => return Err(i),
            }
            let comma = i;
            i = ws(s, i + 1);
            if s.get(i) == Some(&']') {
                return Err(comma);
            }
        }
    }
    match value(text, ws(text, 0), 0) {
        Err(usize::MAX) => None,
        Err(at) => Some(at),
        Ok(end) => Some(ws(text, end)).filter(|&at| at != text.len()),
    }
}

// pydantic's lax checks of each ProxySpec field, in declaration order. A
// rejected value is never echoed.
pub fn proxy_errors(proxy: &serde_json::Map<String, Value>) -> Vec<Value> {
    let mut errors = vec![];
    let mut fail = |field: &str, kind: &str, message: &str| {
        errors.push(json!({"loc":["body","proxy",field],"type":kind,"msg":message}));
    };
    const STRING: &str = "Input should be a valid string";
    for field in [
        "kind",
        "host",
        "port",
        "username",
        "password",
        "auth_key",
        "exit_node",
        "login_server",
        "wg_config",
    ] {
        let secret = matches!(field, "username" | "password" | "auth_key" | "wg_config");
        match (field, proxy.get(field)) {
            ("kind", None) => fail(field, "missing", "Field required"),
            (_, None | Some(Value::String(_))) => {}
            (_, Some(Value::Null)) if secret => {}
            ("port", Some(Value::Bool(_))) => {}
            ("port", Some(Value::Number(n))) => {
                if n.as_f64().is_some_and(|f| f.fract() != 0.0) {
                    fail(
                        field,
                        "int_from_float",
                        "Input should be a valid integer, got a number with a fractional part",
                    );
                }
            }
            ("port", Some(_)) => fail(field, "int_type", "Input should be a valid integer"),
            _ => fail(field, "string_type", STRING),
        }
        if let ("port", Some(Value::String(text))) = (field, proxy.get(field))
            && crate::lifecycle::int_text(text).is_none()
        {
            fail(
                field,
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
            );
        }
    }
    errors
}

fn invalid(loc: Value, kind: &str, message: &str) -> Reply {
    error(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!([{"loc":loc,"type":kind,"msg":message}]),
    )
}

async fn proxy_test(Extension(Fixture(fixture)): Extension<Fixture>, body: Bytes) -> Reply {
    if body.is_empty() || body.trim_ascii() == b"null" {
        return invalid(json!(["body"]), "missing", "Field required");
    }
    let json_invalid = |position: usize| {
        invalid(
            json!(["body", position]),
            "json_invalid",
            "JSON decode error",
        )
    };
    if let Ok(text) = std::str::from_utf8(&body)
        && let Some(position) = json_error(&text.chars().collect::<Vec<_>>())
    {
        return json_invalid(position);
    }
    let request = match serde_json::from_slice::<Value>(&body) {
        Ok(request) => request,
        // A document Python accepts that serde_json does not (NaN, an
        // exponent past f64, a lone surrogate escape, deep nesting).
        Err(err) => {
            let line_start: usize = body
                .split(|&b| b == b'\n')
                .take(err.line().saturating_sub(1))
                .map(|line| line.len() + 1)
                .sum();
            let at = (line_start + err.column().saturating_sub(1)).min(body.len());
            return json_invalid(String::from_utf8_lossy(&body[..at]).chars().count());
        }
    };
    let Some(request) = request.as_object() else {
        return invalid(
            json!(["body"]),
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        );
    };
    let proxy = match request.get("proxy") {
        None => return invalid(json!(["body", "proxy"]), "missing", "Field required"),
        Some(Value::Object(proxy)) => proxy,
        Some(_) => {
            return invalid(
                json!(["body", "proxy"]),
                "model_attributes_type",
                "Input should be a valid dictionary or object to extract fields from",
            );
        }
    };
    let errors = proxy_errors(proxy);
    if !errors.is_empty() {
        return error(StatusCode::UNPROCESSABLE_ENTITY, errors);
    }
    let observation = &fixture["isolation"]["proxy_test"];
    match observation["outcome"].as_str() {
        Some("invalid") => error(
            StatusCode::BAD_REQUEST,
            "A proxy needs a host name or IPv4 address and a port",
        ),
        Some("non_public") => error(
            StatusCode::CONFLICT,
            "The tunnel came up, but its exit address is not a public IP",
        ),
        Some("failed") => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The proxied copy operation failed",
        ),
        // Fixed synthetic sample from test_proxy_tunnel.py. No caller-supplied
        // address can be promoted to an approved exit.
        Some("distinct_public") => (
            StatusCode::OK,
            Json(json!({
                "exit_ip":"93.184.215.14", "country":observation["country"].as_str().unwrap_or(""),
                "ms":observation["ms"].as_u64()
            })),
        ),
        _ => error(UNAVAILABLE, DAEMON),
    }
}
