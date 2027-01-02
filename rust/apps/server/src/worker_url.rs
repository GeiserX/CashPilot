//! Worker destination policy (`app/worker_proxy.py`). Validate all DNS answers,
//! enforce the plain-HTTP private-address rule on the resolved IP, and pin the
//! selected address on the client that sends the request. Shared by both
//! `worker_proxy` and `fleet_admin_routes::probe`.
use crate::worker_proxy::{ApiError, tr};
use axum::http::StatusCode;
use cashpilot_enrollment_api::cleartext::{bearer_allowed, host_of};
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};
use url::{Host, Url};

#[derive(Default)]
struct Policy {
    strict: bool,
    allow_metadata: bool,
    hosts: Vec<String>,
}

impl Policy {
    fn load() -> Self {
        let setting = |name| {
            std::env::var(name)
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        };
        Self {
            strict: setting("CASHPILOT_WORKER_URL_POLICY") == "strict",
            allow_metadata: setting("CASHPILOT_WORKER_ALLOW_METADATA") == "true",
            hosts: setting("CASHPILOT_WORKER_ALLOWED_HOSTS")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    fn validate(&self, ip: IpAddr, by_name: bool, lang: &str) -> Result<(), ApiError> {
        let ip = ip.to_canonical();
        let blocked = |key| ApiError::new(StatusCode::BAD_REQUEST, tr(lang, key, Value::Null));
        if !self.allow_metadata
            && matches!(ip.to_string().as_str(), "169.254.169.254" | "fd00:ec2::254")
        {
            return Err(blocked("api.worker_url_points_cloud_metadata"));
        }
        if ip.is_loopback()
            || ip.is_unspecified()
            || match ip {
                IpAddr::V4(v) => v.octets()[0] == 0 || v.is_link_local(),
                IpAddr::V6(v) => v.is_unicast_link_local(),
            }
        {
            return Err(blocked("api.worker_url_points_loopback_link"));
        }
        if self.strict
            && !by_name
            && !self.hosts.iter().any(|entry| {
                entry.parse::<IpAddr>() == Ok(ip)
                    || entry
                        .parse::<ipnet::IpNet>()
                        .is_ok_and(|net| net.contains(&ip))
            })
        {
            return Err(blocked("api.worker_url_not_allowed_hosts"));
        }
        Ok(())
    }

    fn matches(&self, host: &str) -> bool {
        self.hosts.iter().any(|name| {
            name == host
                || name
                    .strip_prefix("*.")
                    .is_some_and(|s| host == s || host.ends_with(&format!(".{s}")))
        })
    }
}

fn plain_http_error(target: &str, lang: &str) -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        tr(
            lang,
            "api.worker_s_address_plain_http",
            json!({
                "raw_url": target,
                "private_hosts_text": tr(lang, "cleartext.private_hosts", Value::Null),
            }),
        ),
    )
}

fn is_private_ip(addr: &IpAddr) -> bool {
    let ip_url = match addr {
        IpAddr::V4(v4) => format!("http://{v4}"),
        IpAddr::V6(v6) => format!("http://[{v6}]"),
    };
    bearer_allowed(&ip_url)
}

/// Build a worker request URL on the parsed base URL, stripping any query or fragment.
pub(crate) fn join_path(base: &Url, path: &str) -> Url {
    let mut url = base.clone();
    let prefix = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{prefix}{path}"));
    url.set_query(None);
    url.set_fragment(None);
    url
}

/// Shared destination check and IP pinning used by both `worker_proxy` and `probe`.
pub(crate) async fn validate_and_pin(raw: &str, lang: &str) -> Result<(Url, IpAddr), ApiError> {
    validate_and_pin_with_lookup(raw, lang, |name, port| async move {
        tokio::net::lookup_host((name, port))
            .await
            .map(|addrs| addrs.map(|addr| addr.ip()).collect())
            .map_err(|_| ())
    })
    .await
}

