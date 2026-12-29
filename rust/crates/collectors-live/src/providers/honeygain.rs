//! Live collector for Honeygain (`app/collectors/honeygain.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://dashboard.honeygain.com";
/// On every request, as 3.x sent them.
const USER_AGENT: (&str, &str) = ("User-Agent", "Mozilla/5.0");
const REFERER: (&str, &str) = ("Referer", "https://dashboard.honeygain.com/");

async fn authenticate(
    base: &str,
    email: &str,
    password: &str,
    client: &HttpClient,
) -> Result<String, Box<Output>> {
    let url = format!("{base}/api/v1/users/tokens");
    let resp = client
        .post_json(
            &url,
            &[USER_AGENT, REFERER],
            &json!({"email": email, "password": password}),
            None,
        )
        .await
        .map_err(|e| Box::new(e.into_output("Honeygain login failed")))?;
    if matches!(resp.status, 401 | 403) {
        return Err(Box::new(Output::error(ErrorKind::Auth)));
    }
    if (500..=599).contains(&resp.status) {
        return Err(Box::new(Output::error(ErrorKind::Transient)));
    }
    if !(200..=299).contains(&resp.status) {
        return Err(Box::new(Output::unclassified(format!(
            "HTTP {}",
            resp.status
        ))));
    }
    let token = resp
        .json()
        .pointer("/data/access_token")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .unwrap_or_default();
    if token.is_empty() {
        return Err(Box::new(Output::unclassified(
            "No access_token in Honeygain login response",
        )));
    }
    Ok(token)
}

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let email = kwargs.get("email").map(|s| s.trim()).unwrap_or_default();
    let password = kwargs
        .get("password")
        .map(String::as_str)
        .unwrap_or_default();
    if email.is_empty() || password.is_empty() {
        return Output::error(ErrorKind::Auth);
    }

    let base = overrides.resolve("honeygain", DEFAULT_BASE);
    let token = match authenticate(base, email, password, client).await {
        Ok(t) => t,
        Err(out) => return *out,
    };

    let url = format!("{base}/api/v1/users/balances");
    let auth = format!("Bearer {token}");
    let headers = [("Authorization", auth.as_str()), USER_AGENT, REFERER];
    let first = match client.get(&url, &headers, None, false).await {
        Ok(r) => r,
        Err(e) => return e.into_output("Honeygain balance request failed"),
    };
    let mut responses = vec![first.into_collector_response()];
    if responses[0].status == 401 {
        if client.checking() {
            return Output::error(ErrorKind::Auth);
        }
        let fresh = match authenticate(base, email, password, client).await {
            Ok(token) => token,
            Err(out) => return *out,
        };
        let auth2 = format!("Bearer {fresh}");
        let headers2 = [("Authorization", auth2.as_str()), USER_AGENT, REFERER];
        let second = match client.get(&url, &headers2, None, false).await {
            Ok(r) => r,
            Err(e) => return e.into_output("Honeygain balance request failed after a new login"),
        };
        responses.push(second.into_collector_response());
    }

    let input = Input::new(json!({}), now_unix, context, responses);
    parse("honeygain", input).unwrap_or_else(Output::unclassified)
}
