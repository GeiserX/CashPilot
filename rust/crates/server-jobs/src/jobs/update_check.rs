//! Jobs: `UpdateCheck`, `UpdateCheckAndroid`, `UpdateCheckSecurity` —
//! read-only unauthenticated GETs against GitHub's public releases API.
//! Never sends telemetry or version upstream, never pulls or restarts anything,
//! and preserves any previously cached tag on failure.
//!
//! Port of `app/update_check.py:1-405`.

use std::sync::LazyLock;
use std::time::Duration;

use cashpilot_scheduler::Outcome;
use regex::Regex;
use serde_json::Value;

use crate::ServerJobs;
use crate::network_state::{is_newer, parse_release};

// By repository ID: after a rename GitHub answers the old name with a 301, which
// these jobs do not follow, so the check would fail without a sign.
pub const LATEST_URL: &str = "https://api.github.com/repositories/1191597368/releases/latest";
pub const ANDROID_LATEST_URL: &str =
    "https://api.github.com/repositories/1197141839/releases/latest";
pub const RELEASES_URL: &str =
    "https://api.github.com/repositories/1191597368/releases?per_page=100";
pub const RELEASES_NEXT_PREFIX: &str = "https://api.github.com/repositories/1191597368/releases?";
pub const RELEASES_MAX_PAGES: usize = 10;

pub const OVERRIDE_LATEST_KEY: &str = "update_check";
pub const OVERRIDE_ANDROID_KEY: &str = "update_check_android";
pub const OVERRIDE_SECURITY_KEY: &str = "update_check_security";

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const LATEST_MAX_BODY: usize = 256 * 1024;
const RELEASES_MAX_BODY: usize = 4 * 1024 * 1024;

static RELEASE_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$")
        .expect("valid release tag regex")
});

static SECURITY_HEADING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^#{2,3}[ \t]+security[ \t]*#*[ \t\r]*$")
        .expect("valid security heading regex")
});

const MAIN_REPOS: &[&str] = &["GeiserX/CashPilot", "GeiserX/CashPilot-Club"];
const ANDROID_REPOS: &[&str] = &["GeiserX/CashPilot-android"];

/// Require a release URL and check both when GitHub supplies both.
fn matches_repo(release: &Value, allowed: &[&str]) -> bool {
    let mut found = false;
    for (field, prefix) in [
        ("html_url", "https://github.com/"),
        ("url", "https://api.github.com/repos/"),
    ] {
        let Some(value) = release.get(field) else {
            continue;
        };
        let Some((repo, path)) = value
            .as_str()
            .and_then(|url| url.strip_prefix(prefix))
            .and_then(|rest| rest.split_once("/releases/"))
        else {
            return false;
        };
        if !allowed.iter().any(|name| repo.eq_ignore_ascii_case(name))
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            || path.contains(['\\', '?', '#'])
            || path.to_ascii_lowercase().contains("%2e")
        {
            return false;
        }
        found = true;
    }
    found
}

/// Port of `app/update_check.py:_parse_tag`.
pub fn parse_tag(payload: &Value) -> Option<String> {
    let raw = payload.as_object()?.get("tag_name")?.as_str()?.trim();
    if RELEASE_TAG_RE.is_match(raw) && parse_release(raw).is_some() {
        Some(raw.to_owned())
    } else {
        None
    }
}

/// Port of `app/update_check.py:_security_tags_from`.
pub fn security_tags_from(payload: &Value) -> Option<Vec<String>> {
    let items = payload.as_array()?;
    let mut tags = Vec::new();
    for release in items {
        let Some(obj) = release.as_object() else {
            continue;
        };
        if !matches_repo(release, MAIN_REPOS) {
            return None;
        }
        if obj.get("draft").and_then(Value::as_bool) == Some(true)
            || obj.get("prerelease").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let Some(tag) = parse_tag(release) else {
            continue;
        };
        if let Some(body) = obj.get("body").and_then(Value::as_str)
            && SECURITY_HEADING_RE.is_match(body)
        {
            tags.push(tag);
        }
    }
    Some(tags)
}

/// Parse `rel="next"` URL from a `Link` header (`RFC 8288`).
fn parse_next_link(link_header: &str) -> Option<String> {
    for part in link_header.split(',') {
        let mut segments = part.split(';');
        let raw_url = segments.next()?.trim();
        let is_next = segments.any(|seg| {
            let s = seg.trim();
            s.eq_ignore_ascii_case("rel=\"next\"") || s.eq_ignore_ascii_case("rel=next")
        });
        if is_next && raw_url.starts_with('<') && raw_url.ends_with('>') {
            return Some(raw_url[1..raw_url.len() - 1].to_owned());
        }
    }
    None
}