pub(crate) async fn validate_and_pin_with_lookup<F, Fut>(
    raw: &str,
    lang: &str,
    lookup: F,
) -> Result<(Url, IpAddr), ApiError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<IpAddr>, ()>>,
{
    let scheme = raw
        .split_once(':')
        .map_or(String::new(), |(scheme, _)| scheme.to_ascii_lowercase());
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                lang,
                "api.invalid_worker_url_scheme",
                json!({"scheme": scheme}),
            ),
        ));
    }
    let no_host = || {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(lang, "api.worker_url_has_no_host", Value::Null),
        )
    };
    let url = Url::parse(raw).map_err(|_| no_host())?;
    let host = url.host().ok_or_else(no_host)?;
    let parsed_host_display = host.to_string();
    let parsed_host_bare = parsed_host_display.trim_matches(|c| c == '[' || c == ']');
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
            return Err(plain_http_error(parsed_host_bare, lang));
        }
        return Err(no_host());
    }
    let is_http = url.scheme() == "http";
    if is_http && (!bearer_allowed(raw) || !bearer_allowed(url.as_str())) {
        return Err(plain_http_error(parsed_host_bare, lang));
    }
    let policy = Policy::load();
    let port = url.port_or_known_default().unwrap_or(0);
    let (named, ips) = match host {
        Host::Ipv4(ip) => (false, vec![IpAddr::V4(ip)]),
        Host::Ipv6(ip) => (false, vec![IpAddr::V6(ip)]),
        Host::Domain("localhost" | "localhost.localdomain") => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                tr(lang, "api.worker_url_points_localhost", Value::Null),
            ));
        }
        Host::Domain(name) => {
            let named = policy.matches(name);
            let unresolved = || {
                ApiError::new(
                    if policy.strict && !named {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    },
                    tr(lang, "api.worker_url_host_does_not", Value::Null),
                )
            };
            let ips = lookup(name.to_owned(), port)
                .await
                .map_err(|()| unresolved())?;
            if ips.is_empty() {
                return Err(unresolved());
            }
            (named, ips)
        }
    };
    let addrs: Vec<SocketAddr> = ips
        .into_iter()
        .map(|ip| SocketAddr::new(ip, port))
        .collect();
    let chosen =
        checked_address_for_scheme(&policy, named, is_http, addrs, lang)?.ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                tr(lang, "api.worker_url_host_does_not", Value::Null),
            )
        })?;
    Ok((url, chosen.ip()))
}

pub(crate) async fn pin(url: &Url, raw: &str, lang: &str) -> Result<Option<SocketAddr>, ApiError> {
    let (parsed, ip) = validate_and_pin(raw, lang).await?;
    let port = parsed.port_or_known_default().unwrap_or(0);
    match url.host() {
        Some(Host::Domain(_)) => Ok(Some(SocketAddr::new(ip, port))),
        _ => Ok(None),
    }
}

