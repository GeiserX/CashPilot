//! One grammar for every value (§3.4) and the findings a parse produces.
use crate::{
    env::Env,
    schema::{self, Invalid, Key, Status, Type},
};
use std::{collections::BTreeMap, fmt, path::PathBuf};

/// How serious a finding is, most serious first.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Level {
    /// The start refuses. `check` exits 1.
    Refuse,
    /// The start continues with a fallback and logs the warning. `check` exits 2.
    Warn,
    /// 4.x reads the value differently from 3.x. `check` lists it and exits 2.
    Meaning,
    /// A legacy or constant name. `check` lists it. The start stays silent.
    Legacy,
    /// No longer used. The start logs one line. `check` lists it.
    Ignored,
    /// The environment sets a value the dashboard would otherwise own.
    Environment,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Self::Refuse => "refusals",
            Self::Warn => "warnings",
            Self::Meaning => "meaning_changes",
            Self::Legacy => "legacy",
            Self::Ignored => "ignored",
            Self::Environment => "environment_owned",
        }
    }

    /// Whether the start logs findings of this level.
    pub fn logged_at_start(self) -> bool {
        matches!(self, Self::Refuse | Self::Warn | Self::Ignored)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Finding {
    pub key: Shown,
    pub level: Level,
    pub message: Shown,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// A value the start refuses, named in the §3.4 error format.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InvalidSetting {
    pub key: Shown,
    pub expected: Shown,
    /// `None` for secrets, whose values never appear in a message.
    pub got: Option<Shown>,
}

impl fmt::Display for InvalidSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: expected {}", self.key, self.expected)?;
        if let Some(got) = &self.got {
            write!(f, ", got {}", got.quoted())?;
        }
        f.write_str(" (from the environment)")
    }
}

impl std::error::Error for InvalidSetting {}

/// Text a finding or an error may carry. Only these make one:
///
/// - text this crate wrote: a string literal or a key name (`&'static str`);
/// - text from the environment that went through [`shown`] or [`shown_path`],
///   which decide on the whole value;
/// - `shown!`, whose arguments must all be [`SafeText`] and whose format
///   string names no variable inside its braces.
///
/// There is no conversion from a `String`, so text from the environment
/// cannot reach a message without passing the gate. None of these compile:
///
/// ```compile_fail
/// # use cashpilot_config::{Finding, Level};
/// let raw = String::from("http://user:hunter2@proxy");
/// let _ = Finding { key: "K".into(), level: Level::Warn, message: raw.into() };
/// ```
///
/// ```compile_fail
/// # use cashpilot_config::{Finding, Level};
/// let raw = String::from("hunter2");
/// let _ = Finding { key: "K".into(), level: Level::Warn, message: "got ".to_owned() + &raw };
/// ```
///
/// ```compile_fail
/// # use cashpilot_config::{Finding, Level};
/// let raw = String::from("hunter2");
/// let _ = Finding { key: "K".into(), level: Level::Warn, message:raw };
/// ```
///
/// A helper that takes a message (`Ctx::push`, `Reader::warn`,
/// `Reader::refuse`) takes a `Shown`, so a String built from a value does
/// not reach it either:
///
/// ```compile_fail
/// fn warn(_key: &str, _message: cashpilot_config::Shown) {}
/// let raw = String::from("hunter2");
/// let message = raw.to_owned();
/// warn("K", message);
/// ```
///
/// ```compile_fail
/// # use cashpilot_config::InvalidSetting;
/// let raw = String::from("http://user:hunter2@proxy");
/// let _ = InvalidSetting { key: "K".into(), expected: "a URL".into(), got: Some(raw.into()) };
/// ```
///
/// ```compile_fail
/// let raw = String::from("hunter2");
/// let _ = cashpilot_config::shown!("got {}", raw);
/// ```
///
/// ```compile_fail
/// let owned = String::from("hunter2");
/// let raw: &str = &owned;
/// let _ = cashpilot_config::shown!("got {}", raw);
/// ```
///
/// ```compile_fail
/// let raw = cashpilot_config::Redacted("http://user:hunter2@proxy");
/// let _ = cashpilot_config::shown!("got {}", raw);
/// ```
///
/// ```compile_fail
/// let raw = "hunter2";
/// let _ = cashpilot_config::shown!("got {raw}");
/// ```
///
/// The same lines with text this crate wrote compile:
///
/// ```
/// # use cashpilot_config::{Finding, InvalidSetting, Level};
/// let _ = Finding { key: "K".into(), level: Level::Warn, message: "a literal".into() };
/// let _ = InvalidSetting { key: "K".into(), expected: "a URL".into(), got: None };
/// let raw = "a literal";
/// let message = cashpilot_config::shown!("got {} of {}", raw, 3u16);
/// assert_eq!(message, "got a literal of 3");
/// ```
#[derive(Clone, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Shown(String);

