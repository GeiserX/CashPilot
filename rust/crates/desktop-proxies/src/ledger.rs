//! Port of Go `internal/proxies/proxies.go`, the rules a proxy binding applies with
//! no Docker and no database: the definition the form may save (Clean), what the UI
//! sees of it (PublicView, never a secret), the traffic cap (Account, CapReason,
//! CapChange, ResetState, ResetDue) and the exit-IP checks (PublicIP, SameExit).

use cashpilot_desktop_native::i18n::{Arg, t, ts};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::LazyLock;

/// Go proxies.go:24-35.
pub const KINDS: [&str; 3] = ["socks5", "http", "tailscale"];
pub const SECRET_FIELDS: [&str; 3] = ["username", "password", "auth_key"];
pub const DEFAULT_THRESHOLD_PCT: i64 = 90;
pub const GB: f64 = 1_000_000_000.0;
/// Go proxies.go:626.
pub const MIN_CAP_GB: f64 = 0.001;
/// Go proxies.go:657, 31 days in seconds.
pub const BASELINE_KEEP_SECS: i64 = 31 * 24 * 3600;

pub(crate) static HOST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9.-]{1,253}$").unwrap());
static EXIT_NODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._:-]{1,253}$").unwrap());
static LOGIN_SERVER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^https://[A-Za-z0-9.-]{1,253}(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]*)?$").unwrap()
});

/// Go `Definition` (proxies.go:70-84): the stored (encrypted) proxy.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Definition {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: i64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub auth_key: String,
    #[serde(default)]
    pub exit_node: String,
    #[serde(default)]
    pub login_server: String,
    #[serde(default)]
    pub rotating: bool,
    #[serde(default)]
    pub cap_gb: Option<f64>,
    #[serde(default)]
    pub cap_threshold_pct: i64,
    #[serde(default)]
    pub reset_day: Option<i64>,
}

impl std::fmt::Debug for Definition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Definition")
            .field("kind", &self.kind)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

/// Go `Counter` (proxies.go:87-92).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counter {
    #[serde(default)]
    pub rx: u64,
    #[serde(default)]
    pub tx: u64,
    #[serde(default)]
    pub seen_at: i64,
    #[serde(default)]
    pub started_at: String,
}

/// Go `TestResult` (proxies.go:95-99).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestResult {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub at: String,
    #[serde(default)]
    pub error: String,
}

fn is_empty(s: &str) -> bool {
    s.is_empty()
}
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Go `State` (proxies.go:102-112): what changes while a proxy is used, no secret.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub used_bytes: u64,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub period_start: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub capped_at: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub cap_reason: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub last_exit_ip: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub last_country: String,
    #[serde(default, skip_serializing_if = "is_empty")]
    pub last_checked_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_test: Option<TestResult>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub counters: BTreeMap<String, Counter>,
    /// Counts the edits of the connection.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub revision: u64,
    /// The tunnel of each copy, by slug, as the last deploy or start that succeeded left it.
    /// Without an ID while a change of it is not known to have worked.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tunnels: BTreeMap<String, Tunnel>,
    /// The tunnel that `last_exit_ip` was read from, and the revision it was read for. A
    /// test of the proxy names no tunnel. None when that is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_source: Option<Tunnel>,
    /// Until when a stop at the cap that got no answer can still take effect, by slug.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stops_until: BTreeMap<String, i64>,
    /// The copies that were stopped because Docker gives no counters, so that nothing would
    /// hold the limit. Unlike a stop at the cap, a new period does not end it.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub no_counters: BTreeSet<String>,
}

/// Which tunnel a copy runs behind, and the revision of the connection it was given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunnel {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub revision: u64,
}

impl State {
    /// Which tunnel the copy has is not known from now on, only which connection the last
    /// one was given. False when it was not known before.
    pub fn forget_tunnel(&mut self, slug: &str) -> bool {
        let known = self.tunnels.get_mut(slug);
        known.is_some_and(|t| !std::mem::take(&mut t.id).is_empty())
    }
    /// Whether `last_exit_ip` is the exit of this connection: it was read for it, by a test
    /// or from a tunnel that a copy still runs behind.
    pub fn exit_holds(&self) -> bool {
        self.exit_source.as_ref().is_some_and(|from| {
            from.revision == self.revision
                && (from.id.is_empty() || self.tunnels.values().any(|t| t == from))
        })
    }
    /// Whether an exit read of `tunnel` is the exit of this connection. `before` is what
    /// was known of the copy when the reading was asked for: a start since then can have
    /// given the same tunnel another connection.
    pub fn owns_exit(&self, slug: &str, before: Option<&Tunnel>, tunnel: &str) -> bool {
        before.is_some_and(|b| {
            !tunnel.is_empty()
                && b.id == tunnel
                && b.revision == self.revision
                && self.tunnels.get(slug) == Some(b)
        })
    }
}

/// Go `InputError`: a definition the owner has to fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputError(pub String);

impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InputError {}

fn input_err(key: &str) -> InputError {
    InputError(ts(key, &[]))
}