/// Port of `app/update_check.py:_next_releases_page`.
fn next_releases_page(
    link_header: Option<&str>,
    payload: &[Value],
    running: &str,
    allowed_prefix: &str,
) -> Option<String> {
    parse_release(running)?;
    for release in payload {
        let tag = release
            .as_object()
            .and_then(|o| o.get("tag_name"))
            .and_then(Value::as_str);
        if let Some(tag) = tag
            && parse_release(tag).is_some()
            && !is_newer(tag, running)
        {
            return None;
        }
    }
    let next = parse_next_link(link_header?)?;
    if !next.starts_with(allowed_prefix) {
        return None;
    }
    Some(next)
}

/// Neutral User-Agent without product name or version (`app/update_check.py`).
pub const NEUTRAL_USER_AGENT: &str = "Mozilla/5.0";

async fn fetch_latest_tag(jobs: &ServerJobs, url: &str, allowed: &[&str]) -> Result<String, ()> {
    let client = jobs
        .client
        .clone()
        .with_timeout(HTTP_TIMEOUT)
        .with_max_body(LATEST_MAX_BODY);
    let resp = client
        .get(
            url,
            &[
                ("Accept", "application/vnd.github+json"),
                ("User-Agent", NEUTRAL_USER_AGENT),
            ],
            None,
            false,
        )
        .await
        .map_err(|_| ())?;
    if !(200..300).contains(&resp.status) {
        return Err(());
    }
    let body = resp.json();
    if !matches_repo(&body, allowed) {
        return Err(());
    }
    parse_tag(&body).ok_or(())
}

/// Job: `UpdateCheck` (`app/update_check.py:refresh`).
pub async fn run_update_check(jobs: &ServerJobs) -> Outcome {
    if !jobs.settings.update_check || !jobs.updates.is_enabled() {
        return Outcome::Success;
    }
    let url = match jobs.overrides.get(OVERRIDE_LATEST_KEY) {
        Some(base) => format!("{base}/repositories/1191597368/releases/latest"),
        None => LATEST_URL.to_owned(),
    };
    match fetch_latest_tag(jobs, &url, MAIN_REPOS).await {
        Ok(tag) => {
            jobs.updates.set_latest_tag(tag);
            Outcome::Success
        }
        Err(()) => Outcome::Failed,
    }
}

/// Job: `UpdateCheckAndroid` (`app/update_check.py:refresh_android`).
pub async fn run_update_check_android(jobs: &ServerJobs) -> Outcome {
    if !jobs.settings.update_check || !jobs.updates.is_enabled() {
        return Outcome::Success;
    }
    let url = match jobs.overrides.get(OVERRIDE_ANDROID_KEY) {
        Some(base) => format!("{base}/repositories/1197141839/releases/latest"),
        None => ANDROID_LATEST_URL.to_owned(),
    };
    match fetch_latest_tag(jobs, &url, ANDROID_REPOS).await {
        Ok(tag) => {
            jobs.updates.set_android_tag(tag);
            Outcome::Success
        }
        Err(()) => Outcome::Failed,
    }
}

/// Job: `UpdateCheckSecurity` (`app/update_check.py:refresh_security`).
pub async fn run_update_check_security(jobs: &ServerJobs) -> Outcome {
    if !jobs.settings.update_check || !jobs.updates.is_enabled() {
        return Outcome::Success;
    }
    let (mut url, allowed_prefix) = match jobs.overrides.get(OVERRIDE_SECURITY_KEY) {
        Some(base) => (
            format!("{base}/repositories/1191597368/releases?per_page=100"),
            format!("{base}/repositories/1191597368/releases?"),
        ),
        None => (RELEASES_URL.to_owned(), RELEASES_NEXT_PREFIX.to_owned()),
    };
    let running = jobs.settings.common.version.as_str();
    let client = jobs
        .client
        .clone()
        .with_timeout(HTTP_TIMEOUT)
        .with_max_body(RELEASES_MAX_BODY);

    let mut found: Vec<String> = Vec::new();
    for _ in 0..RELEASES_MAX_PAGES {
        let Ok(resp) = client
            .get(
                &url,
                &[
                    ("Accept", "application/vnd.github+json"),
                    ("User-Agent", NEUTRAL_USER_AGENT),
                ],
                None,
                false,
            )
            .await
        else {
            return Outcome::Failed;
        };
        if !(200..300).contains(&resp.status) {
            return Outcome::Failed;
        }
        let link = resp.headers.get("link").and_then(|v| v.first()).cloned();
        let payload = resp.json();
        let Some(page_tags) = security_tags_from(&payload) else {
            return Outcome::Failed;
        };
        found.extend(page_tags);
        let items = payload.as_array().map(Vec::as_slice).unwrap_or(&[]);
        match next_releases_page(link.as_deref(), items, running, &allowed_prefix) {
            Some(next) => url = next,
            None => break,
        }
    }

    jobs.updates.set_security_tags(found);
    Outcome::Success
}