impl Shown {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Quoted for a message: cut when long, control characters escaped.
    pub(crate) fn quoted(&self) -> Self {
        Self(quote(&self.0))
    }

    /// Only for `shown!`, which checks every argument's type.
    #[doc(hidden)]
    pub fn __formatted(args: fmt::Arguments<'_>) -> Self {
        Self(args.to_string())
    }
}

impl From<&'static str> for Shown {
    fn from(text: &'static str) -> Self {
        Self(text.to_owned())
    }
}

impl std::ops::Deref for Shown {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl PartialEq<str> for Shown {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for Shown {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

/// A [`Shown`] from a format string and arguments that are all [`SafeText`].
/// A variable named inside the braces (`{raw}`) is refused when it compiles,
/// because its type would not be checked.
#[macro_export]
macro_rules! shown {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {{
        const _: () = $crate::no_inline_args($fmt);
        $crate::Shown::__formatted(::std::format_args!($fmt $(, $crate::Safe(&$arg))*))
    }};
}

/// Refuses a format string that names a variable inside its braces.
#[doc(hidden)]
pub const fn no_inline_args(fmt: &str) {
    let bytes = fmt.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                i += 2;
                continue;
            }
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != b'}' && bytes[j] != b':' {
                assert!(
                    bytes[j].is_ascii_digit(),
                    "shown!: pass each value as an argument, so its type is checked"
                );
                j += 1;
            }
            i = j;
        }
        i += 1;
    }
}

pub(crate) mod sealed {
    pub trait Sealed {}
}

/// Text that may go into a message as it is: text this crate wrote, text
/// that already passed the gate, numbers and error kinds. Sealed, so no
/// other crate adds a type.
pub trait SafeText: sealed::Sealed {
    #[doc(hidden)]
    fn write(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result;
}

/// An argument of `shown!`. Building one checks that the type is [`SafeText`].
#[doc(hidden)]
pub struct Safe<'a, T: SafeText + ?Sized>(pub &'a T);

impl<T: SafeText + ?Sized> fmt::Display for Safe<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.write(f)
    }
}

macro_rules! safe_display {
    ($($ty:ty),*) => {$(
        impl sealed::Sealed for $ty {}
        impl SafeText for $ty {
            fn write(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(self, f)
            }
        }
    )*};
}

safe_display!(
    &'static str,
    Shown,
    &Shown,
    InvalidSetting,
    std::io::ErrorKind,
    u8,
    u16,
    u32,
    u64,
    usize,
    i32,
    i64
);