/// Go `isTrue` (proxies.go:871-877).
pub fn is_true(v: &str) -> bool {
    matches!(
        v.trim().to_lowercase().as_str(),
        "1" | "true" | "on" | "yes"
    )
}

/// Go `truncate` (proxies.go:879-885), in runes.
pub fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Go `strconv.FormatFloat(f, 'g', -1, 64)`.
pub fn format_g(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 {
            "+Inf".into()
        } else {
            "-Inf".into()
        };
    }
    if f == 0.0 {
        return if f.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    let e = format!("{f:e}");
    let (mant, exp) = e.split_once('e').expect("{:e} has an exponent");
    let exp: i32 = exp.parse().expect("an integer exponent");
    let (neg, mant) = mant.strip_prefix('-').map_or((false, mant), |m| (true, m));
    let digits: String = mant.chars().filter(char::is_ascii_digit).collect();
    let sign = if neg { "-" } else { "" };
    // Go ftoa.go %g: with the shortest digits the cut is precision 6.
    let eprec = 6;
    if exp < -4 || exp >= eprec {
        let frac = if digits.len() > 1 {
            format!(".{}", &digits[1..])
        } else {
            String::new()
        };
        let es = if exp < 0 { "-" } else { "+" };
        return format!("{sign}{}{frac}e{es}{:02}", &digits[..1], exp.abs());
    }
    if exp < 0 {
        return format!("{sign}0.{}{digits}", "0".repeat((-exp - 1) as usize));
    }
    let int_len = (exp + 1) as usize;
    if digits.len() <= int_len {
        format!("{sign}{digits}{}", "0".repeat(int_len - digits.len()))
    } else {
        format!("{sign}{}.{}", &digits[..int_len], &digits[int_len..])
    }
}

fn format_float(f: Option<f64>) -> String {
    f.map(format_g).unwrap_or_default()
}

fn format_int(i: Option<i64>) -> String {
    i.map(|i| i.to_string()).unwrap_or_default()
}

/// Go `strconv.Atoi`.
fn atoi(s: &str) -> Option<i64> {
    s.parse::<i64>().ok()
}

/// Go `strconv.ParseFloat(s, 64)` for decimal input, with Go's Inf and NaN spellings.
fn parse_float(s: &str) -> Option<f64> {
    match s.to_ascii_lowercase().trim_start_matches(['+', '-']) {
        "inf" | "infinity" | "nan" => return s.parse::<f64>().ok(),
        _ => {}
    }
    if s.contains('_') || s.starts_with("0x") || s.starts_with("0X") {
        return None;
    }
    s.parse::<f64>().ok()
}

/// Go `Clean` (proxies.go:135-251): the definition to store, or the field to fix.
pub fn clean(
    values: &BTreeMap<String, String>,
    existing: Option<&Definition>,
) -> Result<Definition, InputError> {
    let base = existing.cloned().unwrap_or_default();
    let get = |key: &str, fallback: &str| -> String {
        match values.get(key) {
            Some(v) => v.trim().to_owned(),
            None => fallback.to_owned(),
        }
    };
    let mut out = Definition {
        name: truncate(&get("name", &base.name), 80),
        ..Default::default()
    };
    if out.name.is_empty() {
        return Err(input_err("go.proxies.input.name"));
    }
    out.kind = get("kind", &base.kind).to_lowercase();
    if !KINDS.contains(&out.kind.as_str()) {
        return Err(input_err("go.proxies.input.kind"));
    }
    let mut kept: BTreeMap<&str, bool> = BTreeMap::new();
    let mut secret = |field: &'static str, stored: &str| -> String {
        if is_true(
            values
                .get(&format!("clear_{field}"))
                .map_or("", String::as_str),
        ) {
            return String::new();
        }
        if let Some(v) = values.get(field)
            && !v.is_empty()
        {
            return v.clone();
        }
        kept.insert(field, !stored.is_empty());
        stored.to_owned()
    };
    out.username = secret("username", &base.username);
    out.password = secret("password", &base.password);
    out.auth_key = secret("auth_key", &base.auth_key);

    if out.kind == "tailscale" {
        out.exit_node = get("exit_node", &base.exit_node);
        out.login_server = get("login_server", &base.login_server);
        if out.auth_key.is_empty() {
            return Err(input_err("go.proxies.input.authKey"));
        }
        if !EXIT_NODE_RE.is_match(&out.exit_node) {
            return Err(input_err("go.proxies.input.exitNode"));
        }
        if !out.login_server.is_empty() && !LOGIN_SERVER_RE.is_match(&out.login_server) {
            return Err(input_err("go.proxies.input.loginServer"));
        }
        out.username.clear();
        out.password.clear();
    } else {
        out.host = get("host", &base.host);
        out.port = atoi(&get("port", &base.port.to_string())).unwrap_or(0);
        if !HOST_RE.is_match(&out.host) {
            return Err(input_err("go.proxies.input.host"));
        }
        if out.port < 1 || out.port > 65535 {
            return Err(input_err("go.proxies.input.port"));
        }
        out.auth_key.clear();
    }
    if let Some(existing) = existing {
        refuse_retargeted_secret(existing, &out, &kept)?;
    }
    out.rotating = values.get("rotating").map_or(base.rotating, |v| is_true(v));

    let cap_text = get("cap_gb", &format_float(base.cap_gb));
    if !cap_text.is_empty() && cap_text != "0" {
        let gb = parse_float(&cap_text).ok_or_else(|| input_err("go.proxies.input.capNumber"))?;
        // NaN is in no range, so it is refused here too.
        if !(MIN_CAP_GB..=1_000_000.0).contains(&gb) {
            return Err(input_err("go.proxies.input.capRange"));
        }
        out.cap_gb = Some(gb);
    }
    let pct_text = get("cap_threshold_pct", &base.cap_threshold_pct.to_string());
    let mut pct = DEFAULT_THRESHOLD_PCT;
    if !pct_text.is_empty() && pct_text != "0" {
        pct = atoi(&pct_text).ok_or_else(|| input_err("go.proxies.input.thresholdNumber"))?;
    }
    if !(10..=100).contains(&pct) {
        return Err(input_err("go.proxies.input.thresholdRange"));
    }
    out.cap_threshold_pct = pct;
    let reset_text = get("reset_day", &format_int(base.reset_day));
    if !reset_text.is_empty() && reset_text != "0" {
        let day = atoi(&reset_text).ok_or_else(|| input_err("go.proxies.input.resetNumber"))?;
        if !(1..=28).contains(&day) {
            return Err(input_err("go.proxies.input.resetRange"));
        }
        out.reset_day = Some(day);
    }
    Ok(out)
}

