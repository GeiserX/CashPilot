//! Stateless dry-run adapter for the worker's direct deploy endpoints.
//! See deployment.md for the external observations under Fixture["deployment"].

use std::collections::{BTreeSet, HashMap};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, Query},
    http::{StatusCode, Uri},
    routing::{get, post},
};
use serde_json::{Value, json};

pub fn routes() -> Router {
    Router::new()
        .route("/api/containers/{slug}/deploy", post(deploy))
        .route(
            "/api/containers/{slug}/deploy-checked",
            get(inventory).post(deploy),
        )
}

type Refusal = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, Refusal>;

fn refuse(status: StatusCode, detail: impl Into<Value>) -> Refusal {
    let detail: Value = detail.into();
    (status, Json(json!({"detail": detail})))
}

fn bad(detail: impl Into<Value>) -> Refusal {
    refuse(StatusCode::BAD_REQUEST, detail)
}

fn forbidden(detail: impl Into<Value>) -> Refusal {
    refuse(StatusCode::FORBIDDEN, detail)
}

fn conflict(detail: impl Into<Value>) -> Refusal {
    refuse(StatusCode::CONFLICT, detail)
}

fn invalid(errors: Vec<Value>) -> Refusal {
    refuse(StatusCode::UNPROCESSABLE_ENTITY, Value::Array(errors))
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn integer(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)),
        Value::String(s) => {
            let text = s.trim();
            let whole = match text.split_once('.') {
                Some((whole, fraction))
                    if !fraction.is_empty() && fraction.bytes().all(|b| b == b'0') =>
                {
                    whole
                }
                _ => text,
            };
            match whole.parse::<i64>() {
                Ok(n) => Some(n),
                Err(e) => match e.kind() {
                    std::num::IntErrorKind::PosOverflow => Some(i64::MAX),
                    std::num::IntErrorKind::NegOverflow => Some(i64::MIN),
                    _ => None,
                },
            }
        }
        _ => None,
    }
}

fn boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Number(n) if n.as_f64() == Some(0.0) => Some(false),
        Value::Number(n) if n.as_f64() == Some(1.0) => Some(true),
        Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "1" | "yes" | "true" | "y" | "t" | "on" => Some(true),
            "0" | "no" | "false" | "n" | "f" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn int_error(loc: Value, value: &Value) -> Value {
    let (kind, msg) = match value {
        Value::String(_) => (
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        ),
        Value::Number(_) => (
            "int_from_float",
            "Input should be a valid integer, got a number with a fractional part",
        ),
        _ => ("int_type", "Input should be a valid integer"),
    };
    json!({"type":kind,"loc":loc,"msg":msg,"input":value})
}

fn check_instance(n: i64) -> Result<(), Refusal> {
    if !(1..=10).contains(&n) {
        return Err(bad("instance must be between 1 and 10"));
    }
    Ok(())
}

fn target<'a>(obs: &'a Value, slug: &str, instance: i64) -> Result<&'a str, Refusal> {
    if obs["lookup_failed"] == true {
        return Err(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "Could not look up the deploy container in Docker.",
        ));
    }
    Ok(obs["targets"][slug][instance.to_string()]
        .as_str()
        .unwrap_or("none"))
}

async fn inventory(
    Path(slug): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    Extension(crate::Fixture(fixture)): Extension<crate::Fixture>,
) -> Reply {
    let instance = match query.get("instance") {
        Some(s) => {
            let input = json!(s);
            integer(&input)
                .ok_or_else(|| invalid(vec![int_error(json!(["query", "instance"]), &input)]))?
        }
        None => 1,
    };
    check_instance(instance)?;
    let current = target(&fixture["deployment"], &slug, instance)?;
    Ok(Json(
        json!({"exists":current != "none", "expected_container":current}),
    ))
}

fn issue(loc: Value, input: &Value, kind: &str, msg: &str) -> Value {
    json!({"loc":loc,"type":kind,"msg":msg,"input":input})
}

fn check_string(errors: &mut Vec<Value>, loc: Value, input: &Value) {
    if !input.is_string() {
        errors.push(issue(
            loc,
            input,
            "string_type",
            "Input should be a valid string",
        ));
    }
}

