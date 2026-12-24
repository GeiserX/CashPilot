//! Live collector for Grass (`app/collectors/grass.py`).

use std::collections::BTreeMap;
use std::time::Duration;

use cashpilot_collectors::{
    Context, ErrorKind, Input, Output, grass_settled_points, number, parse, status_error,
};
use serde_json::json;
use tokio::time::sleep;

use crate::transport::{EndpointOverrides, HttpClient, HttpError, HttpResponse};

pub const DEFAULT_BASE: &str = "https://api.getgrass.io";
const MAX_429_RETRIES: usize = 3;
const DEFAULT_RETRY_AFTER_SECS: u64 = 30;
const MAX_RETRY_AFTER_SECS: u64 = 60;

/// Parse `Retry-After` as integer seconds (defaulting to 30s) and cap at 60s,
/// matching `app/collectors/grass.py:_request_with_retry`.
pub fn retry_after_wait(resp: &HttpResponse) -> Duration {
    let raw = resp
        .header("retry-after")
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(DEFAULT_RETRY_AFTER_SECS as i64);
    let secs = raw.clamp(0, MAX_RETRY_AFTER_SECS as i64) as u64;
    Duration::from_secs(secs)
}

async fn get_with_429_retry(
    client: &HttpClient,
    url: &str,
    headers: &[(&str, &str)],
) -> Result<Vec<HttpResponse>, HttpError> {
    let mut attempts = Vec::with_capacity(MAX_429_RETRIES + 1);
    for attempt in 0..=MAX_429_RETRIES {
        let resp = client.get(url, headers, None, false).await?;
        let status = resp.status;
        let wait = if status == 429 {
            Some(retry_after_wait(&resp))
        } else {
            None
        };
        attempts.push(resp);
        if client.manages_retries() || status != 429 {
            break;
        }
        if attempt < MAX_429_RETRIES
            && let Some(delay) = wait
            && !delay.is_zero()
        {
            sleep(delay).await;
        }
    }
    Ok(attempts)
}

fn rate_limited() -> Output {
    Output::with_error(
        ErrorKind::Transient,
        "Cloudflare rate limit — will retry next collection cycle",
    )
}

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let token = kwargs
        .get("access_token")
        .map(|s| s.trim())
        .unwrap_or_default();
    if token.is_empty() {
        return Output::with_error(
            ErrorKind::Auth,
            "Token expired — get a new accessToken from app.grass.io Local Storage",
        );
    }
    let base = overrides.resolve("grass", DEFAULT_BASE);
    let headers = [
        ("Authorization", token),
        ("Accept", "application/json, text/plain, */*"),
        ("Origin", "https://app.grass.io"),
        ("Referer", "https://app.grass.io/"),
        ("User-Agent", "Mozilla/5.0"),
    ];

    let mut responses = Vec::new();
    let user_url = format!("{base}/retrieveUser");
    let user_attempts = match get_with_429_retry(client, &user_url, &headers).await {
        Ok(list) => list,
        Err(e) => return e.into_output("Grass retrieveUser failed"),
    };
    let last_user = user_attempts.last().expect("at least one attempt");
    let user_status = last_user.status;
    let user_json = last_user.json();
    // Feed the final /retrieveUser response (plus any prior 429 if needed by parser).
    // Note: `cashpilot-collectors` grass parser consumes one /retrieveUser response if non-429,
    // or reads the retries; let's check what `cashpilot-collectors` expects!
    for resp in user_attempts {
        responses.push(resp.into_collector_response());
    }

    // Match GrassCollector._get_settled_points: classify HTTP status before
    // touching the response body, since denials may be plain text or empty.
    if matches!(user_status, 401 | 403) {
        return Output::with_error(
            ErrorKind::Auth,
            "Token expired — get a new accessToken from app.grass.io Local Storage",
        );
    }
    if user_status == 429 {
        return rate_limited();
    }
    if let Some(error) = status_error(user_status) {
        return error;
    }

    // Missing totalPoints is treated as 0 (matching `float(user.get("totalPoints", 0))`),
    // so /activeDevices is still queried when totalPoints is absent or <= 0.
    if client.checking()
        && !user_json
            .pointer("/result/data/totalPoints")
            .is_some_and(|v| number(v).is_some())
    {
        return Output::error(ErrorKind::Shape);
    }
    let needs_devices = match grass_settled_points(&user_json) {
        Ok(Some(_)) => false,
        Ok(None) => true,
        Err(message) => return Output::unclassified(message),
    };
    if (200..=299).contains(&user_status) && needs_devices {
        let dev_url = format!("{base}/activeDevices");
        match get_with_429_retry(client, &dev_url, &headers).await {
            Ok(dev_attempts) => {
                // The parser retries a 429 itself. These are all the answers there are.
                let status = dev_attempts.last().expect("at least one attempt").status;
                if status == 429 {
                    return rate_limited();
                }
                if let Some(error) = status_error(status) {
                    return error;
                }
                for resp in dev_attempts {
                    let mut reply = resp.into_collector_response();
                    if client.desktop
                        && let Some(devices) = reply
                            .json
                            .pointer_mut("/result/data")
                            .and_then(|v| v.as_array_mut())
                    {
                        for device in devices {
                            if device["multiplier"].as_f64() == Some(0.0) {
                                device["multiplier"] = json!(1);
                            }
                        }
                        reply.text = None;
                    }
                    responses.push(reply);
                }
            }
            Err(e) => return e.into_output("Grass activeDevices failed"),
        }
    }

    let input = Input::new(json!({}), now_unix, context, responses);
    parse("grass", input).unwrap_or_else(Output::unclassified)
}
