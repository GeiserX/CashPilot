//! Secret values. Each secret also accepts `<NAME>_FILE`, which wins over the
//! variable itself. The three keys with a stored file keep their 3.x order
//! (§3.2). Nothing here writes a file: a missing key is reported as generated
//! at start, and the start itself writes it.
use crate::{
    Env, Source,
    grammar::{Finding, InvalidSetting, Level, Shown, shown_name, shown_path},
    schema::{self, Key},
};
use base64::Engine;
use std::{
    fmt, fs,
    path::{Path, PathBuf},
};

/// A secret value. `Debug` and `Display` always print `[REDACTED]`, and there
/// is no `Deref`, `AsRef`, `Into`, or `Serialize` conversion to the raw value.
/// Callers must opt in via [`Secret::expose`].
///
/// None of these compile:
///
/// ```compile_fail
/// # use cashpilot_config::secrets::Secret;
/// let s = Secret::new("hunter2");
/// let _: &str = &*s;
/// ```
///
/// ```compile_fail
/// # use cashpilot_config::secrets::Secret;
/// let s = Secret::new("hunter2");
/// let _: &str = s.as_ref();
/// ```
///
/// ```compile_fail
/// # use cashpilot_config::secrets::Secret;
/// let s = Secret::new("hunter2");
/// let _: String = s.into();
/// ```
///
/// ```compile_fail
/// # use cashpilot_config::secrets::Secret;
/// let s = Secret::new("hunter2");
/// let _ = serde_json::to_string(&s);
/// ```
#[derive(Clone, Eq, PartialEq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub secret: Option<Secret>,
    pub source: Source,
}

impl Resolved {
    fn unset() -> Self {
        Self {
            secret: None,
            source: Source::Unset,
        }
    }
}

/// The pairs of keys with the same value. The start refuses the first one and `check` lists
/// them all, both through this function. An empty key is no key.
pub fn same_keys<'n>(keys: &[(&'n str, Option<&Secret>)]) -> Vec<(&'n str, &'n str)> {
    // The start trims what Python's str.strip() trims.
    let value = |key: Option<&Secret>| {
        key.map(|k| {
            k.expose()
                .trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
                .to_owned()
        })
        .filter(|v| !v.is_empty())
    };
    let mut same = Vec::new();
    for (i, (first, a)) in keys.iter().enumerate() {
        for (second, b) in &keys[i + 1..] {
            if value(*a).is_some() && value(*a) == value(*b) {
                same.push((*first, *second));
            }
        }
    }
    same
}

/// Session-key values that 3.x ignored (app/users.py KNOWN_DEFAULT_SECRET_KEYS).
pub const PLACEHOLDERS: &[&str] = &["changeme-generate-a-random-secret", "changeme"];

pub(crate) struct Reader<'e> {
    env: &'e Env,
    pub findings: Vec<Finding>,
    pub refusals: Vec<InvalidSetting>,
    /// Keys whose value was rejected, so the start runs without it.
    pub rejected: Vec<&'static str>,
}

impl<'e> Reader<'e> {
    pub fn new(env: &'e Env) -> Self {
        Self {
            env,
            findings: Vec::new(),
            refusals: Vec::new(),
            rejected: Vec::new(),
        }
    }

    fn refuse(&mut self, key: &str, expected: Shown, got: Option<Shown>) {
        let error = InvalidSetting {
            key: shown_name(key),
            expected,
            got,
        };
        self.findings.push(Finding {
            key: shown_name(key),
            level: Level::Refuse,
            message: crate::shown!("{}", error),
        });
        self.refusals.push(error);
    }

    fn warn(&mut self, key: &str, message: Shown) {
        self.findings.push(Finding {
            key: shown_name(key),
            level: Level::Warn,
            message,
        });
    }

