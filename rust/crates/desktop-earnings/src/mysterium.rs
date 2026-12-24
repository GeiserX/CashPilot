//! Mysterium balance collection from local nodes and the cloud account.
//!
//! - Cloud login (`remember: true`) runs first so wrong credentials always fail.
//! - When `node_reader` is supplied and does not return `ERR_NOT_DECLARED`, the
//!   balance is the sum of deduplicated (by lowercase identity) OK local
//!   unsettled MYST readings, rounded to 6 decimals. Zero readable nodes returns
//!   `KIND_UNREAD` and never falls back to cloud `earningsTotal`.
//! - Best-effort `GET /api/v2/node?page=1&itemsPerPage=100` merges cloud node
//!   metadata with `with_node_readings` and persists the JSON array to
//!   `service_details["mysterium"]` (still saving local readings if the cloud
//!   list call fails).

use crate::collect::{Collected, KIND_UNREAD, ProviderError, scrub_credentials};
use crate::{fields, noderead};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_desktop_app::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub const DEFAULT_BASE: &str = "https://my.mystnodes.com";

/// Async node-reader callback (wired to `EarningsApp::read_nodes`).
pub type NodeReaderFn =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<Vec<noderead::Reading>, String>> + Send + Sync>;

/// Callback persisting per-service detail JSON to `service_details`.
pub type DetailSaverFn = Arc<dyn Fn(String, String) -> Result<(), String> + Send + Sync>;

/// Node identity, status and earnings saved in the service details.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MystNode {
    pub identity: String,
    pub name: String,
    pub local_ip: String,
    pub country: String,
    pub version: String,
    pub online: bool,
    pub earnings30d_myst: f64,
    pub lifetime_myst: f64,
    pub lifetime_settled_myst: f64,
    pub lifetime_unsettled_myst: f64,
}

fn round_dp(v: f64, places: i32) -> f64 {
    let factor = 10_f64.powi(places);
    (v * factor).round() / factor
}

/// Overlay each local node's
/// lifetime/unsettled/settled figures onto the cloud list by case-insensitive
/// identity, appending any local-only node with `online: true`.
pub fn with_node_readings(mut nodes: Vec<MystNode>, read: &[noderead::Reading]) -> Vec<MystNode> {
    for reading in read {
        let lifetime = round_dp(reading.lifetime, 6);
        let unsettled = round_dp(reading.balance, 6);
        let settled = round_dp(lifetime - unsettled, 6);
        let mut found = false;
        for node in &mut nodes {
            if node.identity.eq_ignore_ascii_case(&reading.node) {
                node.lifetime_myst = lifetime;
                node.lifetime_unsettled_myst = unsettled;
                node.lifetime_settled_myst = settled;
                found = true;
            }
        }
        if !found {
            nodes.push(MystNode {
                identity: reading.node.clone(),
                online: true,
                lifetime_myst: lifetime,
                lifetime_unsettled_myst: unsettled,
                lifetime_settled_myst: settled,
                ..Default::default()
            });
        }
    }
    nodes
}

/// Authenticate the account and prefer local node balances when available.
pub async fn collect_mysterium(
    creds: &BTreeMap<String, String>,
    node_reader: Option<&NodeReaderFn>,
    detail_saver: Option<&DetailSaverFn>,
    client: &HttpClient,
    overrides: &EndpointOverrides,
) -> Result<Collected, ProviderError> {
    let email = fields::first_credential(creds, &["MYSTNODES_EMAIL", "email"]);
    let password = fields::first_credential(creds, &["MYSTNODES_PASSWORD", "password"]);
    if email.is_empty() || password.is_empty() {
        return Err(ProviderError {
            message: "MystNodes email and password are required".to_owned(),
            kind: "auth".to_owned(),
        });
    }

    let base = overrides
        .resolve("mysterium", DEFAULT_BASE)
        .trim_end_matches('/');
    let login_url = format!("{base}/api/v2/auth/login");
    let login_resp = client
        .post_json(
            &login_url,
            &[],
            &json!({"email": email, "password": password, "remember": true}),
            None,
        )
        .await
        .map_err(|e| ProviderError {
            message: scrub_credentials(&format!("MystNodes login failed: {e}"), creds),
            kind: "transient".to_owned(),
        })?;

    if login_resp.status == 401 || login_resp.status == 403 {
        return Err(ProviderError {
            message: "MystNodes authentication failed".to_owned(),
            kind: "auth".to_owned(),
        });
    }
    if !(200..=299).contains(&login_resp.status) {
        return Err(ProviderError {
            message: format!("MystNodes login returned HTTP {}", login_resp.status),
            kind: if login_resp.status == 429 || login_resp.status >= 500 {
                "transient".to_owned()
            } else {
                String::new()
            },
        });
    }
    let token = login_resp
        .json()
        .get("accessToken")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    if token.is_empty() {
        return Err(ProviderError {
            message: "MystNodes login returned no accessToken".to_owned(),
            kind: String::new(),
        });
    }
    let auth_header = format!("Bearer {token}");

    if let Some(reader) = node_reader {
        match reader("mysterium".to_owned()).await {
            Err(err) if err == noderead::ERR_NOT_DECLARED => {}
            other => {
                return myst_from_nodes(base, &auth_header, other, detail_saver, client).await;
            }
        }
    }

    // Cloud total-earnings fallback when node_read is not declared.
    let total_url = format!("{base}/api/v2/node/total-earnings");
    let total_resp = client
        .get(&total_url, &[("Authorization", &auth_header)], None, false)
        .await
        .map_err(|e| ProviderError {
            message: scrub_credentials(&format!("MystNodes total earnings failed: {e}"), creds),
            kind: "transient".to_owned(),
        })?;
    if !(200..=299).contains(&total_resp.status) {
        return Err(ProviderError {
            message: format!(
                "MystNodes total earnings returned HTTP {}",
                total_resp.status
            ),
            kind: if total_resp.status == 401 || total_resp.status == 403 {
                "auth".to_owned()
            } else {
                String::new()
            },
        });
    }
    let total = total_resp
        .json()
        .get("earningsTotal")
        .and_then(|v| v.as_f64())
        .ok_or_else(|| ProviderError {
            message: "MystNodes total earnings response missing earningsTotal".to_owned(),
            kind: String::new(),
        })?;

    // Best-effort per-node breakdown.
    let _ = collect_myst_per_node(base, &auth_header, None, detail_saver, client).await;

    Ok(Collected {
        platform: "mysterium".to_owned(),
        balance: round_dp(total, 4),
        currency: "MYST".to_owned(),
        pool_address_hash: String::new(),
        withdrawable_only: false,
    })
}