fn check_port(errors: &mut Vec<Value>, key: &str, value: &Value) {
    // The model accepts an integer, one (address, port) pair, or a list of pairs.
    let pair = |entry: &Value| {
        matches!(entry.as_array().map(Vec::as_slice),
        Some([host, port]) if host.is_string() && integer(port).is_some())
    };
    if integer(value).is_some()
        || pair(value)
        || value.as_array().is_some_and(|a| a.iter().all(pair))
    {
        return;
    }
    errors.push(int_error(json!(["body", "ports", key, "int"]), value));
    let tuple = "tuple[str, int]";
    let list = "list[tuple[str, int]]";
    let Some(items) = value.as_array() else {
        errors.push(issue(
            json!(["body", "ports", key, tuple]),
            value,
            "tuple_type",
            "Input should be a valid tuple",
        ));
        errors.push(issue(
            json!(["body", "ports", key, list]),
            value,
            "list_type",
            "Input should be a valid list",
        ));
        return;
    };
    let mut check_pair = |mut loc: Vec<Value>, item: &Value| {
        let Some(parts) = item.as_array() else {
            errors.push(issue(
                json!(loc),
                item,
                "tuple_type",
                "Input should be a valid tuple",
            ));
            return;
        };
        if parts.len() > 2 {
            let mut error = issue(
                json!(loc),
                item,
                "too_long",
                &format!(
                    "Tuple should have at most 2 items after validation, not {}",
                    parts.len()
                ),
            );
            error["ctx"] = json!({"field_type":"Tuple","max_length":2,"actual_length":parts.len()});
            errors.push(error);
            return;
        }
        for i in 0..2 {
            loc.push(json!(i));
            match parts.get(i) {
                None => errors.push(issue(json!(loc), item, "missing", "Field required")),
                Some(v) if i == 0 => check_string(errors, json!(loc), v),
                Some(v) if integer(v).is_none() => errors.push(int_error(json!(loc), v)),
                _ => {}
            }
            loc.pop();
        }
    };
    check_pair(
        vec![json!("body"), json!("ports"), json!(key), json!(tuple)],
        value,
    );
    for (i, item) in items.iter().enumerate() {
        check_pair(
            vec![
                json!("body"),
                json!("ports"),
                json!(key),
                json!(list),
                json!(i),
            ],
            item,
        );
    }
}