    /// `<NAME>_FILE`, then the variable. `None` means neither is set.
    fn direct(&mut self, key: &'static Key) -> Option<Resolved> {
        let file_name = key.file_name().expect("secret keys accept _FILE");
        let from_env = self
            .env
            .raw(key.name)
            .filter(|raw| !raw.trim().is_empty())
            .map(str::to_owned);
        let not_utf8 = from_env.is_some() && !self.env.utf8(key.name);
        let path = self
            .env
            .raw(&file_name)
            .map(str::trim)
            .filter(|raw| !raw.is_empty());
        if path.is_some() && !self.env.utf8(&file_name) {
            self.refuse(&file_name, "a UTF-8 path".into(), None);
            return Some(Resolved::unset());
        }
        if let Some(path) = path {
            let path = PathBuf::from(path);
            return match read_key_file(&path) {
                Err(error) => {
                    self.refuse(
                        &file_name,
                        crate::shown!("a readable file ({})", error),
                        Some(shown_path(&path)),
                    );
                    Some(Resolved::unset())
                }
                Ok(text) if text.trim().is_empty() => {
                    self.refuse(
                        &file_name,
                        "a file that holds the value".into(),
                        Some(shown_path(&path)),
                    );
                    Some(Resolved::unset())
                }
                Ok(text) => {
                    let value = text.trim().to_owned();
                    if from_env.as_deref().is_some_and(|env| env != value) {
                        self.warn(
                            key.name,
                            crate::shown!(
                                "{} and {} are both set and differ; the file wins",
                                key.name,
                                shown_name(&file_name)
                            ),
                        );
                    }
                    Some(Resolved {
                        secret: Some(Secret(value)),
                        source: Source::File(path),
                    })
                }
            };
        }
        if not_utf8 {
            return Some(self.not_utf8(key));
        }
        from_env.map(|value| Resolved {
            secret: Some(Secret(value)),
            source: Source::Environment,
        })
    }

    /// A value that is not UTF-8 follows the key's policy. 3.x kept such a
    /// value set and failed each call that used it, so access stayed shut. A
    /// key that guards access or signs (`Invalid::Refuse`, every secret's
    /// default) refuses to start: unset, a stored key or a generated one could
    /// open access or bring back a key the owner replaced. A key whose
    /// absence turns one feature off (`Invalid::Deferred`) warns, and that
    /// feature is off; it never falls back to a default endpoint.
    fn not_utf8(&mut self, key: &'static Key) -> Resolved {
        if let schema::Invalid::Deferred(effect) = key.invalid {
            self.warn(
                key.name,
                crate::shown!(
                    "{}: expected UTF-8 text (from the environment); {}",
                    key.name,
                    effect
                ),
            );
            self.rejected.push(key.name);
            return Resolved {
                secret: None,
                source: Source::Environment,
            };
        }
        self.refuse(key.name, "UTF-8 text".into(), None);
        Resolved::unset()
    }

    /// Like [`Self::plain`], but a key with the empty-means-off exception
    /// that is set and empty resolves to off (and a `_FILE` still wins).
    pub fn optional(&mut self, key: &'static Key) -> Resolved {
        let file_set = key
            .file_name()
            .and_then(|file| self.env.raw(&file).map(|raw| !raw.trim().is_empty()))
            .unwrap_or(false);
        let empty = self
            .env
            .raw(key.name)
            .is_some_and(|raw| raw.trim().is_empty());
        if key.empty_off && empty && !file_set {
            return Resolved {
                secret: None,
                source: Source::Off,
            };
        }
        self.plain(key)
    }

    /// A secret URL. A value `valid` rejects is dropped with a warning that
    /// names the key and the effect, never the value.
    pub fn url(
        &mut self,
        key: &'static Key,
        valid: impl Fn(&str) -> bool,
        expected: &'static str,
    ) -> Resolved {
        let mut resolved = self.optional(key);
        let value = match (&resolved.secret, key.default) {
            (Some(secret), _) => secret.expose().to_owned(),
            (None, schema::Default::Value(value))
                if resolved.source == Source::Default && !value.is_empty() =>
            {
                value.to_owned()
            }
            _ => return resolved,
        };
        if valid(&value) {
            if resolved.secret.is_none() {
                resolved.secret = Some(Secret(value));
            }
            return resolved;
        }
        // The same wording as a bad plain value: "using <fallback>" or "; <effect>".
        let effect = match key.invalid {
            schema::Invalid::Fallback(fallback) => crate::shown!("using {}", fallback),
            schema::Invalid::Deferred(effect) => effect.into(),
            _ => "it is ignored".into(),
        };
        self.warn(
            key.name,
            crate::shown!(
                "{}: expected {} (from {}); {}",
                key.name,
                expected,
                resolved.source,
                effect
            ),
        );
        resolved.secret = None;
        self.rejected.push(key.name);
        resolved
    }

    /// Any secret without a stored file: `_FILE`, then the variable, then unset or default.
    pub fn plain(&mut self, key: &'static Key) -> Resolved {
        self.direct(key).unwrap_or(Resolved {
            secret: None,
            source: match key.default {
                schema::Default::Value(value) if !value.is_empty() => Source::Default,
                _ => Source::Unset,
            },
        })
    }

