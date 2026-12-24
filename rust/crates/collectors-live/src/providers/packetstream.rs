//! Live collector for PacketStream (`app/collectors/packetstream.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{CookieJar, EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://app.packetstream.io";

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let auth_token = kwargs
        .get("auth_token")
        .map(|s| s.trim())
        .unwrap_or_default();
    if auth_token.is_empty() {
        return Output::with_error(
            ErrorKind::Auth,
            "Authentication failed — check auth JWT cookie",
        );
    }
    let base = overrides.resolve("packetstream", DEFAULT_BASE);
    let jar = CookieJar::new();
    jar.set_for_url(base, "auth", auth_token);
    let url = format!("{base}/dashboard");
    let resp = match client.get(&url, &[], Some(&jar), false).await {
        Ok(r) => r,
        Err(e) => return e.into_output("PacketStream request failed"),
    };
    if (300..400).contains(&resp.status)
        && resp
            .header("location")
            .is_some_and(|loc| loc.contains("/login"))
    {
        return Output::with_error(
            ErrorKind::Auth,
            "Authentication failed — check auth JWT cookie",
        );
    }
    let input = Input::new(
        json!({}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse("packetstream", input).unwrap_or_else(Output::unclassified)
}
