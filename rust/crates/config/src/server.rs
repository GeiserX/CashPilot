use crate::{
    Common, InvalidSetting,
    addresses::{AllowedHosts, network},
    boolean, csv, enabled, endpoint, normalized, number, opted_in,
};
use ipnet::IpNet;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum CaptchaProvider {
    Turnstile,
    Hcaptcha,
    Recaptcha,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum IpChecks {
    Off,
    Local,
    Online,
}

impl IpChecks {
    fn parse(value: Option<&str>) -> Option<Self> {
        match normalized(value).as_str() {
            "off" => Some(Self::Off),
            "local" => Some(Self::Local),
            "online" => Some(Self::Online),
            _ => None,
        }
    }
}

pub struct ServerSettings {
    pub common: Common,
    /// A failed fleet listener does not prevent dashboard startup.
    pub fleet_port: Result<Option<u16>, InvalidSetting>,
    pub hostname_prefix: String,
    pub collect_interval_minutes: i64,
    pub collect_timeout_seconds: Option<f64>,
    pub session_epoch: f64,
    /// None means auto detection, including for unrecognized spellings.
    pub secure_cookie: Option<bool>,
    pub base_url_https: bool,
    pub trusted_proxy: bool,
    pub base_path_proxies: Vec<IpNet>,
    pub metrics_enabled: bool,
    pub update_check: bool,
    pub allow_ephemeral_key: bool,
    pub accept_unreadable_credentials: bool,
    /// A path only. Credential handling and file checks belong to the host.
    pub encryption_key_file: Option<PathBuf>,
    pub captcha_provider: Option<CaptchaProvider>,
    pub strict_worker_urls: bool,
    pub worker_allow_metadata: bool,
    pub worker_allowed_hosts: AllowedHosts,
    pub ip_checks_override: Option<IpChecks>,
    pub activity_asn_url: String,
    pub timezone: Option<String>,
    pub ssl_cert_file: Option<PathBuf>,
    pub ssl_cert_dir: Option<PathBuf>,
}

impl ServerSettings {
    pub fn parse<'a>(
        mut get: impl FnMut(&'static str) -> Option<&'a str>,
    ) -> Result<Self, InvalidSetting> {
        let timeout = get("CASHPILOT_COLLECT_TIMEOUT")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let captcha_provider = match normalized(get("CASHPILOT_CAPTCHA_PROVIDER")).as_str() {
            "" => None,
            "turnstile" => Some(CaptchaProvider::Turnstile),
            "hcaptcha" => Some(CaptchaProvider::Hcaptcha),
            "recaptcha" => Some(CaptchaProvider::Recaptcha),
            _ => {
                return Err(InvalidSetting {
                    key: "CASHPILOT_CAPTCHA_PROVIDER",
                    expected: "turnstile, hcaptcha, recaptcha or empty",
                });
            }
        };
        Ok(Self {
            common: Common::parse(&mut get),
            fleet_port: fleet_port(get("CASHPILOT_FLEET_PORT")),
            hostname_prefix: get("CASHPILOT_HOSTNAME_PREFIX")
                .unwrap_or("cashpilot")
                .into(),
            collect_interval_minutes: number(
                get("CASHPILOT_COLLECT_INTERVAL").unwrap_or("60"),
                "CASHPILOT_COLLECT_INTERVAL",
                "integer minutes",
            )?,
            collect_timeout_seconds: timeout
                .map(|value| number(value, "CASHPILOT_COLLECT_TIMEOUT", "numeric seconds"))
                .transpose()?,
            session_epoch: number(
                get("CASHPILOT_SESSION_EPOCH").unwrap_or("0"),
                "CASHPILOT_SESSION_EPOCH",
                "a numeric timestamp",
            )?,
            // auth.py and metrics.py lowercase these two values without stripping.
            secure_cookie: boolean(
                &get("CASHPILOT_SECURE_COOKIE")
                    .unwrap_or("auto")
                    .to_ascii_lowercase(),
            ),
            base_url_https: get("CASHPILOT_BASE_URL")
                .unwrap_or_default()
                .starts_with("https"),
            trusted_proxy: opted_in(get("CASHPILOT_TRUSTED_PROXY")),
            base_path_proxies: csv(get("CASHPILOT_BASE_PATH_PROXIES").unwrap_or_default())
                .filter_map(network)
                .collect(),
            metrics_enabled: matches!(
                get("CASHPILOT_METRICS_ENABLED")
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .as_str(),
                "1" | "true" | "yes"
            ),
            update_check: enabled(get("CASHPILOT_UPDATE_CHECK")),
            allow_ephemeral_key: opted_in(get("CASHPILOT_ALLOW_EPHEMERAL_KEY")),
            accept_unreadable_credentials: opted_in(get("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS")),
            encryption_key_file: get("CASHPILOT_ENCRYPTION_KEY_FILE")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            captcha_provider,
            strict_worker_urls: normalized(get("CASHPILOT_WORKER_URL_POLICY")) == "strict",
            worker_allow_metadata: normalized(get("CASHPILOT_WORKER_ALLOW_METADATA")) == "true",
            worker_allowed_hosts: AllowedHosts::parse(
                get("CASHPILOT_WORKER_ALLOWED_HOSTS").unwrap_or_default(),
            ),
            ip_checks_override: IpChecks::parse(get("CASHPILOT_IP_CHECKS")),
            activity_asn_url: endpoint(
                get("CASHPILOT_ACTIVITY_ASN_URL")
                    .unwrap_or("https://iptoasn.com/data/ip2asn-combined.tsv.gz")
                    .trim(),
                "CASHPILOT_ACTIVITY_ASN_URL",
            )?,
            timezone: get("TZ")
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("utc"))
                .map(str::to_owned),
            ssl_cert_file: get("SSL_CERT_FILE").map(PathBuf::from),
            ssl_cert_dir: get("SSL_CERT_DIR").map(PathBuf::from),
        })
    }

    pub fn database_path(&self) -> PathBuf {
        self.common.data_file("cashpilot.db")
    }

    /// app/main.py::_collection_timeout_seconds
    pub fn effective_timeout_seconds(&self) -> f64 {
        let interval = (self.collect_interval_minutes as f64 * 60.).max(1.);
        match self.collect_timeout_seconds {
            Some(t) if t > 0. => t.min(interval * 0.9),
            _ => (interval * 0.8).min(600.),
        }
    }

    pub fn use_secure_cookie(&self, forwarded_proto: Option<&str>) -> bool {
        self.secure_cookie.unwrap_or(
            self.base_url_https
                || (self.trusted_proxy
                    && forwarded_proto.is_some_and(|s| s.eq_ignore_ascii_case("https"))),
        )
    }

    pub fn ip_checks(&self, saved: Option<&str>) -> IpChecks {
        self.ip_checks_override
            .or_else(|| IpChecks::parse(saved))
            .unwrap_or(IpChecks::Local)
    }
}

fn fleet_port(raw: Option<&str>) -> Result<Option<u16>, InvalidSetting> {
    const KEY: &str = "CASHPILOT_FLEET_PORT";
    match normalized(raw).as_str() {
        "" => Ok(Some(8443)),
        "off" => Ok(None),
        value => {
            let port = number::<i64>(value, KEY, "a port number or off")?;
            if !(1..=65535).contains(&port) {
                return Err(InvalidSetting {
                    key: KEY,
                    expected: "a port from 1 through 65535 or off",
                });
            }
            Ok(Some(port as u16))
        }
    }
}
