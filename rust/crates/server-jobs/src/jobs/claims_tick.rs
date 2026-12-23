//! Every-30-minute `ClaimsTick` job (`app/routers/claims.py:claims_tick`, `_auto_claim`,
//! `_attempt`, `_may_claim`, `_consented_config`, `_after_crash`).
//!
//! Safety invariants for money-moving claims:
//! 1. Serialized under a process-wide `claim_lock`; one service's error never stops others.
//! 2. Consent and login fingerprint are checked before `"status"` AND re-checked right
//!    before `"claim"` (`may_claim`). Clearing credentials or changing the login lapses
//!    consent immediately and sends nothing.
//! 3. Before sending `"claim"`, `posts + 1` and a crash-safe `hold_until` are persisted in
//!    `claim_state`, so a timeout, crash, or restart between send and store NEVER sends a
//!    second claim in the same window.
//! 4. Unknown/ambiguous outcomes stay `"unknown"` (never fabricated as `"claimed"` or
//!    `"not_due"`), and `"captcha"` / `"auth"` pause immediately without retrying.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use cashpilot_collectors_live::{
    ClaimOutcome as LiveClaimOutcome, ClaimResult as LiveClaimResult, MysteriumClaimAdapter,
    collector_kwargs, has_credentials, login_changed, login_fingerprint, login_gone_reason,
};
use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_scheduler::Outcome;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::{TransactionBehavior, params};
use serde_json::{Value, json};

use crate::ServerJobs;
use crate::notify::{background_locale, device_masks, push_alert, translate};

/// Maximum claim POSTs allowed per reward window (`app/claims.py:MAX_POSTS_PER_WINDOW`).
pub const MAX_POSTS_PER_WINDOW: i64 = 3;
/// Crash-safe hold window persisted BEFORE sending a claim POST so a crash/timeout/restart
/// between send and store never double-sends in the same window.
pub const PRE_SEND_HOLD_HOURS: i64 = 24;

/// Single process-wide lock serializing claim attempts across services (`app/routers/claims.py:claim_lock`).
pub fn claim_lock() -> Arc<tokio::sync::Mutex<()>> {
    static LOCK: OnceLock<Arc<tokio::sync::Mutex<()>>> = OnceLock::new();
    LOCK.get_or_init(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Action sent to a provider claim adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimAction {
    Status,
    Claim,
}

/// Normalized adapter outcome for `ClaimsTick`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimStepOutcome {
    pub result: String,
    pub amount: Option<f64>,
    pub currency: Option<String>,
    pub detail: String,
    pub posts: Option<i64>,
    pub retry_after_secs: Option<i64>,
}

pub type ClaimAdapterFuture = Pin<Box<dyn Future<Output = ClaimStepOutcome> + Send>>;

/// Pluggable claim adapter boundary (uses `MysteriumClaimAdapter` in production,
/// injectable in tests to simulate timeouts, crashes, mid-flight consent revocation, etc.).
pub trait ClaimAdapterRunner: Send + Sync {
    fn run(
        &self,
        slug: String,
        action: ClaimAction,
        config: BTreeMap<String, String>,
    ) -> ClaimAdapterFuture;
}

struct LiveClaimAdapterRunner {
    jobs: ServerJobs,
}

impl ClaimAdapterRunner for LiveClaimAdapterRunner {
    fn run(
        &self,
        slug: String,
        action: ClaimAction,
        config: BTreeMap<String, String>,
    ) -> ClaimAdapterFuture {
        let client = self.jobs.client.clone();
        let overrides = self.jobs.overrides.clone();
        Box::pin(async move {
            let outcome: LiveClaimOutcome = match slug.as_str() {
                "mysterium" => {
                    let (kwargs, missing) = collector_kwargs("mysterium", &config);
                    if !missing.is_empty() {
                        LiveClaimOutcome::new(LiveClaimResult::Error)
                            .with_detail("missing_credentials")
                    } else {
                        let email = kwargs.get("email").cloned().unwrap_or_default();
                        let password = kwargs.get("password").cloned().unwrap_or_default();
                        let adapter = MysteriumClaimAdapter::new(email, password);
                        match action {
                            ClaimAction::Status => adapter.status(&client, &overrides).await,
                            ClaimAction::Claim => adapter.claim(&client, &overrides).await,
                        }
                    }
                }
                _ => {
                    LiveClaimOutcome::new(LiveClaimResult::Error).with_detail("unsupported_adapter")
                }
            };
            ClaimStepOutcome {
                result: outcome.result.as_str().to_owned(),
                amount: outcome.amount,
                currency: outcome.currency.map(str::to_owned),
                detail: outcome.detail,
                posts: outcome.posts.map(i64::from),
                retry_after_secs: outcome.retry_after.map(|v| v.max(0.0) as i64),
            }
        })
    }
}

#[derive(Debug, Clone)]
struct ClaimStateRow {
    slug: String,
    auto_enabled: bool,
    enabled_at: Option<String>,
    paused: Option<String>,
    failures: i64,
    posts: i64,
    posts_window: Option<String>,
    next_attempt_at: Option<String>,
    hold_until: Option<String>,
    notify_pending: Option<String>,
    login_fp: Option<String>,
}

fn load_claim_states(jobs: &ServerJobs) -> Result<Vec<ClaimStateRow>, String> {
    jobs.store
        .with_connection(|conn| -> rusqlite::Result<Vec<ClaimStateRow>> {
            let mut stmt = conn.prepare(
                "SELECT slug, auto_enabled, enabled_at, paused, failures, posts, posts_window,
                        next_attempt_at, hold_until, notify_pending, login_fp
                 FROM claim_state
                 WHERE auto_enabled = 1
                 ORDER BY slug",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(ClaimStateRow {
                    slug: r.get(0)?,
                    auto_enabled: r.get::<_, i64>(1)? != 0,
                    enabled_at: r.get(2)?,
                    paused: r.get(3)?,
                    failures: r.get(4)?,
                    posts: r.get(5)?,
                    posts_window: r.get(6)?,
                    next_attempt_at: r.get(7)?,
                    hold_until: r.get(8)?,
                    notify_pending: r.get(9)?,
                    login_fp: r.get(10)?,
                })
            })?;
            rows.collect()
        })
        .map_err(|e| e.to_string())
}