/// A schema type, as its description. Every part of it is `'static`.
impl sealed::Sealed for Type {}
impl SafeText for Type {
    fn write(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}

/// A schema default, as its description. Every part of it is `'static`.
impl sealed::Sealed for schema::Default {}
impl SafeText for schema::Default {
    fn write(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}

/// Where a value came from. A path in it shows through [`shown_path`].
impl sealed::Sealed for crate::env::Source {}
impl SafeText for crate::env::Source {
    fn write(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}

/// Quote a value for a message. Long values are cut, control characters escaped.
pub(crate) fn quote(raw: &str) -> String {
    const LIMIT: usize = 80;
    let mut shown: String = raw.chars().take(LIMIT).collect();
    if shown.len() < raw.len() {
        shown.push('…');
    }
    format!("\"{}\"", shown.escape_debug())
}

/// The uniform boolean grammar.
pub(crate) fn boolean(raw: &str) -> Option<bool> {
    boolean_untrimmed(&raw.trim().to_ascii_lowercase())
}

pub(crate) fn boolean_untrimmed(lowercase: &str) -> Option<bool> {
    match lowercase {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Python's int() and float() accept `_` only between two digits.
pub fn number<T: std::str::FromStr>(raw: &str) -> Option<T> {
    let raw = raw.trim();
    if !raw.contains('_') {
        return raw.parse().ok();
    }
    let bytes = raw.as_bytes();
    for (i, _) in raw.match_indices('_') {
        if i == 0
            || !bytes[i - 1].is_ascii_digit()
            || !bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
        {
            return None;
        }
    }
    raw.replace('_', "").parse().ok()
}

pub(crate) fn csv(raw: &str) -> impl Iterator<Item = &str> {
    raw.split(',').map(str::trim).filter(|s| !s.is_empty())
}

/// Parse an endpoint URL. Userinfo, a query and a fragment are allowed.
pub(crate) fn url(raw: &str, schemes: &[&str]) -> Option<url::Url> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let scheme_ok = schemes.contains(&parsed.scheme());
    let host_ok = parsed.has_host() || parsed.scheme() == "unix";
    (scheme_ok && host_ok).then_some(parsed)
}

pub(crate) const DOCKER: &[&str] = &["unix", "tcp", "http"];

/// Match docker-py `docker/utils/utils.py:302-303` (`DEFAULT_HTTP_HOST = '127.0.0.1'`):
/// an empty host with an explicit port (`tcp://:2375`, `http://:2375`) defaults to `127.0.0.1`.
pub(crate) fn normalize_docker_host(raw: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    for (prefix, scheme_len, replacement) in [
        ("tcp://:", 6, "tcp://127.0.0.1"),
        ("http://:", 7, "http://127.0.0.1"),
    ] {
        if lower.starts_with(prefix) {
            return std::borrow::Cow::Owned([replacement, &trimmed[scheme_len..]].concat());
        }
    }
    std::borrow::Cow::Borrowed(trimmed)
}

/// Reports whether a `tcp://` or `http://` Docker host URL carries a non-empty path, query, or
/// fragment (which 4.0 refuses fail-closed).
pub(crate) fn docker_host_has_extra_url_parts(raw: &str) -> bool {
    let normalized = normalize_docker_host(raw);
    let lower = normalized.to_ascii_lowercase();
    let rest = if lower.starts_with("tcp://") {
        &normalized[6..]
    } else if lower.starts_with("http://") {
        &normalized[7..]
    } else {
        return false;
    };
    // A parse probe only; it never reaches a message.
    let probe_str = ["tcp://", rest].concat();
    let Ok(probe) = url::Url::parse(&probe_str) else {
        return false;
    };
    !matches!(probe.path(), "" | "/") || probe.query().is_some() || probe.fragment().is_some()
}

/// Reports whether a `tcp://` or `http://` Docker host URL carries an explicit non-zero port
/// (matching docker-py `docker/utils/utils.py:293-297`).
pub(crate) fn docker_host_has_port(raw: &str) -> bool {
    let normalized = normalize_docker_host(raw);
    let Ok(parsed) = url::Url::parse(&normalized) else {
        return false;
    };
    if !matches!(parsed.scheme(), "tcp" | "http") {
        return false;
    }
    if let Some(port) = parsed.port() {
        return port > 0;
    }
    // `url::Url` strips a scheme's default port from `port()`. Recover an
    // explicitly written numeric port so padded forms such as `:02375` and
    // `http://host:080` remain accepted when they are non-zero.
    let after_scheme = normalized.split_once("://").map_or("", |(_, rest)| rest);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    authority
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .is_some_and(|port| port > 0)
}

/// What an address shows as when it cannot be redacted with certainty.
pub const HIDDEN_URL: &str = "<address hidden>";

/// Text from the environment as logs, errors, `check` and debug output show
/// it. This is the one way such text reaches a message. It never writes a
/// user name, a password, a query, a fragment or anything else that could
/// carry a credential, whether or not the text is a valid address: text it
/// cannot take apart shows as [`HIDDEN_URL`]. Plain text with none of `@`,
/// `?`, `#` and `://` shows as it is.
#[derive(Clone, Copy)]
pub struct Redacted<'a>(pub &'a str);

impl fmt::Display for Redacted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&redact(self.0))
    }
}

