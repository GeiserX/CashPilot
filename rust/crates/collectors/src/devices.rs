use crate::{ErrorKind, Input, Output, Response, number, status_error};
use serde_json::Value;
use std::borrow::Cow;

pub fn parse(slug: &str, input: &Input) -> Output {
    let response = match slug {
        "earnapp" => {
            // Rotation is best effort. Only the balance response determines success.
            input.get("/dashboard/api/sec/rotate_xsrf");
            input.get("/dashboard/api/money")
        }
        "grass" => grass_get(input, "/retrieveUser"),
        "honeygain" => {
            const PATH: &str = "/api/v1/users/balances";
            let first = input.get(PATH);
            // Authentication is stubbed in replay. A 401 repeats the balance request once.
            if first.status == 401 {
                input.get(PATH)
            } else {
                first
            }
        }
        "idlepay" => input.get("/api/overview"),
        "salad" => input.get("/api/v1/profile/balance"),
        _ => return Output::unclassified("unsupported collector"),
    };

    // Only Grass explicitly classifies an exhausted rate limit as transient.
    if response.status == 429 {
        return if slug == "grass" {
            Output::with_error(
                ErrorKind::Transient,
                "Cloudflare rate limit — will retry next collection cycle",
            )
        } else {
            Output::unclassified("HTTP 429")
        };
    }
    if matches!(response.status, 401 | 403) {
        match slug {
            "earnapp" => {
                return Output::with_error(
                    ErrorKind::Auth,
                    "Authentication failed — check OAuth token and session cookie",
                );
            }
            "grass" => {
                return Output::with_error(
                    ErrorKind::Auth,
                    "Token expired — get a new accessToken from app.grass.io Local Storage",
                );
            }
            "idlepay" => {
                return Output::with_error(
                    ErrorKind::Shape,
                    format!(
                        "IdlePay refused the balance request (HTTP {})",
                        response.status
                    ),
                );
            }
            "salad" => {
                return Output::with_error(
                    ErrorKind::Auth,
                    "Auth cookie expired — get a new 'auth' cookie from salad.com",
                );
            }
            _ => {}
        }
    }
    if slug == "idlepay" && matches!(response.status, 401 | 403) {
        return Output::with_error(
            ErrorKind::Shape,
            format!(
                "IdlePay refused the balance request (HTTP {})",
                response.status
            ),
        );
    }
    if let Some(error) = status_error(response.status) {
        return error;
    }
    let Some(body) = json(response) else {
        return if slug == "idlepay" {
            Output::with_error(
                ErrorKind::Shape,
                "/api/overview did not answer JSON — the API shape may have changed",
            )
        } else {
            Output::unclassified("JSONDecodeError")
        };
    };

    match slug {
        "earnapp" => earnapp(input, &body),
        "grass" => grass(input, &body),
        "honeygain" => balance_field(
            &body,
            &["data", "payout", "usd_cents"],
            100.0,
            "usd_cents field missing — API shape may have changed",
        ),
        "idlepay" => idlepay(&body),
        "salad" => balance_field(
            &body,
            &["currentBalance"],
            1.0,
            "currentBalance field missing — API shape may have changed",
        ),
        _ => unreachable!(),
    }
}

fn json(response: &Response) -> Option<Cow<'_, Value>> {
    match &response.text {
        Some(text) => serde_json::from_str(text).ok().map(Cow::Owned),
        None => Some(Cow::Borrowed(&response.json)),
    }
}

fn reading(amount: f64) -> Output {
    // Round the actual binary float to four decimal places, like Python round(x, 4).
    // Multiplying by 10,000 first can move the value onto a false tie.
    Output::reading(format!("{amount:.4}").parse().expect("formatted float"))
}

// Python float() also accepts booleans unless the collector rejects them explicitly.
fn float(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => number(value),
    }
}

/// Return settled Grass points, or `None` when the collector must use devices.
/// This decision is shared by the live request planner and the replay parser.
pub fn grass_settled_points(body: &Value) -> Result<Option<f64>, &'static str> {
    match field(body, &["result", "data", "totalPoints"])? {
        None => Ok(None),
        Some(raw) => match float(raw) {
            Some(points) if points > 0.0 => Ok(Some(points)),
            None if !raw
                .as_str()
                .is_some_and(|s| s.trim().parse::<f64>().is_ok_and(f64::is_nan)) =>
            {
                Err("invalid totalPoints")
            }
            _ => Ok(None),
        },
    }
}

// Chained dict.get calls default missing keys but fail on a non-object parent.
fn field<'a>(mut value: &'a Value, path: &[&str]) -> Result<Option<&'a Value>, &'static str> {
    for key in path {
        let object = value
            .as_object()
            .ok_or("AttributeError: expected an object")?;
        let Some(child) = object.get(*key) else {
            return Ok(None);
        };
        value = child;
    }
    Ok(Some(value))
}

fn balance_field(body: &Value, path: &[&str], divisor: f64, missing_msg: &str) -> Output {
    match field(body, path) {
        Err(message) => Output::unclassified(message),
        Ok(None | Some(Value::Null)) => Output::with_error(ErrorKind::Shape, missing_msg),
        Ok(Some(raw)) => match float(raw) {
            Some(value) => reading(value / divisor),
            None => Output::unclassified("invalid numeric balance"),
        },
    }
}

