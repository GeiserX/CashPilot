//! Is the extension there, and is somebody signed in? Read from a browser's profile, without
//! Chrome's remote control.
//!
//! The worker takes a few files out of the container as Docker archives and passes them here.
//! They stay in memory: nothing is written to a disk. Every byte comes from a browser that
//! visits strange pages, so a file that does not add up gives "unknown" and never a crash.
//!
//! Only the one key a [`SignIn`] names is looked at. Its value never leaves this crate: the
//! answer holds the state and the expiry date.
#![forbid(unsafe_code)]

mod leveldb;
mod tar;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use cashpilot_desktop_instances::{AuthState, ExtensionId, ExtensionState, Provider};
use serde_json::Value;

/// The largest archive that is read. The worker stops its download there too.
pub const MAX_ARCHIVE: usize = 32 << 20;
/// Parsed JSON takes many times its size, and both are small in a real browser.
const MAX_PREFERENCES: usize = 4 << 20;
const MAX_VALUE: usize = 1 << 20;
/// 9999-12-31. A later date is no date.
const LAST_DATE: i64 = 253_402_300_799;
pub const PREFERENCES: &str = "/data/profile/Default/Preferences";

/// Where the extension keeps its sign-in, in `chrome.storage.local`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignIn {
    pub key: String,
    /// The field that holds the token, when the key holds an object.
    pub field: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// The catalog service.
    pub slug: String,
    pub extension_id: ExtensionId,
    pub provider: Provider,
    /// `None` when nobody has found out where it is: the answer is then always unknown.
    pub sign_in: Option<SignIn>,
}

impl Rule {
    /// The rule of a catalog entry, or `None` when it has no usable `browser_extension` block.
    ///
    /// A limit holds unless the entry leaves it out or says `false`, so a typing error can only
    /// make it stricter.
    pub fn from_service(service: &Value) -> Option<Self> {
        let block = service.get("browser_extension")?;
        let text = |value: &Value| value.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let limit = |name: &str| !matches!(block.get(name), None | Some(Value::Bool(false)));
        let sign_in = &block["sign_in"];
        let mut provider = Provider {
            name: text(&service["name"]).unwrap_or_default(),
            terms: serde_json::from_value(block["terms"].clone()).ok(),
            one_per_household: limit("one_per_household"),
            home_connection_only: limit("home_connection_only"),
        };
        // Said in the field as well, for whoever reads only that.
        provider.one_per_household = provider.limited_to_one();
        Some(Self {
            slug: text(service.get("slug")?)?,
            extension_id: ExtensionId::new(block.get("chrome_id")?.as_str()?).ok()?,
            provider,
            sign_in: text(&sign_in["key"]).map(|key| SignIn {
                key,
                field: text(&sign_in["field"]),
            }),
        })
    }

    /// The state before the first probe, or of a browser that does not run.
    pub fn unprobed(&self) -> ExtensionState {
        ExtensionState::unknown(
            self.slug.clone(),
            self.extension_id.clone(),
            self.provider.clone(),
        )
    }

    /// The folder to take out of the container besides [`PREFERENCES`].
    pub fn store_path(&self) -> String {
        format!(
            "/data/profile/Default/Local Extension Settings/{}",
            self.extension_id
        )
    }
}

/// What `GET /containers/{id}/archive?path=` gave.
#[derive(Clone, Copy)]
pub enum Archive<'a> {
    Tar(&'a [u8]),
    /// Docker said there is no such file (404).
    Missing,
    /// Anything else: an error, or more than [`MAX_ARCHIVE`] bytes.
    Unreadable,
}

/// Reads the state of one extension. `now` is in Unix seconds.
///
/// This works on the processor for a moment, so a server calls it outside its async threads and
/// with a time limit. Running out of time is [`Rule::unprobed`].
pub fn probe(
    rule: &Rule,
    preferences: Archive<'_>,
    store: Archive<'_>,
    now: i64,
) -> ExtensionState {
    let mut state = rule.unprobed();
    state.checked_at = Some(now);

    match installed(rule, preferences) {
        Some(Some(found)) => {
            state.installed = Some(true);
            state.version = found.version;
            // It earns nothing now, and an old token must not say otherwise.
            if !found.enabled {
                return state;
            }
        }
        // Without the extension nobody earns with it, whatever its old files say.
        Some(None) => {
            state.installed = Some(false);
            return state;
        }
        None => return state,
    }
    if let Some(sign_in) = &rule.sign_in {
        (state.auth, state.expires_at) = signed_in(sign_in, &rule.extension_id, store, now);
    }
    state
}