impl fmt::Debug for Redacted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", redact(self.0))
    }
}

/// An error message that names `dir` (a data directory from the environment), as logs show
/// it: every spelling of `dir` (as given and canonical) goes through [`Redacted`], and the rest
/// of the message shows as it is.
///
/// It fails closed. Only an absolute spelling with real path content is masked, and only where
/// it starts at a word boundary, so a short or delimiter-only `dir` (`@`, `?`, `#`, `://`)
/// cannot cut into another credential. The credential check then runs on the whole message
/// with each masked spelling replaced by a neutral placeholder: anything that still looks like
/// it could carry a credential hides the whole message.
pub fn redact_message_naming_dir(msg: &str, dir: &std::path::Path) -> String {
    const PLACEHOLDER: &str = "/data";
    let mut forms = vec![dir.display().to_string()];
    if let Ok(canonical) = std::fs::canonicalize(dir) {
        forms.push(canonical.display().to_string());
    }
    forms.retain(|f| maskable_dir_form(f));
    forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
    forms.dedup();
    let mut masked = String::with_capacity(msg.len());
    let mut shown = String::with_capacity(msg.len());
    let mut i = 0;
    'scan: while let Some(ch) = msg[i..].chars().next() {
        let at_boundary = msg[..i]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || "'\"([{<=,".contains(c));
        if at_boundary {
            for form in &forms {
                if msg[i..].starts_with(form.as_str()) {
                    masked.push_str(PLACEHOLDER);
                    shown.push_str(&redact(form));
                    i += form.len();
                    continue 'scan;
                }
            }
        }
        masked.push(ch);
        shown.push(ch);
        i += ch.len_utf8();
    }
    if redact(&masked) == masked {
        shown
    } else {
        HIDDEN_URL.into()
    }
}

/// An absolute path of at least 4 characters with a letter or digit in it.
fn maskable_dir_form(form: &str) -> bool {
    let absolute = form.starts_with('/')
        || form.starts_with('\\')
        || (form.as_bytes().get(1) == Some(&b':') && form.as_bytes()[0].is_ascii_alphabetic());
    absolute && form.chars().count() >= 4 && form.chars().any(char::is_alphanumeric)
}

fn redact(raw: &str) -> String {
    if !raw.contains(['@', '?', '#']) && !raw.contains("://") {
        return raw.to_owned();
    }
    let raw = raw.trim();
    // A value that does not parse has no scheme to trust, so nothing of it shows.
    let Ok(mut parsed) = url::Url::parse(raw) else {
        return HIDDEN_URL.into();
    };
    if parsed.cannot_be_a_base() {
        // `socks5:user:pass@host` parses with everything in an opaque path, so
        // it shows only when nothing after the scheme could be a password or a key.
        let rest = &raw[parsed.scheme().len() + 1..];
        return if rest.contains(['@', ':', '?', '#']) {
            HIDDEN_URL.into()
        } else {
            raw.to_owned()
        };
    }
    // `tcp:/user:pass@host` parses with no host and the credential in the
    // path. A path keeps no `@`, and a path without a host keeps no `:`.
    let path = parsed.path();
    if path.contains('@') || (!parsed.has_host() && path.contains(':')) {
        return HIDDEN_URL.into();
    }
    let credentials = !parsed.username().is_empty() || parsed.password().is_some();
    if !credentials && parsed.query().is_none() && parsed.fragment().is_none() {
        return raw.to_owned();
    }
    if credentials && (parsed.set_username("***").is_err() || parsed.set_password(None).is_err()) {
        return HIDDEN_URL.into();
    }
    if parsed.query().is_some() {
        parsed.set_query(Some("***"));
    }
    if parsed.fragment().is_some() {
        parsed.set_fragment(Some("***"));
    }
    parsed.to_string()
}

/// A path that came from the environment, for a message.
pub(crate) fn shown_path(path: &std::path::Path) -> Shown {
    Shown(Redacted(&path.display().to_string()).to_string())
}

