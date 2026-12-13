use crate::{
    Common, Env, InvalidSetting, Loaded,
    addresses::{AllowedHosts, network},
    grammar::{self, Ctx, csv},
    schema,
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
        match value?.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "local" => Some(Self::Local),
            "online" => Some(Self::Online),
            _ => None,
        }
    }
}

pub struct ServerSettings {
    pub common: Common,
    /// A bad fleet port closes the listener. It does not stop the dashboard.
    pub fleet_port: Result<Option<u16>, InvalidSetting>,
    pub hostname_prefix: String,
    pub collect_interval_minutes: i64,
    pub collect_timeout_seconds: Option<f64>,
    pub session_epoch: f64,
    /// None means auto detection.
    pub secure_cookie: Option<bool>,
    pub base_url: Option<String>,
    pub trusted_proxy: bool,
    pub base_path_proxies: Vec<IpNet>,
    pub metrics_enabled: bool,
    pub update_check: bool,
    pub allow_ephemeral_key: bool,
    pub accept_unreadable_credentials: bool,
    pub captcha_provider: Option<CaptchaProvider>,
    pub captcha_site_key: Option<String>,
    pub strict_worker_urls: bool,
    pub worker_allow_metadata: bool,
    pub worker_allowed_hosts: AllowedHosts,
    pub ip_checks_override: Option<IpChecks>,
    pub activity_asn_url: String,
    pub ip_reputation_url: Option<String>,
    pub telegram_chat_id: Option<String>,
    pub timezone: Option<String>,
    pub ssl_cert_file: Option<PathBuf>,
    pub ssl_cert_dir: Option<PathBuf>,
}

impl ServerSettings {
    /// Read one snapshot. Every problem becomes a finding; refusals leave no settings.
    pub fn read(env: &Env) -> Loaded<Self> {
        let mut ctx = Ctx::new(env);
        let settings = Self::parse_ctx(&mut ctx);
        let refused = !ctx.refusals.is_empty();
        Loaded {
            settings: (!refused).then_some(settings),
            findings: ctx.findings,
            refusals: ctx.refusals,
            consulted: ctx.consulted,
        }
    }

    /// Read a lookup over names. Missing keys and empty values are unset.
    pub fn parse<'a>(
        get: impl FnMut(&'static str) -> Option<&'a str>,
    ) -> Result<Self, InvalidSetting> {
        Self::read(&Env::from_lookup(get)).into_result()
    }