fn idlepay(body: &Value) -> Output {
    let Some(balance) = body.get("balance").and_then(Value::as_object) else {
        return Output::with_error(
            ErrorKind::Shape,
            "balance.available missing from /api/overview — the API shape may have changed",
        );
    };
    // Both parts must be JSON numbers (not booleans or null), even when one is zero.
    let mut sum = 0.0;
    for key in ["available", "estimated"] {
        match balance.get(key).and_then(Value::as_f64) {
            Some(v) if v.is_finite() => sum += v,
            _ => {
                return Output::with_error(
                    ErrorKind::Shape,
                    format!(
                        "balance.{key} missing from /api/overview — the API shape may have changed"
                    ),
                );
            }
        }
    }
    reading(sum / 1_000_000.0)
}

fn earnapp(input: &Input, body: &Value) -> Output {
    if !body.is_object() {
        return Output::with_error(
            ErrorKind::Shape,
            "EarnApp response is not a JSON object — API shape may have changed",
        );
    }
    if let Some(error) = body.get("error") {
        let message = match error {
            _ if !truthy(error) => "EarnApp returned an error with no message".to_owned(),
            Value::String(s) if s.trim().is_empty() => {
                "collection failed with no error message".to_owned()
            }
            Value::String(s) => s.clone(),
            _ => error.to_string(),
        };
        return Output::unclassified(message);
    }
    let Some(raw) = body.get("balance").filter(|v| !v.is_null()) else {
        return Output::with_error(
            ErrorKind::Shape,
            "balance field missing — API shape may have changed",
        );
    };
    let Some(balance) = number(raw) else {
        return Output::with_error(
            ErrorKind::Shape,
            "balance field invalid — API shape may have changed",
        );
    };
    Output {
        unlinked_devices: unlinked_devices(input),
        ..reading(balance)
    }
}

fn unlinked_devices(input: &Input) -> Option<Vec<String>> {
    if input.context.device_ids.is_empty() {
        return None;
    }
    let response = input.get("/dashboard/api/devices");
    if !(200..300).contains(&response.status) {
        return None;
    }
    let body = json(response)?;
    let mut missing = input.context.device_ids.clone();
    // An unreadable list leaves linkage unknown, even if some entries were usable.
    let devices = match body.as_ref() {
        Value::Array(devices) => devices,
        // Python also iterates strings and dictionaries. Only empty ones can
        // complete the lookup without trying to read a UUID from a string.
        Value::String(s) if s.is_empty() => return Some(missing.into_iter().collect()),
        Value::Object(map) if map.is_empty() => return Some(missing.into_iter().collect()),
        _ => return None,
    };
    for device in devices {
        match device.get("uuid")? {
            Value::String(uuid) => {
                missing.remove(uuid);
            }
            Value::Array(_) | Value::Object(_) => return None,
            _ => {} // Other hashable scalars cannot match a deployed string ID.
        }
    }
    Some(missing.into_iter().collect())
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn grass_get<'a>(input: &'a Input, path: &str) -> &'a Response {
    let mut response = input.get(path);
    for _ in 0..3 {
        if response.status != 429 {
            break;
        }
        response = input.get(path);
    }
    response
}

fn grass(input: &Input, body: &Value) -> Output {
    match grass_settled_points(body) {
        Err(message) => return Output::unclassified(message),
        Ok(Some(points)) => return reading(points),
        Ok(None) => (),
    }

    let response = grass_get(input, "/activeDevices");
    if response.status == 429 {
        return Output::with_error(
            ErrorKind::Transient,
            "Cloudflare rate limit — will retry next collection cycle",
        );
    }
    if let Some(error) = status_error(response.status) {
        return error;
    }
    let Some(body) = json(response) else {
        return Output::unclassified("JSONDecodeError");
    };
    if !body.is_object() {
        return Output::unclassified("AttributeError: expected an object");
    }
    let Some(devices) = body["result"].get("data") else {
        let mut keys: Vec<&str> = body
            .as_object()
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default();
        keys.sort_unstable();
        keys.truncate(6);
        let saw = keys
            .iter()
            .map(|k| format!("'{k}'"))
            .collect::<Vec<_>>()
            .join(", ");
        return Output::with_error(
            ErrorKind::Shape,
            format!(
                "Grass /activeDevices has no result.data (saw: [{saw}]) — the API shape may have changed"
            ),
        );
    };
    if !truthy(devices) {
        return reading(0.0);
    }
    let Some(devices) = devices.as_array() else {
        return Output::unclassified("invalid device list");
    };

    let mut total = 0.0;
    for device in devices {
        let Some(points) = device_points(device) else {
            return Output::unclassified("invalid device data");
        };
        total += points;
    }
    // The reference uses -1 as its active-device rate-limit sentinel.
    if total == -1.0 {
        return Output::with_error(
            ErrorKind::Transient,
            "Cloudflare rate limit — will retry next collection cycle",
        );
    }
    reading(total)
}

fn device_points(device: &Value) -> Option<f64> {
    let object = device.as_object()?;
    let value = |key: &str, default| object.get(key).map_or(Some(default), float);
    let uptime = value("aggUptime", 0.0)?;
    let score = value("ipScore", 0.0)?;
    let multiplier = value("multiplier", 1.0)?;
    if uptime <= 0.0 || score <= 0.0 {
        return Some(0.0);
    }
    Some((uptime / 3600.0) * 50.0 * (score / 100.0) * multiplier)
}