/// A variable name from the environment, for a message. A name is not a
/// value, but one with anything other than letters, digits and `_` is hidden.
pub(crate) fn shown_name(name: &str) -> Shown {
    if name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        Shown(name.to_owned())
    } else {
        Shown::from("<name hidden>")
    }
}

/// What a value that is not UTF-8 reads as, for a key whose grammar checks
/// its value: one replacement character, which no such grammar accepts.
pub(crate) const NOT_UTF8: &str = "\u{FFFD}";

/// A value for messages: secrets never appear, and everything else goes
/// through [`Redacted`]. The decision is made on the whole value, whatever
/// the key's type: if [`Redacted`] would change the value, or any piece of it
/// split at a comma or a colon (the separators the schema's lists use), the
/// whole value is hidden. A comma or colon can sit inside a password or a
/// query, so showing the other pieces could show the rest of it.
pub(crate) fn shown(key: &Key, raw: &str) -> Option<Shown> {
    if key.secret {
        return None;
    }
    let changes = |piece: &str| Redacted(piece.trim()).to_string() != piece.trim();
    let hidden = changes(raw) || [',', ':'].iter().any(|sep| raw.split(*sep).any(changes));
    Some(Shown(if hidden {
        HIDDEN_URL.into()
    } else {
        raw.to_owned()
    }))
}

/// How the start read one key. `check` takes every decision about a key
/// from this record and never reads the environment itself, so the two
/// cannot disagree about whether a key is set.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Read {
    /// Set to a value the start reads: not blank, or spaces alone for
    /// `CASHPILOT_UPGRADE_MODE` (§3.4). A value that is not UTF-8 is set.
    pub set: bool,
    /// Set and empty, which turns the feature off (a named exception).
    pub off: bool,
    /// The value as set, for messages: through [`shown`], and `None` when
    /// it is not UTF-8 or not set.
    pub shown: Option<Shown>,
    /// The start read the key. A conditional key that another setting
    /// makes moot, such as `CASHPILOT_EGRESS_IP_URL` beside a fixed
    /// `CASHPILOT_EGRESS_IP`, is recorded for `check` but not read.
    pub consulted: bool,
}