fn load_claim_state(jobs: &ServerJobs, slug: &str) -> Result<Option<ClaimStateRow>, String> {
    jobs.store
        .with_connection(|conn| -> rusqlite::Result<Option<ClaimStateRow>> {
            let mut stmt = conn.prepare(
                "SELECT slug, auto_enabled, enabled_at, paused, failures, posts, posts_window,
                        next_attempt_at, hold_until, notify_pending, login_fp
                 FROM claim_state
                 WHERE slug = ?1",
            )?;
            let mut rows = stmt.query_map([slug], |r| {
                Ok(ClaimStateRow {
                    slug: r.get(0)?,
                    auto_enabled: r.get::<_, i64>(1)? != 0,
                    enabled_at: r.get(2)?,
                    paused: r.get(3)?,
                    failures: r.get(4)?,
                    posts: r.get(5)?,
                    posts_window: r.get(6)?,
                    next_attempt_at: r.get(7)?,
                    hold_until: r.get(8)?,
                    notify_pending: r.get(9)?,
                    login_fp: r.get(10)?,
                })
            })?;
            match rows.next() {
                Some(Ok(row)) => Ok(Some(row)),
                Some(Err(e)) => Err(e),
                None => Ok(None),
            }
        })
        .map_err(|e| e.to_string())
}

fn is_held(state: &ClaimStateRow, now: DateTime<Utc>) -> bool {
    state
        .hold_until
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .is_some_and(|dt| dt.with_timezone(&Utc) > now)
}

fn is_ready(state: &ClaimStateRow, now: DateTime<Utc>) -> bool {
    if !state.auto_enabled || state.paused.is_some() || is_held(state, now) {
        return false;
    }
    if let Some(next_str) = state.next_attempt_at.as_deref()
        && let Ok(next_dt) = DateTime::parse_from_rfc3339(next_str)
        && next_dt.with_timezone(&Utc) > now
    {
        return false;
    }
    true
}

fn window_key(now: DateTime<Utc>) -> String {
    now.date_naive().to_string()
}

