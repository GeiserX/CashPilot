//! Port of Go `session_consent_binding.go` (S26 AcceptSessionRisk, S27
//! RevokeSessionRisk): the per-app record that the user accepted the risk
//! disclosure of a manual-only provider's desktop app, kept in config.json under
//! `sessionConsent` (Go config.go:148, 252-256).

use cashpilot_desktop_app::ERR_STILL_STARTING;
use cashpilot_desktop_native::i18n::ts;
use cashpilot_desktop_runtime::config::{DesktopConfig, update_config};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Go session_consent_binding.go:22.
pub const MAX_CONSENT_VERSION: usize = 64;
const CONFIG_KEY: &str = "sessionConsent";

/// Go `config.SessionConsent`: `acceptedAt` is a `time.Time`, written RFC 3339.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionConsent {
    #[serde(rename = "textVersion")]
    pub text_version: String,
    #[serde(rename = "acceptedAt")]
    pub accepted_at: String,
}

pub type Consents = BTreeMap<String, SessionConsent>;

/// The catalog fields the gate reads.
#[derive(Debug, Clone, Default)]
pub struct ConsentService {
    pub name: String,
    pub manual_only: bool,
    pub category: String,
    pub collector_type: String,
    pub platforms: Vec<String>,
}

/// Go `a.cfg.Update`: one read-modify-write of the config.
pub trait ConfigStore: Send + Sync {
    fn update(&self, change: &mut dyn FnMut(&mut DesktopConfig)) -> Result<(), String>;
}

/// How long an update waits for another writer (Go `lockConfig`, config.go:496-502).
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// config.json in the app folder. The window and the helper each have their own, so
/// the lock file is held from the read to the write.
pub struct FileConfig {
    pub app_dir: PathBuf,
}

impl FileConfig {
    pub fn new(app_dir: PathBuf) -> Self {
        Self { app_dir }
    }
}

impl ConfigStore for FileConfig {
    fn update(&self, change: &mut dyn FnMut(&mut DesktopConfig)) -> Result<(), String> {
        update_config(&self.app_dir, &lock_config, |cfg, _| {
            change(cfg);
            true
        })?
        .map(|_| ())
        .ok_or_else(|| "could not lock the config file".to_owned())
    }
}

/// Takes the config lock, or gives up after [`LOCK_WAIT`].
fn lock_config(file: &std::fs::File) -> Result<bool, String> {
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(true),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() >= deadline => {
                return Ok(false);
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(format!("failed to lock config.json.lock: {e}"));
            }
        }
    }
}