fn check_fields(body: &Value, errors: &mut Vec<Value>) {
    if let Some(image) = body.get("image") {
        check_string(errors, json!(["body", "image"]), image);
    } else {
        errors.push(issue(
            json!(["body", "image"]),
            body,
            "missing",
            "Field required",
        ));
    }
    for field in ["env", "ports", "volumes", "labels"] {
        let Some(value) = body.get(field) else {
            continue;
        };
        let Some(map) = value.as_object() else {
            errors.push(issue(
                json!(["body", field]),
                value,
                "dict_type",
                "Input should be a valid dictionary",
            ));
            continue;
        };
        for (key, entry) in map {
            match field {
                "ports" => check_port(errors, key, entry),
                "volumes" => {
                    if let Some(bind) = entry.as_object() {
                        for (part, v) in bind {
                            check_string(errors, json!(["body", field, key, part]), v);
                        }
                    } else {
                        errors.push(issue(
                            json!(["body", field, key]),
                            entry,
                            "dict_type",
                            "Input should be a valid dictionary",
                        ));
                    }
                }
                _ => check_string(errors, json!(["body", field, key]), entry),
            }
        }
    }
    for field in ["moved_mounts", "cap_add", "devices"] {
        let Some(value) = body.get(field) else {
            continue;
        };
        if value.is_null() && field != "moved_mounts" {
            continue;
        }
        if let Some(items) = value.as_array() {
            for (i, v) in items.iter().enumerate() {
                check_string(errors, json!(["body", field, i]), v);
            }
        } else {
            errors.push(issue(
                json!(["body", field]),
                value,
                "list_type",
                "Input should be a valid list",
            ));
        }
    }
    for field in [
        "network_mode",
        "command",
        "hostname",
        "runtime",
        "runtime_choice",
        "approval",
        "route_approval",
        "expected_container",
    ] {
        if let Some(value) = body
            .get(field)
            .filter(|v| !v.is_null() || field == "expected_container")
        {
            check_string(errors, json!(["body", field]), value);
        }
    }
    if let Some(value) = body.get("privileged").filter(|v| boolean(v).is_none()) {
        let (kind, msg) = if value.is_string() || value.is_number() {
            (
                "bool_parsing",
                "Input should be a valid boolean, unable to interpret input",
            )
        } else {
            ("bool_type", "Input should be a valid boolean")
        };
        errors.push(issue(json!(["body", "privileged"]), value, kind, msg));
    }
    let resources = &body["resources"];
    if !resources.is_null() && !resources.is_object() {
        errors.push(issue(
            json!(["body", "resources"]),
            resources,
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        ));
    }
    for field in ["mem_limit", "mem_reservation"] {
        if !resources[field].is_null() {
            check_string(
                errors,
                json!(["body", "resources", field]),
                &resources[field],
            );
        }
    }
    for field in ["oom_score_adj", "cpu_shares"] {
        if !resources[field].is_null() && integer(&resources[field]).is_none() {
            errors.push(int_error(
                json!(["body", "resources", field]),
                &resources[field],
            ));
        }
    }
    for field in ["instance", "settle_seconds"] {
        let Some(v) = body.get(field) else { continue };
        let loc = json!(["body", field]);
        let Some(n) = integer(v) else {
            errors.push(int_error(loc, v));
            continue;
        };
        if field == "settle_seconds" && !(0..=600).contains(&n) {
            let (kind, msg, ctx) = if n < 0 {
                (
                    "greater_than_equal",
                    "Input should be greater than or equal to 0",
                    json!({"ge":0}),
                )
            } else {
                (
                    "less_than_equal",
                    "Input should be less than or equal to 600",
                    json!({"le":600}),
                )
            };
            errors.push(json!({"type":kind,"loc":loc,"input":v,"msg":msg,"ctx":ctx}));
        }
    }
    if let Some(v) = body.get("expect_image") {
        let loc = json!(["body", "expect_image"]);
        if let Some(s) = v.as_str() {
            if !s.is_empty()
                && !s.strip_prefix("sha256:").is_some_and(|s| {
                    s.len() == 64
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
            {
                let pattern = "^(sha256:[0-9a-f]{64})?$";
                errors.push(json!({"type":"string_pattern_mismatch","loc":loc,"input":v,"msg":format!("String should match pattern '{pattern}'"),"ctx":{"pattern":pattern}}));
            }
        } else {
            check_string(errors, loc, v)
        }
    }
    if let Some(value) = body.get("replace_existing").filter(|v| !v.is_boolean()) {
        errors.push(issue(
            json!(["body", "replace_existing"]),
            value,
            "bool_type",
            "Input should be a valid boolean",
        ));
    }
}

fn parse_body(raw: &[u8], legacy: bool) -> Result<Value, Refusal> {
    let mut errors = vec![];
    let body = if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(raw).map_err(|e| {
            let line_start = raw
                .split_inclusive(|b| *b == b'\n')
                .take(e.line().saturating_sub(1))
                .map(<[u8]>::len)
                .sum::<usize>();
            let offset = line_start + e.column().saturating_sub(usize::from(!e.is_eof()));
            let mut error =
                json!({"type":"json_invalid","loc":["body",offset],"msg":"JSON decode error"});
            if !legacy {
                error["input"] = json!({});
                let reason =
                    if e.to_string().contains("key must be a string") || raw.ends_with(b"{") {
                        "Expecting property name enclosed in double quotes"
                    } else {
                        "Expecting value"
                    };
                error["ctx"] = json!({"error":reason});
            }
            invalid(vec![error])
        })?
    };
    if body.is_null() {
        errors.push(issue(json!(["body"]), &body, "missing", "Field required"));
    } else if !body.is_object() {
        errors.push(issue(
            json!(["body"]),
            &body,
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        ));
    } else {
        check_fields(&body, &mut errors);
    }
    if errors.is_empty() {
        return Ok(body);
    }
    // Pydantic reports errors in model declaration order, even when fields
    // of the same shape are checked together above.
    const FIELD_ORDER: &[&str] = &[
        "image",
        "env",
        "ports",
        "volumes",
        "moved_mounts",
        "network_mode",
        "cap_add",
        "devices",
        "privileged",
        "command",
        "hostname",
        "labels",
        "resources",
        "runtime",
        "runtime_choice",
        "instance",
        "approval",
        "route_approval",
        "settle_seconds",
        "expect_image",
        "expected_container",
        "replace_existing",
    ];
    errors.sort_by_key(|err| FIELD_ORDER.iter().position(|f| err["loc"][1] == *f));
    for error in &mut errors {
        // Never include the submitted environment or opaque approval fields.
        let field = error["loc"][1].as_str().unwrap_or("");
        let sensitive = matches!(field, "env" | "approval" | "route_approval" | "wallet_seed")
            || error["input"].as_object().is_some_and(|m| {
                ["env", "approval", "route_approval", "wallet_seed"]
                    .iter()
                    .any(|key| m.contains_key(*key))
            });
        if (legacy || sensitive)
            && let Some(map) = error.as_object_mut()
        {
            map.remove("input");
            map.remove("ctx");
        }
    }
    Err(invalid(errors))
}

fn check_resources(resources: &Value) -> Result<(), Refusal> {
    for field in ["mem_limit", "mem_reservation"] {
        if let Some(value) = resources[field].as_str() {
            let size = value.strip_suffix('\n').unwrap_or(value);
            let digits = size
                .strip_suffix(['b', 'k', 'm', 'g', 'B', 'K', 'M', 'G'])
                .unwrap_or(size);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad(format!(
                    "Invalid {field} '{value}': expected a size like '768m' or '2g'"
                )));
            }
        }
    }
    if let Some(n) = integer(&resources["oom_score_adj"]).filter(|n| !(-1000..=1000).contains(n)) {
        return Err(bad(format!(
            "Invalid oom_score_adj '{n}': must be between -1000 and 1000"
        )));
    }
    if let Some(n) = integer(&resources["cpu_shares"]).filter(|n| !(2..=262144).contains(n)) {
        return Err(bad(format!(
            "Invalid cpu_shares '{n}': must be between 2 and 262144 (Docker's default is 1024)"
        )));
    }
    Ok(())
}