/// Conditional consent lapse in one `BEGIN IMMEDIATE` transaction (`app/routers/claims.py:_consent_lapsed`).
///
/// Only switches off the exact consent that was judged (`enabled_at IS expected_enabled_at`),
/// so a fresh consent granted meanwhile survives untouched.
pub fn lapse_consent(
    jobs: &ServerJobs,
    slug: &str,
    reason: &str,
    expected_enabled_at: Option<&str>,
    now: DateTime<Utc>,
) -> Result<bool, String> {
    let res = jobs
        .store
        .with_connection_mut(|conn| -> rusqlite::Result<bool> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = tx.execute(
                "UPDATE claim_state
                 SET auto_enabled = 0, paused = NULL, next_attempt_at = NULL,
                     notify_pending = NULL, updated_at = datetime('now')
                 WHERE slug = ?1 AND auto_enabled = 1 AND enabled_at IS ?2",
                params![slug, expected_enabled_at],
            )?;
            if updated == 0 {
                tx.commit()?;
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO claim_log (slug, at, trigger, result, detail)
                 VALUES (?1, ?2, 'system', 'turned_off', ?3)",
                params![slug, now.to_rfc3339(), reason],
            )?;
            let has_audit: i64 = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'audit_log')",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if has_audit == 1 {
                let _ = tx.execute(
                    "INSERT INTO audit_log (action, target, outcome, detail, created_at)
                     VALUES ('reward_auto_off', ?1, 'not_offered', ?2, ?3)",
                    params![slug, reason, now.to_rfc3339()],
                );
            }
            tx.commit()?;
            Ok(true)
        })
        .map_err(|e| e.to_string());
    if let Err(err) = &res {
        eprintln!("ClaimsTick: failed to lapse consent for {slug} ({reason}): {err}");
    }
    res
}

fn load_config_and_unreadable(
    jobs: &ServerJobs,
) -> Result<(BTreeMap<String, String>, BTreeSet<String>), String> {
    let fernet = jobs.store.fernet();
    jobs.store
        .with_connection(
            |conn| -> rusqlite::Result<(BTreeMap<String, String>, BTreeSet<String>)> {
                let mut config = BTreeMap::new();
                let mut unreadable = BTreeSet::new();
                let mut stmt = conn.prepare("SELECT key, value FROM config")?;
                let rows =
                    stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                for row in rows {
                    let (k, raw) = row?;
                    if raw.starts_with("enc:") {
                        match fernet.decrypt_value(&raw) {
                            Ok(plain) => {
                                config.insert(k, plain);
                            }
                            Err(_) => {
                                unreadable.insert(k);
                            }
                        }
                    } else {
                        config.insert(k, raw);
                    }
                }
                Ok((config, unreadable))
            },
        )
        .map_err(|e| e.to_string())
}

fn consented_config(
    jobs: &ServerJobs,
    slug: &str,
    state: &ClaimStateRow,
    now: DateTime<Utc>,
) -> Option<BTreeMap<String, String>> {
    let (config, unreadable) = match load_config_and_unreadable(jobs) {
        Ok(pair) => pair,
        Err(err) => {
            eprintln!("ClaimsTick: failed to read config for {slug}: {err}");
            return None;
        }
    };
    if let Some(reason) = login_gone_reason(slug, state.login_fp.as_deref(), &config, &unreadable) {
        let _ = lapse_consent(jobs, slug, reason, state.enabled_at.as_deref(), now);
        return None;
    }
    if !has_credentials(slug, &config) {
        // Missing only because a `{slug}_*` credential could not be decrypted:
        // do not lapse as removed by owner, and never send a claim.
        eprintln!("ClaimsTick: credentials for {slug} could not be decrypted; skipping claim");
        return None;
    }
    if login_changed(slug, state.login_fp.as_deref(), &config) {
        let _ = lapse_consent(
            jobs,
            slug,
            "login_changed",
            state.enabled_at.as_deref(),
            now,
        );
        return None;
    }
    Some(config)
}

fn already_claimed_in_window(
    jobs: &ServerJobs,
    slug: &str,
    window: &str,
    login_fp: Option<&str>,
) -> bool {
    let prefix = format!("{window}%");
    jobs.store
        .with_connection(|conn| -> rusqlite::Result<bool> {
            let count: i64 = match login_fp {
                Some(fp) => conn.query_row(
                    "SELECT COUNT(*) FROM claim_log
                     WHERE slug = ?1 AND result = 'claimed' AND at LIKE ?2
                       AND (login_fp = ?3 OR login_fp IS NULL)",
                    params![slug, prefix, fp],
                    |r| r.get(0),
                )?,
                None => conn.query_row(
                    "SELECT COUNT(*) FROM claim_log
                     WHERE slug = ?1 AND result = 'claimed' AND at LIKE ?2",
                    params![slug, prefix],
                    |r| r.get(0),
                )?,
            };
            Ok(count > 0)
        })
        .unwrap_or(false)
}

