use std::net::IpAddr;

use axum::http::HeaderMap;
use cashpilot_collectors_live::{HttpClient, HttpError};
use cashpilot_fleet_tls::connections::Registered;
use cashpilot_server_auth::request_messages;
use cashpilot_store_server::ServerStore;
use serde_json::{Value, json};
use url::Url;

use crate::{metadata_routes::tr, placement};

pub(super) struct ProbeTarget {
    pub worker_id: i64,
    pub url: String,
    pub encrypted_key: Option<String>,
    pub info: Option<String>,
}

/// Apply app/worker_proxy.py to every DNS answer. Pass the selected address
/// directly to the transport so Host and TLS SNI still use the original name.
async fn validated_ip(raw: &str, headers: &HeaderMap) -> Result<(Url, IpAddr), String> {
    validated_ip_with_lookup(raw, headers, |name, port| async move {
        #[cfg(test)]
        if let Some(ip) = tests::slow_lookup(&name).await {
            return Ok(vec![ip]);
        }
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
    let lang = request_messages(headers).locale();
    crate::worker_url::validate_and_pin_with_lookup(raw, lang, lookup)
        .await
        .map_err(|e| e.detail.as_str().unwrap_or_default().to_owned())
}

fn status_endpoint(url: &Url) -> String {
    crate::worker_url::join_path(url, "/api/status").into()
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
        let failure = || msg("api.worker_communication_failed");
        // Read the pin now: the worker can be pinned since its row was read. Listed as a stream,
        // the call over plain HTTP also ends when that happens before the key is sent.
        let way = crate::fleet_links::outgoing(store, self.worker_id, true)
            .await
            .map_err(|_| failure())?;
        if way.tls.is_some() {
            // Its key travels over pinned TLS only.
            let answer = crate::worker_proxy::proxy_to_worker(
                store,
                None,
                self.worker_id,
                reqwest::Method::GET,
                "/api/status",
                None,
                None,
                None,
                request_messages(headers).locale(),
                std::time::Duration::from_secs(5),
            )
            .await
            .map_err(|err| {
                err.detail
                    .as_str()
                    .map_or_else(|| msg("api.worker_communication_failed"), str::to_owned)
            })?;
            return (answer["client_id"] == cid)
                .then_some(())
                .ok_or_else(|| msg("api.worker_communication_failed"));
        }
        let (url, ip) = validated_ip(&self.url, headers).await?;
        // A worker accepts the shared fleet key for enrollment only, so probes
        // always use the worker's own key.
        let key = self
            .encrypted_key
            .as_deref()
            .and_then(|s| store.fernet().decrypt_value(s).ok())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                let info = placement::decode_info(self.info.as_deref()).unwrap_or_default();
                msg(if placement::is_desktop(&info) {
                    "api.desktop_key_unreadable"
                } else {
                    "api.worker_key_unreadable"
                })
            })?;
        let endpoint = status_endpoint(&url);
        let auth = format!("Bearer {key}");
        let request_headers = [
            ("Authorization", auth.as_str()),
            ("Accept-Language", request_messages(headers).locale()),
        ];
        // Looking up the name took time.
        crate::fleet_links::still_plain(store, self.worker_id).map_err(|_| failure())?;
        let answer = tokio::select! {
            biased;
            () = Registered::wait(way.registered.watch()) => return Err(failure()),
            answer = client.get_pinned(&endpoint, &request_headers, ip) => answer,
        };
        let answer = answer.map_err(|error| match error {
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

    #[test]
    fn kdo1_probe_builds_status_path_on_parsed_url() {
        for (raw, expected) in [
            (
                "http://10.0.0.5:8080?x=1",
                "http://10.0.0.5:8080/api/status",
            ),
            (
                "http://10.0.0.5:8080#frag",
                "http://10.0.0.5:8080/api/status",
            ),
            (
                "http://10.0.0.5:8080/sub",
                "http://10.0.0.5:8080/sub/api/status",
            ),
            (
                "http://10.0.0.5:8080/sub/",
                "http://10.0.0.5:8080/sub/api/status",
            ),
            (
                "http://10.0.0.5:8080/sub/?a=1#b",
                "http://10.0.0.5:8080/sub/api/status",
            ),
        ] {
            let parsed = Url::parse(raw).unwrap();
            assert_eq!(status_endpoint(&parsed), expected, "raw={raw}");
        }
    }

    /// The address rules refuse loopback, so these tests need the address of a real interface.
    fn own_ip() -> IpAddr {
        let route = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        route.connect("192.0.2.1:9").unwrap();
        route.local_addr().unwrap().ip()
    }

    const SLOW_NAME: &str = "slow-name.lan";

    /// What a real lookup does and an address does not: it makes the probe wait once.
    pub(super) async fn slow_lookup(name: &str) -> Option<IpAddr> {
        if name != SLOW_NAME {
            return None;
        }
        tokio::task::yield_now().await;
        Some(own_ip())
    }

    /// A worker with its key, and a port of this machine that hands over what it got first.
    fn worker_on_a_port(
        store: &ServerStore,
        answers: bool,
    ) -> (ProbeTarget, std::sync::mpsc::Receiver<Vec<u8>>) {
        use std::io::Read;
        let port = std::net::TcpListener::bind((own_ip(), 0)).unwrap();
        let url = format!("http://{}", port.local_addr().unwrap());
        let (tx, got) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut io, _) = port.accept().unwrap();
            let mut first = vec![0; 4096];
            let n = io.read(&mut first).unwrap_or(0);
            first.truncate(n);
            tx.send(first).ok();
            if !answers {
                // Keep the caller waiting until it gives up.
                io.read_to_end(&mut Vec::new()).ok();
            }
        });
        let key = store.fernet().encrypt_value("the-worker-key").unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO workers (id, client_id, name, url, api_key_enc, key_confirmed) \
                 VALUES (1, 'cid', 'box', ?1, ?2, 1)",
                [&url, &key],
            )
            .unwrap();
        });
        let target = ProbeTarget {
            worker_id: 1,
            url,
            encrypted_key: Some(key),
            info: None,
        };
        (target, got)
    }

    async fn probe(target: &ProbeTarget, store: &ServerStore) -> Result<(), String> {
        let client = HttpClient::new(std::time::Duration::from_secs(5));
        target
            .probe(true, "cid", store, &client, &HeaderMap::new())
            .await
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_worker_pinned_after_its_row_was_read_never_gets_its_key_over_plain_http() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), Default::default()).unwrap();
        let (target, got) = worker_on_a_port(&store, true);
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO worker_identities (worker_id, endpoint_id) VALUES (1, ?1)",
                ["a".repeat(64)],
            )
            .unwrap();
        });
        probe(&target, &store).await.unwrap_err();
        let first = got.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        // The first byte of a TLS handshake.
        assert_eq!(first.first(), Some(&0x16));
        assert!(!String::from_utf8_lossy(&first).contains("the-worker-key"));
    }

    #[tokio::test]
    async fn a_worker_pinned_while_its_name_is_looked_up_never_gets_its_key_over_plain_http() {
        for pinned in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (store, _) = ServerStore::open(dir.path(), Default::default()).unwrap();
            let (mut target, got) = worker_on_a_port(&store, true);
            target.url = target.url.replace(&own_ip().to_string(), SLOW_NAME);
            {
                let mut call = std::pin::pin!(probe(&target, &store));
                // Up to the first wait: the pin was read, and the name is not looked up yet.
                tokio::select! {
                    biased;
                    _ = &mut call => panic!("the probe did not wait for the lookup"),
                    () = std::future::ready(()) => {}
                }
                if pinned {
                    // The pin alone: the owner's click also ends the call, a bit later.
                    store.with_connection(|conn| {
                        conn.execute(
                            "INSERT INTO worker_identities (worker_id, endpoint_id) VALUES (1, ?1)",
                            ["a".repeat(64)],
                        )
                        .unwrap();
                    });
                }
                call.await.unwrap_err();
            }
            // The worker hands over what it got before it hangs up, and only then the probe ends.
            let got = got.try_recv().unwrap_or_default();
            // Without a pin the key does go out, so the check is not empty.
            assert_eq!(
                String::from_utf8_lossy(&got).contains("the-worker-key"),
                !pinned
            );
        }
    }

    #[tokio::test]
    async fn a_probe_over_plain_http_ends_when_its_worker_is_removed_or_pinned() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), Default::default()).unwrap();
        let (target, _got) = worker_on_a_port(&store, false);
        let started = std::time::Instant::now();
        let close = async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            crate::fleet_links::close_worker(&store, 1);
        };
        let (answer, ()) = tokio::join!(probe(&target, &store), close);
        answer.unwrap_err();
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }
}
