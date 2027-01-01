//! Live collector for Storj (`app/collectors/storj.py`).
//! Supports comma-separated multi-node `api_url`s (default `http://localhost:14002`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, Input, Output, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient, HttpError};

pub const DEFAULT_BASE: &str = "http://localhost:14002";

/// Remove any username/password embedded in a configured Storj URL so credentials
/// can never appear in error messages or logs, while leaving host/port intact.
fn safe_storj_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut parsed) if !parsed.username().is_empty() || parsed.password().is_some() => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.as_str().trim_end_matches('/').to_owned()
        }
        _ => raw.to_owned(),
    }
}

fn storj_not_reachable(base: &str) -> Output {
    let safe_url = safe_storj_url(base);
    Output::unclassified(format!(
        "Storagenode API not reachable at {safe_url} — if running in Docker, \
         use the node's LAN IP instead of localhost (e.g. http://192.168.1.x:14002)"
    ))
}

pub async fn collect(
    kwargs: &BTreeMap<String, String>,
    context: Context,
    now_unix: Option<i64>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Output {
    let raw_urls = kwargs
        .get("api_url")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| overrides.resolve("storj", DEFAULT_BASE));
    let mut seen = std::collections::BTreeSet::new();
    let urls: Vec<String> = raw_urls
        .split(',')
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty() && seen.insert(safe_storj_url(s)))
        .collect();
    if urls.is_empty() {
        return Output::unclassified("no Storj API URL configured");
    }

    let mut responses = Vec::new();
    for base in &urls {
        let payout = match client
            .get(
                &format!("{base}/api/sno/estimated-payout"),
                &[],
                None,
                false,
            )
            .await
        {
            Ok(r) => r,
            Err(HttpError::Connect(_)) => return storj_not_reachable(base),
            Err(e) => return Output::unclassified(format!("Storj request failed: {e}")),
        };
        let payout_status = payout.status;
        responses.push(payout.into_collector_response());

        let mut ok = (200..=299).contains(&payout_status);
        if payout_status == 404 {
            let fallback = match client
                .get(&format!("{base}/api/sno"), &[], None, false)
                .await
            {
                Ok(r) => r,
                Err(HttpError::Connect(_)) => return storj_not_reachable(base),
                Err(e) => return Output::unclassified(format!("Storj fallback failed: {e}")),
            };
            ok = (200..=299).contains(&fallback.status);
            responses.push(fallback.into_collector_response());
        }

        if ok
            && let Ok(probe) = client
                .get(&format!("{base}/api/sno/"), &[], None, false)
                .await
        {
            responses.push(probe.into_collector_response());
        }
    }

    // The reader names a node by its address, and its texts go into alerts.
    let names: Vec<String> = urls.iter().map(|url| safe_storj_url(url)).collect();
    let input = Input::new(
        json!({"api_url": names.join(",")}),
        now_unix,
        context,
        responses,
    );
    parse("storj", input).unwrap_or_else(Output::unclassified)
}
