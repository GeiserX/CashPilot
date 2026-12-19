//! Job 18: `claims_tick` (`app/routers/claims.py:_attempt`, `app/claims.py`).
//!
//! Faithfully ports the Mysterium monthly auto-claim gate:
//! - honours `paused`, `next_attempt_at`, `hold_until` (with future-clock-skew guard);
//! - checks credentials and `login_fp` match;
//! - skips windows already satisfied in `claim_log` (`claimed` / `skipped`);
//! - enforces `MAX_POSTS_PER_WINDOW = 3` per window, pausing with `paused = "failures"`;
//! - pauses on `captcha` or `auth`; backs off exponentially on `rate_limited` / `error`
//!   honouring provider `Retry-After` (capped at 31 days);
//! - records outcomes in `claim_log` and persists updated `claim_state`.
//!
//! Unported jobs (`proxy_cap_resets`, `obligations`, `exchange_rates`, `restore_sweep`)
//! are CARRIED in `PLAN.md` and excluded from the scheduler registry.

use cashpilot_collectors_live::{ClaimResult, MysteriumClaimAdapter, login_fingerprint};
use cashpilot_scheduler::Outcome;
use cashpilot_store_server::ClaimStateUpdate;
use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};

use crate::ServerJobs;

/// Claim POSTs allowed in one window before pausing (`app/claims.py:MAX_POSTS_PER_WINDOW`).
pub const MAX_POSTS_PER_WINDOW: i64 = 3;
/// Status recheck TTL (`app/claims.py:STATUS_TTL = 6h`).
const STATUS_TTL_SECS: i64 = 6 * 3600;
/// Clock skew tolerance (`app/claims.py:CLOCK_SKEW = 5m`).
const CLOCK_SKEW_SECS: i64 = 5 * 60;
/// Base failure backoff (`app/claims.py:BACKOFF_BASE = 30m`).
const BACKOFF_BASE_SECS: i64 = 30 * 60;
/// Max self-backoff (`app/claims.py:BACKOFF_MAX = 24h`).
const BACKOFF_MAX_SECS: i64 = 24 * 3600;
/// Max provider Retry-After (`app/claims.py:RETRY_AFTER_MAX = 31d`).
const RETRY_AFTER_MAX_SECS: i64 = 31 * 86_400;

fn parse_utc(raw: Option<&str>) -> Option<DateTime<Utc>> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .ok()
}

fn month_window_start(now: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .single()
        .expect("valid month start")
}

fn next_month_window_start(now: DateTime<Utc>) -> DateTime<Utc> {
    let (y, m) = if now.month() == 12 {
        (now.year() + 1, 1)
    } else {
        (now.year(), now.month() + 1)
    };
    Utc.with_ymd_and_hms(y, m, 1, 0, 0, 0)
        .single()
        .expect("valid next month start")
}

fn backoff_duration(failures: i64, retry_after: Option<f64>) -> Duration {
    let shift = (failures - 1).clamp(0, 6) as u32;
    let base = (BACKOFF_BASE_SECS.saturating_mul(1i64 << shift)).min(BACKOFF_MAX_SECS);
    let provider = retry_after
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.min(RETRY_AFTER_MAX_SECS as f64) as i64)
        .unwrap_or(0);
    Duration::seconds(base.max(provider))
}

fn is_ready_now(
    now: DateTime<Utc>,
    next_attempt_at: Option<&str>,
    hold_until: Option<&str>,
) -> bool {
    let skew = Duration::seconds(CLOCK_SKEW_SECS);
    let max_hold = now + Duration::seconds(RETRY_AFTER_MAX_SECS) + skew;
    let latest_next = (next_month_window_start(now) + Duration::hours(6))
        .max(now + Duration::seconds(RETRY_AFTER_MAX_SECS) + Duration::minutes(10))
        + skew;

    if let Some(at) = parse_utc(next_attempt_at)
        && at <= latest_next
        && at > now
    {
        return false;
    }
    if let Some(until) = parse_utc(hold_until)
        && until <= max_hold
        && until > now
    {
        return false;
    }
    true
}

/// Job 18: `claims_tick` — evaluates enabled Mysterium auto-claims honouring the full 3.x gate.
pub async fn run_claims_tick(jobs: &ServerJobs) -> Outcome {
    run_claims_tick_at(jobs, Utc::now()).await
}