fn check_runtime(spec: &Value, obs: &Value) -> Result<(), Refusal> {
    if let Some(runtime) = spec["runtime"].as_str().filter(|s| !s.is_empty()) {
        if obs.get("runtimes").is_some_and(Value::is_null) {
            return Err(refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "Cannot verify the '{runtime}' runtime — the Docker daemon is not answering."
                ),
            ));
        }
        let available: BTreeSet<_> = if obs.get("runtimes").is_some() {
            strings(&obs["runtimes"]).collect()
        } else {
            BTreeSet::from(["runc"])
        };
        if !available.contains(runtime) {
            let shown = if available.is_empty() {
                "none reported".to_owned()
            } else {
                format!(
                    "[{}]",
                    available
                        .into_iter()
                        .map(|r| format!("'{r}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            return Err(bad(format!(
                "This host's Docker daemon does not provide a '{runtime}' runtime. Available: {shown}."
            )));
        }
    }
    if let Some(choice) = spec["runtime_choice"]
        .as_str()
        .filter(|s| !matches!(*s, "runc" | "gvisor"))
    {
        return Err(bad(format!(
            "runtime_choice is '{choice}'; it takes one of runc, gvisor."
        )));
    }
    Ok(())
}

fn own_volumes(docker: &Value, volumes: &Value, instance: i64) -> bool {
    if docker["volume_per_copy"] != true {
        return false;
    }
    let expected: HashMap<_, _> = strings(&docker["volumes"])
        .filter_map(|mapping| {
            let mut parts = mapping.split(':');
            Some((
                format!("{}-{instance}", parts.next()?),
                parts.next()?.trim_end_matches('/'),
            ))
        })
        .collect();
    volumes.as_object().is_some_and(|map| {
        map.len() == expected.len()
            && map.iter().all(|(key, value)| {
                expected.get(key).is_some_and(|target| {
                    *target == value["bind"].as_str().unwrap_or("").trim_end_matches('/')
                })
            })
    })
}

fn serial(path: &str) -> bool {
    ["/dev/ttyUSB", "/dev/ttyACM"].iter().any(|prefix| {
        path.strip_prefix(*prefix)
            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    })
}

