//! Live collector for SupportXMR (`app/collectors/supportxmr.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://www.supportxmr.com";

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
            "This is not a Monero address, so it was not sent to SupportXMR. \
             Paste the address your miner uses as its username, without any .workername or +difficulty part.",
        );
    }
    let base = overrides.resolve("supportxmr", DEFAULT_BASE);
    let url = format!("{base}/api/miner/{address}/stats");
    let resp = match client.get(&url, &[], None, false).await {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("SupportXMR request failed: {e}")),
    };
    let input = Input::new(
        json!({"address": address}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse("supportxmr", input).unwrap_or_else(Output::unclassified)
}
