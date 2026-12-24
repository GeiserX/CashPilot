//! Live collector for unMineable (`app/collectors/unmineable.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://api.unminable.com";

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let address = kwargs.get("address").map(|s| s.trim()).unwrap_or_default();
    let coin = kwargs
        .get("coin")
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_default();
    if coin.is_empty() {
        return Output::with_error(
            ErrorKind::Auth,
            "Enter the ticker of the coin unMineable pays you, such as XMR, SHIB or DOGE.",
        );
    }
    if address.is_empty() {
        return Output::with_error(
            ErrorKind::Auth,
            format!(
                "Enter the {coin} payout address your miner uses on unMineable, \
                 without the coin, worker name or referral code."
            ),
        );
    }
    let base = overrides.resolve("unmineable", DEFAULT_BASE);
    let url = format!("{base}/v4/address/{address}?coin={coin}");
    let resp = match client.get(&url, &[], None, false).await {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("unMineable request failed: {e}")),
    };
    let input = Input::new(
        json!({"address": address, "coin": coin}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse("unmineable", input).unwrap_or_else(Output::unclassified)
}