fn blocked_device(raw: &str, tun: bool, allow_serial: bool) -> Option<&str> {
    if raw.is_empty() {
        return Some("<empty>");
    }
    let parts: Vec<_> = raw.split(':').collect();
    if parts.len() > 3 || raw.contains('\0') || raw.chars().any(char::is_whitespace) {
        return Some(raw);
    }
    let host = parts[0];
    if parts
        .iter()
        .take(2)
        .any(|p| p.split('/').any(|part| part == ".."))
    {
        return Some(host);
    }
    if allow_serial && serial(host) {
        return (!(parts.len() == 3
            && parts[1] == host
            && !parts[2].is_empty()
            && parts[2].bytes().all(|b| matches!(b, b'r' | b'w'))))
        .then_some(raw);
    }
    let host = host.trim_end_matches('/');
    if tun && host == "/dev/net/tun" {
        return parts
            .get(1)
            .filter(|p| p.trim_end_matches('/') != "/dev/net/tun")
            .map(|_| raw);
    }
    Some(if host.is_empty() { raw } else { host })
}

fn check_devices(spec: &Value, docker: &Value, instance: i64, name: &str) -> Result<(), Refusal> {
    let tun = strings(&docker["devices"])
        .any(|d| d.split(':').next().unwrap_or("").trim_end_matches('/') == "/dev/net/tun");
    let allow_serial = docker["serial_devices"] == true;
    let blocked: BTreeSet<_> = strings(&spec["devices"])
        .filter_map(|d| blocked_device(d, tun, allow_serial))
        .collect();
    if !blocked.is_empty() {
        return Err(forbidden(format!(
            "Blocked devices: {}",
            blocked.into_iter().collect::<Vec<_>>().join(", ")
        )));
    }
    if allow_serial {
        let mut receivers: Vec<_> = strings(&spec["devices"])
            .filter(|d| serial(d.split(':').next().unwrap_or("")))
            .collect();
        receivers.sort_unstable();
        if receivers.len() > 1 {
            return Err(forbidden(format!(
                "Blocked devices: {}",
                receivers[1..].join(", ")
            )));
        }
        if instance > 1 && !receivers.is_empty() {
            return Err(bad(format!(
                "{name} reads this machine's USB receiver, whose data two copies would split between them."
            )));
        }
        let mapped = receivers
            .first()
            .and_then(|d| d.split(':').next())
            .unwrap_or("");
        let chosen = spec["env"]["SERIAL_DEVICE"].as_str().unwrap_or("");
        if mapped != chosen {
            let mapped = if mapped.is_empty() { "-" } else { mapped };
            let chosen = if chosen.is_empty() { "-" } else { chosen };
            return Err(forbidden(format!(
                "Blocked devices: {mapped} (SERIAL_DEVICE={chosen})"
            )));
        }
    }
    Ok(())
}

