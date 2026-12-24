//! Live collector for OCEAN Bitcoin pool (`app/collectors/ocean.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://api.ocean.xyz";

fn normalize_address(address: &str) -> String {
    let address = address.trim();
    if address
        .get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bc1"))
    {
        address.to_ascii_lowercase()
    } else {
        address.to_owned()
    }
}

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let address = normalize_address(
        kwargs
            .get("address")
            .map(String::as_str)
            .unwrap_or_default(),
    );
    if address.is_empty() {
        return Output::with_error(
            ErrorKind::Auth,
            "This is not a Bitcoin address, so it was not sent to OCEAN. \
             Paste the address your miner uses as its username, without the .workername part.",
        );
    }
    let base = overrides.resolve("ocean", DEFAULT_BASE);
    let url = format!("{base}/v1/statsnap/{address}");
    let resp = match client.get_with_retry(&url, &[], None, false).await {
        Ok(r) => r,
        Err(e) => return e.into_output("OCEAN request failed"),
    };
    let input = Input::new(
        json!({"address": address}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse("ocean", input).unwrap_or_else(Output::unclassified)
}