/// The consents config.json holds now.
pub fn consents_of(cfg: &DesktopConfig) -> Consents {
    cfg.extra
        .get(CONFIG_KEY)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

/// Go `offComputer` (session_consent_binding.go:100-110): an empty list fails closed.
pub fn off_computer(platforms: &[String]) -> bool {
    !platforms.is_empty()
        && platforms.iter().all(|p| {
            matches!(
                p.trim().to_lowercase().as_str(),
                "android" | "ios" | "hardware"
            )
        })
}

/// Go `checkConsentVersion` (session_consent_binding.go:112-124). Go's `len` counts
/// bytes; `unicode.IsControl` is the Cc category.
pub fn check_consent_version(version: &str) -> Result<(), String> {
    if version.trim().is_empty() {
        return Err("the disclosure version is missing".into());
    }
    if version.len() > MAX_CONSENT_VERSION {
        return Err(format!(
            "the disclosure version is longer than {MAX_CONSENT_VERSION} characters"
        ));
    }
    if version.chars().any(char::is_control) {
        return Err("the disclosure version holds a control character".into());
    }
    Ok(())
}

/// Go `AcceptSessionRisk` (session_consent_binding.go:28-48). `ready` is Go's
/// `a.cfg != nil && a.catalog != nil`; `lookup` is `a.catalog.Get`; `now_secs` the
/// Unix time, truncated to the second as Go stores it.
pub fn accept_session_risk(
    ready: bool,
    cfg: &dyn ConfigStore,
    lookup: impl Fn(&str) -> Option<ConsentService>,
    slug: &str,
    text_version: &str,
    now_secs: i64,
) -> Result<Consents, String> {
    if !ready {
        return Err(ERR_STILL_STARTING.into());
    }
    let svc = lookup(slug).ok_or_else(|| ts("go.app.unknownService", &[("slug", slug)]))?;
    if !svc.manual_only {
        return Err(ts("go.app.consent.container", &[("name", &svc.name)]));
    }
    if svc.category == "mining" && svc.collector_type == "manual" {
        return Err(ts("go.app.consent.mining", &[("name", &svc.name)]));
    }
    if off_computer(&svc.platforms) {
        return Err(ts("go.app.consent.offComputer", &[("name", &svc.name)]));
    }
    check_consent_version(text_version)?;
    let entry = SessionConsent {
        text_version: text_version.to_owned(),
        accepted_at: cashpilot_desktop_native::native::rfc3339_utc(now_secs),
    };
    update_session_consent(cfg, |c| {
        c.insert(slug.to_owned(), entry.clone());
    })
}

/// Go `RevokeSessionRisk` (session_consent_binding.go:53-58): any slug, and a
/// consent that does not exist is no error.
pub fn revoke_session_risk(
    ready: bool,
    cfg: &dyn ConfigStore,
    slug: &str,
) -> Result<Consents, String> {
    if !ready {
        return Err(ERR_STILL_STARTING.into());
    }
    update_session_consent(cfg, |c| {
        c.remove(slug);
    })
}

/// Go `updateSessionConsent` (session_consent_binding.go:63-89): an empty map is
/// stored as nothing (`omitempty`).
fn update_session_consent(
    cfg: &dyn ConfigStore,
    mut change: impl FnMut(&mut Consents),
) -> Result<Consents, String> {
    let mut next = Consents::new();
    cfg.update(&mut |c: &mut DesktopConfig| {
        next = consents_of(c);
        change(&mut next);
        if next.is_empty() {
            c.extra.remove(CONFIG_KEY);
        } else {
            c.extra.insert(
                CONFIG_KEY.into(),
                serde_json::to_value(&next).unwrap_or_default(),
            );
        }
    })?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(slug: &str) -> Option<ConsentService> {
        let s = |name: &str| ConsentService {
            name: name.into(),
            manual_only: true,
            ..Default::default()
        };
        match slug {
            "grass" => Some(s("Grass")),
            "honeygain" => Some(ConsentService {
                manual_only: false,
                ..s("Honeygain")
            }),
            "rig" => Some(ConsentService {
                category: "mining".into(),
                collector_type: "manual".into(),
                ..s("Rig")
            }),
            "phone" => Some(ConsentService {
                platforms: vec!["Android".into(), " ios ".into()],
                ..s("Phone")
            }),
            _ => None,
        }
    }

    #[test]
    fn the_gates_and_their_go_texts() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = FileConfig::new(dir.path().to_path_buf());
        let accept =
            |slug: &str, v: &str| accept_session_risk(true, &cfg, catalog, slug, v, 1_766_188_800);
        assert_eq!(
            accept_session_risk(false, &cfg, catalog, "grass", "v1", 0).unwrap_err(),
            "app is still starting"
        );
        assert_eq!(accept("nope", "v1").unwrap_err(), "unknown service: nope");
        assert_eq!(
            accept("honeygain", "v1").unwrap_err(),
            "Honeygain runs in a container that CashPilot Club manages, so it has no desktop app to accept"
        );
        assert_eq!(
            accept("rig", "v1").unwrap_err(),
            "This disclosure applies to bandwidth sharing. Rig is a mining service."
        );
        assert_eq!(
            accept("phone", "v1").unwrap_err(),
            "Phone runs only on a phone or its own hardware, so it has no desktop app to accept"
        );
        assert_eq!(
            accept("grass", "  ").unwrap_err(),
            "the disclosure version is missing"
        );
        assert_eq!(
            accept("grass", &"x".repeat(65)).unwrap_err(),
            "the disclosure version is longer than 64 characters"
        );
        assert_eq!(
            accept("grass", "v\u{7}").unwrap_err(),
            "the disclosure version holds a control character"
        );
        assert!(!off_computer(&[]), "an empty list fails closed");
        assert!(
            !dir.path().join("config.json").exists(),
            "no refused call writes the config"
        );
    }

    // The window and the helper each hold a FileConfig over one config.json: a change
    // saved while another is being made must survive it.
    #[test]
    fn two_writers_of_one_config_keep_both_changes() {
        let dir = tempfile::tempdir().unwrap();
        let first = FileConfig::new(dir.path().to_path_buf());
        let second = FileConfig::new(dir.path().to_path_buf());
        std::thread::scope(|scope| {
            let mut second = Some(move || {
                accept_session_risk(true, &second, catalog, "grass", "v2", 0).unwrap();
            });
            first
                .update(&mut |cfg| {
                    let second = second.take().unwrap();
                    let lock = std::fs::File::options()
                        .create(true)
                        .truncate(false)
                        .write(true)
                        .open(dir.path().join("config.json.lock"))
                        .unwrap();
                    let free = lock.try_lock().is_ok();
                    drop(lock);
                    if free {
                        // Nothing holds the other writer back: it lands right here.
                        second();
                    } else {
                        // It waits its turn, however slow this computer is.
                        scope.spawn(second);
                    }
                    cfg.extra.insert("other".into(), true.into());
                })
                .unwrap();
        });
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("config.json")).unwrap())
                .unwrap();
        assert_eq!(raw["other"], true);
        assert_eq!(raw["sessionConsent"]["grass"]["textVersion"], "v2");
    }

    #[test]
    fn accept_and_revoke_write_gos_config_shape() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = FileConfig::new(dir.path().to_path_buf());
        let got =
            accept_session_risk(true, &cfg, catalog, "grass", "2026-11-24", 1_766_188_800).unwrap();
        assert_eq!(
            serde_json::to_value(&got).unwrap(),
            serde_json::json!({"grass": {"textVersion": "2026-11-24", "acceptedAt": "2025-12-20T00:00:00Z"}})
        );
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("config.json")).unwrap())
                .unwrap();
        assert_eq!(
            raw["sessionConsent"],
            serde_json::json!({"grass": {"textVersion": "2026-11-24", "acceptedAt": "2025-12-20T00:00:00Z"}})
        );
        // Revoke works for a slug the catalog no longer lists, and twice.
        assert!(
            revoke_session_risk(true, &cfg, "gone")
                .unwrap()
                .contains_key("grass")
        );
        assert!(revoke_session_risk(true, &cfg, "grass").unwrap().is_empty());
        assert!(revoke_session_risk(true, &cfg, "grass").unwrap().is_empty());
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("config.json")).unwrap())
                .unwrap();
        assert!(
            raw.get("sessionConsent").is_none(),
            "an empty map is omitted, as Go's omitempty does"
        );
    }
}
