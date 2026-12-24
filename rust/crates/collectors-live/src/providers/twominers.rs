//! Live collector for 2Miners ETC (`app/collectors/twominers.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://etc.2miners.com";

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let address = kwargs.get("address").map(|s| s.trim()).unwrap_or_default();
    if address.is_empty() {
        return Output::with_error(
            ErrorKind::Auth,
            "Enter the ETC payout address your miner uses on 2Miners.",
        );
    }
    let base = overrides.resolve("2miners-etc", DEFAULT_BASE);
    let url = format!("{base}/api/accounts/{address}");
    let resp = match client.get(&url, &[], None, false).await {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("2Miners request failed: {e}")),
    };
    let input = Input::new(
        json!({"address": address}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse("2miners-etc", input).unwrap_or_else(Output::unclassified)
}