// Lexical POSIX paths only. Synthetic realpath observations stand in for symlinks.
fn normalized(path: &str) -> String {
    let mut parts = vec![];
    for part in path.split('/') {
        match part {
            "" | "." => (),
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

fn within(path: &str, parent: &str) -> bool {
    path == parent
        || path
            .strip_prefix(parent.trim_end_matches('/'))
            .is_some_and(|tail| tail.starts_with('/'))
}

fn check_volume(source: &str, obs: &Value) -> Result<(), Refusal> {
    if matches!(
        source,
        "cashpilot-docker-api" | "cashpilot-docker-api-owned"
    ) {
        return Err(forbidden(format!(
            "Volume '{source}' is the worker's Docker socket"
        )));
    }
    if !source.starts_with('/') {
        return Ok(());
    }
    let path = normalized(source);
    if let Some(dir) = obs["compose_dir"]
        .as_str()
        .map(str::trim)
        .filter(|dir| dir.starts_with('/'))
    {
        let key = path.to_lowercase();
        let compose = normalized(dir).to_lowercase();
        if within(&key, &compose) || within(&compose, &key) {
            return Err(forbidden(format!(
                "Volume '{source}' reaches the compose folder (CASHPILOT_COMPOSE_DIR); no service may bind it"
            )));
        }
    }
    if let Some(why) = obs["bind_refusals"][source]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        return Err(forbidden(format!(
            "The worker does not let containers bind {source}: {why}"
        )));
    }
    let real = obs["realpaths"][source].as_str().unwrap_or(&path);
    if strings(&obs["allowed_volume_roots"]).any(|root| within(real, root)) {
        return Ok(());
    }
    let mut components = real.split('/').skip(1);
    let root = components.next().unwrap_or("");
    let system = |root: &str| {
        matches!(
            root,
            "etc"
                | "root"
                | "proc"
                | "sys"
                | "dev"
                | "boot"
                | "usr"
                | "bin"
                | "sbin"
                | "lib"
                | "lib64"
                | "run"
                | "var"
        )
    };
    if system(root)
        || matches!(
            root,
            "" | "home" | "mnt" | "media" | "opt" | "srv" | "data" | "tmp"
        )
    {
        let mut message = format!("Volume mount '{source}' is blocked");
        if !root.is_empty()
            && !system(root)
            && !system(path.split('/').nth(1).unwrap_or(""))
            && components.count() >= 2
        {
            message.push_str(". To allow it, add the path to CASHPILOT_ALLOWED_VOLUME_ROOTS on this worker and restart it");
        }
        return Err(forbidden(message));
    }
    Ok(())
}

fn validate(
    slug: &str,
    spec: &Value,
    obs: &Value,
    instance: i64,
    expected: &str,
) -> Result<(), Refusal> {
    let service = &obs["catalog"][slug];
    let name = service["name"].as_str().unwrap_or(slug);
    let docker = &service["docker"];
    check_runtime(spec, obs)?;
    let mut blocked_env: Vec<_> = spec["env"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .filter(|k| k.to_uppercase().starts_with("NVIDIA_"))
        .map(String::as_str)
        .collect();
    if !blocked_env.is_empty() {
        blocked_env.sort_unstable();
        return Err(forbidden(format!(
            "CashPilot sets the NVIDIA_ variables itself; refused: {}",
            blocked_env.join(", ")
        )));
    }
    check_instance(instance)?;
    let ports = spec["ports"].as_object().map_or(0, |m| m.len());
    if ports > 1024 {
        return Err(bad("At most 1024 ports can be published"));
    }
    let volumes = spec["volumes"].as_object();
    if instance > 1 {
        if ports != 0
            || (volumes.is_some_and(|m| !m.is_empty())
                && !own_volumes(docker, &spec["volumes"], instance))
        {
            return Err(bad(
                "Only services without volumes or published ports can run more than once",
            ));
        }
        if matches!(expected, "" | "none")
            && let Some(key) = service["device_link"]["id_env"]
                .as_str()
                .filter(|s| !s.is_empty())
        {
            let label = docker["env"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|v| v["key"] == key)
                .and_then(|v| v["label"].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(key);
            return Err(bad(format!(
                "{name} knows each device by its {label}, which two copies would share."
            )));
        }
    }
    if boolean(&spec["privileged"]) == Some(true) {
        return Err(forbidden("Privileged containers are not allowed"));
    }
    let allowed: BTreeSet<_> = strings(&docker["cap_add"]).map(str::to_uppercase).collect();
    let blocked: BTreeSet<_> = strings(&spec["cap_add"])
        .map(str::to_uppercase)
        .filter(|cap| !allowed.contains(cap))
        .collect();
    if !blocked.is_empty() {
        return Err(forbidden(format!(
            "Blocked capabilities: {}",
            blocked.into_iter().collect::<Vec<_>>().join(", ")
        )));
    }
    check_devices(spec, docker, instance, name)?;
    let mode = spec["network_mode"].as_str().unwrap_or("");
    if !matches!(mode, "" | "bridge" | "none" | "host") {
        return Err(forbidden(format!("Network mode '{mode}' is not allowed")));
    }
    if mode == "host" && docker["network_mode"] != "host" {
        return Err(forbidden(format!(
            "Network mode 'host' is not allowed for '{slug}'"
        )));
    }
    if docker["fence_gated"] == true {
        let image = &spec["image"];
        if image == ""
            || (image != &docker["image"]
                && !docker["image_by_arch"]
                    .as_object()
                    .is_some_and(|map| map.values().any(|v| v == image)))
        {
            return Err(forbidden(format!(
                "'{slug}' runs only the image this worker's catalog pins"
            )));
        }
        if !matches!(mode, "" | "bridge") {
            return Err(forbidden(format!(
                "'{slug}' runs only on the fenced bridge"
            )));
        }
    }
    let gpu = &obs["gpu"];
    if let Some(msg) = gpu["grant_error"].as_str() {
        return Err(refuse(runtime_status(gpu), msg));
    }
    if gpu["granted"] == true {
        if let Some(fix) = gpu["proxy_fix"].as_str().filter(|s| !s.is_empty()) {
            return Err(conflict(format!(
                "{name} needs this machine's GPU, and the Docker socket proxy would refuse it: {fix} Nothing was deployed."
            )));
        }
        if let Some(problem) = gpu["missing"].as_str().filter(|s| !s.is_empty()) {
            return Err(conflict(format!("{problem} Nothing was deployed.")));
        }
    }
    for source in volumes.into_iter().flat_map(|m| m.keys()) {
        check_volume(source, obs)?;
    }
    check_resources(&spec["resources"])
}

fn approval_checks(slug: &str, spec: &Value, obs: &Value) -> Result<bool, Refusal> {
    // Only the presence of the opaque fields matters. The synthetic verifier's
    // decision is independent of their contents.
    let deviations = strings(&obs["critical_deviations"]).collect::<Vec<_>>();
    for key in ["approval", "route_approval"] {
        if key == "approval" && deviations.is_empty() {
            continue;
        }
        if spec[key].as_str().is_none_or(str::is_empty) {
            if key == "route_approval" {
                return Ok(false);
            }
            let found = deviations.join("; ");
            return Err(forbidden(
                json!({"error":"step_up_required","message":format!("{slug} keeps a wallet or node identity, and this deploy differs from the catalog: {found}. That needs the owner's password. Nothing was deployed.")}),
            ));
        }
        let decision = &obs["checks"][key];
        if decision["accepted"] != true {
            let reason = decision["reason"].as_str().unwrap_or("Approval rejected");
            return Err(forbidden(
                json!({"error":"step_up_rejected","message":format!("{reason}. Nothing was deployed.")}),
            ));
        }
    }
    if let Some(reason) = obs["route_lookup_error"].as_str() {
        return Err(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "Could not check whether {slug} still runs through a proxy on this worker ({reason}); nothing changed"
            ),
        ));
    }
    if let (Some(pid), Some(name)) = (
        obs["routed_copy"]["proxy_id"].as_i64(),
        obs["routed_copy"]["name"].as_str(),
    ) {
        return Err(conflict(format!(
            "{slug} still runs through proxy {pid} on this worker ({name}). Remove that copy first, then deploy it direct; nothing changed"
        )));
    }
    Ok(true)
}

fn target_changed(legacy: bool, spec: &Value, current: &str, obs: &Value) -> Refusal {
    if spec["replace_existing"] == true
        && spec["expected_container"].as_str().unwrap_or("none") == "none"
    {
        return conflict(
            json!({"error":"replace_existing","message":"Update CashPilot-Desktop to confirm the exact container before replacing it.","current_container":current}),
        );
    }
    if legacy && spec.get("expected_container").is_none() {
        let build = obs["version"].as_str().unwrap_or("").trim();
        let version = build.strip_prefix('v').unwrap_or(build);
        let mut parts = version.split('.');
        let shown = if (0..2).all(|_| {
            parts.next().is_some_and(|s| {
                (1..=9).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
            })
        }) {
            format!("CashPilot v{version}")
        } else {
            "a newer CashPilot".to_owned()
        };
        return conflict(format!(
            "This worker runs {shown} and replaces an existing container only when the UI confirms which container it replaces, and this UI is too old to do that. Update the UI, then redeploy. Nothing was changed."
        ));
    }
    conflict(
        json!({"error":"deploy_target_changed","message":"The container on this worker no longer matches the deploy request. Review the current container and use Redeploy to confirm a replacement.","current_container":current}),
    )
}

fn runtime_status(outcome: &Value) -> StatusCode {
    match outcome["status_code"].as_u64() {
        Some(400) => StatusCode::BAD_REQUEST,
        Some(403) => StatusCode::FORBIDDEN,
        Some(503) => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::CONFLICT,
    }
}

// Synthetic diagnostics are already safe text. Suppress HTTP query strings
// before applying the worker's whitespace normalization and character limit.
fn diagnostic(message: &str) -> String {
    let mut result = String::new();
    for chunk in message.split_inclusive(|c: char| c.is_whitespace() || matches!(c, '\'' | '"')) {
        let word = chunk.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '\'' | '"'));
        if let Some((base, _)) = word.split_once('?')
            && !base.contains('#')
            && ["http://", "https://"]
                .iter()
                .any(|scheme| base.to_ascii_lowercase().contains(*scheme))
        {
            result.push_str(base);
            result.push_str("?<redacted>");
            result.push_str(&chunk[word.len()..]);
        } else {
            result.push_str(chunk);
        }
    }
    result
}