fn record_claim_log(
    jobs: &ServerJobs,
    slug: &str,
    now: DateTime<Utc>,
    result: &str,
    amount: Option<f64>,
    currency: Option<&str>,
    detail: &str,
    login_fp: Option<&str>,
) {
    let _ = jobs.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO claim_log (slug, at, trigger, result, amount, currency, detail, login_fp)
             VALUES (?1, ?2, 'auto', ?3, ?4, ?5, ?6, ?7)",
            params![
                slug,
                now.to_rfc3339(),
                result,
                amount,
                currency,
                detail,
                login_fp
            ],
        )
    });
}

async fn deliver_claim_event(
    jobs: &ServerJobs,
    slug: &str,
    event: &str,
    now: DateTime<Utc>,
    locale: &str,
) {
    if !matches!(event, "claimed" | "captcha" | "auth" | "failures") {
        let store = jobs.store.clone();
        let slug_c = slug.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            store.with_connection(|c| {
                c.execute(
                    "UPDATE claim_state SET notify_pending = NULL WHERE slug = ?1",
                    [slug_c],
                )
            })
        })
        .await;
        return;
    }
    let name = jobs
        .catalog
        .get(slug)
        .and_then(|s| s.data().get("name").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .unwrap_or(slug)
        .to_owned();
    let (title, body) = if event == "claimed" {
        (
            translate(
                locale,
                "claims.push.claimed_title",
                &[("name", json!(name))],
            ),
            translate(locale, "claims.push.claimed", &[("name", json!(name))]),
        )
    } else {
        (
            translate(
                locale,
                "claims.push.needs_you_title",
                &[("name", json!(name))],
            ),
            translate(
                locale,
                &format!("claims.push.{event}"),
                &[("name", json!(name))],
            ),
        )
    };
    let subject = format!("{slug}:{event}");
    let alert_id = {
        let store = jobs.store.clone();
        let catalog = jobs.catalog.clone();
        let subj = subject.clone();
        let msg = body.clone();
        tokio::task::spawn_blocking(move || {
            let masks = device_masks(&catalog, None);
            store
                .with_connection_mut(|conn| {
                    let mut ns = NotificationStore::new(conn, &masks)?;
                    ns.record_alert(&StoreAlert::new("claim", &subj, &msg), now)
                })
                .ok()
                .flatten()
        })
        .await
        .ok()
        .flatten()
    };
    let delivered = match alert_id {
        Some(id) => push_alert(jobs, "claim", &subject, &title, &body, id, None, now).await,
        None => true,
    };
    if delivered {
        let store = jobs.store.clone();
        let slug_c = slug.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            store.with_connection(|c| {
                c.execute(
                    "UPDATE claim_state SET notify_pending = NULL WHERE slug = ?1",
                    [slug_c],
                )
            })
        })
        .await;
    }
}