/// The [`Read`] of every key a parse consulted.
#[derive(Clone, Debug, Default)]
pub struct Reads(BTreeMap<&'static str, Read>);

impl Reads {
    /// How the start read `name`; unset when the parse never consulted it.
    pub fn get(&self, name: &str) -> Read {
        self.0.get(name).cloned().unwrap_or_default()
    }

    /// Whether the start read `name` as set. The start and `check` both
    /// decide presence through this.
    pub fn set(&self, name: &str) -> bool {
        self.0.get(name).is_some_and(|read| read.set)
    }

    /// Whether the parse consulted `name`.
    pub fn contains(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    /// The one place a key's presence is read from the environment.
    fn record(&mut self, env: &Env, key: &'static Key, consulted: bool) {
        let read = match env.raw(key.name) {
            None => Read {
                consulted,
                ..Read::default()
            },
            Some(_) if !env.utf8(key.name) => Read {
                set: true,
                off: false,
                shown: None,
                consulted,
            },
            Some(raw) => {
                let blank = raw.trim().is_empty();
                // UPGRADE_MODE keeps its 3.x lock for spaces alone (§3.4); DOCKER_TLS_VERIFY and
                // DOCKER_CERT_PATH treat any non-empty value (including whitespace) as TLS enabled
                // in docker-py (`kwargs_from_env`).
                let set = !blank
                    || (matches!(
                        key.name,
                        "CASHPILOT_UPGRADE_MODE" | "DOCKER_TLS_VERIFY" | "DOCKER_CERT_PATH"
                    ) && !raw.is_empty());
                Read {
                    set,
                    off: blank && key.empty_off,
                    shown: if set { shown(key, raw) } else { None },
                    consulted,
                }
            }
        };
        self.0.insert(key.name, read);
    }
}

/// Reads keys from one environment snapshot and collects every finding.
pub(crate) struct Ctx<'e> {
    pub env: &'e Env,
    pub findings: Vec<Finding>,
    pub refusals: Vec<InvalidSetting>,
    /// Keys this parse consulted, in order.
    pub consulted: Vec<&'static str>,
    /// Keys whose environment value the start does not use as it is.
    pub rejected: Vec<&'static str>,
    /// What the start uses instead of the raw value, for a key whose value
    /// was dropped (`None`) or partly skipped (the entries kept, as shown).
    pub used: BTreeMap<&'static str, Option<Shown>>,
    /// How the start read each key it consulted.
    pub reads: Reads,
}

impl<'e> Ctx<'e> {
    pub fn new(env: &'e Env) -> Self {
        Self {
            env,
            findings: Vec::new(),
            refusals: Vec::new(),
            consulted: Vec::new(),
            rejected: Vec::new(),
            used: BTreeMap::new(),
            reads: Reads::default(),
        }
    }

    /// Whether a consulted environment value was present but not UTF-8.
    /// Callers use this to preserve fail-closed distinctions without reading
    /// the environment outside the grammar context.
    pub fn unreadable(&self, name: &str) -> bool {
        self.env.raw(name).is_some() && !self.env.utf8(name)
    }

    /// Records how the environment sets every other key `role` reads, so
    /// `check` can show it without reading the environment itself.
    pub fn record_rest(&mut self, role: crate::check::Role) {
        for key in schema::keys() {
            if role.reads(key) && !key.secret && !self.reads.contains(key.name) {
                self.reads.record(self.env, key, false);
            }
        }
    }

    /// Records the entries the start keeps after skipping bad ones.
    pub fn kept(&mut self, name: &'static str, kept: &[&str], separator: &str) {
        if kept.is_empty() {
            self.rejected.push(name);
            self.used.insert(name, None);
        } else {
            // The entries kept of a value that has to be hidden stay hidden.
            let key = schema::key(name);
            let shown = match self.reads.get(name).shown {
                Some(whole) if whole == HIDDEN_URL => Some(whole),
                _ => shown(key, &kept.join(separator)),
            };
            self.used.insert(name, shown);
        }
    }

    /// As [`Ctx::kept`], for a list the socket proxy and the worker read
    /// differently: the value names what each of them uses.
    pub fn kept_apart(&mut self, name: &'static str, proxy: &[&str], worker: &[&str]) {
        let key = schema::key(name);
        let whole = self.reads.get(name).shown;
        let list = |entries: &[&str]| -> Shown {
            match &whole {
                Some(whole) if *whole == HIDDEN_URL => whole.clone(),
                _ if entries.is_empty() => "none".into(),
                _ => shown(key, &entries.join(",")).unwrap_or_else(|| HIDDEN_URL.into()),
            }
        };
        let used = crate::shown!(
            "{} on the socket proxy; {} on the worker",
            list(proxy),
            list(worker)
        );
        self.used.insert(name, Some(used));
    }

    /// Records a key the start reads without a grammar of its own (another
    /// part reads the process environment). Bytes that are not UTF-8 get
    /// the key's policy, since any text would do.
    pub fn consult(&mut self, name: &'static str) {
        self.consulted.push(name);
        self.reads.record(self.env, schema::key(name), true);
        if self.env.raw(name).is_some() && !self.env.utf8(name) {
            self.reject(name, None, "UTF-8 text");
        }
    }

    /// The value as set, or `None` when unset or empty. Records meaning changes.
    pub fn value(&mut self, name: &'static str) -> Option<&'e str> {
        let key = schema::key(name);
        self.consulted.push(name);
        self.reads.record(self.env, key, true);
        let mut raw = self.env.raw(name)?;
        // A value that is not UTF-8 is never unset. A key with a grammar
        // reads the stand-in, which no grammar accepts, so the key's own
        // invalid-value path runs exactly as for a bad UTF-8 value. A key
        // that takes any text gets its policy here. Neither shows the bytes.
        if !self.env.utf8(name) {
            if matches!(key.ty, Type::Text | Type::Path) {
                self.reject(name, None, "UTF-8 text");
                return None;
            }
            raw = NOT_UTF8;
        }
        if let Some(meaning) = key.meaning
            && let Some((old, new)) = meaning(raw)
        {
            self.meaning(key, raw, old, new);
        }
        if !self.reads.set(name) {
            if let Some(old) = key.blank {
                self.push(
                    key.name,
                    Level::Meaning,
                    crate::shown!(
                        "{}: an empty value now means unset, so the default ({}); 3.x read it as {}",
                        key.name,
                        key.default,
                        old
                    ),
                );
            }
            return None;
        }
        Some(raw)
    }

    fn meaning(&mut self, key: &'static Key, raw: &str, old: &'static str, new: &'static str) {
        let value =
            shown(key, raw).map_or_else(Shown::default, |v| crate::shown!("={}", v.quoted()));
        let message = if old == new {
            crate::shown!("{}{} still means {}, as in 3.x", key.name, value, new)
        } else {
            crate::shown!(
                "{}{} now means {}; 3.x read it as {}",
                key.name,
                value,
                new,
                old
            )
        };
        self.push(key.name, Level::Meaning, message);
    }

    pub fn push(&mut self, key: &'static str, level: Level, message: Shown) {
        self.findings.push(Finding {
            key: key.into(),
            level,
            message,
        });
    }

    /// Apply the key's policy to a value the grammar rejected. `raw` may be
    /// one entry of a list; when the whole value has to be hidden (a comma
    /// inside a password or a query), the entry is hidden too. Returns the
    /// error recorded, so a deferred key fails at use with the same words.
    pub fn invalid(
        &mut self,
        name: &'static str,
        raw: &str,
        expected: impl SafeText,
    ) -> InvalidSetting {
        if !self.env.utf8(name) {
            return self.reject(name, None, "UTF-8 text");
        }
        let got = self.entry_shown(name, raw);
        self.reject(name, got, expected)
    }

    /// One entry as a message shows it: hidden with the whole value.
    fn entry_shown(&self, name: &'static str, raw: &str) -> Option<Shown> {
        let key = schema::key(name);
        match self.env.raw(name).and_then(|whole| shown(key, whole)) {
            Some(whole) if whole == HIDDEN_URL => Some(whole),
            _ => shown(key, raw),
        }
    }

    /// A list entry that one reader skips and another uses: warns with what
    /// happens to it, and rejects nothing.
    pub fn entry_read_apart(
        &mut self,
        name: &'static str,
        raw: &str,
        expected: &'static str,
        effect: &'static str,
    ) {
        let error = InvalidSetting {
            key: name.into(),
            expected: expected.into(),
            got: self.entry_shown(name, raw),
        };
        self.push(name, Level::Warn, crate::shown!("{}; {}", error, effect));
    }

    fn reject(
        &mut self,
        name: &'static str,
        got: Option<Shown>,
        expected: impl SafeText,
    ) -> InvalidSetting {
        let key = schema::key(name);
        let error = InvalidSetting {
            key: key.name.into(),
            expected: crate::shown!("{}", expected),
            got,
        };
        match key.invalid {
            Invalid::Refuse => {
                self.push(key.name, Level::Refuse, crate::shown!("{}", error));
                self.refusals.push(error.clone());
                self.rejected.push(key.name);
            }
            Invalid::Fallback(fallback) => {
                self.push(
                    key.name,
                    Level::Warn,
                    crate::shown!("{}; using {}", error, fallback),
                );
                self.rejected.push(key.name);
            }
            Invalid::Deferred(effect) => {
                self.push(
                    key.name,
                    Level::Warn,
                    crate::shown!("{}; {}", error, effect),
                );
                self.rejected.push(key.name);
                self.used.insert(key.name, None);
            }
            Invalid::Skip => {
                self.push(
                    key.name,
                    Level::Warn,
                    crate::shown!("{}; that entry is skipped", error),
                );
            }
        }
        error
    }

    pub fn boolean(&mut self, name: &'static str) -> bool {
        let fallback = default_bool(name);
        match self.value(name) {
            None => fallback,
            Some(raw) => boolean(raw).unwrap_or_else(|| {
                self.invalid(name, raw, Type::Bool);
                fallback
            }),
        }
    }

    pub fn integer<T: std::str::FromStr>(
        &mut self,
        name: &'static str,
        expected: &'static str,
    ) -> Option<T> {
        let raw = self.value(name)?;
        let parsed = number(raw);
        if parsed.is_none() {
            self.invalid(name, raw, expected);
        }
        parsed
    }

    pub fn choice(&mut self, name: &'static str) -> Option<&'static str> {
        let Type::Enum(values) = schema::key(name).ty else {
            unreachable!("{name} is not an enum")
        };
        let raw = self.value(name)?;
        let wanted = raw.trim().to_ascii_lowercase();
        let found = values.iter().copied().find(|v| *v == wanted);
        if found.is_none() {
            self.invalid(name, raw, Type::Enum(values));
        }
        found
    }

    /// A URL in one of the schemes the key's type names.
    pub fn url(&mut self, name: &'static str) -> Option<String> {
        let (schemes, is_docker) = match schema::key(name).ty {
            Type::Url(schemes) => (schemes, false),
            Type::DockerHost => (DOCKER, true),
            other => unreachable!("{name} is {other:?}, not a URL"),
        };
        let raw = self.value(name)?;
        let candidate = if is_docker {
            normalize_docker_host(raw)
        } else {
            std::borrow::Cow::Borrowed(raw)
        };
        if url(&candidate, schemes).is_none() {
            self.invalid(name, raw, schema::key(name).ty);
            // A deferred value keeps failing where 3.x failed: at use. The
            // start keeps it, so check shows it as set; bytes that are not
            // UTF-8 keep only the stand-in, which never shows.
            let deferred = matches!(schema::key(name).invalid, Invalid::Deferred(_));
            if deferred {
                let kept = self.reads.get(name).shown;
                self.used.insert(name, kept);
            }
            return deferred.then(|| raw.trim().to_owned());
        }
        Some(raw.trim().to_owned())
    }

    /// A named exception to "empty means unset": the key is set and empty,
    /// which turns its feature off, as in 3.x.
    pub fn off(&mut self, name: &'static str) -> bool {
        self.consulted.push(name);
        self.reads.record(self.env, schema::key(name), true);
        self.reads.get(name).off
    }

    pub fn text(&mut self, name: &'static str) -> Option<String> {
        self.value(name).map(|raw| raw.trim().to_owned())
    }

    pub fn path(&mut self, name: &'static str) -> PathBuf {
        let raw = self.value(name).map(str::trim);
        let default = match schema::key(name).default {
            schema::Default::Value(value) => value,
            _ => "",
        };
        crate::clean_path(raw.unwrap_or(default))
    }

    pub fn optional_path(&mut self, name: &'static str) -> Option<PathBuf> {
        self.value(name).map(|raw| PathBuf::from(raw.trim()))
    }
}

fn default_bool(name: &str) -> bool {
    match schema::key(name).default {
        schema::Default::Value(value) => boolean(value).expect("schema default is a boolean"),
        _ => false,
    }
}

/// Findings for names in the environment that are not plain current settings.
pub(crate) fn names(env: &Env, role_reads: impl Fn(&Key) -> bool) -> Vec<Finding> {
    let mut findings = Vec::new();
    for name in env.names() {
        if env.raw(name).is_none_or(|raw| raw.trim().is_empty()) {
            continue;
        }
        match schema::lookup(name) {
            Some(key) if !role_reads(key) => {}
            Some(key) => {
                let (level, message) = match key.status {
                    Status::Keep => continue,
                    Status::Legacy(instead) => (
                        Level::Legacy,
                        crate::shown!(
                            "{} is a legacy name and still works; the current name is {}",
                            key.name,
                            instead
                        ),
                    ),
                    Status::Constant(why) => (
                        Level::Legacy,
                        crate::shown!("{} is no longer a setting: {}", key.name, why),
                    ),
                    Status::Ignored(why) | Status::Removed(why) => (
                        Level::Ignored,
                        crate::shown!(
                            "{} is no longer used and is harmless to keep: {}",
                            key.name,
                            why
                        ),
                    ),
                };
                findings.push(Finding {
                    key: key.name.into(),
                    level,
                    message,
                });
            }
            None if name.starts_with("CASHPILOT_") && !schema::exclusions().any(|n| n == name) => {
                findings.push(Finding {
                    key: shown_name(name),
                    level: Level::Warn,
                    message: crate::shown!(
                        "{} is not a CashPilot setting and is ignored; check the spelling",
                        shown_name(name)
                    ),
                });
            }
            None => {}
        }
    }
    findings
}
