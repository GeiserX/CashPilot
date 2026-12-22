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
async fn validated_ip(raw: &str, headers: &HeaderMap) -> Result<(Url, IpAddr), String> {
    validated_ip_with_lookup(raw, headers, |name, port| async move {
        tokio::net::lookup_host((name, port))
            .await
            .map(|addrs| addrs.map(|addr| addr.ip()).collect())
            .map_err(|_| ())
    })
    .await
}

async fn validated_ip_with_lookup<F, Fut>(
    raw: &str,
    headers: &HeaderMap,
    lookup: F,
) -> Result<(Url, IpAddr), String>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<IpAddr>, ()>>,
{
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
    let parsed_host_display = host.to_string();
    let parsed_host_bare = parsed_host_display.trim_matches(|c| c == '[' || c == ']');
    let plain_http_err = |target: &str| {
        tr(
            headers,
            "api.worker_s_address_plain_http",
            &json!({"raw_url": target, "private_hosts_text": msg("cleartext.private_hosts")}),
        )
    };
    let raw_host = host_of(raw);
    let raw_parsed = if raw_host == "(unparseable)" {
        None
    } else if raw_host.contains(':') {
        Host::parse(&format!("[{raw_host}]")).ok()
    } else {
        Host::parse(&raw_host).ok()
    };
    if raw_parsed.as_ref() != Some(&host.to_owned()) {
        if url.scheme() == "http" && !bearer_allowed(url.as_str()) {
            return Err(plain_http_err(parsed_host_bare));
        }
        return Err(msg("api.worker_url_has_no_host"));
    }
    if url.scheme() == "http" && (!bearer_allowed(raw) || !bearer_allowed(url.as_str())) {
        return Err(plain_http_err(parsed_host_bare));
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
        Host::Domain(name) => lookup(
            name.to_owned(),
            url.port_or_known_default().unwrap_or_default(),
        )
        .await
        .map_err(|()| msg("api.worker_url_host_does_not"))?,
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
    let ip = if url.scheme() == "http" {
        if ips.is_empty() {
            return Err(msg("api.worker_url_host_does_not"));
        }
        let is_private = |addr: &IpAddr| {
            let ip_url = match addr {
                IpAddr::V4(v4) => format!("http://{v4}"),
                IpAddr::V6(v6) => format!("http://[{v6}]"),
            };
            bearer_allowed(&ip_url)
        };
        match ips
            .iter()
            .copied()
            .filter(is_private)
            .min_by_key(ToString::to_string)
        {
            Some(allowed) => allowed,
            None => {
                let rejected = ips
                    .iter()
                    .min_by_key(|addr| addr.to_string())
                    .expect("ips checked non-empty");
                return Err(plain_http_err(&rejected.to_string()));
            }
        }
    } else {
        ips.into_iter()
            .min_by_key(ToString::to_string)
            .ok_or_else(|| msg("api.worker_url_host_does_not"))?
    };
    Ok((url, ip))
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
        let (url, ip) = validated_ip(&self.url, headers).await?;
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
        let endpoint = format!("{}/api/status", url.as_str().trim_end_matches('/'));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[tokio::test]
    async fn cr1_probe_rejects_private_hostname_resolving_to_public_ip_over_http() {
        let headers = HeaderMap::new();
        let res = validated_ip_with_lookup("http://worker.lan:8080", &headers, |_, _| async {
            Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))])
        })
        .await;
        let err = res
            .expect_err("plain http to private-looking hostname resolving to public IP must fail");
        assert!(err.contains("plain http://"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn cr1_probe_allows_https_and_private_or_tailscale_pinned_ips() {
        let headers = HeaderMap::new();
        let (_, ip) = validated_ip_with_lookup("https://worker.lan:8080", &headers, |_, _| async {
            Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))])
        })
        .await
        .expect("https to public IP must remain allowed");
        assert_eq!(ip, IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)));

        for private_ip in [
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
            IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1)),
        ] {
            let (_, got) = validated_ip_with_lookup(
                "http://worker.lan:8080",
                &headers,
                move |_, _| async move { Ok(vec![private_ip]) },
            )
            .await
            .expect("private or Tailscale IP over http must remain allowed");
            assert_eq!(got, private_ip);
        }
    }

    #[tokio::test]
    async fn cr1_probe_accepts_normal_urls_and_rejects_host_mismatch() {
        let headers = HeaderMap::new();
        let err =
            validated_ip_with_lookup("http://93.184.216.34\\@10.0.0.1", &headers, |_, _| async {
                unreachable!("literal IP must not resolve DNS")
            })
            .await
            .expect_err("backslash host mismatch must be rejected");
        assert!(err.contains("plain http://"), "unexpected error: {err}");

        assert!(
            validated_ip_with_lookup("https://93.184.216.34\\@10.0.0.1", &headers, |_, _| async {
                unreachable!("literal IP must not resolve DNS")
            })
            .await
            .is_err(),
            "https backslash host mismatch must also be rejected"
        );

        for (raw, resolved) in [
            (
                "http://Worker.LAN:8080",
                IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)),
            ),
            (
                "https://M\u{00fc}nchen.de",
                IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
            ),
            (
                "http://[fd00::1]:8080",
                IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1)),
            ),
            (
                "http://[fd00::1]",
                IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1)),
            ),
            (
                "http://worker.lan.",
                IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5)),
            ),
            ("http://10.0.0.1/", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))),
        ] {
            let (_, ip) =
                validated_ip_with_lookup(
                    raw,
                    &headers,
                    move |_, _| async move { Ok(vec![resolved]) },
                )
                .await
                .unwrap_or_else(|e| panic!("normal URL {raw} should pass, got: {e}"));
            assert_eq!(ip, resolved);
        }
    }

    #[tokio::test]
    async fn cr2_probe_picks_private_address_from_mixed_answers_in_both_orders() {
        let headers = HeaderMap::new();
        let public_v6 = IpAddr::V6("2a02:9000::5".parse().unwrap());
        let private_v6 = IpAddr::V6("fd00::5".parse().unwrap());

        for answers in [vec![public_v6, private_v6], vec![private_v6, public_v6]] {
            let (_, got) = validated_ip_with_lookup(
                "http://worker.lan:8080",
                &headers,
                move |_, _| async move { Ok(answers) },
            )
            .await
            .expect("mixed answers containing a private IP must pick the private IP");
            assert_eq!(got, private_v6);
        }

        // A blocked address in any answer still refuses the URL even when a private IP is present.
        let blocked = validated_ip_with_lookup("http://worker.lan:8080", &headers, |_, _| async {
            Ok(vec![
                IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
                IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            ])
        })
        .await;
        assert!(
            blocked.is_err(),
            "blocked loopback answer must still refuse"
        );
    }

    #[tokio::test]
    async fn cr2_probe_public_only_names_resolved_ip_not_hostname() {
        let headers = HeaderMap::new();
        let err = validated_ip_with_lookup("http://worker.lan:8080", &headers, |_, _| async {
            Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))])
        })
        .await
        .expect_err("public-only answers over http must be refused");
        assert!(
            err.contains("93.184.216.34"),
            "refusal should name the resolved IP, got: {err}"
        );
        assert!(
            !err.contains("worker.lan"),
            "refusal should not blame the hostname when DNS was the cause, got: {err}"
        );
    }
}
