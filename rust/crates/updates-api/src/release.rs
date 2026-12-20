//! Pure release judgments for dashboard and worker cards.
use cashpilot_contracts::{VersionComparison, compare_versions};
use serde_json::{Value, json};
use std::cmp::Ordering;

// Python str.strip also removes the four ASCII information separators.
fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

fn current(value: &Value) -> &str {
    value
        .as_str()
        .map(strip)
        .filter(|v| !v.is_empty())
        .unwrap_or("dev")
}

fn parts(text: &str) -> impl Iterator<Item = &str> {
    text.strip_prefix('v').unwrap_or(text).split('.')
}

fn number(part: &str) -> Option<u32> {
    if part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

fn release(text: &str) -> Option<Vec<u32>> {
    parts(text).map(number).collect()
}

// The display and dashboard series check only need the first two components.
fn series(text: &str) -> Option<(u32, u32)> {
    let mut fields = parts(text);
    Some((number(fields.next()?)?, number(fields.next()?)?))
}

fn tag(value: &Value) -> Option<&str> {
    let text = value.as_str()?.trim();
    (text.starts_with('v')
        && parts(text).count() == 3
        && parts(text).all(|p| number(p).is_some() && (p == "0" || !p.starts_with('0'))))
    .then_some(text)
}

pub fn is_newer(candidate: &str, running: &str) -> bool {
    let (Some(a), Some(b)) = (release(strip(candidate)), release(strip(running))) else {
        return false;
    };
    let n = a.len().max(b.len());
    let pad = |v: Vec<u32>| v.into_iter().chain(std::iter::repeat(0)).take(n);
    pad(a).cmp(pad(b)) == Ordering::Greater
}

pub fn status(check: &Value) -> Value {
    let running = current(&check["current"]);
    let latest = tag(&check["latest"]);
    let security = super::rows(&check["security_tags"])
        .filter_map(tag)
        .filter(|t| is_newer(t, running))
        .max_by_key(|t| release(t));
    let comparison = series(running).zip(latest.and_then(series));
    json!({
        "enabled":check["enabled"].as_bool().unwrap_or(true),
        "current":running, "latest":latest, "known":comparison.is_some(),
        "behind":comparison.is_some_and(|(own, published)| published > own),
        "security":security.is_some(), "security_latest":security
    })
}

pub fn worker_card(reported: &Value, latest: &Value) -> Value {
    let running = current(reported);
    let latest = tag(latest);
    let display = if series(running).is_some() {
        format!("v{}", running.strip_prefix('v').unwrap_or(running))
    } else {
        running.to_owned()
    };
    // A malformed suffix can have a readable series but cannot be judged.
    let comparison = compare_versions(latest, Some(running));
    json!({
        "current":running, "current_display":display, "latest":latest,
        "known":comparison != VersionComparison::Unknown,
        "behind":comparison == VersionComparison::Skewed && latest.and_then(series) > series(running),
        "patch_available":comparison == VersionComparison::SameSeries && latest.is_some_and(|t| is_newer(t, running))
    })
}

/// The first lockstep release: from here on, a CashPilotClub release also ships
/// Desktop, so the server's newest release is the Desktop reference too.
pub const DESKTOP_LOCKSTEP_MAJOR: u32 = 4;

/// Where the lockstep release keeps its Desktop downloads.
pub const DESKTOP_RELEASES: &str = "https://github.com/GeiserX/CashPilot/releases/tag/";

/// The newest release on Desktop's track: the server's own newest release, once it
/// is a lockstep release. Before 4.0 the server's releases carry no Desktop files,
/// so there is no reference (as Python's `/api/workers` gives none).
pub fn desktop_latest(latest: &Value) -> Option<&str> {
    tag(latest).filter(|t| release(t).is_some_and(|v| v[0] >= DESKTOP_LOCKSTEP_MAJOR))
}

/// Ledger L33, proposal §7 #33: the Fleet card of a joined Desktop. Desktop 2.3.0
/// has no release check of its own, so it never learns that 4.0 exists; the server
/// that sees it report an older version tells the owner, with the download page.
/// The notice only announces: Desktop is updated from its own installer, never from
/// the dashboard (`DESKTOP_UPDATE_REFUSAL`).
pub fn desktop_card(reported: &Value, latest: &Value) -> Value {
    let running = current(reported);
    let latest = desktop_latest(latest);
    let update = latest.is_some_and(|t| is_newer(t, running));
    let display = |v: &str| v.strip_prefix('v').unwrap_or(v).to_owned();
    let (url, notice) = match latest.filter(|_| update) {
        Some(tag) => {
            let url = format!("{DESKTOP_RELEASES}{tag}");
            let notice = format!(
                "CashPilotClub Desktop {} runs on this computer. Desktop {} is out, in the CashPilotClub release. Desktop does not update itself: download it from {url} and install it over the old one.",
                display(running),
                display(tag)
            );
            (Some(url), Some(notice))
        }
        None => (None, None),
    };
    json!({
        "current": running, "latest": latest, "update_available": update,
        "download_url": url, "notice": notice
    })
}