pub async fn run_claims_tick_at(jobs: &ServerJobs, now: DateTime<Utc>) -> Outcome {
    let Ok(enabled) = jobs.store.list_enabled_claims() else {
        return Outcome::Failed;
    };
    if enabled.is_empty() {
        return Outcome::Success;
    }
    let Ok(config) = jobs.store.get_all_config() else {
        return Outcome::Failed;
    };

    for row in enabled {
        if row.slug != "mysterium" || row.paused.is_some() {
            continue;
        }
        if !is_ready_now(
            now,
            row.next_attempt_at.as_deref(),
            row.hold_until.as_deref(),
        ) {
            continue;
        }
        let (Some(email), Some(password)) = (
            config.get("mysterium_email").filter(|s| !s.is_empty()),
            config.get("mysterium_password").filter(|s| !s.is_empty()),
        ) else {
            continue;
        };
        let current_fp = login_fingerprint("mysterium", &config);
        if let (Some(saved_fp), Some(cur_fp)) = (row.login_fp.as_deref(), current_fp.as_deref())
            && !saved_fp.is_empty()
            && saved_fp != cur_fp
        {
            continue;
        }

        let win_start = month_window_start(now);
        let window_key = win_start.to_rfc3339();
        let last_sat = jobs
            .store
            .last_claim_satisfied("mysterium", row.login_fp.as_deref())
            .ok()
            .flatten()
            .and_then(|s| parse_utc(Some(&s)))
            .filter(|dt| *dt <= now + Duration::seconds(CLOCK_SKEW_SECS));

        if last_sat.is_some_and(|dt| dt >= win_start) {
            let next_at = (next_month_window_start(now) + Duration::minutes(15)).to_rfc3339();
            let _ = jobs.store.update_claim_state(
                "mysterium",
                &ClaimStateUpdate {
                    posts: row.posts,
                    posts_window: row.posts_window.as_deref().unwrap_or(&window_key),
                    failures: row.failures,
                    paused: None,
                    next_attempt_at: Some(&next_at),
                    notify_pending: None,
                },
            );
            continue;
        }

        let mut posts = if row.posts_window.as_deref() == Some(window_key.as_str()) {
            row.posts
        } else {
            0
        };
        let mut failures = row.failures;

        if posts >= MAX_POSTS_PER_WINDOW {
            let _ = jobs.store.update_claim_state(
                "mysterium",
                &ClaimStateUpdate {
                    posts,
                    posts_window: &window_key,
                    failures,
                    paused: Some("failures"),
                    next_attempt_at: None,
                    notify_pending: Some("failures"),
                },
            );
            continue;
        }

        let adapter = MysteriumClaimAdapter::new(email, password);
        let status = adapter.status(&jobs.client, &jobs.overrides).await;
        let now_iso = now.to_rfc3339();
        let (final_result, retry_after) = if status.result == ClaimResult::Due {
            let outcome = adapter.claim(&jobs.client, &jobs.overrides).await;
            let normalized = if outcome.result == ClaimResult::Due {
                ClaimResult::NotDue
            } else {
                outcome.result
            };
            posts += i64::from(
                outcome
                    .posts
                    .unwrap_or(if normalized != ClaimResult::NotDue {
                        1
                    } else {
                        0
                    }),
            );
            let claimed = normalized == ClaimResult::Claimed;
            let _ = jobs.store.record_claim_log(
                "mysterium",
                &now_iso,
                "auto",
                normalized.as_str(),
                if claimed { outcome.amount } else { None },
                if claimed { outcome.currency } else { None },
                &outcome.detail,
                row.login_fp.as_deref(),
            );
            (normalized, outcome.retry_after)
        } else {
            if matches!(
                status.result,
                ClaimResult::Captcha
                    | ClaimResult::RateLimited
                    | ClaimResult::Auth
                    | ClaimResult::Error
            ) {
                let _ = jobs.store.record_claim_log(
                    "mysterium",
                    &now_iso,
                    "auto",
                    status.result.as_str(),
                    None,
                    None,
                    &status.detail,
                    row.login_fp.as_deref(),
                );
            }
            (status.result, status.retry_after)
        };

        match final_result {
            ClaimResult::Claimed => {
                let next_at = (next_month_window_start(now) + Duration::minutes(15)).to_rfc3339();
                let _ = jobs.store.update_claim_state(
                    "mysterium",
                    &ClaimStateUpdate {
                        posts,
                        posts_window: &window_key,
                        failures: 0,
                        paused: None,
                        next_attempt_at: Some(&next_at),
                        notify_pending: Some("claimed"),
                    },
                );
            }
            ClaimResult::NotDue | ClaimResult::Due => {
                let next_at = (now + Duration::seconds(STATUS_TTL_SECS)).to_rfc3339();
                let _ = jobs.store.update_claim_state(
                    "mysterium",
                    &ClaimStateUpdate {
                        posts,
                        posts_window: &window_key,
                        failures: 0,
                        paused: None,
                        next_attempt_at: Some(&next_at),
                        notify_pending: None,
                    },
                );
            }
            ClaimResult::Captcha | ClaimResult::Auth => {
                let reason = final_result.as_str();
                let _ = jobs.store.update_claim_state(
                    "mysterium",
                    &ClaimStateUpdate {
                        posts,
                        posts_window: &window_key,
                        failures,
                        paused: Some(reason),
                        next_attempt_at: None,
                        notify_pending: Some(reason),
                    },
                );
            }
            ClaimResult::RateLimited | ClaimResult::Error => {
                failures += 1;
                if posts >= MAX_POSTS_PER_WINDOW {
                    let _ = jobs.store.update_claim_state(
                        "mysterium",
                        &ClaimStateUpdate {
                            posts,
                            posts_window: &window_key,
                            failures,
                            paused: Some("failures"),
                            next_attempt_at: None,
                            notify_pending: Some("failures"),
                        },
                    );
                } else {
                    let next_at = (now + backoff_duration(failures, retry_after)).to_rfc3339();
                    let _ = jobs.store.update_claim_state(
                        "mysterium",
                        &ClaimStateUpdate {
                            posts,
                            posts_window: &window_key,
                            failures,
                            paused: None,
                            next_attempt_at: Some(&next_at),
                            notify_pending: None,
                        },
                    );
                }
            }
        }
    }

    Outcome::Success
}