async fn attempt_one(
    jobs: &ServerJobs,
    slug: &str,
    now: DateTime<Utc>,
    runner: &dyn ClaimAdapterRunner,
) -> Option<String> {
    let state = {
        let jobs_c = jobs.clone();
        let slug_c = slug.to_owned();
        tokio::task::spawn_blocking(move || load_claim_state(&jobs_c, &slug_c))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()?
    };
    if !is_ready(&state, now) {
        return None;
    }

    let config = {
        let jobs_c = jobs.clone();
        let slug_c = slug.to_owned();
        let st = state.clone();
        tokio::task::spawn_blocking(move || consented_config(&jobs_c, &slug_c, &st, now))
            .await
            .ok()
            .flatten()?
    };

    let window = window_key(now);
    let fp = login_fingerprint(slug, &config);
    let already_done = {
        let jobs_c = jobs.clone();
        let slug_c = slug.to_owned();
        let win = window.clone();
        let fp_c = fp.clone();
        tokio::task::spawn_blocking(move || {
            already_claimed_in_window(&jobs_c, &slug_c, &win, fp_c.as_deref())
        })
        .await
        .unwrap_or(false)
    };
    if already_done {
        let next_at = (now + ChronoDuration::hours(24)).to_rfc3339();
        let store = jobs.store.clone();
        let slug_c = slug.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            store.with_connection(|c| {
                c.execute(
                    "UPDATE claim_state SET next_attempt_at = ?1, updated_at = datetime('now') WHERE slug = ?2",
                    params![next_at, slug_c],
                )
            })
        })
        .await;
        return None;
    }

    let mut posts = if state.posts_window.as_deref() == Some(window.as_str()) {
        state.posts
    } else {
        0
    };
    let mut failures = state.failures;
    if posts >= MAX_POSTS_PER_WINDOW {
        let store = jobs.store.clone();
        let slug_c = slug.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            store.with_connection(|c| {
                c.execute(
                    "UPDATE claim_state
                     SET paused = 'failures', next_attempt_at = NULL, notify_pending = 'failures',
                         updated_at = datetime('now')
                     WHERE slug = ?1",
                    [slug_c],
                )
            })
        })
        .await;
        return Some("failures".to_owned());
    }

    // 1. Read provider status.
    let status_out = runner
        .run(slug.to_owned(), ClaimAction::Status, config.clone())
        .await;
    let final_outcome = if status_out.result == "due" {
        // 2. Re-check consent, pause, hold, and credentials RIGHT BEFORE sending claim (`_may_claim`).
        let recheck = {
            let jobs_c = jobs.clone();
            let slug_c = slug.to_owned();
            let win = window.clone();
            tokio::task::spawn_blocking(move || -> Option<BTreeMap<String, String>> {
                let fresh = load_claim_state(&jobs_c, &slug_c).ok().flatten()?;
                if !fresh.auto_enabled || fresh.paused.is_some() || is_held(&fresh, now) {
                    return None;
                }
                let cfg = consented_config(&jobs_c, &slug_c, &fresh, now)?;
                let fp_now = login_fingerprint(&slug_c, &cfg);
                if already_claimed_in_window(&jobs_c, &slug_c, &win, fp_now.as_deref()) {
                    return None;
                }
                Some(cfg)
            })
            .await
            .ok()
            .flatten()
        };
        let Some(fresh_config) = recheck else {
            return None;
        };

        // 3. Persist posts + 1 and crash-safe `hold_until` BEFORE sending POST /claim so a
        //    crash, timeout, or restart between send and store NEVER sends a second claim.
        let pre_send_posts = posts + 1;
        let hold_until = (now + ChronoDuration::hours(PRE_SEND_HOLD_HOURS)).to_rfc3339();
        let persist_res = {
            let store = jobs.store.clone();
            let slug_c = slug.to_owned();
            let win = window.clone();
            let hold = hold_until.clone();
            tokio::task::spawn_blocking(move || {
                store
                    .with_connection(|c| {
                        c.execute(
                            "UPDATE claim_state
                             SET posts = ?1, posts_window = ?2, hold_until = ?3, updated_at = datetime('now')
                             WHERE slug = ?4",
                            params![pre_send_posts, win, hold, slug_c],
                        )
                    })
                    .map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r)
        };
        if let Err(err) = persist_res {
            eprintln!("ClaimsTick: failed to persist pre-send hold for {slug}: {err}");
            return None;
        }
        posts = pre_send_posts;

        let claim_out = runner
            .run(slug.to_owned(), ClaimAction::Claim, fresh_config.clone())
            .await;
        let normalized_result = if claim_out.result == "due" {
            "not_due".to_owned()
        } else {
            claim_out.result.clone()
        };
        if let Some(delta) = claim_out.posts
            && delta > 1
        {
            posts = posts.saturating_add(delta - 1);
        }
        let fp_after = login_fingerprint(slug, &fresh_config);
        let jobs_c = jobs.clone();
        let slug_c = slug.to_owned();
        let res_c = normalized_result.clone();
        let detail_c = claim_out.detail.clone();
        let amount = if normalized_result == "claimed" {
            claim_out.amount
        } else {
            None
        };
        let currency = if normalized_result == "claimed" {
            claim_out.currency.clone()
        } else {
            None
        };
        let _ = tokio::task::spawn_blocking(move || {
            record_claim_log(
                &jobs_c,
                &slug_c,
                now,
                &res_c,
                amount,
                currency.as_deref(),
                &detail_c,
                fp_after.as_deref(),
            );
        })
        .await;

        ClaimStepOutcome {
            result: normalized_result,
            ..claim_out
        }
    } else {
        if matches!(
            status_out.result.as_str(),
            "captcha" | "auth" | "rate_limited" | "error" | "unknown"
        ) {
            let jobs_c = jobs.clone();
            let slug_c = slug.to_owned();
            let res_c = status_out.result.clone();
            let detail_c = status_out.detail.clone();
            let fp_c = fp.clone();
            let _ = tokio::task::spawn_blocking(move || {
                record_claim_log(
                    &jobs_c,
                    &slug_c,
                    now,
                    &res_c,
                    None,
                    None,
                    &detail_c,
                    fp_c.as_deref(),
                );
            })
            .await;
        }
        status_out
    };

    // 4. Transition durable state according to the outcome.
    let (paused, next_attempt_at, hold_until, event): (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = match final_outcome.result.as_str() {
        "claimed" => (
            None,
            Some((now + ChronoDuration::hours(24)).to_rfc3339()),
            None,
            Some("claimed".to_owned()),
        ),
        "not_due" => (
            None,
            Some((now + ChronoDuration::hours(6)).to_rfc3339()),
            None,
            None,
        ),
        "captcha" | "auth" => (
            Some(final_outcome.result.clone()),
            None,
            None,
            Some(final_outcome.result.clone()),
        ),
        "unknown" => {
            // Unknown outcome stays unknown AND keeps the crash-safe hold so it is never
            // automatically retried and double-sent in the same window.
            failures += 1;
            (
                None,
                None,
                Some((now + ChronoDuration::hours(PRE_SEND_HOLD_HOURS)).to_rfc3339()),
                None,
            )
        }
        _ => {
            failures += 1;
            if posts >= MAX_POSTS_PER_WINDOW {
                (
                    Some("failures".to_owned()),
                    None,
                    None,
                    Some("failures".to_owned()),
                )
            } else {
                let wait_secs = final_outcome
                    .retry_after_secs
                    .unwrap_or_else(|| (1800 * (1i64 << failures.clamp(0, 4))).min(6 * 3600));
                (
                    None,
                    Some((now + ChronoDuration::seconds(wait_secs)).to_rfc3339()),
                    None,
                    None,
                )
            }
        }
    };
    if matches!(final_outcome.result.as_str(), "claimed" | "not_due") {
        failures = 0;
    }

    let store = jobs.store.clone();
    let slug_c = slug.to_owned();
    let win = window.clone();
    let event_c = event.clone();
    let _ = tokio::task::spawn_blocking(move || {
        store.with_connection(|c| {
            c.execute(
                "UPDATE claim_state
                 SET posts = ?1, posts_window = ?2, failures = ?3,
                     paused = ?4, next_attempt_at = ?5, hold_until = ?6,
                     notify_pending = COALESCE(?7, notify_pending),
                     updated_at = datetime('now')
                 WHERE slug = ?8",
                params![
                    posts,
                    win,
                    failures,
                    paused,
                    next_attempt_at,
                    hold_until,
                    event_c,
                    slug_c
                ],
            )
        })
    })
    .await;

    event
}

/// Job: `ClaimsTick` (`app/routers/claims.py:claims_tick`).
pub async fn run_claims_tick(jobs: &ServerJobs) -> Outcome {
    let runner = LiveClaimAdapterRunner { jobs: jobs.clone() };
    run_claims_tick_with(jobs, Utc::now(), &runner).await
}

/// Deterministic entry point for tests with an injectable claim adapter.
pub async fn run_claims_tick_with(
    jobs: &ServerJobs,
    now: DateTime<Utc>,
    runner: &dyn ClaimAdapterRunner,
) -> Outcome {
    let rows = {
        let jobs_c = jobs.clone();
        tokio::task::spawn_blocking(move || load_claim_states(&jobs_c))
            .await
            .ok()
            .and_then(Result::ok)
    };
    let Some(rows) = rows else {
        eprintln!("ClaimsTick: failed to load claim_state");
        return Outcome::Failed;
    };

    let locale = background_locale(jobs);
    let lock = claim_lock();
    for row in rows {
        if let Some(pending) = row.notify_pending.as_deref().filter(|s| !s.is_empty()) {
            deliver_claim_event(jobs, &row.slug, pending, now, &locale).await;
        }
        if !is_ready(&row, now) {
            continue;
        }
        let event = {
            let _guard = lock.lock().await;
            attempt_one(jobs, &row.slug, now, runner).await
        };
        if let Some(ev) = event {
            deliver_claim_event(jobs, &row.slug, &ev, now, &locale).await;
        }
    }
    Outcome::Success
}