struct Installed {
    version: Option<String>,
    enabled: bool,
}

/// `None`: cannot tell. `Some(None)`: not installed.
fn installed(rule: &Rule, preferences: Archive<'_>) -> Option<Option<Installed>> {
    let archive = match preferences {
        Archive::Tar(archive) if archive.len() <= MAX_ARCHIVE => archive,
        // A profile that Chrome has not used yet.
        Archive::Missing => return Some(None),
        _ => return None,
    };
    let files = tar::files(archive, "")?;
    let [("Preferences", json)] = files[..] else {
        return None;
    };
    if json.len() > MAX_PREFERENCES {
        return None;
    }
    let json: Value = serde_json::from_slice(json).ok()?;
    // Each step may be absent, and must be an object when it is there. An extension that was
    // removed can leave an entry without its folder.
    let mut at = &json;
    for step in ["extensions", "settings", rule.extension_id.as_str(), "path"] {
        match at.as_object()?.get(step) {
            Some(next) if step != "path" => at = next,
            Some(_) => break,
            None => return Some(None),
        }
    }
    let path = at["path"].as_str().filter(|path| !path.is_empty())?;
    // Older versions write `state`, newer ones the reasons, as a number or as a list.
    let enabled = matches!(at.get("state").map(Value::as_i64), None | Some(Some(1)))
        && match at.get("disable_reasons") {
            None => true,
            Some(Value::Array(reasons)) => reasons.is_empty(),
            Some(reasons) => reasons.as_i64() == Some(0),
        };
    // "<id>/<version>_0"
    let version = path
        .rsplit('/')
        .next()
        .and_then(|folder| folder.split('_').next())
        .filter(|v| {
            !v.is_empty() && v.len() <= 32 && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        })
        .map(str::to_owned);
    Some(Some(Installed { version, enabled }))
}

fn signed_in(
    sign_in: &SignIn,
    id: &ExtensionId,
    store: Archive<'_>,
    now: i64,
) -> (AuthState, Option<i64>) {
    let unknown = (AuthState::Unknown, None);
    let archive = match store {
        Archive::Tar(archive) if archive.len() <= MAX_ARCHIVE => archive,
        // Also when the extension has stored nothing: it may keep its sign-in elsewhere by now.
        _ => return unknown,
    };
    let Some(files) = tar::files(archive, &format!("{id}/")) else {
        return unknown;
    };
    let value = match leveldb::newest(&files, sign_in.key.as_bytes()) {
        // A key that is not there says nothing: the extension may use another name by now.
        None | Some(None) => return unknown,
        Some(Some(value)) if value.len() > MAX_VALUE => return unknown,
        Some(Some(value)) => value,
    };
    // Chrome stores the value as JSON.
    let Ok(mut value) = serde_json::from_slice::<Value>(&value) else {
        return unknown;
    };
    if let Some(field) = &sign_in.field {
        value = match value {
            Value::Object(mut object) => match object.remove(field) {
                Some(value) => value,
                None => return unknown,
            },
            Value::Null => Value::Null,
            _ => return unknown,
        };
    }
    let token = match value {
        // Some extensions turn it into JSON themselves first.
        Value::String(text) => serde_json::from_str::<String>(&text).unwrap_or(text),
        Value::Null => return (AuthState::LoggedOut, None),
        _ => return unknown,
    };
    if token.is_empty() {
        return (AuthState::LoggedOut, None);
    }
    match expiry(&token) {
        Some(at) if at <= now => (AuthState::Expired, Some(at)),
        Some(at) => (AuthState::LoggedIn, Some(at)),
        // Something is there, and it does not say until when it works.
        None => unknown,
    }
}

/// The `exp` of a JWT. The signature is not checked, so this only says what the token claims.
fn expiry(token: &str) -> Option<i64> {
    let mut parts = token.split('.');
    let (header, claims, signature) = (parts.next()?, parts.next()?, parts.next()?);
    if header.is_empty() || signature.is_empty() || parts.next().is_some() {
        return None;
    }
    let claims = URL_SAFE_NO_PAD.decode(claims.trim_end_matches('=')).ok()?;
    let claims: Value = serde_json::from_slice(&claims).ok()?;
    let at = claims.get("exp")?;
    let at = at.as_i64().or_else(|| at.as_f64().map(|at| at as i64))?;
    (0..=LAST_DATE).contains(&at).then_some(at)
}
