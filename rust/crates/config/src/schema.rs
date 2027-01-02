//! Every setting the server, the worker and their packages know, declared once.
//!
//! The parser, `check`, the generated docs and packaging lists, and the name
//! lint all read this table. A key that is missing here does not exist.

/// Which process reads a key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Server,
    Worker,
    Both,
    /// Compose interpolation only: host binds and host ports. No binary reads it.
    Compose,
    /// The Home Assistant add-on launcher.
    Launcher,
    /// CashPilot Desktop. The server and the worker never read it.
    Desktop,
}

impl Role {
    pub fn server(self) -> bool {
        matches!(self, Self::Server | Self::Both)
    }

    pub fn worker(self) -> bool {
        matches!(self, Self::Worker | Self::Both)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Worker => "worker",
            Self::Both => "server and worker",
            Self::Compose => "compose only",
            Self::Launcher => "Home Assistant launcher",
            Self::Desktop => "Desktop",
        }
    }
}

/// The value grammar (§3.4 of the 4.0 proposal).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Type {
    /// `1/0/true/false/yes/no/on/off`, any case, trimmed.
    Bool,
    /// A boolean, or `auto`.
    BoolOrAuto,
    /// A whole number in base ten.
    Integer,
    /// A decimal number.
    Number,
    /// A port from 1 through 65535, or `off`.
    PortOrOff,
    Enum(&'static [&'static str]),
    /// Comma-separated entries.
    List,
    /// Colon-separated paths. Only the legacy `CASHPILOT_ALLOWED_VOLUME_ROOTS`.
    ColonList,
    /// Comma-separated `name=value` pairs.
    Pairs,
    /// A URL with one of these schemes. Userinfo, a query and a fragment
    /// are allowed.
    Url(&'static [&'static str]),
    /// A Docker endpoint: `unix`, `tcp` or `http` (`https`/TLS, `ssh` and `npipe` are refused in 4.0).
    DockerHost,
    /// An IP address.
    Address,
    Path,
    /// A container image reference.
    Image,
    Text,
    /// Read through the secrets module. Never shown, never logged.
    Secret,
}

impl Type {
    pub fn describe(self) -> String {
        match self {
            Self::Bool => "true or false".into(),
            Self::BoolOrAuto => "auto, true or false".into(),
            Self::Integer => "a whole number".into(),
            Self::Number => "a number".into(),
            Self::PortOrOff => "a port from 1 through 65535, or off".into(),
            Self::Enum(values) => one_of(values),
            Self::List => "a comma-separated list".into(),
            Self::ColonList => "a colon-separated list of paths".into(),
            Self::Pairs => "comma-separated name=value pairs".into(),
            Self::Url(schemes) => format!("an {} URL", one_of(schemes)),
            Self::DockerHost => {
                "a unix, tcp or http address (`https`/TLS, `ssh` and `npipe` are not supported in 4.0 yet)"
                    .into()
            }
            Self::Address => "an IP address".into(),
            Self::Path => "a path".into(),
            Self::Image => "an image reference".into(),
            Self::Text => "text".into(),
            Self::Secret => "a secret".into(),
        }
    }
}

/// The schemes each URL key takes.
pub const HTTP: &[&str] = &["http", "https"];
pub const HTTPS: &[&str] = &["https"];
pub const PROXY: &[&str] = &["http", "https", "socks5", "socks5h"];