    /// Whether `/metrics` answers without a token: the server's own rule
    /// (`read_metrics_token`). A value of only spaces is a token there. A named
    /// `_FILE` gives a token or refuses the start with its own finding.
    pub fn metrics_open(&self) -> bool {
        let set =
            |name: &str, unset: fn(&str) -> bool| self.env.raw(name).is_some_and(|v| !unset(v));
        !set("CASHPILOT_METRICS_TOKEN", str::is_empty)
            && !set("CASHPILOT_METRICS_TOKEN_FILE", |path| {
                path.trim().is_empty()
            })
    }

    /// `_FILE` > environment > `<data>/.secret_key` > generate (app/auth.py).
    pub fn session_key(&mut self, data_dir: &Path) -> Resolved {
        let key = schema::key("CASHPILOT_SECRET_KEY");
        if let Some(resolved) = self.direct(key) {
            let placeholder = resolved
                .secret
                .as_ref()
                .is_some_and(|s| PLACEHOLDERS.contains(&s.expose()));
            if !placeholder {
                return resolved;
            }
            self.warn(
                key.name,
                crate::shown!(
                    "{} is a known placeholder and is ignored; remove it or set a random value",
                    key.name
                ),
            );
        }
        let stored = data_dir.join(".secret_key");
        if let Ok(text) = read_key_file(&stored) {
            let text = text.trim();
            if !text.is_empty() && !PLACEHOLDERS.contains(&text) {
                return Resolved {
                    secret: Some(Secret(text.to_owned())),
                    source: Source::Stored(stored),
                };
            }
        }
        Resolved {
            secret: None,
            source: Source::Generated(stored),
        }
    }

