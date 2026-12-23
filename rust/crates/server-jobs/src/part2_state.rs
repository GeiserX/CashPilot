//! Shared in-memory runtime state for Part 2 jobs and startup steps:
//! - `UpdateCheckState`: cached latest server tag, Android tag, and security release tags
//! - `IpChecksState`: resolved IP-check mode (`off` / `local` / `online`), remote gate,
//!   and single-flight download locks
//! - `ActivityBellState`: cached last-24h Activity bell entries

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

/// Cached release-check results (`oracle/app/update_check.py`).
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

    /// JSON snapshot matching `oracle/app/update_check.py:state(running)`.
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

pub(crate) fn parse_release(text: &str) -> Option<Vec<u32>> {
    let trimmed = text.trim();
    let stripped = trimmed.strip_prefix('v').unwrap_or(trimmed);
    stripped
        .split('.')
        .map(|part| {
            if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            part.parse::<u32>().ok()
        })
        .collect()
}

pub(crate) fn parse_series(text: &str) -> Option<(u32, u32)> {
    let parts = parse_release(text)?;
    if parts.len() >= 2 {
        Some((parts[0], parts[1]))
    } else {
        None
    }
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

/// Cached IP-check configuration gate (`oracle/app/ip_quality.py:read_config` / `online`).
#[derive(Debug, Default)]
pub struct IpChecksInner {
    pub mode: Option<String>,
    pub remote_possible: Option<bool>,
    pub config_version: u64,
}

#[derive(Clone, Default, Debug)]
pub struct IpChecksState {
    pub inner: Arc<Mutex<IpChecksInner>>,
    /// Single-flight lock for blocklist downloads (`ip_quality._download_lock`).
    pub lists_lock: Arc<tokio::sync::Mutex<()>>,
    /// Single-flight lock for `ipgeo.sqlite` downloads (`ipgeo._lock`).
    pub ipgeo_lock: Arc<tokio::sync::Mutex<()>>,
}

impl IpChecksState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(&self) -> Option<String> {
        self.inner.lock().ok().and_then(|g| g.mode.clone())
    }

    pub fn remote_possible(&self) -> Option<bool> {
        self.inner.lock().ok().and_then(|g| g.remote_possible)
    }

    pub fn config_version(&self) -> u64 {
        self.inner.lock().map(|g| g.config_version).unwrap_or(0)
    }

    pub fn note_config(&self, resolved_mode: String, remote_possible: bool, expected_version: u64) {
        if let Ok(mut g) = self.inner.lock()
            && g.config_version == expected_version
        {
            g.mode = Some(resolved_mode);
            g.remote_possible = Some(remote_possible);
        }
    }

    pub fn bump_version(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.config_version = g.config_version.saturating_add(1);
        }
    }
}

/// One cached entry in the Activity bell (`oracle/app/main.py:_activity_bell`).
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
