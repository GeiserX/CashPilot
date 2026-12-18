//! Live collector for EarnApp (`app/collectors/earnapp.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{CookieJar, EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://earnapp.com";

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let oauth_token = kwargs
        .get("oauth_token")
        .map(|s| s.trim())
        .unwrap_or_default();
    if oauth_token.is_empty() {
        return Output::error(ErrorKind::Auth);
    }
    let jar = CookieJar::new();
    jar.set("auth-method", "google");
    jar.set("oauth-refresh-token", oauth_token);
    if let Some(sess) = kwargs.get("brd_sess_id").filter(|s| !s.trim().is_empty()) {
        jar.set("brd_sess_id", sess.trim());
    }

    let base = overrides.resolve("earnapp", DEFAULT_BASE);
    let rotate = match client
        .get(
            &format!("{base}/dashboard/api/sec/rotate_xsrf"),
            &[],
            Some(&jar),
            false,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("EarnApp XSRF rotation failed: {e}")),
    };
    let xsrf = jar.get("xsrf-token").unwrap_or_default();
    let mut headers = vec![("X-Requested-With", "XMLHttpRequest")];
    if !xsrf.is_empty() {
        headers.push(("xsrf-token", xsrf.as_str()));
    }
    let money = match client
        .get(
            &format!("{base}/dashboard/api/money"),
            &headers,
            Some(&jar),
            false,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return Output::unclassified(format!("EarnApp money request failed: {e}")),
    };
    let money_ok = (200..=299).contains(&money.status);
    let mut responses = vec![
        rotate.into_collector_response(),
        money.into_collector_response(),
    ];

    if money_ok
        && !context.device_ids.is_empty()
        && let Ok(devices) = client
            .get(
                &format!("{base}/dashboard/api/devices"),
                &headers,
                Some(&jar),
                false,
            )
            .await
    {
        responses.push(devices.into_collector_response());
    }

    let input = Input::new(json!({}), now_unix, context, responses);
    parse("earnapp", input).unwrap_or_else(Output::unclassified)
}