pub(crate) fn one_of(values: &[&str]) -> String {
    match values {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// The built-in value when the environment does not set the key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Default {
    /// A literal, parsed with the key's own grammar.
    Value(&'static str),
    /// Read from or written to a file in a data folder.
    Generated(&'static str),
    /// Worked out at run time.
    Derived(&'static str),
    /// The dashboard's value, then this literal.
    Dashboard(&'static str),
    None,
}

impl Default {
    pub fn describe(self) -> String {
        match self {
            Self::Value("") | Self::None => "unset".into(),
            Self::Value(value) => format!("`{value}`"),
            Self::Generated(place) => format!("generated, stored in `{place}`"),
            Self::Derived(how) => how.into(),
            Self::Dashboard(value) => format!("the dashboard's setting, else `{value}`"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    /// Addresses, ports, paths, proxy trust, endpoints: environment, then default.
    Deploy,
    /// The dashboard also edits it. The environment wins and the dashboard shows it read-only.
    Dashboard,
    /// A box owner's lock. The dashboard cannot change it on purpose.
    BoxLock,
    Secret,
    /// Tests and development. Not documented for owners.
    Hidden,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Deploy => "deploy",
            Self::Dashboard => "dashboard-editable",
            Self::BoxLock => "box lock",
            Self::Secret => "secret",
            Self::Hidden => "hidden",
        }
    }
}

/// What happens to a value the grammar rejects (§3.4, decision D7).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Invalid {
    /// 3.x crashed at start, or the key is new in 4.x: refuse to start with a named error.
    Refuse,
    /// 3.x silently fell back: keep that fallback and warn at each start.
    Fallback(&'static str),
    /// 3.x failed only when the value was used: warn at start, fail the same operation.
    Deferred(&'static str),
    /// 3.x skipped bad list entries: skip them and warn.
    Skip,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    /// The same name as in 3.x.
    Keep,
    /// The old name still works, and `check` lists it. No startup line, so a rollback stays clean.
    Legacy(&'static str),
    /// No longer a setting. `check` lists it. No startup line.
    Constant(&'static str),
    /// 4.x ignores it and logs one line saying it is harmless to keep.
    Ignored(&'static str),
    /// Read by nothing. 4.x ignores it and logs one line.
    Removed(&'static str),
}

/// Packages that expose a key to owners.
pub mod platform {
    pub const COMPOSE: u8 = 1;
    pub const UNRAID: u8 = 1 << 1;
    pub const STORES: u8 = 1 << 2;
    pub const HA: u8 = 1 << 3;
    pub const UMBREL: u8 = 1 << 4;
    pub const VM: u8 = 1 << 5;
    pub const STANDARD: u8 = COMPOSE | UNRAID | STORES;
    pub const NONE: u8 = 0;
}

/// How 3.x read a raw value, when the uniform grammar reads it differently.
/// Returns the 3.x reading and the 4.x reading.
pub type Meaning = fn(&str) -> Option<(&'static str, &'static str)>;

pub struct Key {
    pub name: &'static str,
    /// A short label for dashboards and generated forms.
    pub label: &'static str,
    pub role: Role,
    pub ty: Type,
    pub default: Default,
    /// Read through the secrets module, redacted, and accepted as `<name>_FILE`.
    pub secret: bool,
    pub kind: Kind,
    pub invalid: Invalid,
    pub status: Status,
    pub doc: &'static str,
    /// Bit set of [`platform`] values.
    pub platforms: u8,
    /// A valid value for the customised-install matrix and the generated examples.
    pub example: &'static str,
    /// What 3.x did with an explicit empty value, when that was not the default.
    /// 4.x treats every empty value as unset.
    pub blank: Option<&'static str>,
    /// A named exception to "empty means unset": as in 3.x, an empty value
    /// turns the feature off. `check` shows it as off and says nothing more.
    pub empty_off: bool,
    pub meaning: Option<Meaning>,
    /// Exact generated-table wording for keys whose bad-value behavior is
    /// conditional on the endpoint they are used with.
    pub bad_value: Option<&'static str>,
}

impl Key {
    pub fn file_name(&self) -> Option<String> {
        self.secret.then(|| format!("{}_FILE", self.name))
    }

    pub fn current(&self) -> bool {
        self.status == Status::Keep
    }

    pub fn exposed(&self, platform: u8) -> bool {
        self.current() && self.kind != Kind::Hidden && self.platforms & platform != 0
    }
}

pub fn keys() -> &'static [Key] {
    KEYS
}

/// The entry for a variable name. A `<secret>_FILE` name resolves to its secret.
pub fn lookup(name: &str) -> Option<&'static Key> {
    KEYS.iter().find(|key| key.name == name).or_else(|| {
        let base = name.strip_suffix("_FILE")?;
        KEYS.iter().find(|key| key.secret && key.name == base)
    })
}

pub(crate) fn key(name: &str) -> &'static Key {
    KEYS.iter()
        .find(|key| key.name == name)
        .unwrap_or_else(|| panic!("{name} is not in the schema"))
}

/// Names in the product prefix that are not settings: build tags, script
/// delimiters, internal flags and other clients' variables.
pub fn exclusions() -> impl Iterator<Item = &'static str> {
    include_str!("../lint-exclusions.txt")
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|line| !line.is_empty())
}

const fn key_(name: &'static str, label: &'static str, role: Role, ty: Type) -> Key {
    Key {
        name,
        label,
        role,
        ty,
        default: Default::None,
        secret: false,
        kind: Kind::Deploy,
        invalid: Invalid::Fallback("unset"),
        status: Status::Keep,
        doc: "",
        platforms: platform::STANDARD,
        example: "",
        blank: None,
        empty_off: false,
        meaning: None,
        bad_value: None,
    }
}

const fn secret(name: &'static str, label: &'static str, role: Role) -> Key {
    Key {
        secret: true,
        kind: Kind::Secret,
        invalid: Invalid::Refuse,
        ..key_(name, label, role, Type::Secret)
    }
}

const BOOL: Type = Type::Bool;
use Role::{Both, Compose, Desktop, Launcher, Server, Worker};

const CAPTCHA: &[&str] = &["turnstile", "hcaptcha", "recaptcha"];

// 3.x lowercased these two without trimming, and metrics accepted only 1, true and yes.
fn metrics_meaning(raw: &str) -> Option<(&'static str, &'static str)> {
    let old = matches!(raw.to_ascii_lowercase().as_str(), "1" | "true" | "yes");
    let new = crate::grammar::boolean(raw) == Some(true);
    (old != new).then_some(("off", "on"))
}

fn secure_cookie_meaning(raw: &str) -> Option<(&'static str, &'static str)> {
    let old = crate::grammar::boolean_untrimmed(&raw.to_ascii_lowercase());
    let new = crate::grammar::boolean(raw);
    let name = |value: Option<bool>| match value {
        Some(true) => "on",
        Some(false) => "off",
        None => "auto",
    };
    (old != new && !(new.is_none() && old.is_none())).then(|| (name(old), name(new)))
}

// app/worker_proxy.py accepted only the exact word true.
fn metadata_meaning(raw: &str) -> Option<(&'static str, &'static str)> {
    let old = raw.trim().eq_ignore_ascii_case("true");
    let new = crate::grammar::boolean(raw) == Some(true);
    (old != new).then_some(("off", "on"))
}

// An empty value stays unlocked, but spaces alone kept the lock in 3.x and keep it now.
fn upgrade_meaning(raw: &str) -> Option<(&'static str, &'static str)> {
    (!raw.is_empty() && raw.trim().is_empty()).then_some(("locked", "locked"))
}

static KEYS: &[Key] = &[
    // ---- Server --------------------------------------------------------
    Key {
        default: Default::Generated("<data>/.secret_key"),
        doc: "Signs login sessions; it does not encrypt credentials. Order: `CASHPILOT_SECRET_KEY_FILE`, this variable, `<data>/.secret_key`, then a new key written there. Known placeholders such as `changeme` are ignored with a warning. A different key only signs everyone out.",
        example: "s3ssion-key-example-0123456789abcdef",
        ..secret("CASHPILOT_SECRET_KEY", "Session key", Server)
    },
    Key {
        default: Default::Value("0"),
        invalid: Invalid::Refuse,
        doc: "Sessions issued before this Unix time are refused. Raise it to sign everyone out.",
        example: "1700000000",
        ..key_(
            "CASHPILOT_SESSION_EPOCH",
            "Session epoch",
            Server,
            Type::Number,
        )
    },
    Key {
        default: Default::Value("auto"),
        invalid: Invalid::Fallback("auto"),
        doc: "Mark the session cookie Secure. `auto` turns it on for an `https` `CASHPILOT_BASE_URL`, or for HTTPS reported by a trusted proxy.",
        example: "true",
        meaning: Some(secure_cookie_meaning),
        ..key_(
            "CASHPILOT_SECURE_COOKIE",
            "Secure cookie",
            Server,
            Type::BoolOrAuto,
        )
    },
    Key {
        invalid: Invalid::Fallback("unset"),
        doc: "The dashboard's public address, such as `https://cashpilot.example`. An `https` address turns on secure cookies.",
        example: "https://cashpilot.example",
        ..key_(
            "CASHPILOT_BASE_URL",
            "Public address",
            Server,
            Type::Url(HTTP),
        )
    },
    Key {
        default: Default::Value("false"),
        invalid: Invalid::Fallback("off"),
        doc: "Trust `X-Forwarded-Proto` and `X-Forwarded-For` from the direct peer. Turn it on only behind your own reverse proxy.",
        example: "true",
        ..key_("CASHPILOT_TRUSTED_PROXY", "Trusted proxy", Server, BOOL)
    },
    Key {
        invalid: Invalid::Skip,
        doc: "Addresses or networks, comma-separated, that may serve the dashboard under a path prefix, such as Home Assistant ingress. Netmask spellings such as `10.0.0.0/255.0.0.0` work.",
        example: "172.30.32.2,10.0.0.0/255.0.0.0",
        platforms: platform::STANDARD | platform::HA,
        ..key_(
            "CASHPILOT_BASE_PATH_PROXIES",
            "Path-prefix proxies",
            Server,
            Type::List,
        )
    },
    Key {
        default: Default::Generated("<data>/.fernet_key"),
        doc: "Encrypts stored credentials. Order: `CASHPILOT_ENCRYPTION_KEY_FILE`, `<data>/.fernet_key`, this variable, then a new key written to `<data>/.fernet_key`. A stored key wins over this variable, with a warning, because a different key cannot read the stored credentials.",
        example: "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVowMTIzNDU=",
        ..secret("CASHPILOT_ENCRYPTION_KEY", "Encryption key", Server)
    },
    Key {
        default: Default::Value("false"),
        invalid: Invalid::Fallback("off"),
        doc: "Start even when the encryption key cannot be stored, so stored credentials are lost at the next restart. For recovery only.",
        example: "true",
        ..key_(
            "CASHPILOT_ALLOW_EPHEMERAL_KEY",
            "Allow a temporary key",
            Server,
            BOOL,
        )
    },
    Key {
        default: Default::Value("false"),
        invalid: Invalid::Fallback("off"),
        doc: "Start with an encryption key that cannot read the credentials already stored. For recovery only.",
        example: "true",
        ..key_(
            "CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS",
            "Accept unreadable credentials",
            Server,
            BOOL,
        )
    },
    Key {
        default: Default::Generated("<fleet>/.fleet_key"),
        doc: "The shared key that enrols boxes. Order: `CASHPILOT_API_KEY_FILE`, this variable, `<fleet>/.fleet_key`, then a new key written there. When this variable and the file disagree, the variable wins with a warning.",
        example: "fleet-key-example-0123456789abcdef",
        platforms: platform::STANDARD | platform::VM,
        ..secret("CASHPILOT_API_KEY", "Fleet key", Both)
    },
    Key {
        default: Default::Value("/fleet"),
        blank: Some("the working folder"),
        doc: "Folder of the shared fleet key file.",
        example: "/srv/fleet",
        platforms: platform::HA,
        ..key_("CASHPILOT_FLEET_DIR", "Fleet key folder", Both, Type::Path)
    },
    Key {
        doc: "An optional bearer key with owner rights, for automation.",
        example: "admin-key-example-0123456789abcdef",
        ..secret("CASHPILOT_ADMIN_API_KEY", "Admin API key", Server)
    },
    Key {
        doc: "An optional bearer key that reads earnings and changes nothing, for Home Assistant, Grafana or cashpilot-mcp.",
        example: "readonly-key-example-0123456789abcdef",
        ..secret("CASHPILOT_READONLY_API_KEY", "Read-only API key", Server)
    },
    Key {
        default: Default::Value("/data"),
        blank: Some("the working folder"),
        doc: "The server's database and key files, or the worker's state files.",
        example: "/srv/cashpilot",
        platforms: platform::HA,
        ..key_("CASHPILOT_DATA_DIR", "Data folder", Both, Type::Path)
    },
    Key {
        default: Default::Value("8443"),
        invalid: Invalid::Deferred(
            "the fleet listener stays closed and the dashboard still starts",
        ),
        doc: "Port of the TLS listener for boxes and phones. In compose it is also the host port. `off` closes the listener: use it only where no port is mapped, such as Home Assistant.",
        example: "9443",
        platforms: platform::STANDARD | platform::HA,
        ..key_(
            "CASHPILOT_FLEET_PORT",
            "Fleet port",
            Server,
            Type::PortOrOff,
        )
    },
    Key {
        default: Default::Value("cashpilot"),
        blank: Some("no prefix"),
        doc: "Starts the device name that a service registers with its provider when a deploy names no host, as `<prefix>-<code of the box>`. Container names stay `cashpilot-<service>`.",
        example: "earn",
        ..key_(
            "CASHPILOT_HOSTNAME_PREFIX",
            "Device name prefix",
            Server,
            Type::Text,
        )
    },
    Key {
        default: Default::Value("60"),
        invalid: Invalid::Refuse,
        doc: "Minutes between earnings collections.",
        example: "30",
        ..key_(
            "CASHPILOT_COLLECT_INTERVAL",
            "Collection interval",
            Server,
            Type::Integer,
        )
    },
    Key {
        default: Default::Derived("80% of the interval, at most 600 seconds"),
        invalid: Invalid::Refuse,
        doc: "Time limit in seconds for one collection run, capped at 90% of the interval.",
        example: "120",
        ..key_(
            "CASHPILOT_COLLECT_TIMEOUT",
            "Collection time limit",
            Server,
            Type::Number,
        )
    },
    Key {
        default: Default::Value("dev"),
        invalid: Invalid::Fallback("dev"),
        platforms: platform::NONE,
        doc: "Release tag supplied by the server image. Read once when the server starts.",
        example: "4.0.1",
        ..key_("CASHPILOT_VERSION", "Version", Server, Type::Text)
    },
    Key {
        default: Default::Value("false"),
        invalid: Invalid::Fallback("off"),
        doc: "Serve Prometheus metrics at `/metrics`.",
        example: "true",
        meaning: Some(metrics_meaning),
        ..key_(
            "CASHPILOT_METRICS_ENABLED",
            "Prometheus metrics",
            Server,
            BOOL,
        )
    },
    Key {
        doc: "An optional bearer token that `/metrics` then requires.",
        example: "metrics-token-example",
        ..secret("CASHPILOT_METRICS_TOKEN", "Metrics token", Server)
    },
    Key {
        default: Default::Value(""),
        invalid: Invalid::Refuse,
        doc: "A CAPTCHA on the sign-in page: `turnstile`, `hcaptcha` or `recaptcha`. Unset means none. It needs both keys below, or the start refuses.",
        example: "turnstile",
        ..key_(
            "CASHPILOT_CAPTCHA_PROVIDER",
            "CAPTCHA provider",
            Server,
            Type::Enum(CAPTCHA),
        )
    },
    Key {
        doc: "The CAPTCHA provider's site key.",
        example: "site-key-example",
        ..key_(
            "CASHPILOT_CAPTCHA_SITE_KEY",
            "CAPTCHA site key",
            Server,
            Type::Text,
        )
    },
    Key {
        doc: "The CAPTCHA provider's secret key.",
        example: "captcha-secret-example",
        ..secret("CASHPILOT_CAPTCHA_SECRET_KEY", "CAPTCHA secret key", Server)
    },
    Key {
        default: Default::Value("true"),
        invalid: Invalid::Fallback("on"),
        doc: "Warn when the containers drift from the catalog. On a worker it is the box owner's lock: `false` stops this box reporting drift.",
        example: "false",
        ..key_("CASHPILOT_DRIFT_WARNINGS", "Drift warnings", Both, BOOL)
    },
    Key {
        status: Status::Removed("it never changed the log"),
        platforms: platform::NONE,
        doc: "No longer used.",
        example: "info,json",
        ..key_("CASHPILOT_LOG", "Log level and format", Both, Type::Text)
    },
    Key {
        default: Default::Value("true"),
        invalid: Invalid::Fallback("on"),
        doc: "Check GitHub for new releases.",
        example: "false",
        ..key_("CASHPILOT_UPDATE_CHECK", "Update check", Server, BOOL)
    },
    Key {
        doc: "An ntfy topic URL for notifications. It can hold credentials, so it is treated as a secret.",
        example: "https://ntfy.example/cashpilot",
        invalid: Invalid::Deferred("ntfy notifications are off"),
        ..secret("CASHPILOT_NTFY_URL", "ntfy URL", Server)
    },
    Key {
        doc: "A webhook URL for notifications. It can hold credentials, so it is treated as a secret.",
        example: "https://hooks.example/cashpilot",
        invalid: Invalid::Deferred("webhook notifications are off"),
        ..secret("CASHPILOT_WEBHOOK_URL", "Webhook URL", Server)
    },
    Key {
        doc: "A Telegram bot token for notifications.",
        example: "123456:telegram-token-example",
        invalid: Invalid::Deferred("Telegram notifications are off"),
        ..secret("CASHPILOT_TELEGRAM_BOT_TOKEN", "Telegram bot token", Server)
    },
    Key {
        doc: "The Telegram chat that receives notifications.",
        example: "-1001234567890",
        ..key_(
            "CASHPILOT_TELEGRAM_CHAT_ID",
            "Telegram chat",
            Server,
            Type::Text,
        )
    },
    Key {
        default: Default::Value("permissive"),
        invalid: Invalid::Fallback("permissive"),
        doc: "`strict` accepts only worker addresses in `CASHPILOT_WORKER_ALLOWED_HOSTS`. `permissive` accepts any address except loopback, link-local and cloud metadata ones. In both, a public address needs `https`.",
        example: "strict",
        ..key_(
            "CASHPILOT_WORKER_URL_POLICY",
            "Worker address policy",
            Server,
            Type::Enum(&["permissive", "strict"]),
        )
    },
    Key {
        default: Default::Value("false"),
        invalid: Invalid::Fallback("off"),
        doc: "Allow cloud metadata addresses as worker addresses. Leave it off.",
        example: "true",
        meaning: Some(metadata_meaning),
        ..key_(
            "CASHPILOT_WORKER_ALLOW_METADATA",
            "Allow metadata addresses",
            Server,
            BOOL,
        )
    },
    Key {
        doc: "Networks, `*.suffix` names and exact names, comma-separated, that the strict worker address policy accepts.",
        example: "192.168.1.0/24,*.lan",
        invalid: Invalid::Skip,
        ..key_(
            "CASHPILOT_WORKER_ALLOWED_HOSTS",
            "Allowed worker hosts",
            Server,
            Type::List,
        )
    },
    Key {
        default: Default::Value("https://iptoasn.com/data/ip2asn-combined.tsv.gz"),
        invalid: Invalid::Deferred("the network-name download fails"),
        empty_off: true,
        doc: "Where the IP-to-network table for the activity view comes from. Set it empty to turn the download off.",
        example: "https://mirror.example/ip2asn.tsv.gz",
        ..key_(
            "CASHPILOT_ACTIVITY_ASN_URL",
            "Network table URL",
            Server,
            Type::Url(HTTP),
        )
    },
    Key {
        ty: Type::Url(HTTPS),
        invalid: Invalid::Deferred("reputation lookups are off, so every address stays unknown"),
        doc: "An optional ipapi-compatible URL template for the IP checks, such as `https://api.ipapi.is/?q={ip}&key=<key>`. HTTPS only. It can hold an API key, so it is treated as a secret.",
        example: "https://reputation.example/check?q={ip}&key=example-key",
        ..secret("CASHPILOT_IP_REPUTATION_URL", "IP reputation URL", Server)
    },
    Key {
        default: Default::Dashboard("local"),
        kind: Kind::Dashboard,
        invalid: Invalid::Fallback("the dashboard's setting"),
        doc: "IP checks: `off`, `local` or `online`. Set here, it wins and the dashboard shows it read-only.",
        example: "off",
        ..key_(
            "CASHPILOT_IP_CHECKS",
            "IP checks",
            Server,
            Type::Enum(&["off", "local", "online"]),
        )
    },
    onchain(
        "CASHPILOT_ONCHAIN_URL_ETHEREUM",
        "Ethereum RPC",
        "https://ethereum-rpc.publicnode.com",
    ),
    onchain(
        "CASHPILOT_ONCHAIN_URL_ETHEREUM_CLASSIC",
        "Ethereum Classic RPC",
        "https://geth-at.etc-network.info",
    ),
    onchain(
        "CASHPILOT_ONCHAIN_URL_POLYGON",
        "Polygon RPC",
        "https://polygon-bor-rpc.publicnode.com",
    ),
    onchain(
        "CASHPILOT_ONCHAIN_URL_SOLANA",
        "Solana RPC",
        "https://api.mainnet-beta.solana.com",
    ),
    onchain(
        "CASHPILOT_ONCHAIN_URL_BITCOIN",
        "Bitcoin API",
        "https://mempool.space/api",
    ),
    onchain(
        "CASHPILOT_ONCHAIN_URL_KASPA",
        "Kaspa API",
        "https://api.kaspa.org",
    ),
    Key {
        doc: "An Etherscan API key for payout receipts.",
        example: "etherscan-key-example",
        invalid: Invalid::Deferred("payout receipts on EVM chains are off"),
        ..secret("CASHPILOT_ETHERSCAN_API_KEY", "Etherscan API key", Server)
    },
    Key {
        doc: "Umbrel only. The first-run setup token, read only while no user exists.",
        example: "umbrel-setup-token-example",
        platforms: platform::UMBREL,
        ..secret("CASHPILOT_UMBREL_SETUP_TOKEN", "Umbrel setup token", Server)
    },
    Key {
        default: Default::Value("UTC"),
        invalid: Invalid::Fallback("UTC"),
        doc: "The time zone, as an IANA name such as `Europe/Madrid`. The owner's saved time zone wins over it.",
        example: "Europe/Madrid",
        ..key_("TZ", "Time zone", Both, Type::Text)
    },
    Key {
        doc: "A CA bundle for outbound HTTPS.",
        example: "/etc/ssl/certs/ca-certificates.crt",
        platforms: platform::COMPOSE,
        ..key_("SSL_CERT_FILE", "CA bundle file", Server, Type::Path)
    },
    Key {
        doc: "A folder of CA certificates for outbound HTTPS.",
        example: "/etc/ssl/certs",
        platforms: platform::COMPOSE,
        ..key_("SSL_CERT_DIR", "CA folder", Server, Type::Path)
    },
    proxy("HTTP_PROXY", "HTTP proxy"),
    proxy("HTTPS_PROXY", "HTTPS proxy"),
    proxy("ALL_PROXY", "Proxy for all schemes"),
    Key {
        doc: "Hosts that skip the outbound proxy, comma-separated.",
        example: "localhost,.lan",
        platforms: platform::NONE,
        ..key_("NO_PROXY", "No proxy for", Both, Type::List)
    },
    Key {
        default: Default::Value("127.0.0.1"),
        doc: "Compose only. The host address the dashboard port binds to.",
        example: "0.0.0.0",
        platforms: platform::COMPOSE,
        ..key_(
            "CASHPILOT_BIND_ADDR",
            "Dashboard bind address",
            Compose,
            Type::Address,
        )
    },
    Key {
        default: Default::Value("8080"),
        doc: "Compose only. The host port of the dashboard.",
        example: "8090",
        platforms: platform::COMPOSE,
        ..key_(
            "CASHPILOT_UI_PORT",
            "Dashboard host port",
            Compose,
            Type::Integer,
        )
    },
    // ---- Worker --------------------------------------------------------
    Key {
        invalid: Invalid::Deferred("the worker cannot report"),
        doc: "The dashboard this worker reports to, such as `http://192.168.1.10:8080`. Unset, the worker does not report, as in Desktop mode.",
        example: "http://192.168.1.10:8080",
        platforms: platform::STANDARD | platform::VM,
        ..key_(
            "CASHPILOT_UI_URL",
            "Dashboard address",
            Worker,
            Type::Url(HTTP),
        )
    },
    Key {
        doc: "A one-time enrolment token from Add a box. You can remove it after the first claim.",
        example: "enrol-token-example",
        platforms: platform::STANDARD | platform::VM,
        ..secret("CASHPILOT_ENROLL_TOKEN", "Enrolment token", Worker)
    },
    Key {
        default: Default::Derived("the host name"),
        blank: Some("an empty name"),
        doc: "The name the dashboard shows for this box.",
        example: "living-room",
        platforms: platform::STANDARD | platform::VM,
        ..key_("CASHPILOT_WORKER_NAME", "Box name", Worker, Type::Text)
    },
    Key {
        invalid: Invalid::Deferred("Docker cannot publish the worker port"),
        doc: "The host address the compose file publishes the worker port on. The worker never advertises it; set `CASHPILOT_WORKER_URL` for that.",
        example: "192.168.1.20",
        platforms: platform::STANDARD | platform::VM,
        ..key_(
            "CASHPILOT_WORKER_BIND_ADDR",
            "Worker bind address",
            Worker,
            Type::Address,
        )
    },
    Key {
        default: Default::Derived("this machine's address on port 8081"),
        invalid: Invalid::Deferred("the dashboard cannot reach this worker"),
        doc: "The address the dashboard uses to reach this worker.",
        example: "http://192.168.1.20:8081",
        platforms: platform::STANDARD | platform::VM,
        ..key_(
            "CASHPILOT_WORKER_URL",
            "Worker address",
            Worker,
            Type::Url(HTTP),
        )
    },
    Key {
        invalid: Invalid::Refuse,
        status: Status::Ignored(
            "set CASHPILOT_WORKER_URL instead; while that is unset this port still goes into the advertised address",
        ),
        platforms: platform::NONE,
        doc: "No longer used. The worker always listens on 8081.",
        example: "8081",
        ..key_("CASHPILOT_PORT", "Advertised port", Worker, Type::Integer)
    },
    Key {
        doc: "Set by the Secure VM installer: the name of the box this VM serves.",
        example: "living-room",
        platforms: platform::VM,
        ..key_("CASHPILOT_SECURE_VM_OF", "Secure VM of", Worker, Type::Text)
    },
    Key {
        invalid: Invalid::Skip,
        doc: "AxeOS and cgminer addresses on the LAN, comma-separated, such as `axeos://192.168.1.50,cgminer://192.168.1.51:4028`.",
        example: "axeos://192.168.1.50",
        ..key_("CASHPILOT_MINERS", "LAN miners", Worker, Type::List)
    },
    Key {
        default: Default::Derived("detected from the hardware"),
        invalid: Invalid::Fallback("detected"),
        doc: "`residential` or `hosting`, when detection gets it wrong.",
        example: "residential",
        ..key_(
            "CASHPILOT_WORKER_NETWORK",
            "Network type",
            Worker,
            Type::Enum(&["residential", "hosting"]),
        )
    },
    Key {
        default: Default::Value("true"),
        invalid: Invalid::Fallback("on"),
        doc: "Look up this box's public address.",
        example: "false",
        ..key_(
            "CASHPILOT_EGRESS_DETECT",
            "Detect public address",
            Worker,
            BOOL,
        )
    },
    Key {
        default: Default::Derived("detected"),
        invalid: Invalid::Fallback("detected"),
        doc: "This box's public address, when detection should not run. Private addresses are ignored.",
        example: "203.0.114.7",
        ..key_(
            "CASHPILOT_EGRESS_IP",
            "Public address",
            Worker,
            Type::Address,
        )
    },
    Key {
        default: Default::Derived("three public lookup services"),
        invalid: Invalid::Deferred("the public address lookup fails"),
        doc: "One service that returns this box's public address as plain text.",
        example: "https://ip.example",
        ..key_(
            "CASHPILOT_EGRESS_IP_URL",
            "Public address lookup",
            Worker,
            Type::Url(HTTP),
        )
    },
    Key {
        default: Default::Value("600"),
        invalid: Invalid::Fallback("600"),
        doc: "Seconds between two checks that no running tunnel leaves from this box's own public address, from 10 through 3600.",
        example: "300",
        ..key_(
            "CASHPILOT_OWN_IP_CHECK_SECONDS",
            "Tunnel address check",
            Worker,
            Type::Integer,
        )
    },
    Key {
        status: Status::Legacy("CASHPILOT_PROXY_BIND_MOUNTS"),
        invalid: Invalid::Skip,
        platforms: platform::NONE,
        doc: "The old, colon-separated list of host folders earners may bind.",
        example: "/mnt/user/storj",
        ..key_(
            "CASHPILOT_ALLOWED_VOLUME_ROOTS",
            "Allowed volume roots",
            Worker,
            Type::ColonList,
        )
    },
    Key {
        kind: Kind::BoxLock,
        invalid: Invalid::Skip,
        doc: "Host folders, comma-separated, that earners may bind. The socket proxy gets the same list.",
        example: "/mnt/user/storj",
        ..key_(
            "CASHPILOT_PROXY_BIND_MOUNTS",
            "Allowed bind mounts",
            Worker,
            Type::List,
        )
    },
    Key {
        doc: "The folder that holds the compose file, as the host sees it, without a trailing slash. The in-app update needs it.",
        example: "/opt/cashpilot",
        ..key_(
            "CASHPILOT_COMPOSE_DIR",
            "Compose folder",
            Worker,
            Type::Path,
        )
    },
    Key {
        status: Status::Ignored("the socket proxy image carries its own policy"),
        platforms: platform::NONE,
        doc: "No longer used.",
        example: "bf36af85a1e0f393",
        ..key_(
            "CASHPILOT_PROXY_POLICY",
            "Proxy policy fingerprint",
            Worker,
            Type::Text,
        )
    },
    Key {
        default: Default::Dashboard("announce"),
        kind: Kind::Dashboard,
        invalid: Invalid::Fallback("locked"),
        doc: "`announce` makes this box refuse updates from the dashboard. So does any other value, spaces alone included, except `managed`. With `managed` or unset, the dashboard's setting for the box applies.",
        example: "announce",
        meaning: Some(upgrade_meaning),
        ..key_(
            "CASHPILOT_UPGRADE_MODE",
            "Updates",
            Worker,
            Type::Enum(&["managed", "announce"]),
        )
    },
    Key {
        default: Default::Value("auto"),
        kind: Kind::Dashboard,
        invalid: Invalid::Fallback("auto"),
        doc: "LAN isolation for earners: `auto`, `on` or `off`.",
        example: "on",
        platforms: platform::STANDARD | platform::HA | platform::VM,
        ..key_(
            "CASHPILOT_ISOLATION",
            "LAN isolation",
            Worker,
            Type::Enum(&["auto", "on", "off"]),
        )
    },
    Key {
        default: Default::Value("auto"),
        kind: Kind::Hidden,
        invalid: Invalid::Fallback("auto"),
        platforms: platform::NONE,
        doc: "Tests only: force the firewall backend.",
        example: "nft",
        ..key_(
            "CASHPILOT_FENCE_BACKEND",
            "Fence backend",
            Worker,
            Type::Enum(&["auto", "nft", "legacy"]),
        )
    },
    Key {
        invalid: Invalid::Skip,
        doc: "Public IPv4 addresses and host names, comma-separated, of your other internet lines. The fence drops the earners' traffic to each of them, as it drops this box's own public address.",
        example: "1.1.1.1,exit.example",
        ..key_("CASHPILOT_FENCE_EXITS", "Fence exits", Worker, Type::List)
    },
    Key {
        default: Default::Value("false"),
        kind: Kind::BoxLock,
        invalid: Invalid::Fallback("off"),
        doc: "Refuse earners that would run without a proxy.",
        example: "true",
        ..key_(
            "CASHPILOT_PROXIED_ONLY",
            "Only proxied earners",
            Worker,
            BOOL,
        )
    },
    Key {
        kind: Kind::Dashboard,
        invalid: Invalid::Fallback("env"),
        doc: "`file` hands earner credentials to containers as files instead of environment variables, so `docker inspect` does not show them.",
        example: "file",
        ..key_(
            "CASHPILOT_EARNER_SECRETS",
            "Earner credentials",
            Worker,
            Type::Enum(&["env", "file"]),
        )
    },
    Key {
        default: Default::Value("/usr/local/lib/cashpilot/cashpilot-env"),
        kind: Kind::Hidden,
        blank: Some("the working folder"),
        platforms: platform::NONE,
        doc: "Development only: the credential shim binary.",
        example: "/opt/cashpilot-env",
        ..key_(
            "CASHPILOT_SHIM_BINARY",
            "Credential shim",
            Worker,
            Type::Path,
        )
    },
    Key {
        default: Default::Value("512"),
        invalid: Invalid::Fallback("512"),
        doc: "The process limit of each earner container.",
        example: "1024",
        ..key_(
            "CASHPILOT_PIDS_LIMIT",
            "Process limit",
            Worker,
            Type::Integer,
        )
    },
    Key {
        doc: "A Docker network for earners instead of the default.",
        example: "earners",
        ..key_(
            "CASHPILOT_CONTAINER_NETWORK",
            "Earner network",
            Worker,
            Type::Text,
        )
    },
    Key {
        default: Default::Value("1.1.1.1,9.9.9.9"),
        invalid: Invalid::Deferred("deployments on an isolated network fail"),
        blank: Some("no resolvers, so Docker's own"),
        doc: "DNS servers, comma-separated, for earners on the isolated network.",
        example: "9.9.9.9",
        ..key_("CASHPILOT_CONTAINER_DNS", "Earner DNS", Worker, Type::List)
    },
    Key {
        kind: Kind::Dashboard,
        invalid: Invalid::Fallback("the dashboard's setting"),
        doc: "A container runtime, such as `runsc`, for earners on bridge networking. Services on the host's network do not use it. Set here, it wins over the dashboard's choice.",
        example: "runsc",
        platforms: platform::STANDARD | platform::VM,
        ..key_(
            "CASHPILOT_CONTAINER_RUNTIME",
            "Earner runtime",
            Worker,
            Type::Text,
        )
    },
    Key {
        kind: Kind::Dashboard,
        invalid: Invalid::Deferred("deployments fail"),
        doc: "Per-service runtimes as `service=runtime`, comma-separated.",
        example: "honeygain=runc",
        platforms: platform::STANDARD | platform::VM,
        ..key_(
            "CASHPILOT_CONTAINER_RUNTIME_OVERRIDES",
            "Runtime per service",
            Worker,
            Type::Pairs,
        )
    },
    Key {
        default: Default::Derived("the worker's own image"),
        invalid: Invalid::Fallback("the worker's own image"),
        doc: "The image of short-lived helper containers, for when the worker cannot see its own container. Otherwise they use the worker's own image.",
        example: "drumsergio/cashpilot-worker:4.0.0",
        platforms: platform::STANDARD | platform::HA,
        ..key_(
            "CASHPILOT_HELPER_IMAGE",
            "Helper image",
            Worker,
            Type::Image,
        )
    },
    Key {
        default: Default::Derived("`drumsergio/cashpilot-tunnel:<version>`"),
        invalid: Invalid::Deferred("proxied copies fail to start"),
        doc: "The image of the proxy tunnel sidecar. It needs a fixed tag or a digest.",
        example: "drumsergio/cashpilot-tunnel:4.0.0",
        ..key_(
            "CASHPILOT_TUNNEL_IMAGE",
            "Tunnel image",
            Worker,
            Type::Image,
        )
    },
    Key {
        default: Default::Value("unix:///var/run/docker.sock"),
        invalid: Invalid::Deferred("Docker calls fail"),
        bad_value: Some("refuses to start"),
        doc: "How the worker reaches Docker. Compose and the stores set the socket proxy, `unix:///run/cashpilot-docker/docker.sock`; leave that line as it is.",
        example: "unix:///run/cashpilot-docker/docker.sock",
        platforms: platform::NONE,
        ..key_("DOCKER_HOST", "Docker host", Worker, Type::DockerHost)
    },
    Key {
        doc: "TLS Docker endpoints are not supported in 4.0 yet; any non-empty value is refused by check and serve for tcp:// and http:// hosts (ignored for unix://).",
        bad_value: Some(
            "refuses to start with a tcp:// or http:// host, a value that is not UTF-8 included; ignored with a unix:// host",
        ),
        example: "1",
        platforms: platform::NONE,
        ..key_("DOCKER_TLS_VERIFY", "Docker TLS verify", Worker, Type::Text)
    },
    Key {
        doc: "TLS Docker endpoints are not supported in 4.0 yet; any non-empty value is refused by check and serve for tcp:// and http:// hosts (ignored for unix://).",
        bad_value: Some(
            "refuses to start with a tcp:// or http:// host, a value that is not UTF-8 included; ignored with a unix:// host",
        ),
        example: "/certs",
        platforms: platform::NONE,
        ..key_(
            "DOCKER_CERT_PATH",
            "Docker certificates",
            Worker,
            Type::Path,
        )
    },
    Key {
        doc: "The Docker client's configuration folder.",
        example: "/config/docker",
        platforms: platform::NONE,
        ..key_("DOCKER_CONFIG", "Docker client folder", Worker, Type::Path)
    },
    Key {
        invalid: Invalid::Skip,
        platforms: platform::NONE,
        doc: "Read only by the one-time owner migration: old and new volume names as `old=new` pairs.",
        example: "cashpilot_old=cashpilot_new",
        ..key_(
            "CASHPILOT_MIGRATE_COMPOSE_VOLUMES",
            "Volume renames",
            Worker,
            Type::Pairs,
        )
    },
    Key {
        invalid: Invalid::Refuse,
        platforms: platform::COMPOSE | platform::UNRAID,
        doc: "The dashboard's public key, 64 hex characters, from Add a box on the Fleet page. Set, this worker asks that dashboard to pair and then talks to it over pinned TLS only. Unset on a worker that was never paired, it reports to `CASHPILOT_UI_URL` as before. To take a paired worker back to plain HTTP, press Back to Legacy on the Fleet page and run `cashpilot unpair` in its container.",
        example: "5a2fe1db0c4e7304ea22ec6fa22b1b4b9ed2c1f0a3b4c5d6e7f8091a2b3cb223",
        ..key_("CASHPILOT_UI_KEY", "Dashboard identity", Worker, Type::Text)
    },
    Key {
        platforms: platform::COMPOSE | platform::UNRAID,
        doc: "The dashboard's fleet port, used with `CASHPILOT_UI_KEY`. Pairing needs both.",
        example: "https://192.168.1.10:8443",
        ..key_(
            "CASHPILOT_UI_FLEET_URL",
            "Fleet address",
            Worker,
            Type::Url(&["https"]),
        )
    },
    Key {
        status: Status::Removed("a design that is not built"),
        platforms: platform::NONE,
        doc: "Not built.",
        example: "on",
        ..key_("CASHPILOT_IROH", "Iroh transport", Worker, Type::Text)
    },
    Key {
        status: Status::Removed("a design that is not built"),
        platforms: platform::NONE,
        doc: "Not built.",
        example: "https://relay.example",
        ..key_("CASHPILOT_IROH_RELAY", "Iroh relay", Worker, Type::Text)
    },
    // ---- Launcher and Desktop -----------------------------------------
    Key {
        platforms: platform::HA,
        doc: "Home Assistant add-on launcher only: its data folder.",
        example: "/data",
        ..key_("CASHPILOTCLUB_DATA", "Add-on data", Launcher, Type::Path)
    },
    Key {
        platforms: platform::HA,
        doc: "Home Assistant add-on launcher only: the raw Docker socket.",
        example: "/run/docker.sock",
        ..key_(
            "CASHPILOTCLUB_RAW_SOCKET",
            "Add-on raw socket",
            Launcher,
            Type::Path,
        )
    },
    Key {
        platforms: platform::NONE,
        doc: "Desktop only: moves the whole app folder.",
        example: "/srv/cashpilot-desktop",
        ..key_(
            "CASHPILOT_DESKTOP_DATA_DIR",
            "Desktop data folder",
            Desktop,
            Type::Path,
        )
    },
    Key {
        platforms: platform::NONE,
        doc: "Desktop only: the EarnFM collector key.",
        example: "earnfm-key-example",
        ..key_(
            "CASHPILOT_EARNFM_SUPABASE_ANON_KEY",
            "EarnFM collector key",
            Desktop,
            Type::Text,
        )
    },
    Key {
        platforms: platform::NONE,
        doc: "Desktop only: the Repocket collector key.",
        example: "repocket-key-example",
        ..key_(
            "CASHPILOT_REPOCKET_FIREBASE_KEY",
            "Repocket collector key",
            Desktop,
            Type::Text,
        )
    },
];

const fn onchain(name: &'static str, label: &'static str, default: &'static str) -> Key {
    Key {
        ty: Type::Url(HTTP),
        default: Default::Value(default),
        invalid: Invalid::Deferred("that chain's lookups are off"),
        empty_off: true,
        doc: "A chain endpoint for wallet balances: an http or https base URL without a user name, a query or a fragment. Set it empty to turn that chain's lookups off. It can hold an API key in its path, so it is treated as a secret.",
        example: "https://rpc.example",
        ..secret(name, label, Server)
    }
}

const fn proxy(name: &'static str, label: &'static str) -> Key {
    Key {
        invalid: Invalid::Deferred("outbound calls fail"),
        doc: "Honoured by every outbound call. Credentials in it are hidden in logs and in `check`.",
        example: "http://proxy.lan:3128",
        platforms: platform::NONE,
        ..key_(name, label, Both, Type::Url(PROXY))
    }
}
