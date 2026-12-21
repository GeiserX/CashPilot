use crate::secrets::{Reader, Secret};
use crate::{
    Common, Env, InvalidSetting, Loaded,
    addresses::{AllowedHosts, network},
    grammar::{self, Ctx, csv},
    schema,
};
use ipnet::IpNet;
use std::{collections::BTreeMap, path::PathBuf};

const ONCHAIN: &str = "CASHPILOT_ONCHAIN_URL_";

/// app/ipgeo.py::_validate_https_url, after the `{ip}` placeholder is filled.
/// `urlsplit` finds a host only after exactly two slashes, so `https:host`,
/// `https:/host` and `https:///host` have none.
fn reputation_url(template: &str) -> bool {
    let url = template.trim().replace("{ip}", "192.0.2.1");
    let authority = url
        .split_once(':')
        .is_some_and(|(_, rest)| rest.starts_with("//") && !rest.starts_with("///"));
    authority
        && !url.contains(['{', '}'])
        && url::Url::parse(&url)
            .is_ok_and(|u| u.scheme() == "https" && u.host_str().is_some_and(|h| !h.is_empty()))
}

/// app/onchain.py::endpoint: http or https, a host, a valid port, and no
/// user name, query or fragment.
fn onchain_url(raw: &str) -> bool {
    let raw = raw.trim();
    !raw.contains(['?', '#'])
        && url::Url::parse(raw.trim_end_matches('/')).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.host_str().is_some_and(|h| !h.is_empty())
                && u.port() != Some(0)
                && u.username().is_empty()
                && u.password().is_none()
        })
}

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
    /// Resolved by `check::server`, which refuses a provider without it.
    pub captcha_secret_key: Option<Secret>,
    pub strict_worker_urls: bool,
    pub worker_allow_metadata: bool,
    pub worker_allowed_hosts: AllowedHosts,
    pub ip_checks_override: Option<IpChecks>,
    /// `None` when the download is off: the variable is set and empty.
    pub activity_asn_url: Option<String>,
    /// `None` when unset, or when 3.x would refuse the lookups.
    pub ip_reputation_url: Option<Secret>,
    /// Umbrel first-run setup token resolved via `CASHPILOT_UMBREL_SETUP_TOKEN[_FILE]`.
    pub umbrel_setup_token: Option<Secret>,
    /// Each `CASHPILOT_ONCHAIN_URL_*` key and its endpoint; `None` turns that
    /// chain's lookups off.
    pub onchain: BTreeMap<&'static str, Option<Secret>>,
    pub telegram_chat_id: Option<String>,
    pub timezone: Option<String>,
    pub ssl_cert_file: Option<PathBuf>,
    pub ssl_cert_dir: Option<PathBuf>,
}

impl ServerSettings {
    /// Read one snapshot. Every problem becomes a finding; refusals leave no settings.
    pub fn read(env: &Env) -> Loaded<Self> {
        let mut ctx = Ctx::new(env);
        let mut settings = Self::parse_ctx(&mut ctx);
        ctx.record_rest(crate::check::Role::Server);
        let mut secrets = Reader::new(env);
        let mut resolved = Vec::new();
        // ipgeo.py refuses any lookup whose URL is not https with a host.
        let reputation = secrets.url(
            schema::key("CASHPILOT_IP_REPUTATION_URL"),
            reputation_url,
            "an https URL with a host",
        );
        settings.ip_reputation_url = reputation.secret.clone();
        resolved.push(("CASHPILOT_IP_REPUTATION_URL", reputation));
        let umbrel = secrets.plain(schema::key("CASHPILOT_UMBREL_SETUP_TOKEN"));
        settings.umbrel_setup_token = umbrel.secret.clone();
        resolved.push(("CASHPILOT_UMBREL_SETUP_TOKEN", umbrel));
        for key in schema::keys()
            .iter()
            .filter(|k| k.name.starts_with(ONCHAIN))
        {
            let endpoint = secrets.url(
                key,
                onchain_url,
                "an http or https base URL without a user name, a query or a fragment",
            );
            settings.onchain.insert(key.name, endpoint.secret.clone());
            resolved.push((key.name, endpoint));
        }
        let mut findings = ctx.findings;
        findings.append(&mut secrets.findings);
        let mut refusals = ctx.refusals;
        refusals.append(&mut secrets.refusals);
        let mut rejected = ctx.rejected;
        rejected.append(&mut secrets.rejected);
        let (data_dir, fleet_dir) = (
            settings.common.data_dir.clone(),
            settings.common.fleet_dir.clone(),
        );
        Loaded {
            settings: refusals.is_empty().then_some(settings),
            findings,
            refusals,
            consulted: ctx.consulted,
            resolved,
            rejected,
            used: ctx.used,
            reads: ctx.reads,
            data_dir,
            fleet_dir,
        }
    }

