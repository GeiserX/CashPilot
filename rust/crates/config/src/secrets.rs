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

/// A secret value. It never prints itself.
#[derive(Clone, Eq, PartialEq)]
pub struct Secret(String);

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<hidden>)")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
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
            return match fs::read_to_string(&path) {
                Err(error) => {
                    self.refuse(
                        &file_name,
                        crate::shown!("a readable file ({})", error.kind()),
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
        if let Ok(text) = fs::read_to_string(&stored) {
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
        // Token enrolment never touches the stored file (app/worker_api.py:110).
        if direct.is_none() && enrolling {
            return Resolved::unset();
        }
        let read = fs::read_to_string(&stored);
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
        // 3.x logged an unreadable key file and carried on (app/fleet_key.py).
        if let Err(error) = &read
            && error.kind() != std::io::ErrorKind::NotFound
        {
            self.warn(
                key.name,
                crate::shown!(
                    "{}: {} cannot be read ({}); a replacement key would reject every enrolled worker, so fix the file's permissions or set {}",
                    key.name,
                    shown_path(&stored),
                    error.kind(),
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
            return match fs::read_to_string(&path) {
                Err(error) => {
                    self.refuse(
                        FILE,
                        crate::shown!("a readable file ({})", error.kind()),
                        shown,
                    );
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
        match fs::read_to_string(&stored) {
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
                    crate::shown!("a readable {} ({})", shown_path(&stored), error.kind()),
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

/// A Fernet key: 32 bytes in urlsafe base64.
pub fn fernet_key(raw: &str) -> bool {
    base64::engine::general_purpose::URL_SAFE
        .decode(raw.trim())
        .is_ok_and(|bytes| bytes.len() == 32)
}