fn checked_address_for_scheme(
    policy: &Policy,
    named: bool,
    is_http: bool,
    addresses: impl IntoIterator<Item = SocketAddr>,
    lang: &str,
) -> Result<Option<SocketAddr>, ApiError> {
    let mut checked = Vec::new();
    for addr in addresses {
        policy.validate(addr.ip(), true, lang)?;
        checked.push(addr);
    }
    for addr in &checked {
        policy.validate(addr.ip(), named, lang)?;
    }
    if checked.is_empty() {
        return Ok(None);
    }
    if is_http {
        match checked
            .iter()
            .copied()
            .filter(|a| is_private_ip(&a.ip()))
            .min_by_key(|a| a.ip().to_string())
        {
            Some(allowed) => Ok(Some(allowed)),
            None => {
                let rejected = checked
                    .iter()
                    .min_by_key(|a| a.ip().to_string())
                    .expect("checked non-empty");
                Err(plain_http_error(&rejected.ip().to_string(), lang))
            }
        }
    } else {
        Ok(checked.into_iter().min_by_key(|a| a.ip().to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_answers_must_pass_even_when_the_name_is_allowed() {
        let policy = Policy {
            strict: true,
            ..Default::default()
        };
        let first = "10.0.0.10:8000".parse().unwrap();
        let second = "10.0.0.2:8000".parse().unwrap();
        let forbidden = "169.254.169.254:8000".parse().unwrap();
        assert_eq!(
            checked_address_for_scheme(&policy, true, false, [second, first], "en").unwrap(),
            Some(first)
        );
        assert!(
            checked_address_for_scheme(&policy, true, false, [first, forbidden], "en").is_err()
        );
        assert!(checked_address_for_scheme(&policy, false, false, [first, second], "en").is_err());
    }

    #[test]
    fn strict_and_blocked_addresses() {
        let policy = Policy {
            strict: true,
            hosts: vec!["*.lan".into(), "10.1.0.0/16".into()],
            ..Default::default()
        };
        assert!(policy.matches("box.lan"));
        assert!(!policy.matches("boxlan"));
        assert!(
            policy
                .validate("10.1.2.4".parse().unwrap(), false, "en")
                .is_ok()
        );
        assert!(
            policy
                .validate("10.2.2.4".parse().unwrap(), false, "en")
                .is_err()
        );
        for ip in [
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "169.254.169.254",
            "fd00:ec2::254",
            "fe80::2",
            "0.2.3.4",
        ] {
            assert!(
                policy.validate(ip.parse().unwrap(), true, "en").is_err(),
                "{ip}"
            );
        }
    }

    #[tokio::test]
    async fn plain_http_refuses_public_resolved_ip() {
        let err = validate_and_pin_with_lookup("http://ws.:8080", "en", |_, _| async {
            Ok(vec!["64.70.19.33".parse().unwrap()])
        })
        .await
        .expect_err("plain http:// resolving to public IP must be refused before key decryption");
        assert!(
            err.detail.to_string().contains("64.70.19.33"),
            "refusal should name resolved public IP, got: {}",
            err.detail
        );
    }

    async fn resolve(url: &str, answers: Result<&[&str], ()>) -> Result<IpAddr, u16> {
        let answers: Result<Vec<IpAddr>, ()> =
            answers.map(|ips| ips.iter().map(|ip| ip.parse().unwrap()).collect());
        validate_and_pin_with_lookup(url, "en", |_, _| async move { answers })
            .await
            .map(|(_, ip)| ip)
            .map_err(|e| e.status.as_u16())
    }

    #[tokio::test]
    async fn an_address_that_means_this_machine_is_refused() {
        for url in [
            "http://0.0.0.0:8080",
            "http://[::]:8080",
            "http://[::ffff:0.0.0.0]:8080",
            "http://0.1.2.3:8080",
            "http://0:8080",
            "https://0.0.0.0:8080",
            "https://[::]:8080",
            "https://[::ffff:0.0.0.0]:8080",
            "https://0.1.2.3:8080",
        ] {
            assert_eq!(resolve(url, Err(())).await, Err(400), "{url}");
        }
        for ip in ["0.0.0.0", "127.0.0.1", "::", "169.254.169.254"] {
            for url in ["http://box.lan:8081", "https://box.lan:8081"] {
                assert_eq!(resolve(url, Ok(&[ip])).await, Err(400), "{url} at {ip}");
            }
        }
        assert_eq!(
            resolve("http://192.168.1.50:8081", Err(())).await,
            Ok("192.168.1.50".parse().unwrap())
        );
        assert_eq!(
            resolve("http://box.lan:8081", Ok(&["192.168.1.50"])).await,
            Ok("192.168.1.50".parse().unwrap())
        );
    }

    /// A name that failed the check must not go out unpinned: a second lookup could
    /// answer with this machine.
    #[tokio::test]
    async fn a_name_that_does_not_resolve_is_refused() {
        for answers in [Err(()), Ok(&[][..])] {
            assert_eq!(resolve("http://flip.lan:8081", answers).await, Err(503));
        }
        if std::env::var_os("CASHPILOT_TEST_STRICT_URL_CHILD").is_some() {
            // The list of allowed names waives the address check, not the lookup.
            assert_eq!(
                resolve("http://box.mango.ts.net:8081", Err(())).await,
                Err(503)
            );
            assert_eq!(resolve("http://other.lan:8081", Err(())).await, Err(400));
            return;
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env("CASHPILOT_TEST_STRICT_URL_CHILD", "1")
            .env("CASHPILOT_WORKER_URL_POLICY", "strict")
            .env("CASHPILOT_WORKER_ALLOWED_HOSTS", "*.ts.net,flip.lan")
            .args([
                "--exact",
                "worker_url::tests::a_name_that_does_not_resolve_is_refused",
                "--nocapture",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "child process failed: {status}");
    }

    async fn refusal(url: &str) -> (u16, String) {
        let e = validate_and_pin_with_lookup(url, "en", |_, _| async { Err(()) })
            .await
            .unwrap_err();
        (e.status.as_u16(), e.detail.as_str().unwrap().to_owned())
    }

    #[tokio::test]
    async fn a_refused_url_is_answered_with_its_reason() {
        for (url, why) in [
            ("http://localhost:8081", "Worker URL points to localhost"),
            ("https://LOCALHOST:8081", "Worker URL points to localhost"),
            (
                "https://localhost.localdomain",
                "Worker URL points to localhost",
            ),
            ("http://", "Worker URL has no host"),
            ("https://:8081", "Worker URL has no host"),
            ("ftp://host:21", "Invalid worker URL scheme: ftp"),
            ("file:///etc/passwd", "Invalid worker URL scheme: file"),
            (
                "https://[fd00:ec2::254]:80/",
                "Worker URL points to a cloud metadata address",
            ),
            (
                "https://169.254.169.254/latest/meta-data/",
                "Worker URL points to a cloud metadata address",
            ),
        ] {
            assert_eq!(refusal(url).await, (400, why.to_owned()), "{url}");
        }
    }

    /// Each case is a process with its own environment, then the URL, the answer of the
    /// lookup, and the address that the request goes to.
    #[tokio::test]
    async fn the_url_settings_come_from_the_environment() {
        const CASE: &str = "CASHPILOT_TEST_URL_SETTINGS_CASE";
        type Row = (
            &'static str,
            &'static [&'static str],
            Result<&'static str, u16>,
        );
        let strict: &[(&str, &str)] = &[
            ("CASHPILOT_WORKER_URL_POLICY", " Strict "),
            (
                "CASHPILOT_WORKER_ALLOWED_HOSTS",
                "192.168.50.7, 10.1.0.0/16,",
            ),
        ];
        let strict_rows: &[Row] = &[
            ("http://192.168.50.7:8081", &[], Ok("192.168.50.7")),
            ("http://192.168.50.8:8081", &[], Err(400)),
            ("http://10.1.2.3:8081", &[], Ok("10.1.2.3")),
            ("http://10.2.0.1:8081", &[], Err(400)),
            ("http://box.lan:8081", &["10.1.2.3"], Ok("10.1.2.3")),
            ("http://box.lan:8081", &["10.2.0.1"], Err(400)),
            ("http://box.lan:8081", &["10.1.2.3", "10.2.0.1"], Err(400)),
            ("http://box.lan:8081", &[], Err(400)),
        ];
        // The setting opens the metadata address only. 169.254.169.254 is link-local too.
        let metadata: &[(&str, &str)] = &[("CASHPILOT_WORKER_ALLOW_METADATA", "True")];
        let metadata_rows: &[Row] = &[
            ("https://[fd00:ec2::254]:80/", &[], Ok("fd00:ec2::254")),
            ("https://169.254.169.254", &[], Err(400)),
            ("https://[::1]:8081", &[], Err(400)),
            ("http://127.0.0.1:8081", &[], Err(400)),
        ];
        let cases = [(strict, strict_rows), (metadata, metadata_rows)];

        if let Ok(case) = std::env::var(CASE) {
            for &(url, answers, expected) in cases[case.parse::<usize>().unwrap()].1 {
                assert_eq!(
                    resolve(url, Ok(answers)).await,
                    expected.map(|ip| ip.parse().unwrap()),
                    "{url} at {answers:?}"
                );
            }
            return;
        }
        for (n, (vars, _)) in cases.iter().enumerate() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .env(CASE, n.to_string())
                .envs(vars.iter().copied())
                .args([
                    "--exact",
                    "worker_url::tests::the_url_settings_come_from_the_environment",
                    "--nocapture",
                ])
                .status()
                .unwrap();
            assert!(status.success(), "{vars:?}: {status}");
        }
    }
}