    /// `_FILE` > environment > `<fleet>/.fleet_key` > generate (app/fleet_key.py).
    /// A worker never generates the shared key. A worker that enrols with a
    /// token and has no key set uses no shared key at all (app/worker_api.py).
    pub fn fleet_key(&mut self, fleet_dir: &Path, generate: bool, enrolling: bool) -> Resolved {
        let key = schema::key("CASHPILOT_API_KEY");
        let stored = fleet_dir.join(".fleet_key");
        let direct = self.direct(key);
        // Token enrolment never touches the stored file (app/worker_api.py:110),
        // with or without a key set.
        if enrolling {
            return direct.unwrap_or_else(Resolved::unset);
        }
        let read = read_key_file(&stored);
        let file = read
            .as_ref()
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty());
        if let Some(resolved) = direct {
            if let (Some(secret), Some(file)) = (&resolved.secret, &file)
                && secret.expose() != file
            {
                self.warn(
                    key.name,
                    crate::shown!(
                        "{} differs from the key stored in {}; the variable wins",
                        key.name,
                        shown_path(&stored)
                    ),
                );
            }
            return resolved;
        }
        // The start creates the file but never replaces one, so an empty file means no key.
        if read.is_ok() && file.is_none() {
            self.warn(
                key.name,
                crate::shown!(
                    "{}: {} exists but is empty, so there is no shared fleet key and no new server can join; delete the empty file or set {}, then restart",
                    key.name,
                    shown_path(&stored),
                    key.name
                ),
            );
        }
        // 3.x logged an unreadable key file and carried on (app/fleet_key.py).
        if let Err(why) = read
            && !why.missing()
        {
            self.warn(
                key.name,
                crate::shown!(
                    "{}: {} cannot be read ({}); a replacement key would reject every enrolled worker, so fix the file's permissions or set {}",
                    key.name,
                    shown_path(&stored),
                    why,
                    key.name
                ),
            );
        }
        match file {
            Some(text) => Resolved {
                secret: Some(Secret(text)),
                source: Source::Stored(stored),
            },
            None if generate => Resolved {
                secret: None,
                source: Source::Generated(stored),
            },
            None => Resolved::unset(),
        }
    }

    /// `_FILE` > `<data>/.fernet_key` > environment > generate (app/database.py).
    /// The stored key wins over the variable, with a warning, as in 3.x.
    pub fn encryption_key(&mut self, data_dir: &Path) -> Resolved {
        const NAME: &str = "CASHPILOT_ENCRYPTION_KEY";
        const FILE: &str = "CASHPILOT_ENCRYPTION_KEY_FILE";
        let env_value = self
            .env
            .raw(NAME)
            .map(str::trim)
            .filter(|raw| !raw.is_empty())
            .map(str::to_owned);
        // Bytes that are not UTF-8 are no Fernet key; 3.x failed to encode
        // them and treated the variable as invalid, as here.
        let env_utf8 = self.env.utf8(NAME);
        let env_valid = env_value
            .as_deref()
            .map(|value| env_utf8 && fernet_key(value));
        let external = self
            .env
            .raw(FILE)
            .map(str::trim)
            .filter(|raw| !raw.is_empty());
        if external.is_some() && !self.env.utf8(FILE) {
            self.refuse(FILE, "a UTF-8 path".into(), None);
            return Resolved::unset();
        }
        if let Some(path) = external {
            let path = PathBuf::from(path);
            let shown = Some(shown_path(&path));
            return match read_key_file(&path) {
                Err(error) => {
                    self.refuse(FILE, crate::shown!("a readable file ({})", error), shown);
                    Resolved::unset()
                }
                Ok(text) if !fernet_key(text.trim()) => {
                    self.refuse(FILE, "a file that holds only a Fernet key".into(), shown);
                    Resolved::unset()
                }
                Ok(text) => {
                    if env_value.as_deref().is_some_and(|env| env != text.trim()) {
                        self.warn(
                            NAME,
                            crate::shown!(
                                "{} differs from the key in {}; the file wins",
                                NAME,
                                FILE
                            ),
                        );
                    }
                    Resolved {
                        secret: Some(Secret(text.trim().to_owned())),
                        source: Source::File(path),
                    }
                }
            };
        }
        let stored = data_dir.join(".fernet_key");
        match read_key_file(&stored) {
            Ok(text) if !text.trim().is_empty() => {
                let text = text.trim();
                if !fernet_key(text) {
                    self.refuse(
                        NAME,
                        crate::shown!("a valid Fernet key in {}", shown_path(&stored)),
                        None,
                    );
                    return Resolved::unset();
                }
                if env_valid == Some(false) {
                    let what = if env_utf8 {
                        "a valid Fernet key"
                    } else {
                        "UTF-8 text"
                    };
                    self.warn(
                        NAME,
                        crate::shown!(
                            "{} is not {} and is ignored; the key stored in {} wins",
                            NAME,
                            what,
                            shown_path(&stored)
                        ),
                    );
                } else if env_value.as_deref().is_some_and(|env| env != text) {
                    self.warn(
                        NAME,
                        crate::shown!(
                            "{} differs from the key stored in {}; the stored key wins, because a different key cannot read the stored credentials",
                            NAME,
                            shown_path(&stored)
                        ),
                    );
                }
                return Resolved {
                    secret: Some(Secret(text.to_owned())),
                    source: Source::Stored(stored),
                };
            }
            Err(error) if stored.exists() => {
                self.refuse(
                    NAME,
                    crate::shown!("a readable {} ({})", shown_path(&stored), error),
                    None,
                );
                return Resolved::unset();
            }
            _ => {}
        }
        match (env_value, env_valid) {
            (Some(value), Some(true)) => Resolved {
                secret: Some(Secret(value)),
                source: Source::Environment,
            },
            (Some(_), _) if !env_utf8 => {
                self.refuse(NAME, "UTF-8 text".into(), None);
                Resolved::unset()
            }
            (Some(_), _) => {
                self.refuse(NAME, "a urlsafe-base64 32-byte Fernet key".into(), None);
                Resolved::unset()
            }
            (None, _) => Resolved {
                secret: None,
                source: Source::Generated(stored),
            },
        }
    }
}

/// Decode a Fernet key or token using a strict subset of Python 3.15
/// `cryptography.fernet` / `base64.urlsafe_b64decode`: strips ASCII whitespace (excluding VT
/// `\x0b`), maps standard Base64 `+`/`/` to `-`/`_`, trims missing or extra trailing `=` padding,
/// and allows non-zero trailing pad bits. Unlike Python's lenient decoder, interior vertical tabs
/// (`\x0b`) and other stray non-alphabet characters are rejected rather than silently discarded;
/// hand-edited 3.x key files containing such bytes must have those stray characters removed.
pub fn decode_fernet_base64(raw: &str) -> Option<Vec<u8>> {
    use base64::alphabet;
    use base64::engine::DecodePaddingMode;
    use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};

    const DECODER: GeneralPurpose = GeneralPurpose::new(
        &alphabet::URL_SAFE,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );

    let normalized: String = raw
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            other => other,
        })
        .collect();
    let trimmed = normalized.trim_end_matches('=');
    if trimmed.is_empty() || trimmed.contains('=') {
        return None;
    }
    DECODER.decode(trimmed.as_bytes()).ok()
}