    fn parse_ctx(ctx: &mut Ctx<'_>) -> Self {
        let common = Common::parse(ctx);
        let fleet_port = fleet_port(ctx);
        let hostname_prefix = ctx
            .value("CASHPILOT_HOSTNAME_PREFIX")
            .unwrap_or("cashpilot")
            .to_owned();
        let collect_interval_minutes = ctx
            .integer("CASHPILOT_COLLECT_INTERVAL", "a whole number of minutes")
            .unwrap_or(60);
        let collect_timeout_seconds =
            ctx.integer("CASHPILOT_COLLECT_TIMEOUT", "a number of seconds");
        let session_epoch = ctx
            .integer("CASHPILOT_SESSION_EPOCH", "a number of seconds since 1970")
            .unwrap_or(0.);
        let secure_cookie = match ctx.value("CASHPILOT_SECURE_COOKIE") {
            None => None,
            Some(raw) if raw.trim().eq_ignore_ascii_case("auto") => None,
            Some(raw) => grammar::boolean(raw).or_else(|| {
                ctx.invalid(
                    "CASHPILOT_SECURE_COOKIE",
                    raw,
                    &schema::Type::BoolOrAuto.describe(),
                );
                None
            }),
        };
        let base_url = ctx.url("CASHPILOT_BASE_URL", grammar::HTTP);
        let trusted_proxy = ctx.boolean("CASHPILOT_TRUSTED_PROXY");
        let mut base_path_proxies = Vec::new();
        if let Some(raw) = ctx.value("CASHPILOT_BASE_PATH_PROXIES") {
            for entry in csv(raw) {
                match network(entry) {
                    Some(net) => base_path_proxies.push(net),
                    None => ctx.invalid(
                        "CASHPILOT_BASE_PATH_PROXIES",
                        entry,
                        "an IP address or network",
                    ),
                }
            }
        }
        let metrics_enabled = ctx.boolean("CASHPILOT_METRICS_ENABLED");
        let update_check = ctx.boolean("CASHPILOT_UPDATE_CHECK");
        let allow_ephemeral_key = ctx.boolean("CASHPILOT_ALLOW_EPHEMERAL_KEY");
        let accept_unreadable_credentials = ctx.boolean("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS");
        let captcha_provider = ctx
            .choice("CASHPILOT_CAPTCHA_PROVIDER")
            .map(|name| match name {
                "turnstile" => CaptchaProvider::Turnstile,
                "hcaptcha" => CaptchaProvider::Hcaptcha,
                _ => CaptchaProvider::Recaptcha,
            });
        let captcha_site_key = ctx.text("CASHPILOT_CAPTCHA_SITE_KEY");
        let strict_worker_urls = ctx.choice("CASHPILOT_WORKER_URL_POLICY") == Some("strict");
        let worker_allow_metadata = ctx.boolean("CASHPILOT_WORKER_ALLOW_METADATA");
        let worker_allowed_hosts = AllowedHosts::parse(
            ctx.value("CASHPILOT_WORKER_ALLOWED_HOSTS")
                .unwrap_or_default(),
        );
        let ip_checks_override = ctx
            .choice("CASHPILOT_IP_CHECKS")
            .and_then(|v| IpChecks::parse(Some(v)));
        let activity_asn_url = ctx
            .url("CASHPILOT_ACTIVITY_ASN_URL", grammar::HTTP)
            .unwrap_or_else(|| "https://iptoasn.com/data/ip2asn-combined.tsv.gz".into());
        let ip_reputation_url = ctx.url("CASHPILOT_IP_REPUTATION_URL", grammar::HTTP);
        let telegram_chat_id = ctx.text("CASHPILOT_TELEGRAM_CHAT_ID");
        let timezone = ctx.text("TZ").filter(|tz| !tz.eq_ignore_ascii_case("utc"));
        let ssl_cert_file = ctx.optional_path("SSL_CERT_FILE");
        let ssl_cert_dir = ctx.optional_path("SSL_CERT_DIR");
        Self {
            common,
            fleet_port,
            hostname_prefix,
            collect_interval_minutes,
            collect_timeout_seconds,
            session_epoch,
            secure_cookie,
            base_url,
            trusted_proxy,
            base_path_proxies,
            metrics_enabled,
            update_check,
            allow_ephemeral_key,
            accept_unreadable_credentials,
            captcha_provider,
            captcha_site_key,
            strict_worker_urls,
            worker_allow_metadata,
            worker_allowed_hosts,
            ip_checks_override,
            activity_asn_url,
            ip_reputation_url,
            telegram_chat_id,
            timezone,
            ssl_cert_file,
            ssl_cert_dir,
        }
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
        let base_url_https = self
            .base_url
            .as_deref()
            .is_some_and(|url| url.starts_with("https"));
        self.secure_cookie.unwrap_or(
            base_url_https
                || (self.trusted_proxy
                    && forwarded_proto.is_some_and(|s| s.eq_ignore_ascii_case("https"))),
        )
    }

    /// The environment wins over the dashboard's saved value (§3.2).
    pub fn ip_checks(&self, saved: Option<&str>) -> IpChecks {
        self.ip_checks_override
            .or_else(|| IpChecks::parse(saved))
            .unwrap_or(IpChecks::Local)
    }
}

fn fleet_port(ctx: &mut Ctx<'_>) -> Result<Option<u16>, InvalidSetting> {
    const KEY: &str = "CASHPILOT_FLEET_PORT";
    let Some(raw) = ctx.value(KEY) else {
        return Ok(Some(8443));
    };
    if raw.trim().eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    match grammar::number::<i64>(raw) {
        Some(port @ 1..=65535) => Ok(Some(port as u16)),
        _ => {
            let expected = schema::Type::PortOrOff.describe();
            ctx.invalid(KEY, raw, &expected);
            Err(InvalidSetting {
                key: KEY.into(),
                expected,
                got: Some(raw.to_owned()),
            })
        }
    }
}