/// Go `target` (proxies.go:253-258).
pub fn target(d: &Definition) -> String {
    if d.kind == "tailscale" {
        format!("tailscale|{}", d.login_server)
    } else {
        format!("net|{}|{}", d.host.to_lowercase(), d.port)
    }
}

/// Go `refuseRetargetedSecret` (proxies.go:262-285).
fn refuse_retargeted_secret(
    existing: &Definition,
    out: &Definition,
    kept: &BTreeMap<&str, bool>,
) -> Result<(), InputError> {
    let k = |f: &str| kept.get(f).copied().unwrap_or(false);
    let mut carried = Vec::new();
    if k("username") && !out.username.is_empty() {
        carried.push(ts("go.proxies.secret.user", &[]));
    }
    if k("password") && !out.password.is_empty() {
        carried.push(ts("go.proxies.secret.password", &[]));
    }
    if k("auth_key") && !out.auth_key.is_empty() {
        carried.push(ts("go.proxies.secret.authKey", &[]));
    }
    if carried.is_empty() || target(existing) == target(out) {
        return Ok(());
    }
    let mut secrets = carried[0].clone();
    for next in &carried[1..] {
        secrets = ts(
            "go.proxies.secret.and",
            &[("first", &secrets), ("next", next)],
        );
    }
    let key = if out.kind == "tailscale" {
        "go.proxies.retarget.loginServer"
    } else {
        "go.proxies.retarget.hostPort"
    };
    Err(InputError(ts(key, &[("secrets", &secrets)])))
}

impl Definition {
    /// Whether both reach the same exit the same way: all but the name, the cap and the
    /// rotating mark. A result says something only about the connection it came from.
    pub fn same_connection(&self, other: &Self) -> bool {
        let connection = |d: &Self| Self {
            name: String::new(),
            rotating: false,
            cap_gb: None,
            cap_threshold_pct: 0,
            reset_day: None,
            ..d.clone()
        };
        connection(self) == connection(other)
    }

    /// Go `SecretValues` (proxies.go:288-296), for redacting messages.
    pub fn secret_values(&self) -> Vec<String> {
        [&self.password, &self.auth_key, &self.username]
            .into_iter()
            .filter(|v| !v.is_empty())
            .cloned()
            .collect()
    }
}

/// Go `CapView` (proxies.go:299-308).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapView {
    pub enabled: bool,
    pub cap_bytes: u64,
    pub threshold_pct: i64,
    pub reset_day: i64,
    pub used_bytes: u64,
    pub period_start: String,
    pub capped_at: String,
    pub cap_reason: String,
}

/// Go `ipscore.Score`, carried as the JSON the scorer gives.
pub type Score = serde_json::Value;

/// Go `CopyView` (proxies.go:311-327).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyView {
    pub slug: String,
    pub name: String,
    pub status: String,
    pub tunnel_status: String,
    pub exit_ip: String,
    pub exit_country: String,
    pub stopped_by_cap: bool,
    /// Why else the app stopped it, or empty.
    pub stopped_reason: String,
    pub tripped: bool,
    pub reduced: Option<Vec<String>>,
    pub exit_score: Option<Score>,
}

/// Go `View` (proxies.go:330-349).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub host: String,
    pub port: i64,
    pub exit_node: String,
    pub login_server: String,
    pub rotating: bool,
    pub secrets: BTreeMap<String, bool>,
    pub cap: CapView,
    pub last_exit_ip: String,
    pub last_country: String,
    pub last_checked_at: String,
    pub last_test: Option<TestResult>,
    pub copies: Vec<CopyView>,
    pub last_exit_score: Option<Score>,
}

