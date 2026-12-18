//! Live collector for Salad (`app/collectors/salad.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{CookieJar, EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://app-api.salad.com";

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let auth_cookie = kwargs
        .get("auth_cookie")
        .map(|s| s.trim())
        .unwrap_or_default();
    if auth_cookie.is_empty() {
        return Output::error(ErrorKind::Auth);
    }
    let jar = CookieJar::new();
    jar.set("auth", auth_cookie);
    let base = overrides.resolve("salad", DEFAULT_BASE);
    let resp = match client
        .get(
            &format!("{base}/api/v1/profile/balance"),
            &[("X-XSRF-TOKEN", auth_cookie)],
            Some(&jar),
            false,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("Salad balance request failed: {e}")),
    };
    let input = Input::new(
        json!({}),
        now_unix,
        context,
        vec![resp.into_collector_response()],
    );
    parse("salad", input).unwrap_or_else(Output::unclassified)
}
