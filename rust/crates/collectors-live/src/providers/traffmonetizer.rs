//! Live collector for Traffmonetizer (`app/collectors/traffmonetizer.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://data.traffmonetizer.io";

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let token = kwargs.get("token").map(|s| s.trim()).unwrap_or_default();
    if token.is_empty() {
        return Output::unclassified(
            "No token configured — copy authToken from browser Local Storage",
        );
    }
    let base = overrides.resolve("traffmonetizer", DEFAULT_BASE);
    let url = format!("{base}/api/app_user/get_balance");
    let auth = format!("Bearer {token}");
    let headers = [
        ("Authorization", auth.as_str()),
        ("Origin", "https://app.traffmonetizer.io"),
        ("Referer", "https://app.traffmonetizer.io/"),
    ];
    let resp = match client.get(&url, &headers, None, false).await {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("Traffmonetizer request failed: {e}")),
    };
    let input = Input::new(
        json!({}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse("traffmonetizer", input).unwrap_or_else(Output::unclassified)
}
