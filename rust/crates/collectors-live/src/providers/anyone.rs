//! Live collector for Anyone Protocol (`app/collectors/anyone.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://hb.anyone.tech";
pub const RELAY_REWARDS_PROCESS_ID: &str = "pb-19qeB0qlobop3QHOCiR_rQLUR7phal0avuJQJLSs";

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let raw_fps = kwargs
        .get("fingerprints")
        .map(|s| s.trim())
        .unwrap_or_default();
    let fps: Vec<&str> = raw_fps
        .split([',', '\n', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if fps.is_empty() {
        return Output::unclassified("No fingerprints configured");
    }

    let base = overrides.resolve("anyone-protocol", DEFAULT_BASE);
    let mut responses = Vec::with_capacity(fps.len());
    for fp in &fps {
        let encoded: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("fingerprint", fp)
            .finish();
        let url = format!("{base}/{RELAY_REWARDS_PROCESS_ID}~process@1.0/as/rewards?{encoded}");
        let resp = match client.get_with_retry(&url, &[], None, false).await {
            Ok(r) => r,
            Err(e) => return Output::unclassified(format!("HttpError: {e}")),
        };
        responses.push(resp.into_collector_response());
    }

    let input = Input::new(
        json!({"fingerprints": raw_fps}),
        now_unix,
        context,
        responses,
    );
    parse("anyone-protocol", input).unwrap_or_else(Output::unclassified)
}
