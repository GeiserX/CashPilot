//! Live collector for EarnApp (`app/collectors/earnapp.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{CookieJar, EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://earnapp.com";
pub const API_VERSION: &str = "1.627.783";
const API_QUERY: &str = "appid=earnapp&version=1.627.783";

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    mut context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let oauth_token = kwargs
        .get("oauth_token")
        .map(|s| s.trim())
        .unwrap_or_default();
    if oauth_token.is_empty() {
        return Output::with_error(
            ErrorKind::Auth,
            "Authentication failed — check OAuth token and session cookie",
        );
    }
    let base = overrides.resolve("earnapp", DEFAULT_BASE);
    let jar = CookieJar::new();
    jar.set_for_url(base, "auth", "1");
    jar.set_for_url(base, "auth-method", "google");
    jar.set_for_url(base, "oauth-refresh-token", oauth_token);
    if let Some(sess) = kwargs.get("brd_sess_id").filter(|s| !s.trim().is_empty()) {
        jar.set_for_url(base, "brd_sess_id", sess.trim());
    }

    let rotate = match client
        .get(
            &format!("{base}/dashboard/api/sec/rotate_xsrf?{API_QUERY}"),
            &[],
            Some(&jar),
            false,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return e.into_output("EarnApp XSRF rotation failed"),
    };
    let xsrf = jar.get_for_url(base, "xsrf-token").unwrap_or_default();
    let mut headers = vec![("X-Requested-With", "XMLHttpRequest")];
    if !xsrf.is_empty() {
        headers.push(("xsrf-token", xsrf.as_str()));
    }
    let money_url = format!("{base}/dashboard/api/money?{API_QUERY}");
    let money = match client
        .get_with_retry(&money_url, &headers, Some(&jar), false)
        .await
    {
        Ok(r) => r,
        Err(e) => return e.into_output("EarnApp money request failed"),
    };
    let money_ok = (200..=299).contains(&money.status);
    if client.desktop
        && let Some(mut failure) = cashpilot_collectors::status_error(money.status)
    {
        failure.error = format!("EarnApp returned an error (HTTP {})", money.status);
        return failure;
    }
    let mut responses = vec![
        rotate.into_collector_response(),
        money.into_collector_response(),
    ];

    if client.desktop
        && let Some(error) = responses[1].json.get("error")
    {
        // Provider text can echo parts of a credential or a newly issued cookie.
        if error != "" {
            return Output::unclassified("EarnApp returned an error");
        }
        if let Some(fields) = responses[1].json.as_object_mut() {
            fields.remove("error");
        }
        responses[1].text = None;
    }
    if money_ok
        && !context.device_ids.is_empty()
        && let Ok(devices) = client
            .get(
                &format!("{base}/dashboard/api/devices?{API_QUERY}"),
                &headers,
                Some(&jar),
                false,
            )
            .await
    {
        let devices = devices.into_collector_response();
        // Desktop expects a list of UUIDs. In particular, an empty object or
        // string is not an empty list, even though Python can iterate it.
        if client.desktop
            && !devices
                .json
                .as_array()
                .is_some_and(|list| list.iter().all(|item| item["uuid"].is_string()))
        {
            context.device_ids.clear();
        } else {
            responses.push(devices);
        }
    }

    let input = Input::new(json!({}), now_unix, context, responses);
    parse("earnapp", input).unwrap_or_else(Output::unclassified)
}
