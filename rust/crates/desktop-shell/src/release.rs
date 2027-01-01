//! L24 and L25: the release check and `DismissReleaseNotice`.
//!
//! Ported from CashPilot-Desktop `internal/releasecheck/releasecheck.go` and
//! `app_release_check.go` at `9aeb83bc`. Once a day the window asks GitHub for the
//! newest release and, when it is newer than this build, shows a note the user can
//! close. It never downloads or installs anything, and the request names nothing
//! about the user: one unauthenticated GET with a fixed User-Agent and the Accept
//! header, no version, no ID and no cookie. The query is the same for everybody.
//!
//! One change from Go, from the lockstep 4.0 release (ledger L24): Desktop ships in
//! CashPilot's own release, and some releases are for the server only. So the check
//! reads the list of the newest releases and takes the highest version whose Desktop
//! checksum file and archive for exactly this system and processor are completely
//! uploaded. The checksum file goes up last. A system without a download asks for
//! nothing and never gets a note.
//!
//! A list that was read is the truth: when no release in it qualifies, the stored one is
//! forgotten. Any other answer changes nothing.
//!
//! The state lives in `config.json` under `updateCheck` (Go `config.UpdateCheck`),
//! next to `updateCheckOff`, and every change to it is made under `config.json.lock`,
//! so the window and any other process share the once-a-day limit.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use cashpilot_desktop_runtime::config::{DesktopConfig, load_config, update_config};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

/// The newest 30 releases of CashPilot (Go `LatestURL`, moved to the lockstep repository).
pub const RELEASES_URL: &str =
    "https://api.github.com/repositories/1191597368/releases?per_page=30";

/// The original release path remains the fallback for saved notices.
pub const RELEASES_PREFIX: &str = "https://github.com/GeiserX/CashPilot/releases/";
const CLUB_RELEASES_PREFIX: &str = "https://github.com/GeiserX/CashPilot-Club/releases/";

/// The checksums of the Desktop files. It is uploaded last: without it, a release does
/// not have all its Desktop files yet.
pub const DESKTOP_CHECKSUMS: &str = "CashPilot-Desktop-SHA256SUMS";

/// The download for a system and processor, named as in [`std::env::consts`]. `None`
/// where a release has none. Windows also has a portable program beside this setup.
pub fn archive_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("CashPilot-Desktop-darwin-arm64.zip"),
        ("macos", "x86_64") => Some("CashPilot-Desktop-darwin-amd64.zip"),
        ("linux", "aarch64") => Some("CashPilot-Desktop-linux-arm64.tar.gz"),
        ("linux", "x86_64") => Some("CashPilot-Desktop-linux-amd64.tar.gz"),
        ("windows", "aarch64") => Some("CashPilot-Desktop-windows-arm64-setup.exe"),
        ("windows", "x86_64") => Some("CashPilot-Desktop-windows-amd64-setup.exe"),
        _ => None,
    }
}

/// [`archive_for`] this build.
pub fn own_archive() -> Option<&'static str> {
    archive_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// The whole User-Agent the request sends. It carries no version (Go `UserAgent`).
pub const USER_AGENT: &str = "CashPilotClub-Desktop";

/// The least time between two requests (Go `Interval`).
pub const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// How often the window wakes to see whether a check is due (Go `releaseCheckTick`).
pub const CHECK_TICK: Duration = Duration::from_secs(60 * 60);

/// The request timeout (Go `releaseHTTP`).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The event the window gets when the newest release changed (Go `release:changed`).
pub const EVENT_RELEASE_CHANGED: &str = "release:changed";

/// An answer of this size or more counts as not readable (Go `maxBody`). The list had
/// 173,204 bytes on 2026-12-26. GitHub limits the notes of a release to 125,000
/// characters, so 30 of the longest ones fit too.
pub const MAX_BODY: usize = 8 << 20;

const STATE_KEY: &str = "updateCheck";
const OFF_KEY: &str = "updateCheckOff";

/// The newest published Desktop release: its tag, the page that says what changed, and
/// the archive that was seen complete on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub url: String,
    pub archive: String,
}

/// What the release check last saw (Go `config.UpdateCheck`, same JSON names).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheck {
    /// When the last request was made (RFC 3339), stamped before it goes out.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_check: String,
    /// The newest release tag seen (`v4.1.0`) and its release page.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub latest: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// The archive that was complete on that release. The note shows only in a build
    /// that uses this one. A state without it (an older check) shows nothing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub archive: String,
    /// The tag whose note the user closed. A newer tag shows again.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dismissed: String,
}

