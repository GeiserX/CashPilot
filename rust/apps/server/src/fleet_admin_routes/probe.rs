use std::net::IpAddr;

use axum::http::HeaderMap;
use cashpilot_collectors_live::{HttpClient, HttpError};
use cashpilot_enrollment_api::cleartext::{bearer_allowed, host_of};
use cashpilot_server_auth::request_messages;
use cashpilot_store_server::ServerStore;
use ipnet::IpNet;
use serde_json::{Value, json};
use url::{Host, Url};

use crate::{metadata_routes::tr, placement};

pub(super) struct ProbeTarget {
    pub url: String,
    pub encrypted_key: Option<String>,
    pub info: Option<String>,
}

/// Apply app/worker_proxy.py to every DNS answer. Pass the selected address
/// directly to the transport so Host and TLS SNI still use the original name.
async fn validated_ip(raw: &str, headers: &HeaderMap) -> Result<IpAddr, String> {
    let msg = |key| tr(headers, key, &json!({}));
    let scheme = raw
        .split_once(':')
        .map_or(String::new(), |(scheme, _)| scheme.to_ascii_lowercase());
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err(tr(
            headers,
            "api.invalid_worker_url_scheme",
            &json!({"scheme":scheme}),
        ));
    }
    let url = Url::parse(raw).map_err(|_| msg("api.worker_url_has_no_host"))?;
    let host = url
        .host()
        .ok_or_else(|| msg("api.worker_url_has_no_host"))?;
    if !bearer_allowed(raw) {
        return Err(tr(
            headers,
            "api.worker_s_address_plain_http",
            &json!({"raw_url":host_of(raw),"private_hosts_text":msg("cleartext.private_hosts")}),
        ));
    }
    let mut allowed_name = false;
    let entries = std::env::var("CASHPILOT_WORKER_ALLOWED_HOSTS")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut networks = Vec::new();
    for entry in entries.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(net) = entry.parse::<IpNet>() {
            networks.push(net);
        } else if let Ok(ip) = entry.parse::<IpAddr>() {
            networks.push(IpNet::from(ip));
        } else if let Host::Domain(name) = host {
            allowed_name |= entry.strip_prefix("*.").map_or(name == entry, |suffix| {
                name == suffix || name.ends_with(&format!(".{suffix}"))
            });
        }
    }
    let ips = match host {
        Host::Ipv4(ip) => vec![IpAddr::V4(ip)],
        Host::Ipv6(ip) => vec![IpAddr::V6(ip)],
        Host::Domain("localhost" | "localhost.localdomain") => {
            return Err(msg("api.worker_url_points_localhost"));
        }
        Host::Domain(name) => {
            tokio::net::lookup_host((name, url.port_or_known_default().unwrap_or_default()))
                .await
                .map_err(|_| msg("api.worker_url_host_does_not"))?
                .map(|addr| addr.ip())
                .collect()
        }
    };
    let allow_metadata = std::env::var("CASHPILOT_WORKER_ALLOW_METADATA")
        .is_ok_and(|v| v.trim().eq_ignore_ascii_case("true"));
    for ip in &ips {
        let ip = ip.to_canonical();
        if !allow_metadata && matches!(ip.to_string().as_str(), "169.254.169.254" | "fd00:ec2::254")
        {
            return Err(msg("api.worker_url_points_cloud_metadata"));
        }
        let blocked = match ip {
            IpAddr::V4(v) => v.octets()[0] == 0 || v.is_link_local(),
            IpAddr::V6(v) => v.is_unicast_link_local(),
        };
        if blocked || ip.is_loopback() || ip.is_unspecified() {
            return Err(msg("api.worker_url_points_loopback_link"));
        }
    }
    if !allowed_name
        && std::env::var("CASHPILOT_WORKER_URL_POLICY")
            .is_ok_and(|v| v.trim().eq_ignore_ascii_case("strict"))
        && ips
            .iter()
            .any(|ip| !networks.iter().any(|net| net.contains(&ip.to_canonical())))
    {
        return Err(msg("api.worker_url_not_allowed_hosts"));
    }
    ips.into_iter()
        .min_by_key(ToString::to_string)
        .ok_or_else(|| msg("api.worker_url_host_does_not"))
}

impl ProbeTarget {
    pub(super) async fn probe(
        &self,
        online: bool,
        cid: &str,
        store: &ServerStore,
        client: &HttpClient,
        headers: &HeaderMap,
    ) -> Result<(), String> {
        let msg = |key| tr(headers, key, &json!({}));
        if self.url.is_empty() {
            return Err(msg("api.device_only_reports_cashpilot_server"));
        }
        if !online {
            return Err(msg("api.worker_offline"));
        }
        let ip = validated_ip(&self.url, headers).await?;
        // This lookup always has a bound enrollment token. shared_key_may_sign
        // (app/database.py:5196) forbids a fleet-key fallback for these workers.
        let key = self
            .encrypted_key
            .as_deref()
            .and_then(|s| store.fernet().decrypt_value(s).ok())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                let info = placement::decode_info(self.info.as_deref()).unwrap_or_default();
                msg(if placement::is_desktop(&info) {
                    "api.desktop_has_not_finished_joining"
                } else {
                    "api.worker_still_joining"
                })
            })?;
        let endpoint = format!("{}/api/status", self.url.trim_end_matches('/'));
        let auth = format!("Bearer {key}");
        let request_headers = [
            ("Authorization", auth.as_str()),
            ("Accept-Language", request_messages(headers).locale()),
        ];
        let failure = || msg("api.worker_communication_failed");
        let answer = client
            .get_pinned(&endpoint, &request_headers, ip)
            .await
            .map_err(|error| match error {
                HttpError::Timeout => concat!(
                    "The worker did not answer within 5 s. ",
                    "It may still be working on it; check the worker."
                )
                .to_owned(),
                HttpError::Protocol(_) => concat!(
                    "The connection to the worker dropped before it answered. ",
                    "It may still be working on it; check the worker."
                )
                .to_owned(),
                _ => failure(),
            })?;
        match answer.status {
            401 => Err(msg("api.worker_refused_our_key")),
            status if status >= 400 => Err(refusal(status, &answer.json())),
            _ if answer.json().get("client_id").and_then(Value::as_str) == Some(cid) => Ok(()),
            _ => Err(failure()),
        }
    }
}

// app/main.py:8741. This GET sends no spec or environment values.
fn refusal(status: u16, body: &Value) -> String {
    if matches!(status, 400 | 403 | 404 | 409 | 503)
        && let Some(detail) = body
            .get("detail")
            .and_then(Value::as_str)
            .filter(|value| *value != "Not Found")
    {
        let text = detail.split_whitespace().collect::<Vec<_>>().join(" ");
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if text.chars().count() > 400 {
            let prefix: String = text.chars().take(399).collect();
            return format!("{}…", prefix.trim_end());
        }
        if !text.is_empty() {
            return text;
        }
    }
    super::worker_failure_text(status)
}
