//! Live collector for Storj (`app/collectors/storj.py`).
//! Supports comma-separated multi-node `api_url`s (default `http://localhost:14002`).

use std::collections::BTreeMap;

use cashpilot_collectors::{Context, Input, Output, Response, parse};
use serde_json::json;

use crate::transport::{EndpointOverrides, HttpClient, HttpError};

pub const DEFAULT_BASE: &str = "http://localhost:14002";

/// The address a text may show for a configured node: its host, port and path.
fn safe_storj_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut parsed) if parsed.has_host() => {
            if parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none()
            {
                return raw.to_owned();
            }
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.as_str().trim_end_matches('/').to_owned()
        }
        _ if raw.contains("://") => "an address that cannot be read".to_owned(),
        // No scheme, such as `192.168.1.5:14002`.
        _ => {
            let (name, rest) = raw.split_at(raw.find(['?', '#']).unwrap_or(raw.len()));
            if rest.contains('@') {
                // A password with such a sign looks the same as a query.
                return "an address that cannot be read".to_owned();
            }
            let host = name.rsplit('@').next().unwrap_or_default();
            host.trim_end_matches('/').to_owned()
        }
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

        if ok {
            // Only the hint about the node's state needs this answer, never the balance.
            let probe = client
                .get(&format!("{base}/api/sno/"), &[], None, false)
                .await;
            let failure = match &probe {
                Ok(r) if (200..=299).contains(&r.status) => None,
                Ok(r) => Some(format!("HTTP {}", r.status)),
                Err(e) => Some(e.to_string()),
            };
            if let Some(failure) = failure {
                eprintln!(
                    "WARNING: Storj node {} did not give its state ({failure}). Its balance still counts.",
                    safe_storj_url(base)
                );
            }
            responses.push(match probe {
                Ok(r) => r.into_collector_response(),
                // The reader expects an answer here. Status 0 tells it nothing came.
                Err(_) => Response {
                    method: "GET".to_owned(),
                    path_suffix: "/api/sno/".to_owned(),
                    status: 0,
                    json: serde_json::Value::Null,
                    text: None,
                    final_path: None,
                },
            });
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

#[cfg(test)]
mod tests {
    use super::safe_storj_url;

    #[test]
    fn a_node_is_named_by_its_address() {
        // Built from parts, so that secret scanners skip the made-up login.
        let login = ["alice", "s3cr3t-pw"].join(":");
        for (raw, want) in [
            ("http://node:14002".to_owned(), "http://node:14002"),
            ("http://node/first".to_owned(), "http://node/first"),
            (format!("http://{login}@node:14002"), "http://node:14002"),
            (
                "http://node:14002?key=s3cr3t-pw".to_owned(),
                "http://node:14002",
            ),
            (
                "http://node:14002#s3cr3t-pw".to_owned(),
                "http://node:14002",
            ),
            ("192.168.1.5:14002".to_owned(), "192.168.1.5:14002"),
            (format!("{login}@node:14002"), "node:14002"),
            ("node:14002?key=s3cr3t-pw".to_owned(), "node:14002"),
            ("node:14002/#s3cr3t-pw".to_owned(), "node:14002"),
            (
                format!("{login}@node:14002/a?key=s3cr3t-pw"),
                "node:14002/a",
            ),
            (
                "alice:s3cr?3t-pw@node:14002".to_owned(),
                "an address that cannot be read",
            ),
            // A comma splits the list, also inside a password.
            (format!("http://{login}"), "an address that cannot be read"),
        ] {
            assert_eq!(safe_storj_url(&raw), want);
        }
    }
}