/// The note the window shows: the new version and its release page (Go `ReleaseNotice`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseNotice {
    pub version: String,
    pub url: String,
}

/// Read a tag the way the web app does: `vMAJOR.MINOR.PATCH`, no leading zeros, at
/// most nine digits a part, no suffix (Go `tagPattern`).
fn tag_parts(tag: &str) -> Option<[u32; 3]> {
    let rest = tag.strip_prefix('v')?;
    let mut out = [0u32; 3];
    let mut parts = rest.split('.');
    for slot in &mut out {
        let part = parts.next()?;
        let ok = !part.is_empty()
            && part.len() <= 9
            && part.bytes().all(|b| b.is_ascii_digit())
            && (part == "0" || !part.starts_with('0'));
        if !ok {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

/// `"v1.2.3"` or `"1.2.3"`; `None` for anything else (Go `version`).
fn version(s: &str) -> Option<[u32; 3]> {
    // Go strings.TrimSpace: Unicode White_Space.
    let s = s.trim();
    if s.starts_with('v') {
        tag_parts(s)
    } else {
        tag_parts(&format!("v{s}"))
    }
}

/// True only when both versions are known and `latest` is above `current`. An
/// unknown side (`""` on a development build) is never newer (Go `Newer`).
pub fn newer(latest: &str, current: &str) -> bool {
    match (version(latest), version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// True when no check is recorded, the record does not parse, the clock went back
/// past it, or a full [`INTERVAL`] has passed (Go `Due`).
pub fn due(last: &str, now: DateTime<Utc>) -> bool {
    let Ok(t) = DateTime::parse_from_rfc3339(last) else {
        return true;
    };
    let t = t.with_timezone(&Utc);
    if t > now {
        return true;
    }
    (now - t)
        .to_std()
        .map(|elapsed| elapsed >= INTERVAL)
        .unwrap_or(true)
}

/// The stamp a claim writes: Go `now.UTC().Format(time.RFC3339)`.
pub fn stamp(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn release_page(url: &str) -> bool {
    [RELEASES_PREFIX, CLUB_RELEASES_PREFIX]
        .iter()
        .any(|prefix| url.starts_with(prefix) && url.len() > prefix.len())
        && !url.contains('\'')
        && reqwest::Url::parse(url).is_ok_and(|parsed| {
            parsed.as_str() == url && parsed.query().is_none() && parsed.fragment().is_none()
        })
}

/// Saved notices may still need a fallback. Reject a bad link in a fresh response.
pub fn page_url(tag: &str, html_url: &str) -> String {
    if release_page(html_url) {
        html_url.to_owned()
    } else {
        format!("{RELEASES_PREFIX}tag/{tag}")
    }
}

#[derive(Deserialize)]
struct RawAsset {
    name: String,
    /// `uploaded` when GitHub has the whole file, `starter` before that.
    state: String,
    size: u64,
}

/// A missing URL is allowed. An explicit null is not a URL.
fn present_url<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

/// A missing required field must not look like a release without files.
#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    html_url: String,
    #[serde(default, deserialize_with = "present_url")]
    url: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<RawAsset>,
}

impl RawRelease {
    fn belongs_to_project(&self) -> bool {
        release_page(&self.html_url)
            && self.url.as_deref().is_none_or(|url| {
                let Some((repo, id)) = url
                    .strip_prefix("https://api.github.com/repos/")
                    .and_then(|path| path.split_once("/releases/"))
                else {
                    return false;
                };
                matches!(repo, "GeiserX/CashPilot" | "GeiserX/CashPilot-Club")
                    && !id.is_empty()
                    && id.bytes().all(|b| b.is_ascii_digit())
            })
    }

    /// The version, when this is a published plain `vX.Y.Z` with a complete `archive` and
    /// complete Desktop checksums.
    fn offers(&self, archive: &str) -> Option<[u32; 3]> {
        if self.draft || self.prerelease {
            return None;
        }
        let complete = |name: &str| {
            let done = |a: &RawAsset| a.name == name && a.state == "uploaded" && a.size > 0;
            self.assets.iter().any(done)
        };
        if !complete(archive) || !complete(DESKTOP_CHECKSUMS) {
            return None;
        }
        tag_parts(&self.tag_name)
    }
}

/// Read GitHub's list. The answer is the highest version that a computer with `archive`
/// can install, or `None` when no release in the list qualifies. An unexpected
/// repository invalidates the list so the previous offer survives.
pub fn parse(body: &[u8], archive: &str) -> Result<Option<Release>, String> {
    let list: Vec<RawRelease> =
        serde_json::from_slice(body).map_err(|e| format!("releasecheck: read answer: {e}"))?;
    if !list.iter().all(RawRelease::belongs_to_project) {
        return Err("releasecheck: unexpected release repository".to_owned());
    }
    let offered = list
        .iter()
        .filter_map(|raw| Some((raw.offers(archive)?, raw)));
    let highest = offered.max_by_key(|(version, _)| *version);
    Ok(highest.map(|(_, raw)| Release {
        tag: raw.tag_name.clone(),
        url: raw.html_url.clone(),
        archive: archive.to_owned(),
    }))
}

/// An HTTP client with TLS from rustls on `ring` and the platform's roots, the way
/// `desktop-fleet` builds its clients, with Go's 10 s request timeout.
pub fn http_client() -> Result<reqwest::Client, String> {
    static PROVIDER: std::sync::Once = std::sync::Once::new();
    PROVIDER.call_once(|| {
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let _ = provider.install_default();
    });
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| format!("releasecheck: {e}"))
}

/// Ask `url` for the list and [`parse`] it. Any answer other than 200 is an error, and so
/// is a list that is cut off or too long (Go `Fetch`).
pub async fn fetch(
    client: &reqwest::Client,
    url: &str,
    archive: &str,
) -> Result<Option<Release>, String> {
    let mut resp = client
        .get(url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("releasecheck: {e}"))?;
    if resp.status() != reqwest::StatusCode::OK {
        return Err(format!(
            "releasecheck: GitHub answered {}",
            resp.status().as_u16()
        ));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("releasecheck: {e}"))?
    {
        if body.len() + chunk.len() >= MAX_BODY {
            return Err("releasecheck: the answer is too long".to_owned());
        }
        body.extend_from_slice(&chunk);
    }
    parse(&body, archive)
}

/// What a check found: the release to offer, `None` when there is none, or an error when
/// nothing is known.
pub type Fetched<'a> = Pin<Box<dyn Future<Output = Result<Option<Release>, String>> + Send + 'a>>;

/// Where the release comes from. Tests swap it; the window uses [`GithubFetcher`].
pub trait ReleaseFetcher: Send + Sync {
    fn fetch<'a>(&'a self, archive: &'a str) -> Fetched<'a>;
}

/// The live fetcher: [`fetch`] against [`RELEASES_URL`] (or another URL).
pub struct GithubFetcher {
    client: reqwest::Client,
    url: String,
}

impl GithubFetcher {
    pub fn new(url: impl Into<String>) -> Result<Self, String> {
        Ok(Self {
            client: http_client()?,
            url: url.into(),
        })
    }
}

impl ReleaseFetcher for GithubFetcher {
    fn fetch<'a>(&'a self, archive: &'a str) -> Fetched<'a> {
        Box::pin(fetch(&self.client, &self.url, archive))
    }
}

/// Whether the user turned the check off (`updateCheckOff`, read as B19a's Settings
/// row reads it).
pub fn check_off(cfg: &DesktopConfig) -> bool {
    cfg.extra
        .get(OFF_KEY)
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// The stored state. A value that is not the Go object shape is an error, so nothing
/// is claimed or shown from a state this build cannot read.
pub fn read_state(cfg: &DesktopConfig) -> Result<UpdateCheck, String> {
    match cfg.extra.get(STATE_KEY) {
        None | Some(serde_json::Value::Null) => Ok(UpdateCheck::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("config.json {STATE_KEY} is not readable: {e}")),
    }
}

fn write_state(cfg: &mut DesktopConfig, state: &UpdateCheck) -> Result<(), String> {
    let value = serde_json::to_value(state).map_err(|e| e.to_string())?;
    cfg.extra.insert(STATE_KEY.to_owned(), value);
    Ok(())
}

fn wait_for_lock(file: &std::fs::File) -> Result<bool, String> {
    file.lock()
        .map(|()| true)
        .map_err(|e| format!("failed to lock config.json.lock: {e}"))
}

/// Take the lock only when it is free: `Ok(false)` while another process holds it.
fn try_lock_now(file: &std::fs::File) -> Result<bool, String> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(format!("failed to lock config.json.lock: {e}"))
        }
    }
}

/// How long the checker waits between two tries of a busy `config.json.lock`.
const LOCK_RETRY: Duration = Duration::from_millis(25);

/// [`update_config`] for the checker: it waits for a busy `config.json.lock` by
/// trying again, never inside a blocking lock call, so the window's cancellation is
/// seen while another process holds the lock.
async fn update_config_cancellable(
    app_dir: &Path,
    mut change: impl FnMut(&mut DesktopConfig) -> bool,
) -> Result<bool, String> {
    loop {
        if let Some(done) = update_config(app_dir, &try_lock_now, |cfg, _| change(cfg))? {
            return Ok(done);
        }
        tokio::time::sleep(LOCK_RETRY).await;
    }
}

/// The note to show, or `None`: the check is off, this build does not know its
/// version, the newest release is not newer, the user closed the note for that release
/// (Go `releaseNotice`), or the release was not seen complete with `archive`, the
/// download of this build. The last one covers a stored state from an older check and a
/// data folder that comes from another computer.
pub fn release_notice(
    cfg: &DesktopConfig,
    current_version: &str,
    archive: Option<&str>,
) -> Option<ReleaseNotice> {
    if check_off(cfg) {
        return None;
    }
    let state = read_state(cfg).ok()?;
    if state.latest.is_empty() || archive != Some(state.archive.as_str()) {
        return None;
    }
    if !newer(&state.latest, current_version) || state.dismissed == state.latest {
        return None;
    }
    Some(ReleaseNotice {
        version: state.latest.trim().trim_start_matches('v').to_owned(),
        url: page_url(&state.latest, &state.url),
    })
}

/// [`release_notice`] of this build for the `config.json` in `app_dir`.
pub fn release_notice_at(app_dir: &Path, current_version: &str) -> Option<ReleaseNotice> {
    let (cfg, _) = load_config(app_dir).ok()?;
    release_notice(&cfg, current_version, own_archive())
}

/// Close the note for `version` (`"4.1.0"` or `"v4.1.0"`). It stays closed until a
/// newer release comes out (Go `DismissReleaseNotice`).
pub fn dismiss_release_notice(app_dir: &Path, version: &str) -> Result<(), String> {
    let tag = if !version.is_empty() && !version.starts_with('v') {
        format!("v{version}")
    } else {
        version.to_owned()
    };
    let mut failure = None;
    update_config(app_dir, &wait_for_lock, |cfg, _| {
        let mut state = match read_state(cfg) {
            Ok(state) => state,
            Err(e) => {
                failure = Some(e);
                return false;
            }
        };
        state.dismissed = tag;
        match write_state(cfg, &state) {
            Ok(()) => true,
            Err(e) => {
                failure = Some(e);
                false
            }
        }
    })?;
    failure.map_or(Ok(()), Err)
}

struct Pending {
    claimed_at: String,
    /// `None`: no release qualifies, so the stored one is forgotten.
    release: Option<Release>,
    /// A write that may have stored this release failed: announce it once a write
    /// succeeds, even when the stored release already matches by then.
    announce: bool,
}

/// The window's release check (Go `App.runReleaseCheck` and its mutex).
pub struct ReleaseChecker {
    app_dir: PathBuf,
    archive: Option<&'static str>,
    pending: tokio::sync::Mutex<Option<Pending>>,
}

impl ReleaseChecker {
    /// `archive` is the download of this computer: [`own_archive`]. Without one, no
    /// check ever asks.
    pub fn new(app_dir: impl Into<PathBuf>, archive: Option<&'static str>) -> Self {
        Self {
            app_dir: app_dir.into(),
            archive,
            pending: tokio::sync::Mutex::new(None),
        }
    }

    /// Ask for the newest release when the check is on and due, and report whether
    /// it did. The day is claimed under the config lock BEFORE the request, so a
    /// failed request, a crash or a second process never makes a second one.
    /// `announce` runs when the stored newest release changed.
    pub async fn run(
        &self,
        fetcher: &dyn ReleaseFetcher,
        now: DateTime<Utc>,
        announce: &(dyn Fn() + Send + Sync),
    ) -> bool {
        let Some(archive) = self.archive else {
            return false;
        };
        let mut pending = self.pending.lock().await;
        if pending.is_some() {
            self.save_result(&mut pending, announce).await;
            return false;
        }
        let claimed_at = stamp(now);
        let mut claimed = false;
        let res = update_config_cancellable(&self.app_dir, |cfg| {
            if check_off(cfg) {
                return false;
            }
            let Ok(mut state) = read_state(cfg) else {
                return false;
            };
            if !due(&state.last_check, now) {
                return false;
            }
            state.last_check = claimed_at.clone();
            if write_state(cfg, &state).is_err() {
                return false;
            }
            claimed = true;
            true
        })
        .await;
        if res.is_err() || !claimed {
            return false;
        }
        let Ok(release) = fetcher.fetch(archive).await else {
            // Unknown: keep what was seen before and say nothing until tomorrow.
            return true;
        };
        *pending = Some(Pending {
            claimed_at,
            release,
            announce: false,
        });
        self.save_result(&mut pending, announce).await;
        true
    }

    /// [`ReleaseChecker::run`] at the current time.
    pub async fn run_now(
        &self,
        fetcher: &dyn ReleaseFetcher,
        announce: &(dyn Fn() + Send + Sync),
    ) -> bool {
        self.run(fetcher, Utc::now(), announce).await
    }

    /// [`ReleaseChecker::run_now`] that stops as soon as `cancelled` resolves, the
    /// request in flight included (Go passes the window's context to the request,
    /// `app_release_check.go:91`). Returns `None` when it was cancelled; a day already
    /// claimed stays claimed, as in Go.
    pub async fn run_now_until(
        &self,
        fetcher: &dyn ReleaseFetcher,
        announce: &(dyn Fn() + Send + Sync),
        cancelled: impl Future<Output = ()>,
    ) -> Option<bool> {
        let mut run = std::pin::pin!(self.run_now(fetcher, announce));
        let mut cancelled = std::pin::pin!(cancelled);
        std::future::poll_fn(|cx| {
            if cancelled.as_mut().poll(cx).is_ready() {
                return std::task::Poll::Ready(None);
            }
            run.as_mut().poll(cx).map(Some)
        })
        .await
    }

    /// Called with the pending lock held. A failed write is retried on the next tick;
    /// a later claim by another process supersedes this result (Go `saveReleaseResult`).
    /// A failed write may still have stored the release (the file renamed in, then the
    /// folder sync failed), so the duty to announce it is kept with the result until a
    /// write succeeds. Go dropped it there (`app_release_check.go:111-118`).
    async fn save_result(
        &self,
        pending: &mut Option<Pending>,
        announce: &(dyn Fn() + Send + Sync),
    ) {
        let Some(p) = pending.as_mut() else {
            return;
        };
        let mut changed = false;
        let (claimed_at, release) = (p.claimed_at.clone(), p.release.clone());
        let res = update_config_cancellable(&self.app_dir, |cfg| {
            changed = false;
            let Ok(mut state) = read_state(cfg) else {
                return false;
            };
            if state.last_check != claimed_at {
                return false;
            }
            let (tag, url, archive) = match &release {
                Some(r) => (r.tag.as_str(), r.url.as_str(), r.archive.as_str()),
                None => ("", "", ""),
            };
            changed = state.latest != tag || state.url != url || state.archive != archive;
            state.latest = tag.to_owned();
            state.url = url.to_owned();
            state.archive = archive.to_owned();
            write_state(cfg, &state).is_ok()
        })
        .await;
        let owed = p.announce || changed;
        if res.is_err() {
            p.announce = owed;
            return;
        }
        *pending = None;
        if owed {
            announce();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn a_release_a_failed_write_stored_is_still_announced() {
        let dir = tempfile::tempdir().unwrap();
        let claimed_at = "2026-12-20T10:00:00Z";
        let release = Release {
            tag: "v4.1.0".to_owned(),
            url: format!("{RELEASES_PREFIX}tag/v4.1.0"),
            archive: "CashPilot-Desktop-linux-amd64.tar.gz".to_owned(),
        };
        // The failed write stored the release; only its folder sync failed.
        update_config(dir.path(), &wait_for_lock, |cfg, _| {
            let state = UpdateCheck {
                last_check: claimed_at.to_owned(),
                latest: release.tag.clone(),
                url: release.url.clone(),
                archive: release.archive.clone(),
                ..UpdateCheck::default()
            };
            write_state(cfg, &state).is_ok()
        })
        .unwrap();
        let checker = ReleaseChecker::new(dir.path(), own_archive());
        *checker.pending.lock().await = Some(Pending {
            claimed_at: claimed_at.to_owned(),
            release: Some(release),
            announce: true,
        });
        let calls = AtomicUsize::new(0);
        let announce = || {
            calls.fetch_add(1, Ordering::SeqCst);
        };
        let mut pending = checker.pending.lock().await;
        checker.save_result(&mut pending, &announce).await;
        assert!(pending.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