    /// Read a lookup over names. Missing keys and empty values are unset.
    pub fn parse<'a>(
        get: impl FnMut(&'static str) -> Option<&'a str>,
    ) -> Result<Self, InvalidSetting> {
        Self::read(&Env::from_lookup(get)).into_result()
    }

    /// app/version.py current(). Python strip also removes ASCII separators.
    pub fn release_version(raw: Option<&str>) -> &str {
        raw.map(|s| {
            s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        })
        .filter(|s| !s.is_empty())
        .unwrap_or("dev")
    }

    fn parse_ctx(ctx: &mut Ctx<'_>) -> Self {
        let mut common = Common::parse(ctx);
        common.version = Self::release_version(ctx.value("CASHPILOT_VERSION")).to_owned();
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
                ctx.invalid("CASHPILOT_SECURE_COOKIE", raw, schema::Type::BoolOrAuto);
                None
            }),
        };
        let base_url = ctx.url("CASHPILOT_BASE_URL");
        let trusted_proxy = ctx.boolean("CASHPILOT_TRUSTED_PROXY");
        let mut base_path_proxies = Vec::new();
        if let Some(raw) = ctx.value("CASHPILOT_BASE_PATH_PROXIES") {
            let mut kept = Vec::new();
            for entry in csv(raw) {
                match network(entry) {
                    Some(net) => {
                        base_path_proxies.push(net);
                        kept.push(entry);
                    }
                    None => {
                        ctx.invalid(
                            "CASHPILOT_BASE_PATH_PROXIES",
                            entry,
                            "an IP address or network",
                        );
                    }
                }
            }
            if kept.len() < csv(raw).count() {
                ctx.kept("CASHPILOT_BASE_PATH_PROXIES", &kept, ",");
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
        const HOSTS: &str = "CASHPILOT_WORKER_ALLOWED_HOSTS";
        let raw_hosts = ctx.value(HOSTS).unwrap_or_default();
        let (worker_allowed_hosts, skipped) = AllowedHosts::parse(raw_hosts);
        for entry in &skipped {
            ctx.invalid(HOSTS, entry, "a network, a *.suffix or a host name");
        }
        if !skipped.is_empty() {
            let kept: Vec<_> = csv(raw_hosts).filter(|e| !skipped.contains(e)).collect();
            ctx.kept(HOSTS, &kept, ",");
        }
        let ip_checks_override = ctx
            .choice("CASHPILOT_IP_CHECKS")
            .and_then(|v| IpChecks::parse(Some(v)));
        // An empty value turned the download off in 3.x, and still does.
        let activity_asn_url = (!ctx.off("CASHPILOT_ACTIVITY_ASN_URL")).then(|| {
            ctx.url("CASHPILOT_ACTIVITY_ASN_URL")
                .unwrap_or_else(|| "https://iptoasn.com/data/ip2asn-combined.tsv.gz".into())
        });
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
            captcha_secret_key: None,
            strict_worker_urls,
            worker_allow_metadata,
            worker_allowed_hosts,
            ip_checks_override,
            activity_asn_url,
            ip_reputation_url: None,
            umbrel_setup_token: None,
            onchain: BTreeMap::new(),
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
        _ => Err(ctx.invalid(KEY, raw, schema::Type::PortOrOff)),
    }
}
