//! Live collector for Grass (`app/collectors/grass.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://api.getgrass.io";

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
        return Output::error(ErrorKind::Auth);
    }
    let base = overrides.resolve("grass", DEFAULT_BASE);
    let headers = [
        ("Authorization", token),
        ("Origin", "https://app.grass.io"),
        ("Referer", "https://app.grass.io/"),
    ];

    let mut responses = Vec::new();
    let user_url = format!("{base}/retrieveUser");
    let first = match client.get(&user_url, &headers, None, false).await {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("Grass retrieveUser failed: {e}")),
    };
    let mut user_status = first.status;
    let mut user_json = first.json();
    responses.push(first.into_collector_response());
    if user_status == 429
        && let Ok(retry) = client.get(&user_url, &headers, None, false).await
    {
        user_status = retry.status;
        user_json = retry.json();
        responses.push(retry.into_collector_response());
    }

    // If settled totalPoints is 0 (or missing), Grass falls back to /activeDevices.
    let settled_zero = (200..=299).contains(&user_status)
        && user_json
            .pointer("/result/data/totalPoints")
            .and_then(|v| v.as_f64())
            .is_some_and(|pts| pts == 0.0);
    if settled_zero {
        let dev_url = format!("{base}/activeDevices");
        if let Ok(dev_resp) = client.get(&dev_url, &headers, None, false).await {
            let dev_status = dev_resp.status;
            responses.push(dev_resp.into_collector_response());
            if dev_status == 429
                && let Ok(dev_retry) = client.get(&dev_url, &headers, None, false).await
            {
                responses.push(dev_retry.into_collector_response());
            }
        }
    }

    let input = Input::new(json!({}), now_unix, context, responses);
    parse("grass", input).unwrap_or_else(Output::unclassified)
}
