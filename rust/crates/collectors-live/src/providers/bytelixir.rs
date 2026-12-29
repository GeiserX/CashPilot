//! Live collector for Bytelixir (`app/collectors/bytelixir.py`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, ErrorKind, Input, Output, parse};
use serde_json::json;

use crate::transport::{CookieJar, EndpointOverrides, HttpClient};

pub const DEFAULT_BASE: &str = "https://dash.bytelixir.com";

fn unquote(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            decoded.push(high * 16 + low);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let session = kwargs
        .get("session_cookie")
        .map(|s| unquote(s.trim()))
        .unwrap_or_default();
    if session.is_empty() {
        return Output::with_error(
            ErrorKind::Auth,
            "Session expired — refresh bytelixir_session cookie in Settings",
        );
    }
    let base = overrides.resolve("bytelixir", DEFAULT_BASE);
    let jar = CookieJar::new();
    jar.set_for_url(base, "bytelixir_session", session);
    if let Some(rem) = kwargs.get("remember_web").filter(|s| !s.trim().is_empty()) {
        jar.set_for_url(
            base,
            "remember_web_59ba36addc2b2f9401580f014c7f58ea4e30989d",
            unquote(rem.trim()),
        );
    }
    if let Some(xsrf) = kwargs.get("xsrf_token").filter(|s| !s.trim().is_empty()) {
        jar.set_for_url(base, "XSRF-TOKEN", unquote(xsrf.trim()));
    }

    let page = match client
        .get_with_retry(
            &format!("{base}/"),
            &[("Accept", "text/html")],
            Some(&jar),
            true,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => return e.into_output("Bytelixir page request failed"),
    };
    if client.desktop && matches!(page.status, 401 | 403) {
        return Output::error(ErrorKind::Auth);
    }
    let page_resp = page.into_collector_response();
    let mut responses = vec![page_resp];

    // If the dashboard HTML did not redirect to /login and we still need the JSON fallback,
    // fetch /api/v1/user when the parser expects it (e.g. non-HTML / no balance in HTML).
    let needs_api = {
        let probe_input = Input::new(
            json!({}),
            now_unix,
            Context::default(),
            vec![cashpilot_collectors::Response {
                method: responses[0].method.clone(),
                path_suffix: responses[0].path_suffix.clone(),
                status: responses[0].status,
                json: responses[0].json.clone(),
                text: responses[0].text.clone(),
                final_path: responses[0].final_path.clone(),
            }],
        );
        // If parsing with just `/` fails due to extra request `/api/v1/user`, fetch it.
        matches!(
            parse("bytelixir", probe_input),
            Err(ref msg) if msg.contains("/api/v1/user")
        )
    };
    if needs_api {
        let referer = format!("{base}/en");
        let headers = [
            ("Accept", "application/json"),
            ("X-Requested-With", "XMLHttpRequest"),
            ("Referer", referer.as_str()),
            ("Origin", base),
        ];
        let api_resp = match client
            .get_with_retry(&format!("{base}/api/v1/user"), &headers, Some(&jar), false)
            .await
        {
            Ok(r) => r,
            Err(e) => return e.into_output("Bytelixir API request failed"),
        };
        if client.desktop && (200..300).contains(&api_resp.status) {
            // A partial balance would inflate earnings when the dashboard returns.
            let amount = api_resp.json().pointer("/data/balance").and_then(|raw| {
                raw.as_f64()
                    .or_else(|| raw.as_str()?.trim().parse::<f64>().ok())
            });
            if context.previous_balance.is_some() || amount != Some(0.0) {
                return Output::error(ErrorKind::Unread);
            }
            // As in the shared parser, warning marks a withdrawable-only API reading.
            return Output {
                warning: true,
                ..Output::reading(0.0)
            };
        }
        responses.push(api_resp.into_collector_response());
    }

    let input = Input::new(json!({}), now_unix, context, responses);
    parse("bytelixir", input).unwrap_or_else(Output::unclassified)
}
