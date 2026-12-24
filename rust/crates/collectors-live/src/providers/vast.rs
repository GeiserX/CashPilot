//! Vast.ai machine earnings for desktop accounts.
//!
//! The desktop registry calls this directly. The server dispatch list stays unchanged.

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse, status_error};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://console.vast.ai";

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let api_key = kwargs
        .get("api_key")
        .or_else(|| kwargs.get("vast_api_key"))
        .or_else(|| kwargs.get("VAST_API_KEY"))
        .map(|s| s.trim())
        .unwrap_or_default();
    if api_key.is_empty() {
        return Output::error(ErrorKind::Auth);
    }

    let base = overrides.resolve("vast-ai", DEFAULT_BASE);
    let url = format!("{base}/api/v0/users/me/machine-earnings");
    let auth = format!("Bearer {api_key}");
    let headers = [
        ("Authorization", auth.as_str()),
        ("Accept", "application/json"),
    ];

    let mut responses = Vec::new();
    for attempt in 0..3 {
        let resp = match client.get(&url, &headers, None, false).await {
            Ok(r) => r,
            Err(e) => return e.into_output("Vast.ai request failed"),
        };
        let retryable = resp.status == 429 || resp.status >= 500;
        if retryable && (client.manages_retries() || attempt == 2) {
            // The parser would ask again. The provider is busy or down for now.
            return status_error(resp.status).expect("not a success");
        }
        responses.push(resp.into_collector_response());
        if !retryable {
            break;
        }
    }

    let input = Input::new(json!({}), now_unix, context, responses);
    parse("vast-ai", input).unwrap_or_else(Output::unclassified)
}
