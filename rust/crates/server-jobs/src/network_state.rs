//! Shared in-memory runtime state for network, update, and activity jobs:
//! - `UpdateCheckState`: cached latest server tag, Android tag, and security release tags
//! - `IpChecksState`: resolved IP-check mode (`off` / `local` / `online`) and list download lock
//! - `ActivityBellState`: cached last-24h Activity bell entries

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

/// Cached release-check results (`app/update_check.py`).
#[derive(Debug, Default)]
pub struct UpdateCheckInner {
    pub enabled: bool,
    pub latest_tag: Option<String>,
    pub android_tag: Option<String>,
    pub security_tags: Option<Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct UpdateCheckState {
    pub inner: Arc<Mutex<UpdateCheckInner>>,
}

impl Default for UpdateCheckState {
    fn default() -> Self {
        Self::new(true)
    }
}

impl UpdateCheckState {
    pub fn new(enabled: bool) -> Self {
        Self {
            inner: Arc::new(Mutex::new(UpdateCheckInner {
                enabled,
                ..UpdateCheckInner::default()
            })),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.lock().map(|g| g.enabled).unwrap_or(true)
    }

    pub fn latest_tag(&self) -> Option<String> {
        self.inner.lock().ok().and_then(|g| g.latest_tag.clone())
    }

    pub fn set_latest_tag(&self, tag: String) {
        if let Ok(mut g) = self.inner.lock() {
            g.latest_tag = Some(tag);
        }
    }

    pub fn android_tag(&self) -> Option<String> {
        self.inner.lock().ok().and_then(|g| g.android_tag.clone())
    }

    pub fn set_android_tag(&self, tag: String) {
        if let Ok(mut g) = self.inner.lock() {
            g.android_tag = Some(tag);
        }
    }

    pub fn security_tags(&self) -> Option<Vec<String>> {
        self.inner.lock().ok().and_then(|g| g.security_tags.clone())
    }

    pub fn set_security_tags(&self, tags: Vec<String>) {
        if let Ok(mut g) = self.inner.lock() {
            g.security_tags = Some(tags);
        }
    }

    /// JSON snapshot matching `app/update_check.py:state(running)`.
    pub fn status_json(&self, running: &str) -> Value {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let latest = g.latest_tag.as_deref();
        let security_tags: Vec<String> = g.security_tags.clone().unwrap_or_default();
        let running_series = parse_series(running);
        let latest_series = latest.and_then(parse_series);
        let behind = running_series
            .zip(latest_series)
            .is_some_and(|(cur, pub_s)| pub_s > cur);
        let security_latest = security_tags
            .iter()
            .filter(|t| is_newer(t, running))
            .max_by_key(|t| parse_release(t))
            .cloned();
        json!({
            "enabled": g.enabled,
            "known": latest.is_some() && running_series.is_some(),
            "current": running,
            "latest": latest,
            "behind": behind,
            "security": security_latest.is_some(),
            "security_latest": security_latest,
        })
    }
}

fn is_ascii_digits(part: &str) -> bool {
    !part.is_empty() && part.len() <= 9 && part.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn parse_release(text: &str) -> Option<Vec<u32>> {
    let trimmed = text.trim();
    let stripped = trimmed.strip_prefix('v').unwrap_or(trimmed);
    if matches!(stripped, "" | "dev" | "latest") {
        return None;
    }
    stripped
        .split('.')
        .map(|part| {
            if !is_ascii_digits(part) {
                return None;
            }
            part.parse::<u32>().ok()
        })
        .collect()
}

/// Parse `MAJOR.MINOR` series (`app/version.py:series`): checks only the first two parts,
/// so pre-release builds such as `4.0.0-rc1` still yield `Some((4, 0))`.
pub(crate) fn parse_series(text: &str) -> Option<(u32, u32)> {
    let trimmed = text.trim();
    let stripped = trimmed.strip_prefix('v').unwrap_or(trimmed);
    if matches!(stripped, "" | "dev" | "latest") {
        return None;
    }
    let mut parts = stripped.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    if !is_ascii_digits(major) || !is_ascii_digits(minor) {
        return None;
    }
    Some((major.parse().ok()?, minor.parse().ok()?))
}

pub(crate) fn is_newer(candidate: &str, running: &str) -> bool {
    let (Some(a), Some(b)) = (parse_release(candidate), parse_release(running)) else {
        return false;
    };
    let n = a.len().max(b.len());
    let mut aa = a;
    let mut bb = b;
    aa.resize(n, 0);
    bb.resize(n, 0);
    aa > bb
}

/// Public release comparison matching `app/version.py:is_newer`.
pub fn is_newer_release(candidate: &str, running: &str) -> bool {
    is_newer(candidate, running)
}

/// Cached IP-check configuration gate (`app/ip_quality.py:read_config`).
#[derive(Debug, Default)]
pub struct IpChecksInner {
    pub mode: Option<String>,
}

#[derive(Clone, Default, Debug)]
pub struct IpChecksState {
    pub inner: Arc<Mutex<IpChecksInner>>,
    /// Single-flight lock for blocklist downloads (`app/ip_quality.py:_download_lock`).
    pub lists_lock: Arc<tokio::sync::Mutex<()>>,
}

impl IpChecksState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(&self) -> Option<String> {
        self.inner.lock().ok().and_then(|g| g.mode.clone())
    }

    pub fn set_mode(&self, resolved_mode: String) {
        if let Ok(mut g) = self.inner.lock() {
            g.mode = Some(resolved_mode);
        }
    }
}

/// One cached entry in the Activity bell (`app/main.py:_activity_bell`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityBellEntry {
    pub kind: String,
    pub platform: String,
    pub subject: String,
    pub error: String,
}

#[derive(Clone, Default, Debug)]
pub struct ActivityBellState {
    pub entries: Arc<Mutex<Vec<ActivityBellEntry>>>,
}

impl ActivityBellState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, entries: Vec<ActivityBellEntry>) {
        if let Ok(mut g) = self.entries.lock() {
            *g = entries;
        }
    }

    pub fn snapshot(&self) -> Vec<ActivityBellEntry> {
        self.entries.lock().map(|g| g.clone()).unwrap_or_default()
    }
}