async fn myst_from_nodes(
    base: &str,
    auth_header: &str,
    read_result: Result<Vec<noderead::Reading>, String>,
    detail_saver: Option<&DetailSaverFn>,
    client: &HttpClient,
) -> Result<Collected, ProviderError> {
    let (readings, read_err) = match read_result {
        Ok(r) => (r, None),
        Err(e) => (Vec::new(), Some(e)),
    };

    let mut seen = BTreeSet::new();
    let mut nodes = Vec::new();
    for r in &readings {
        let id = r.node.to_lowercase();
        if !r.ok() || !seen.insert(id) {
            continue;
        }
        nodes.push(r.clone());
    }

    if nodes.is_empty() {
        let why = read_err.or_else(|| {
            readings
                .iter()
                .find(|r| !r.error.is_empty())
                .map(|r| r.error.clone())
        });
        let message = match why {
            Some(reason) if !reason.is_empty() => format!("Mysterium node unread: {reason}"),
            _ => "Mysterium node could not be read".to_owned(),
        };
        return Err(ProviderError {
            message,
            kind: KIND_UNREAD.to_owned(),
        });
    }

    // Best-effort per-node breakdown merged with local readings.
    let _ = collect_myst_per_node(base, auth_header, Some(&nodes), detail_saver, client).await;

    let balance: f64 = nodes.iter().map(|n| n.balance).sum();
    Ok(Collected {
        platform: "mysterium".to_owned(),
        balance: round_dp(balance, 6),
        currency: "MYST".to_owned(),
        pool_address_hash: String::new(),
        withdrawable_only: false,
    })
}

async fn collect_myst_per_node(
    base: &str,
    auth_header: &str,
    read: Option<&[noderead::Reading]>,
    detail_saver: Option<&DetailSaverFn>,
    client: &HttpClient,
) -> Result<(), String> {
    let Some(saver) = detail_saver else {
        return Err("no detail store configured".to_owned());
    };
    let read_slice = read.unwrap_or(&[]);
    let url = format!("{base}/api/v2/node?page=1&itemsPerPage=100");
    let resp = match client
        .get(&url, &[("Authorization", auth_header)], None, false)
        .await
    {
        Ok(r) if (200..=299).contains(&r.status) => r,
        Ok(r) => {
            if !read_slice.is_empty()
                && let Ok(detail) = serde_json::to_string(&with_node_readings(vec![], read_slice))
            {
                let _ = saver("mysterium".to_owned(), detail);
            }
            return Err(format!("HTTP {}", r.status));
        }
        Err(e) => {
            if !read_slice.is_empty()
                && let Ok(detail) = serde_json::to_string(&with_node_readings(vec![], read_slice))
            {
                let _ = saver("mysterium".to_owned(), detail);
            }
            return Err(e.to_string());
        }
    };

    let body = resp.json();
    let mut nodes = Vec::new();
    if let Some(arr) = body.get("nodes").and_then(|v| v.as_array()) {
        for n in arr {
            let earnings30d: f64 = n
                .get("earnings")
                .and_then(|v| v.as_array())
                .map(|earns| {
                    earns
                        .iter()
                        .filter_map(|e| e.get("etherAmount").and_then(|x| x.as_f64()))
                        .sum()
                })
                .unwrap_or(0.0);
            let lt = n.get("lifetimeEarnings");
            let num = |k: &str| {
                lt.and_then(|obj| obj.get(k))
                    .and_then(|v| {
                        v.as_f64()
                            .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
                    })
                    .unwrap_or(0.0)
            };
            nodes.push(MystNode {
                identity: n
                    .get("identity")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                name: n
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                local_ip: n
                    .get("localIp")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                country: n
                    .pointer("/country/code")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                version: n
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                online: n
                    .pointer("/nodeStatus/online")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                earnings30d_myst: round_dp(earnings30d, 6),
                lifetime_myst: round_dp(num("totalEther"), 6),
                lifetime_settled_myst: round_dp(num("settledEther"), 6),
                lifetime_unsettled_myst: round_dp(num("unsettledEther"), 6),
            });
        }
    }

    let merged = with_node_readings(nodes, read_slice);
    let detail = serde_json::to_string(&merged).map_err(|e| e.to_string())?;
    saver("mysterium".to_owned(), detail)
}
