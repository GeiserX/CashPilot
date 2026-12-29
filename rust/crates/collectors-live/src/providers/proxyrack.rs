//! Live collector for ProxyRack (`app/collectors/proxyrack.py`), including device registration.

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://peer.proxyrack.com";

/// ProxyRack answers 400 "Invalid headers" unless a request accepts JSON by name.
fn headers(api_key: &str) -> [(&str, &str); 2] {
    [("Api-Key", api_key), ("Accept", "application/json")]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceRegisterOutcome {
    Registered,
    RetryLater,
    Failed,
}

/// Register a ProxyRack device UUID (`app/collectors/proxyrack.py:register_device`).
pub async fn register_device(
    api_key: &str,
    device_id: &str,
    name: &str,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> DeviceRegisterOutcome {
    let base = overrides.resolve("proxyrack", DEFAULT_BASE);
    let headers = headers(api_key);
    let Ok(resp) = client
        .post_json(
            &format!("{base}/api/device/add"),
            &headers,
            &json!({"device_id": device_id, "device_name": name}),
            None,
        )
        .await
    else {
        return DeviceRegisterOutcome::Failed;
    };
    let body = resp.json();
    if resp.status == 200 && body.get("status").and_then(|v| v.as_str()) == Some("success") {
        return DeviceRegisterOutcome::Registered;
    }
    if resp.status == 400
        && body
            .get("details")
            .map(|v| v.to_string().to_ascii_lowercase())
            .is_some_and(|d| d.contains("try again"))
    {
        return DeviceRegisterOutcome::RetryLater;
    }
    let Ok(status_resp) = client
        .post_json(
            &format!("{base}/api/device/status"),
            &headers,
            &json!({"device_id": device_id}),
            None,
        )
        .await
    else {
        return DeviceRegisterOutcome::Failed;
    };
    if status_resp.status == 200
        && status_resp.json().get("status").and_then(|v| v.as_str()) == Some("success")
    {
        DeviceRegisterOutcome::Registered
    } else {
        DeviceRegisterOutcome::Failed
    }
}

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    mut context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let api_key = kwargs.get("api_key").map(|s| s.trim()).unwrap_or_default();
    if api_key.is_empty() {
        return Output::with_error(ErrorKind::Auth, "Authentication failed — check API key");
    }
    let base = overrides.resolve("proxyrack", DEFAULT_BASE);
    let headers = headers(api_key);
    let balance_resp = match client
        .post_json(&format!("{base}/api/balance"), &headers, &json!({}), None)
        .await
    {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("ProxyRack balance request failed: {e}")),
    };
    let balance_ok = (200..=299).contains(&balance_resp.status);
    let mut responses = vec![balance_resp.into_collector_response()];

    if balance_ok {
        for device_id in &context.device_ids {
            if let Ok(r) = client
                .post_json(
                    &format!("{base}/api/device/status"),
                    &headers,
                    &json!({"device_id": device_id}),
                    None,
                )
                .await
            {
                let status = r.into_collector_response();
                // Go Desktop recognizes only this exact refusal. A different
                // validation error says nothing about the account.
                if client.desktop
                    && status.status == 400
                    && !status.json["details"]["device_id"]
                        .as_str()
                        .is_some_and(|s| {
                            s.trim()
                                .eq_ignore_ascii_case("The selected device id is invalid.")
                        })
                {
                    context.device_ids.clear();
                    responses.truncate(1);
                    break;
                }
                responses.push(status);
            }
        }
    }

    let input = Input::new(json!({}), now_unix, context, responses);
    parse("proxyrack", input).unwrap_or_else(Output::unclassified)
}
