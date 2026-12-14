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
    pub key: String,
    pub level: Level,
    pub message: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// A value the start refuses, named in the §3.4 error format.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InvalidSetting {
    pub key: String,
    pub expected: String,
    /// `None` for secrets, whose values never appear in a message.
    pub got: Option<String>,
}

impl fmt::Display for InvalidSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: expected {}", self.key, self.expected)?;
        if let Some(got) = &self.got {
            write!(f, ", got {}", quote(got))?;
        }
        f.write_str(" (from the environment)")
    }
}

impl std::error::Error for InvalidSetting {}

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
pub(crate) fn number<T: std::str::FromStr>(raw: &str) -> Option<T> {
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
    let host_ok = parsed.has_host() || matches!(parsed.scheme(), "unix" | "npipe");
    (scheme_ok && host_ok).then_some(parsed)
}

pub(crate) const DOCKER: &[&str] = &["unix", "npipe", "tcp", "ssh", "http", "https"];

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
pub(crate) fn shown_path(path: &std::path::Path) -> String {
    Redacted(&path.display().to_string()).to_string()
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
pub(crate) fn shown(key: &Key, raw: &str) -> Option<String> {
    if key.secret {
        return None;
    }
    let changes = |piece: &str| Redacted(piece.trim()).to_string() != piece.trim();
    let hidden = changes(raw) || [',', ':'].iter().any(|sep| raw.split(*sep).any(changes));
    Some(if hidden {
        HIDDEN_URL.into()
    } else {
        raw.to_owned()
    })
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
    /// was dropped (`None`) or partly skipped (the entries kept).
    pub used: BTreeMap<&'static str, Option<String>>,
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
        }
    }

    /// Records the entries the start keeps after skipping bad ones.
    pub fn kept(&mut self, name: &'static str, kept: &[&str], separator: &str) {
        if kept.is_empty() {
            self.rejected.push(name);
            self.used.insert(name, None);
        } else {
            self.used.insert(name, Some(kept.join(separator)));
        }
    }

    /// Records a key the start reads without a grammar of its own (another
    /// part reads the process environment). Bytes that are not UTF-8 get
    /// the key's policy, since any text would do.
    pub fn consult(&mut self, name: &'static str) {
        self.consulted.push(name);
        if self.env.raw(name).is_some() && !self.env.utf8(name) {
            self.reject(name, None, "UTF-8 text");
        }
    }

    /// The value as set, or `None` when unset or empty. Records meaning changes.
    pub fn value(&mut self, name: &'static str) -> Option<&'e str> {
        let key = schema::key(name);
        self.consulted.push(name);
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
        // UPGRADE_MODE keeps its 3.x lock for spaces alone (§3.4).
        if raw.trim().is_empty() && !(name == "CASHPILOT_UPGRADE_MODE" && !raw.is_empty()) {
            if let Some(old) = key.blank {
                self.push(
                    key.name,
                    Level::Meaning,
                    format!(
                        "{}: an empty value now means unset, so the default ({}); 3.x read it as {old}",
                        key.name,
                        key.default.describe()
                    ),
                );
            }
            return None;
        }
        Some(raw)
    }

    fn meaning(&mut self, key: &Key, raw: &str, old: &str, new: &str) {
        let value = shown(key, raw).map_or_else(String::new, |v| format!("={}", quote(&v)));
        let message = if old == new {
            format!("{}{value} still means {new}, as in 3.x", key.name)
        } else {
            format!("{}{value} now means {new}; 3.x read it as {old}", key.name)
        };
        self.push(key.name, Level::Meaning, message);
    }

    pub fn push(&mut self, key: &str, level: Level, message: String) {
        self.findings.push(Finding {
            key: key.to_owned(),
            level,
            message,
        });
    }

    /// Apply the key's policy to a value the grammar rejected. `raw` may be
    /// one entry of a list; when the whole value has to be hidden (a comma
    /// inside a password or a query), the entry is hidden too.
    pub fn invalid(&mut self, name: &'static str, raw: &str, expected: &str) {
        let key = schema::key(name);
        if !self.env.utf8(name) {
            return self.reject(name, None, "UTF-8 text");
        }
        let got = match self.env.raw(name).and_then(|whole| shown(key, whole)) {
            Some(whole) if whole == HIDDEN_URL => Some(whole),
            _ => shown(key, raw),
        };
        self.reject(name, got, expected);
    }

    fn reject(&mut self, name: &'static str, got: Option<String>, expected: &str) {
        let key = schema::key(name);
        let error = InvalidSetting {
            key: key.name.to_owned(),
            expected: expected.to_owned(),
            got,
        };
        match key.invalid {
            Invalid::Refuse => {
                self.push(key.name, Level::Refuse, error.to_string());
                self.refusals.push(error);
                self.rejected.push(key.name);
            }
            Invalid::Fallback(fallback) => {
                self.push(key.name, Level::Warn, format!("{error}; using {fallback}"));
                self.rejected.push(key.name);
            }
            Invalid::Deferred(effect) => {
                self.push(key.name, Level::Warn, format!("{error}; {effect}"));
                self.rejected.push(key.name);
                self.used.insert(key.name, None);
            }
            Invalid::Skip => {
                self.push(
                    key.name,
                    Level::Warn,
                    format!("{error}; that entry is skipped"),
                );
            }
        }
    }

    pub fn boolean(&mut self, name: &'static str) -> bool {
        let fallback = default_bool(name);
        match self.value(name) {
            None => fallback,
            Some(raw) => boolean(raw).unwrap_or_else(|| {
                self.invalid(name, raw, &Type::Bool.describe());
                fallback
            }),
        }
    }

    pub fn integer<T: std::str::FromStr>(
        &mut self,
        name: &'static str,
        expected: &str,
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
            self.invalid(name, raw, &schema::one_of(values));
        }
        found
    }

    /// A URL in one of the schemes the key's type names.
    pub fn url(&mut self, name: &'static str) -> Option<String> {
        let schemes = match schema::key(name).ty {
            Type::Url(schemes) => schemes,
            Type::DockerHost => DOCKER,
            other => unreachable!("{name} is {other:?}, not a URL"),
        };
        let raw = self.value(name)?;
        if url(raw, schemes).is_none() {
            let expected = schema::key(name).ty.describe();
            self.invalid(name, raw, &expected);
            // A deferred value keeps failing where 3.x failed: at use.
            return matches!(schema::key(name).invalid, Invalid::Deferred(_))
                .then(|| raw.trim().to_owned());
        }
        Some(raw.trim().to_owned())
    }

    /// A named exception to "empty means unset": the key is set and empty,
    /// which turns its feature off, as in 3.x.
    pub fn off(&mut self, name: &'static str) -> bool {
        let key = schema::key(name);
        self.consulted.push(name);
        key.empty_off && self.env.raw(name).is_some_and(|raw| raw.trim().is_empty())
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
                        format!(
                            "{name} is a legacy name and still works; the current name is {instead}"
                        ),
                    ),
                    Status::Constant(why) => (
                        Level::Legacy,
                        format!("{name} is no longer a setting: {why}"),
                    ),
                    Status::Ignored(why) | Status::Removed(why) => (
                        Level::Ignored,
                        format!("{name} is no longer used and is harmless to keep: {why}"),
                    ),
                };
                findings.push(Finding {
                    key: name.to_owned(),
                    level,
                    message,
                });
            }
            None if name.starts_with("CASHPILOT_") && !schema::exclusions().any(|n| n == name) => {
                findings.push(Finding {
                    key: name.to_owned(),
                    level: Level::Warn,
                    message: format!(
                        "{name} is not a CashPilot setting and is ignored; check the spelling"
                    ),
                });
            }
            None => {}
        }
    }
    findings
}
