//! Live collector for OCEAN Bitcoin pool (`app/collectors/ocean.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://api.ocean.xyz";

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let address = kwargs.get("address").map(|s| s.trim()).unwrap_or_default();
    if address.is_empty() {
        return Output::error(ErrorKind::Auth);
    }
    let base = overrides.resolve("ocean", DEFAULT_BASE);
    let url = format!("{base}/v1/statsnap/{address}");
    let resp = match client.get(&url, &[], None, false).await {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("OCEAN request failed: {e}")),
    };
    let input = Input::new(
        json!({"address": address}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse("ocean", input).unwrap_or_else(Output::unclassified)
}