fn success(outcome: &Value) -> Json<Value> {
    let id = outcome["container_id"].as_str().unwrap_or("dry-run");
    let mut result = json!({"status":"deployed","container_id":id});
    let update = &outcome["image_update"];
    if let (Some(old), Some(new)) = (update["old_image"].as_str(), update["new_image"].as_str()) {
        result["image_update"] = json!({"old_image":old,"new_image":new,"old_kept":update["old_kept"].as_str().unwrap_or("")});
    }
    let mounts: Vec<_> = outcome["kept_mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let target = entry["target"].as_str()?;
            let kept = entry["kept"].as_str()?;
            let requested = entry["requested"].as_str()?;
            Some(json!({"target":target,"kept":kept,"requested":requested}))
        })
        .collect();
    if !mounts.is_empty() {
        result["kept_mounts"] = Value::Array(mounts);
    }
    if let Some(digest) = outcome["identity_digest"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        result["replaced_identity_digest"] = json!(digest);
    }
    Json(result)
}

fn finish(outcome: &Value) -> Reply {
    let message = outcome["message"].as_str().unwrap_or("");
    let error = match outcome["kind"].as_str().unwrap_or("success") {
        "success" => return Ok(success(outcome)),
        "network" => conflict(message),
        "critical_mount" => forbidden(json!({"error":"critical_volume_mount","message":message})),
        "route" => forbidden(
            json!({"error":outcome["code"].as_str().unwrap_or("route_locked"),"message":message}),
        ),
        "image_update_failed" => {
            let code = match (outcome["restored"] != false, outcome["verified"] != false) {
                (false, true) => "image_update_restore_failed",
                (false, false) => "image_update_restore_failed_unverified",
                (true, false) => "image_update_unverified",
                (true, true) => "image_update_rolled_back",
            };
            conflict(json!({"error":code,"message":diagnostic(message)}))
        }
        "runtime" => refuse(runtime_status(outcome), diagnostic(message)),
        "api_error" => {
            if let Some(reason) = outcome["proxy_refusal"].as_str().filter(|s| !s.is_empty()) {
                forbidden(reason)
            } else {
                let explanation = outcome["explanation"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(message);
                let reason = diagnostic(explanation)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(300)
                    .collect::<String>();
                conflict(format!("Docker refused the container: {reason}"))
            }
        }
        _ => refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Container deployment failed",
        ),
    };
    Err(error)
}