/// Go `PublicView` (proxies.go:352-376).
pub fn public_view(id: i64, d: &Definition, s: &State, copies: Vec<CopyView>) -> View {
    let holds = s.exit_holds();
    let known = |v: &String| if holds { v.clone() } else { String::new() };
    View {
        id,
        name: d.name.clone(),
        kind: d.kind.clone(),
        host: d.host.clone(),
        port: d.port,
        exit_node: d.exit_node.clone(),
        login_server: d.login_server.clone(),
        rotating: d.rotating,
        secrets: [
            ("username".to_owned(), !d.username.is_empty()),
            ("password".to_owned(), !d.password.is_empty()),
            ("auth_key".to_owned(), !d.auth_key.is_empty()),
        ]
        .into(),
        cap: cap_view(d, s),
        last_exit_ip: known(&s.last_exit_ip),
        last_country: known(&s.last_country),
        last_checked_at: known(&s.last_checked_at),
        last_test: s.last_test.clone(),
        copies,
        last_exit_score: None,
    }
}

fn cap_view(d: &Definition, s: &State) -> CapView {
    let mut v = CapView {
        threshold_pct: threshold_pct(d),
        used_bytes: s.used_bytes,
        period_start: s.period_start.clone(),
        capped_at: s.capped_at.clone(),
        cap_reason: s.cap_reason.clone(),
        ..Default::default()
    };
    if let Some(c) = cap_bytes(d) {
        v.enabled = true;
        v.cap_bytes = c;
    }
    v.reset_day = d.reset_day.unwrap_or(0);
    v
}

/// Go `CapBytes` (proxies.go:629-634).
pub fn cap_bytes(d: &Definition) -> Option<u64> {
    match d.cap_gb {
        Some(gb) if gb.is_finite() && gb > 0.0 => Some((gb * GB) as u64),
        _ => None,
    }
}

fn threshold_pct(d: &Definition) -> i64 {
    if d.cap_threshold_pct == 0 {
        DEFAULT_THRESHOLD_PCT
    } else {
        d.cap_threshold_pct
    }
}

/// Go `ThresholdBytes` (proxies.go:644-651).
pub fn threshold_bytes(d: &Definition) -> Option<u64> {
    cap_bytes(d).map(|c| c.wrapping_mul(threshold_pct(d) as u64) / 100)
}

/// Go `capDelta` (proxies.go:662-673).
pub fn cap_delta(prev: Option<&Counter>, current: u64, prev_value: u64, started_at: &str) -> u64 {
    let Some(prev) = prev else {
        return current;
    };
    if !started_at.is_empty() && !prev.started_at.is_empty() && started_at != prev.started_at {
        return current;
    }
    if current < prev_value {
        return current;
    }
    current - prev_value
}

/// Go `Traffic` (proxies.go:676-683).
#[derive(Debug, Clone, Default)]
pub struct Traffic {
    pub tunnel_id: String,
    pub started_at: String,
    pub rx: Option<u64>,
    pub tx: Option<u64>,
    pub exit_ip: String,
    pub exit_country: String,
}

/// A civil date (Go `time.Time.Date()` in UTC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date {
    pub y: i64,
    pub m: u32,
    pub d: u32,
}

impl Date {
    pub fn from_unix(secs: i64) -> Self {
        let (y, m, d) = civil(secs.div_euclid(86_400));
        Self { y, m, d }
    }
    /// `Format("2006-01-02")`.
    pub fn ymd(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.y, self.m, self.d)
    }
    pub fn parse(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
            return None;
        }
        let y: i64 = s[..4].parse().ok()?;
        let m: u32 = s[5..7].parse().ok()?;
        let d: u32 = s[8..].parse().ok()?;
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let dim = [
            31,
            if leap { 29 } else { 28 },
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        ((1..=12).contains(&m) && d >= 1 && d <= dim[(m - 1) as usize]).then_some(Self { y, m, d })
    }
}

fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `time.Unix(secs).UTC().Format(time.RFC3339)`.
pub fn rfc3339(secs: i64) -> String {
    cashpilot_desktop_native::native::rfc3339_utc(secs)
}