/// A Fernet key: 32 bytes in urlsafe or standard base64, using the strict subset in
/// [`decode_fernet_base64`] (rejects interior vertical tabs `\x0b` and other non-alphabet bytes).
pub fn fernet_key(raw: &str) -> bool {
    decode_fernet_base64(raw).is_some_and(|bytes| bytes.len() == 32)
}

/// The largest key or secret file read. Real ones hold a few hundred bytes.
pub const KEY_FILE_LIMIT: u64 = 64 * 1024;

/// Why a key or secret file could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileError {
    Io(std::io::ErrorKind),
    /// A pipe, a device, a folder or a socket.
    NotRegular,
    TooLarge,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::grammar::SafeText::write(self, f)
    }
}

impl std::error::Error for FileError {}

impl FileError {
    fn missing(self) -> bool {
        self == Self::Io(std::io::ErrorKind::NotFound)
    }
}

impl crate::grammar::sealed::Sealed for FileError {}

impl crate::grammar::SafeText for FileError {
    fn write(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(kind) => std::fmt::Display::fmt(kind, f),
            Self::NotRegular => f.write_str("not a regular file"),
            Self::TooLarge => f.write_str("larger than 64 KiB"),
        }
    }
}

/// The one way this crate reads a key or secret file, a `<NAME>_FILE` or a
/// stored key. Nothing here can block: a pipe opens without waiting for a
/// writer, and only a regular file is read, at most [`KEY_FILE_LIMIT`]
/// bytes of it. A symlink is followed, as for a mounted secret.
pub fn read_key_file(path: &Path) -> Result<String, FileError> {
    use std::io::Read as _;
    let io = |error: std::io::Error| FileError::Io(error.kind());
    // Refuse a pipe or a device before any open where the platform has no
    // open that cannot block; on Unix the open below cannot block either way.
    if !fs::metadata(path).map_err(io)?.is_file() {
        return Err(FileError::NotRegular);
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(io)?;
    // The path may have changed since the check: decide on the open handle.
    let meta = file.metadata().map_err(io)?;
    if !meta.is_file() {
        return Err(FileError::NotRegular);
    }
    if meta.len() > KEY_FILE_LIMIT {
        return Err(FileError::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take(KEY_FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > KEY_FILE_LIMIT {
        return Err(FileError::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| FileError::Io(std::io::ErrorKind::InvalidData))
}

/// Read a small regular non-symlink file (at most `limit` bytes) without ever blocking on a
/// FIFO or following a symlink. Opens with `O_NONBLOCK | O_NOFOLLOW` on Unix and re-checks
/// `is_file()` on the open handle so a FIFO or symlink swapped in after `symlink_metadata`
/// cannot block or redirect the read.
pub fn read_regular_file_bounded(path: &Path, limit: u64) -> Result<String, FileError> {
    use std::io::Read as _;
    let io = |error: std::io::Error| FileError::Io(error.kind());
    let lmeta = fs::symlink_metadata(path).map_err(io)?;
    if lmeta.file_type().is_symlink() || !lmeta.is_file() {
        return Err(FileError::NotRegular);
    }
    if lmeta.len() > limit {
        return Err(FileError::TooLarge);
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path).map_err(io)?;
    let fmeta = file.metadata().map_err(io)?;
    if !fmeta.is_file() {
        return Err(FileError::NotRegular);
    }
    if fmeta.len() > limit {
        return Err(FileError::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > limit {
        return Err(FileError::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| FileError::Io(std::io::ErrorKind::InvalidData))
}

#[cfg(test)]
mod tests {
    use super::{FileError, KEY_FILE_LIMIT, read_key_file};
    use std::path::PathBuf;

    // Conditions only: a message here would print a read value.
    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("cp-keyfile")
            .join(std::process::id().to_string())
            .join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_a_regular_file_up_to_the_limit() {
        let dir = dir("regular");
        let small = dir.join("small");
        std::fs::write(&small, " key\n").unwrap();
        assert!(read_key_file(&small).as_deref() == Ok(" key\n"));
        let big = dir.join("big");
        std::fs::write(&big, vec![b'a'; KEY_FILE_LIMIT as usize + 1]).unwrap();
        assert!(read_key_file(&big) == Err(FileError::TooLarge));
        let none = read_key_file(&dir.join("none"));
        assert!(none == Err(FileError::Io(std::io::ErrorKind::NotFound)));
        assert!(read_key_file(&dir) == Err(FileError::NotRegular));
        std::fs::remove_dir_all(&dir).ok();
    }

    // A pipe with no writer and an endless device are refused, not read,
    // both directly and through a symlink (mounted secrets are symlinks).
    #[cfg(unix)]
    #[test]
    fn refuses_a_pipe_and_a_device_without_blocking() {
        use std::path::Path;

        let dir = dir("pipe");
        let fifo = dir.join("fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        let fifo_link = dir.join("fifo-link");
        std::os::unix::fs::symlink(&fifo, &fifo_link).unwrap();
        let zero_link = dir.join("zero-link");
        std::os::unix::fs::symlink(Path::new("/dev/zero"), &zero_link).unwrap();
        assert!(read_key_file(&fifo) == Err(FileError::NotRegular));
        assert!(read_key_file(&fifo_link) == Err(FileError::NotRegular));
        assert!(read_key_file(Path::new("/dev/zero")) == Err(FileError::NotRegular));
        assert!(read_key_file(&zero_link) == Err(FileError::NotRegular));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_empty_fleet_key_file_warns() {
        use crate::{check, env::Env};

        let dir = dir("empty-fleet-key");
        let (data, fleet) = (dir.join("data"), dir.join("fleet"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&fleet).unwrap();
        let (data, fleet_dir) = (data.to_str().unwrap(), fleet.to_str().unwrap());
        let warned = |more: &[(&str, &str)]| {
            let mut pairs = vec![
                ("CASHPILOT_DATA_DIR", data),
                ("CASHPILOT_FLEET_DIR", fleet_dir),
            ];
            pairs.extend_from_slice(more);
            let env = Env::from_pairs(pairs);
            [check::server(&env).0, check::worker(&env, "n").0].map(|report| {
                report.findings.iter().any(|f| {
                    f.message.contains(".fleet_key exists but is empty")
                        && f.message
                            .contains("delete the empty file or set CASHPILOT_API_KEY")
                })
            })
        };
        assert_eq!(
            warned(&[]),
            [false, false],
            "the start makes a missing file"
        );
        for empty in ["", " \n"] {
            std::fs::write(fleet.join(".fleet_key"), empty).unwrap();
            assert_eq!(warned(&[]), [true, true], "{empty:?}");
            let set = [("CASHPILOT_API_KEY", "fixture-fleet")];
            assert_eq!(warned(&set), [false, false], "the variable is the key");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_interior_vertical_tab_and_non_alphabet_bytes() {
        use base64::Engine as _;
        use base64::engine::general_purpose::URL_SAFE;

        let raw_bytes: Vec<u8> = (0u8..32u8).collect();
        let valid = URL_SAFE.encode(raw_bytes);
        assert!(super::fernet_key(&valid));
        assert!(super::decode_fernet_base64(&valid).is_some());

        let mut with_vt = valid.clone();
        with_vt.insert(12, '\x0b');
        assert!(super::decode_fernet_base64(&with_vt).is_none());
        assert!(!super::fernet_key(&with_vt));

        let mut with_bang = valid.clone();
        with_bang.insert(12, '!');
        assert!(super::decode_fernet_base64(&with_bang).is_none());
        assert!(!super::fernet_key(&with_bang));
    }

    #[cfg(unix)]
    #[test]
    fn r9b_read_regular_file_bounded_rejects_fifo_and_symlink() {
        let dir = dir("bounded");
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();

        let regular = dir.join("policy");
        std::fs::write(&regular, "external-file\n").unwrap();
        assert!(super::read_regular_file_bounded(&regular, 64) == Ok("external-file\n".to_owned()));
        assert!(super::read_regular_file_bounded(&regular, 4) == Err(FileError::TooLarge));

        let link = dir.join("policy-link");
        std::os::unix::fs::symlink(&regular, &link).unwrap();
        assert!(super::read_regular_file_bounded(&link, 64) == Err(FileError::NotRegular));

        let fifo = dir.join("policy-fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        assert!(super::read_regular_file_bounded(&fifo, 64) == Err(FileError::NotRegular));
        std::fs::remove_dir_all(&dir).ok();
    }
}