async fn deploy(
    Path(slug): Path<String>,
    uri: Uri,
    Extension(crate::Fixture(fixture)): Extension<crate::Fixture>,
    raw: Bytes,
) -> Reply {
    let obs = &fixture["deployment"];
    let legacy = uri.path().ends_with("/deploy");
    let spec = parse_body(&raw, legacy)?;
    let instance = integer(&spec["instance"]).unwrap_or(1);
    let expected = spec["expected_container"].as_str().unwrap_or("none");
    validate(&slug, &spec, obs, instance, expected)?;
    let leaving = approval_checks(&slug, &spec, obs)?;
    let actual = target(obs, &slug, instance)?;
    if actual != expected {
        return Err(target_changed(legacy, &spec, actual, obs));
    }
    if !leaving && obs["routed"] == true {
        return Err(forbidden(
            json!({"error":"route_locked","message":format!("{slug} runs through a proxy on this worker. Running it from the worker's own IP needs the owner's password. Nothing was deployed.")}),
        ));
    }
    let update = integer(&spec["settle_seconds"]).unwrap_or(0) > 0;
    if update
        && let Some(image_id) = obs["pulled_image"].as_str()
        && spec["expect_image"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id != image_id)
    {
        let image = spec["image"].as_str().unwrap_or("");
        return Err(conflict(format!(
            "The tag {image} moved to another build after the check. Nothing changed; the next check tries it."
        )));
    }
    // A second observation can model a change between the initial lookup and replacement.
    if let Some(current) = obs["rechecked_target"]
        .as_str()
        .filter(|id| *id != expected)
    {
        return Err(target_changed(legacy, &spec, current, obs));
    }
    if update && actual != "none" && obs["running"] == false {
        let suffix = if instance > 1 {
            format!("-{instance}")
        } else {
            String::new()
        };
        return Err(conflict(format!(
            "cashpilot-{slug}{suffix} was stopped after the check, and an update would start it. Nothing changed."
        )));
    }
    finish(&obs["outcome"])
}