/// Go `Account` (proxies.go:687-729): one reading folded in, and whether it crossed
/// the cap threshold.
///
/// `before` are the counters that were stored when the readings were asked for. Where they
/// changed since, another count was saved while the reading was on its way, and nobody knows
/// which of the two is older. A counter that is smaller or of another run is no new beginning
/// then, and is left to the next reading, which has all of it.
pub fn account(
    s: &State,
    d: &Definition,
    readings: &[Traffic],
    before: &BTreeMap<String, Counter>,
    now: i64,
) -> (State, bool) {
    let mut out = s.clone();
    let mut counters = s.counters.clone();
    let mut used = s.used_bytes;
    for r in readings {
        let (Some(rx), Some(tx)) = (r.rx, r.tx) else {
            continue;
        };
        if r.tunnel_id.is_empty() {
            continue;
        }
        let prev = counters.get(&r.tunnel_id).cloned();
        if let Some(p) = prev
            .as_ref()
            .filter(|p| before.get(&r.tunnel_id) != Some(p))
            && (p.started_at != r.started_at || rx < p.rx || tx < p.tx)
        {
            continue;
        }
        let (prx, ptx) = prev.as_ref().map_or((0, 0), |p| (p.rx, p.tx));
        used = used.wrapping_add(cap_delta(prev.as_ref(), rx, prx, &r.started_at));
        used = used.wrapping_add(cap_delta(prev.as_ref(), tx, ptx, &r.started_at));
        counters.insert(
            r.tunnel_id.clone(),
            Counter {
                rx,
                tx,
                seen_at: now,
                started_at: r.started_at.clone(),
            },
        );
        let ip = public_ip(&r.exit_ip);
        if !ip.is_empty() {
            out.last_exit_ip = ip;
            out.last_country = r.exit_country.clone();
            out.last_checked_at = rfc3339(now);
            out.exit_source = Some(Tunnel {
                id: r.tunnel_id.clone(),
                revision: s.revision,
            });
        }
    }
    counters.retain(|_, v| now - v.seen_at < BASELINE_KEEP_SECS);
    out.counters = counters;
    out.used_bytes = used;
    let crossed = threshold_bytes(d).is_some_and(|limit| out.capped_at.is_empty() && used >= limit);
    if crossed {
        out.capped_at = rfc3339(now);
        out.cap_reason = cap_reason(d, Date::from_unix(now));
    }
    (out, crossed)
}

/// Go `CapReason` (proxies.go:732-742).
pub fn cap_reason(d: &Definition, when: Date) -> String {
    let c = cap_bytes(d).unwrap_or(0);
    let name = if d.name.is_empty() {
        "This proxy"
    } else {
        d.name.as_str()
    };
    let reason = format!(
        "{name} reached {}% of its {} GB cap on {}",
        threshold_pct(d),
        format_g(c as f64 / GB),
        when.ymd()
    );
    match d.reset_day {
        Some(day) => format!("{reason}; it resets on day {day} of the month"),
        None => format!("{reason}; reset it by hand to start the copies again"),
    }
}

/// Go `CapChange` (proxies.go:749-770).
pub fn cap_change(old: &Definition, updated: &Definition, s: &State, today: Date) -> (State, bool) {
    if cap_bytes(updated).is_some() && cap_bytes(old).is_none() {
        return (reset_state(s, today), !s.capped_at.is_empty());
    }
    if s.capped_at.is_empty() {
        return (s.clone(), false);
    }
    if threshold_bytes(updated).is_none_or(|limit| s.used_bytes < limit) {
        let mut out = s.clone();
        out.capped_at.clear();
        out.cap_reason.clear();
        return (out, true);
    }
    if !same_cap(old, updated) {
        let mut out = s.clone();
        out.cap_reason = cap_reason(updated, today);
        return (out, false);
    }
    (s.clone(), false)
}

fn same_cap(a: &Definition, b: &Definition) -> bool {
    format_float(a.cap_gb) == format_float(b.cap_gb)
        && a.cap_threshold_pct == b.cap_threshold_pct
        && format_int(a.reset_day) == format_int(b.reset_day)
        && a.name == b.name
}

/// Go `ResetState` (proxies.go:779-786).
pub fn reset_state(s: &State, today: Date) -> State {
    let mut out = s.clone();
    out.used_bytes = 0;
    out.period_start = today.ymd();
    out.capped_at.clear();
    out.cap_reason.clear();
    out
}

/// Drop what was learned about the connection before an edit. Tunnels that run keep that
/// connection until they start again, so with a new revision their exit does not count.
pub fn forget_connection(s: &mut State) {
    s.last_exit_ip.clear();
    s.last_country.clear();
    s.last_checked_at.clear();
    s.last_test = None;
    s.exit_source = None;
    s.revision += 1;
}

/// Go `ResetDue` (proxies.go:789-809).
pub fn reset_due(d: &Definition, s: &State, today: Date) -> bool {
    let day = match d.reset_day {
        Some(day) if day != 0 => day as u32,
        _ => return false,
    };
    let mut boundary = Date {
        y: today.y,
        m: today.m,
        d: day,
    };
    if today.d < day {
        boundary = if today.m == 1 {
            Date {
                y: today.y - 1,
                m: 12,
                d: day,
            }
        } else {
            Date {
                m: today.m - 1,
                ..boundary
            }
        };
    }
    if s.period_start.is_empty() {
        return true;
    }
    match Date::parse(&s.period_start) {
        Some(start) => start < boundary,
        None => true,
    }
}

/// Go `PublicIP` (proxies.go:816-829).
pub fn public_ip(ip: &str) -> String {
    let Ok(addr) = ip.trim().parse::<IpAddr>() else {
        return String::new();
    };
    let addr = match addr {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    let public = match addr {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_loopback()
                || v4.is_multicast()
                || v4.is_link_local()
                || v4.is_private()
                || (o[0] == 100 && (o[1] & 0xC0) == 64))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] & 0xfe00) == 0xfc00)
        }
    };
    if public {
        addr.to_string()
    } else {
        String::new()
    }
}

/// Go `Exit` (proxies.go:832-837).
#[derive(Debug, Clone, Default)]
pub struct Exit {
    pub slug: String,
    pub proxy_id: i64,
    pub exit_ip: String,
    pub rotating: bool,
}

