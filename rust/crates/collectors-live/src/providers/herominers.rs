//! Live collectors for the HeroMiners pools (`app/collectors/herominers.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, hero_address, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

/// One HeroMiners pool. Every pool answers the same API on its own host.
pub struct Pool {
    slug: &'static str,
    base: &'static str,
    currency: &'static str,
}

pub const KASPA: Pool = Pool {
    slug: "herominers-kas",
    base: "https://kaspa.herominers.com",
    currency: "KAS",
};

pub const PEARL: Pool = Pool {
    slug: "herominers-prl",
    base: "https://pearl.herominers.com",
    currency: "PRL",
};

pub const QUANTUS: Pool = Pool {
    slug: "herominers-quantus",
    base: "https://quantus.herominers.com",
    currency: "QTC",
};

pub async fn collect(
    pool: &Pool,
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let address = kwargs.get("address").map(|s| s.trim()).unwrap_or_default();
    // The pool is asked only about an address it can know.
    if !hero_address(pool.slug, address) {
        return Output::with_error(
            ErrorKind::Auth,
            format!(
                "Enter the full {} payout address your miner uses on HeroMiners.",
                pool.currency
            ),
        );
    }
    let base = overrides.resolve(pool.slug, pool.base);
    let encoded: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("address", address)
        .append_pair("recentBlocksAmount", "0")
        .append_pair("longpoll", "false")
        .finish();
    let url = format!("{base}/api/stats_address?{encoded}");
    let resp = match client.get(&url, &[], None, false).await {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("HeroMiners request failed: {e}")),
    };
    let input = Input::new(
        json!({"address": address}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse(pool.slug, input).unwrap_or_else(Output::unclassified)
}
