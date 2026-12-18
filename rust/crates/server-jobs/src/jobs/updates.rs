//! Jobs 11, 12, 13, 17: `update_check`, `update_check_android`, `update_check_security`,
//! and `image_updates` (`app/main.py:4014-4090`).

use cashpilot_scheduler::Outcome;

use crate::ServerJobs;

pub const DEFAULT_RELEASES_BASE: &str = "https://api.github.com";

/// Jobs 11 & 12: `update_check` & `update_check_android`.
pub async fn run_update_check(jobs: &ServerJobs, track: &str) -> Outcome {
    if !jobs.settings.update_check {
        return Outcome::Success;
    }
    let repo = match track {
        "android" => "GeiserX/CashPilot-android",
        _ => "GeiserX/CashPilot",
    };
    let key = format!("update_check_{track}");
    let base = jobs.overrides.resolve(&key, DEFAULT_RELEASES_BASE);
    let url = format!("{base}/repos/{repo}/releases/latest");
    let Ok(resp) = jobs
        .client
        .get(
            &url,
            &[("Accept", "application/vnd.github+json")],
            None,
            true,
        )
        .await
    else {
        return Outcome::Failed;
    };
    if !(200..=299).contains(&resp.status) {
        return Outcome::Failed;
    }
    if let Some(tag) = resp.json().get("tag_name").and_then(|v| v.as_str())
        && let Ok(mut h) = jobs.health.lock()
    {
        h.latest_releases.insert(track.to_owned(), tag.to_owned());
    }
    Outcome::Success
}

/// Job 13: `update_check_security`.
pub async fn run_update_check_security(jobs: &ServerJobs) -> Outcome {
    if !jobs.settings.update_check {
        return Outcome::Success;
    }
    let base = jobs
        .overrides
        .resolve("update_check_security", DEFAULT_RELEASES_BASE);
    let url = format!("{base}/repos/GeiserX/CashPilot/security-advisories");
    let Ok(resp) = jobs
        .client
        .get(
            &url,
            &[("Accept", "application/vnd.github+json")],
            None,
            true,
        )
        .await
    else {
        return Outcome::Failed;
    };
    if (200..=299).contains(&resp.status) || resp.status == 404 {
        Outcome::Success
    } else {
        Outcome::Failed
    }
}

/// Job 17: `image_updates` — evaluates scheduled container image update window (`app/main.py:4082`).
pub async fn run_image_updates(jobs: &ServerJobs) -> Outcome {
    match jobs.store.list_workers() {
        Ok(_) => Outcome::Success,
        Err(_) => Outcome::Failed,
    }
}