/// Go `SameExit` (proxies.go:842-860).
pub fn same_exit(
    slug: &str,
    exit_ip: &str,
    own_ip: &str,
    own_runs: bool,
    others: &[Exit],
    self_id: i64,
) -> Vec<String> {
    let ip = public_ip(exit_ip);
    if ip.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    if own_runs && public_ip(own_ip) == ip {
        found.push(ts("go.proxies.exit.ownConnection", &[]));
    }
    for e in others {
        if e.proxy_id == self_id || e.slug != slug || e.rotating {
            continue;
        }
        if public_ip(&e.exit_ip) == ip {
            found.push(t("go.proxies.exit.proxy", &[("id", Arg::N(e.proxy_id))]));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vals(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn secret(n: u8) -> String {
        // Built at run time: no credential-shaped literal in the source.
        format!("{}{}", "s".repeat(3), n)
    }

    #[test]
    fn format_g_is_gos() {
        for (f, want) in [
            (100.0, "100"),
            (0.001, "0.001"),
            (1e6, "1e+06"),
            (123456.0, "123456"),
            (1.5, "1.5"),
            (0.00001, "1e-05"),
            (2.5e-5, "2.5e-05"),
            (1234567.0, "1.234567e+06"),
            (50.0, "50"),
        ] {
            assert_eq!(format_g(f), want, "{f}");
        }
    }

    #[test]
    fn clean_refuses_with_gos_texts() {
        let err = |v: &[(&str, &str)]| clean(&vals(v), None).unwrap_err().0;
        assert_eq!(err(&[]), "Give the proxy a name");
        assert_eq!(
            err(&[("name", "a"), ("kind", "socks4")]),
            "The type must be socks5, http or tailscale"
        );
        assert_eq!(
            err(&[
                ("name", "a"),
                ("kind", "socks5"),
                ("host", "bad host"),
                ("port", "1")
            ]),
            "The host must be a host name or an IPv4 address"
        );
        assert_eq!(
            err(&[
                ("name", "a"),
                ("kind", "http"),
                ("host", "h"),
                ("port", "70000")
            ]),
            "The port must be between 1 and 65535"
        );
        assert_eq!(
            err(&[("name", "a"), ("kind", "tailscale")]),
            "A Tailscale proxy needs an auth key"
        );
        let k = secret(1);
        assert_eq!(
            err(&[
                ("name", "a"),
                ("kind", "tailscale"),
                ("auth_key", &k),
                ("exit_node", "")
            ]),
            "Name the exit node by its Tailscale name or IP"
        );
        assert_eq!(
            err(&[
                ("name", "a"),
                ("kind", "tailscale"),
                ("auth_key", &k),
                ("exit_node", "n"),
                ("login_server", "https://u:p@x")
            ]),
            "The login server must be an https:// URL with no user name, password, query or fragment"
        );
        let ok = [
            ("name", "a"),
            ("kind", "socks5"),
            ("host", "h.example"),
            ("port", "1080"),
        ];
        let with = |extra: (&str, &str)| {
            let mut v = vals(&ok);
            v.insert(extra.0.into(), extra.1.into());
            clean(&v, None)
        };
        assert_eq!(
            with(("cap_gb", "x")).unwrap_err().0,
            "The traffic cap is a number of GB, or empty for none"
        );
        assert_eq!(
            with(("cap_gb", "0.0001")).unwrap_err().0,
            "The traffic cap must be between 0.001 and 1,000,000 GB"
        );
        // Not a number and no end are no cap to count against.
        for cap in ["NaN", "nan", "-NaN", "Inf", "+Infinity", "-inf"] {
            assert_eq!(
                with(("cap_gb", cap)).map(|d| d.cap_gb).unwrap_err().0,
                "The traffic cap must be between 0.001 and 1,000,000 GB",
                "{cap}"
            );
        }
        // One set in memory without `clean` is no cap either.
        for cap in [f64::INFINITY, f64::NAN] {
            let d = Definition {
                cap_gb: Some(cap),
                ..Default::default()
            };
            assert_eq!((cap_bytes(&d), threshold_bytes(&d)), (None, None), "{cap}");
        }
        for none in ["", "0"] {
            assert_eq!(with(("cap_gb", none)).unwrap().cap_gb, None);
        }
        assert_eq!(
            with(("cap_threshold_pct", "5")).unwrap_err().0,
            "The stop threshold must be between 10 and 100 percent"
        );
        assert_eq!(
            with(("cap_threshold_pct", "x")).unwrap_err().0,
            "The stop threshold is a percentage"
        );
        assert_eq!(
            with(("reset_day", "29")).unwrap_err().0,
            "The reset day must be between 1 and 28, so every month has it"
        );
        let d = with(("cap_gb", "50")).unwrap();
        assert_eq!(
            (
                d.cap_gb,
                d.cap_threshold_pct,
                d.reset_day,
                d.auth_key.as_str()
            ),
            (Some(50.0), 90, None, "")
        );
        assert_eq!(truncate(&"é".repeat(100), 80).chars().count(), 80);
    }

    #[test]
    fn an_edit_never_sends_a_stored_secret_elsewhere() {
        let (u, p) = (secret(2), secret(3));
        let stored = clean(
            &vals(&[
                ("name", "a"),
                ("kind", "socks5"),
                ("host", "h.example"),
                ("port", "1080"),
                ("username", &u),
                ("password", &p),
            ]),
            None,
        )
        .unwrap();
        // Blank secrets keep the stored ones on the same server.
        let same = clean(&vals(&[("name", "b")]), Some(&stored)).unwrap();
        assert_eq!(
            (
                same.username.as_str(),
                same.password.as_str(),
                same.host.as_str()
            ),
            (u.as_str(), p.as_str(), "h.example")
        );
        assert_eq!(
            clean(&vals(&[("port", "1081")]), Some(&stored))
                .unwrap_err()
                .0,
            "The host or port changed, so type the user and password again, or tick Remove to save without it. CashPilot Club never sends a stored secret to a server it was not entered for."
        );
        let cleared = clean(
            &vals(&[
                ("host", "other.example"),
                ("clear_username", "true"),
                ("clear_password", "on"),
            ]),
            Some(&stored),
        )
        .unwrap();
        assert!(cleared.username.is_empty() && cleared.password.is_empty());
        // socks5 and http on the same host and port are the same server.
        assert!(
            clean(
                &vals(&[("kind", "http"), ("host", "H.EXAMPLE")]),
                Some(&stored)
            )
            .is_ok()
        );
        assert_eq!(stored.secret_values(), [p.clone(), u.clone()]);
        let v =
            serde_json::to_value(public_view(7, &stored, &State::default(), Vec::new())).unwrap();
        assert_eq!(
            v["secrets"],
            serde_json::json!({"auth_key": false, "password": true, "username": true})
        );
        assert_eq!(v["copies"], serde_json::json!([]));
        assert!(!v.to_string().contains(&p), "a view never carries a secret");
        assert_eq!(
            v["cap"],
            serde_json::json!({"enabled": false, "capBytes": 0, "thresholdPct": 90, "resetDay": 0, "usedBytes": 0, "periodStart": "", "cappedAt": "", "capReason": ""})
        );
    }

    // proxies_test.go: the cap ledger.
    #[test]
    fn the_cap_ledger_is_gos() {
        let d = Definition {
            name: "Home".into(),
            cap_gb: Some(1.0),
            cap_threshold_pct: 90,
            reset_day: Some(5),
            ..Default::default()
        };
        assert_eq!(threshold_bytes(&d), Some(900_000_000));
        // Nothing else was saved while a reading was on its way.
        let count =
            |s: &State, d: &Definition, r: &[Traffic], now: i64| account(s, d, r, &s.counters, now);
        let now = 1_766_188_800; // 2025-12-20T00:00:00Z
        let r = |id: &str, rx: u64, tx: u64, start: &str| Traffic {
            tunnel_id: id.into(),
            started_at: start.into(),
            rx: Some(rx),
            tx: Some(tx),
            exit_ip: "203.0.113.9".into(),
            exit_country: "NL".into(),
        };
        let (s, crossed) = count(&State::default(), &d, &[r("t1", 100, 50, "a")], now);
        assert!(!crossed);
        assert_eq!(
            (
                s.used_bytes,
                s.last_exit_ip.as_str(),
                s.last_checked_at.as_str()
            ),
            (150, "203.0.113.9", "2025-12-20T00:00:00Z")
        );
        let (s, _) = count(&s, &d, &[r("t1", 150, 70, "a")], now + 60);
        assert_eq!(s.used_bytes, 220, "the difference on the same start");
        let (s, _) = count(&s, &d, &[r("t1", 10, 5, "b")], now + 120);
        assert_eq!(s.used_bytes, 235, "a restart counts from zero");
        let missing = Traffic {
            tunnel_id: "t2".into(),
            rx: None,
            tx: Some(5),
            ..Default::default()
        };
        assert_eq!(
            count(&s, &d, &[missing], now).0.used_bytes,
            235,
            "a missing counter is unknown, not zero"
        );
        let (s, crossed) = count(&s, &d, &[r("t1", 900_000_000, 5, "b")], now + 180);
        assert!(crossed);
        assert_eq!(
            s.cap_reason,
            "Home reached 90% of its 1 GB cap on 2025-12-20; it resets on day 5 of the month"
        );
        assert!(
            !count(&s, &d, &[r("t1", 900_000_100, 5, "b")], now + 240).1,
            "crossed once"
        );
        let (old, _) = count(
            &State::default(),
            &d,
            &[r("t9", 1, 1, "")],
            now - BASELINE_KEEP_SECS,
        );
        assert!(
            count(&old, &d, &[], now).0.counters.is_empty(),
            "an old baseline goes"
        );
        let manual = Definition {
            reset_day: None,
            ..d.clone()
        };
        assert_eq!(
            cap_reason(&manual, Date::from_unix(now)),
            "Home reached 90% of its 1 GB cap on 2025-12-20; reset it by hand to start the copies again"
        );
        // Raising the cap above what was used lifts the stop.
        let raised = Definition {
            cap_gb: Some(10.0),
            ..d.clone()
        };
        let (lifted, restart) = cap_change(&d, &raised, &s, Date::from_unix(now));
        assert!(restart && lifted.capped_at.is_empty());
        let none = Definition {
            cap_gb: None,
            ..d.clone()
        };
        let (fresh, restart) = cap_change(&none, &d, &s, Date::from_unix(now));
        assert!(
            restart && fresh.used_bytes == 0 && fresh.period_start == "2025-12-20",
            "a cap turned on starts a fresh period"
        );
        // Reset day 5: on 2025-12-20 a period that began 2025-12-01 is due, 2025-12-05 is not.
        let today = Date::from_unix(now);
        assert!(reset_due(
            &d,
            &State {
                period_start: "2025-12-01".into(),
                ..Default::default()
            },
            today
        ));
        assert!(!reset_due(
            &d,
            &State {
                period_start: "2025-12-05".into(),
                ..Default::default()
            },
            today
        ));
        let jan3 = Date {
            y: 2026,
            m: 1,
            d: 3,
        };
        assert!(!reset_due(
            &d,
            &State {
                period_start: "2025-12-05".into(),
                ..Default::default()
            },
            jan3
        ));
        assert!(reset_due(
            &d,
            &State {
                period_start: "bad".into(),
                ..Default::default()
            },
            jan3
        ));
        assert!(!reset_due(&manual, &State::default(), jan3));
    }

    #[test]
    fn same_exit_is_gos() {
        let others = [
            Exit {
                slug: "pawns".into(),
                proxy_id: 2,
                exit_ip: "203.0.113.9".into(),
                rotating: false,
            },
            Exit {
                slug: "pawns".into(),
                proxy_id: 3,
                exit_ip: "203.0.113.9".into(),
                rotating: true,
            },
            Exit {
                slug: "grass".into(),
                proxy_id: 4,
                exit_ip: "203.0.113.9".into(),
                rotating: false,
            },
            Exit {
                slug: "pawns".into(),
                proxy_id: 1,
                exit_ip: "203.0.113.9".into(),
                rotating: false,
            },
        ];
        assert_eq!(
            same_exit("pawns", "203.0.113.9", "203.0.113.9", true, &others, 1),
            ["this machine's own connection", "proxy 2"]
        );
        assert!(
            same_exit("pawns", "10.0.0.1", "", false, &others, 1).is_empty(),
            "unknown is not shared"
        );
        assert_eq!(public_ip("100.64.0.1"), "");
        assert_eq!(public_ip("::ffff:203.0.113.9"), "203.0.113.9");
    }

    /// Two readings of a tunnel can be saved in the other order than they were taken.
    #[test]
    fn a_reading_that_was_overtaken_is_counted_once() {
        let d = Definition::default();
        let r = |rx: u64, start: &str| Traffic {
            tunnel_id: "t1".into(),
            started_at: start.into(),
            rx: Some(rx),
            tx: Some(0),
            ..Default::default()
        };
        let count = |s: &State, rx, start, before: &State| {
            account(s, &d, &[r(rx, start)], &before.counters, 100).0
        };
        let none = State::default();
        let first = count(&none, 40, "a", &none);
        // A pass reads 100 and waits, a stop saves 160, and the pass goes on.
        let stopped = count(&first, 160, "a", &first);
        let late = count(&stopped, 100, "a", &first);
        assert_eq!((late.used_bytes, late.counters["t1"].rx), (160, 160));
        // It was started again and has moved 5 before the first run arrives.
        let again = count(&stopped, 5, "b", &stopped);
        let late = count(&again, 160, "a", &first);
        assert_eq!(late.used_bytes, 165);
        assert_eq!(late.counters, again.counters);
        // The one that was ahead counts what is new.
        assert_eq!(count(&stopped, 170, "a", &first).used_bytes, 170);
        // Nothing came between: also with a clock that was set back it is a new beginning.
        assert_eq!(count(&again, 6, "a", &again).used_bytes, 171);
        assert_eq!(count(&stopped, 6, "a", &stopped).used_bytes, 166);
        // Nothing is lost by leaving one out.
        let left = count(&stopped, 6, "b", &first);
        assert_eq!(count(&left, 8, "b", &left).used_bytes, 168);
    }

    /// One pass reads a run that ends, and the next pass has saved the new run by then.
    #[test]
    fn a_reading_of_a_run_that_is_over_adds_nothing() {
        let d = Definition::default();
        let count = |s: &State, rx, start: &str, before: &State| {
            let reading = Traffic {
                tunnel_id: "t1".into(),
                started_at: start.into(),
                rx: Some(rx),
                tx: Some(0),
                ..Default::default()
            };
            account(s, &d, &[reading], &before.counters, 100).0
        };
        let none = State::default();
        let first = count(&none, 50, "a", &none);
        // In the second case the new run stands where the old one stood.
        for moved in [5, 50] {
            let second = count(&first, moved, "b", &first);
            assert_eq!(second.used_bytes, 50 + moved);
            let late = count(&second, 60, "a", &first);
            assert_eq!(late.used_bytes, second.used_bytes);
            assert_eq!(late.counters, second.counters);
        }
    }
}
