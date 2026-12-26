//! Every-30-minute `ClaimsTick` job (`app/routers/claims.py:claims_tick`, `_auto_claim`,
//! `_attempt`, `_may_claim`, `_consented_config`, `_after_crash`).
//!
//! All window, mark, backoff, jitter, clock-skew, offer, and reminder-closing rules
//! delegate directly to `cashpilot_claims_api` (`schedule`, `rewards`, `reminders`)
//! and `crate::reward_snapshot` so the rewards page and the background job share one
//! source of truth.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use cashpilot_catalog::Overlay;
use cashpilot_claims_api::{
    reminders::{self, State as ObligationState},
    rewards::{self, Observation},
    schedule::{COOLDOWN, Window, hold_until as schedule_hold_until, iso, provider_wait},
};
use cashpilot_collectors_live::{
    ClaimOutcome as LiveClaimOutcome, ClaimResult as LiveClaimResult, MysteriumClaimAdapter,
    collector_kwargs, has_credentials, login_changed, login_fingerprint, login_gone_reason,
};
use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_scheduler::Outcome;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};

use crate::ServerJobs;
use crate::notify::{background_locale, device_masks, push_alert, translate};
use crate::reward_snapshot::{Accounts, build_reward_snapshot};

/// Maximum claim POSTs allowed per reward window (`app/claims.py:MAX_POSTS_PER_WINDOW`).
pub const MAX_POSTS_PER_WINDOW: i64 = 3;
/// Crash-safe hold window persisted BEFORE sending a claim POST so a crash, timeout,
/// or restart between send and store never double-sends in the same window.
/// While this hold is active, the manual Claim button also answers 409 (held) until
/// the hold expires so a manual click cannot double-send after an uncertain crash.
pub const PRE_SEND_HOLD_HOURS: i64 = 24;

/// Shared per-database lock serializing claim actions across the HTTP buttons
/// (`reward_routes`) and the scheduled `ClaimsTick` job (`routers/claims.py:claim_lock`).
/// Keyed by `store.db_path()` so every route and job on the same server shares
/// one lock while independent test stores never contend on each other.
pub fn claim_lock(store: &cashpilot_store_server::ServerStore) -> Arc<tokio::sync::Mutex<()>> {
    let Some(path) = store.db_path() else {
        return Arc::new(tokio::sync::Mutex::new(()));
    };
    static LOCKS: OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<std::path::PathBuf, Arc<tokio::sync::Mutex<()>>>,
        >,
    > = OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(path.to_path_buf())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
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
    pub retry_after_secs: Option<f64>,
}

pub type ClaimAdapterFuture = Pin<Box<dyn Future<Output = ClaimStepOutcome> + Send>>;

/// Pluggable claim adapter boundary (uses `MysteriumClaimAdapter` in production,
/// injectable in tests to count POSTs or simulate timeouts, crashes, and races).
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
                retry_after_secs: outcome.retry_after,
            }
        })
    }
}

fn random_fraction() -> f64 {
    let state = std::collections::hash_map::RandomState::new();
    let mut hasher = state.build_hasher();
    hasher.write_u64(Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64);
    let bits = hasher.finish();
    (bits as f64) / (u64::MAX as f64 + 1.0)
}

fn is_failed_result(result: &str) -> bool {
    matches!(result, "captcha" | "rate_limited" | "auth" | "error")
}

fn row_auto_enabled(row: &Value) -> bool {
    row["auto_enabled"] == true || row["auto_enabled"].as_i64() == Some(1)
}

fn row_paused(row: &Value) -> Option<&str> {
    row["paused"].as_str().filter(|s| !s.is_empty())
}

fn row_enabled_at(row: &Value) -> Option<String> {
    row["enabled_at"].as_str().map(str::to_owned)
}

fn ready(row: &Value, now: DateTime<Utc>, window: Window) -> bool {
    if !row_auto_enabled(row) || row_paused(row).is_some() {
        return false;
    }
    window.next_try(now, row).is_none()
}

/// Conditionally switch off auto-claim in ONE `BEGIN IMMEDIATE` transaction if and only
/// if the stored consent still matches `expected_enabled_at` (`routers/claims.py:_consent_lapsed`).
/// Writes both `claim_log` (`turned_off`) and `audit_events` (`reward_auto_off`).
pub fn lapse_consent(
    jobs: &ServerJobs,
    slug: &str,
    reason: &str,
    expected_enabled_at: Option<&str>,
    now: DateTime<Utc>,
) -> Result<bool, String> {
    jobs.store
        .with_connection_mut(|conn| -> rusqlite::Result<bool> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "UPDATE claim_state
                 SET auto_enabled = 0, next_attempt_at = NULL, updated_at = datetime('now')
                 WHERE slug = ?1 AND auto_enabled = 1 AND enabled_at IS ?2",
                params![slug, expected_enabled_at],
            )?;
            if changed == 0 {
                tx.commit()?;
                return Ok(false);
            }
            let at = iso(now);
            tx.execute(
                "INSERT INTO claim_log (slug, at, trigger, result, detail)
                 VALUES (?1, ?2, 'system', 'turned_off', ?3)",
                params![slug, at, rewards::scrub(reason)],
            )?;
            tx.execute(
                "INSERT INTO audit_events (action, target, outcome, detail)
                 VALUES ('reward_auto_off', ?1, 'not_offered', ?2)",
                params![slug, rewards::scrub(reason)],
            )?;
            tx.commit()?;
            Ok(true)
        })
        .map_err(|e| {
            eprintln!("ClaimsTick: failed to lapse consent for {slug}: {e}");
            e.to_string()
        })
}

fn load_claim_snapshot(
    jobs: &ServerJobs,
    now: DateTime<Utc>,
    locale: &str,
) -> Result<
    (
        cashpilot_claims_api::Scene,
        Accounts,
        cashpilot_store_server::store::ConfigSnapshot,
    ),
    String,
> {
    let overlay = Overlay::from_bytes(
        locale,
        cashpilot_bundled_assets::catalog_overlay_yml(locale),
    );
    let rejected = BTreeSet::new();
    // Read config and claim_state in ONE SQLite read transaction so a concurrent login
    // update + fresh consent cannot be torn across two separate reads.
    jobs.store
        .with_connection_mut(|conn| -> rusqlite::Result<_> {
            let tx = conn.transaction()?;
            let settings = jobs.store.config_snapshot_in(&tx)?;
            let (scene, accounts) = build_reward_snapshot(
                &tx,
                &settings,
                &jobs.catalog,
                &overlay,
                &jobs.rates,
                now,
                false,
                &rejected,
            )?;
            Ok((scene, accounts, settings))
        })
        .map_err(|e| {
            eprintln!("ClaimsTick: could not build reward snapshot: {e}");
            e.to_string()
        })
}

#[derive(Debug, Clone)]
struct EligibleItem {
    slug: String,
    name: String,
    url: String,
    reward: Value,
}

/// Port of `app/routers/claims.py:items` for the scheduler: evaluates catalog offers,
/// in-use/unknown eligibility, and saved credentials, lapsing any disqualified consent
/// and returning only services with `auto_enabled = 1` that are currently offered.
fn list_eligible_items(
    jobs: &ServerJobs,
    now: DateTime<Utc>,
    locale: &str,
) -> Result<Vec<EligibleItem>, String> {
    let (scene, _accounts, settings) = load_claim_snapshot(jobs, now, locale)?;
    let config = &settings.values;
    let states = &scene.seed.claim_state;
    let mut listed = BTreeSet::new();
    let mut catalog_eligible = BTreeSet::new();
    let mut disqualified: BTreeMap<String, String> = BTreeMap::new();
    let mut eligible = Vec::new();

    for service in &scene.services {
        let Some(slug) = service["slug"].as_str() else {
            continue;
        };
        if matches!(
            service["status"].as_str(),
            Some("dead" | "dropped" | "broken")
        ) {
            continue;
        }
        let Some(reward) = rewards::reward(service) else {
            continue;
        };
        let static_obs = Observation {
            adapter: cashpilot_collectors_live::providers::has_claim_adapter(slug),
            account: Some(0),
            ..Default::default()
        };
        if let Some(reason) = rewards::unavailable(reward, &static_obs) {
            disqualified.insert(slug.to_owned(), reason.to_owned());
        } else {
            catalog_eligible.insert(slug.to_owned());
        }
        if !scene.facts.contains_key(slug) {
            continue;
        }
        listed.insert(slug.to_owned());
        let Some(mut state) = states.get(slug).cloned() else {
            continue;
        };
        if !row_auto_enabled(&state) {
            continue;
        }
        let stored_fp = state["login_fp"].as_str();
        if login_changed(slug, stored_fp, config) {
            let expected = row_enabled_at(&state);
            if lapse_consent(jobs, slug, "login_changed", expected.as_deref(), now)? {
                continue;
            }
            // Fresh consent given meanwhile: reload current row.
            let fresh = load_claim_snapshot(jobs, now, locale)?;
            let Some(new_row) = fresh.0.seed.claim_state.get(slug).cloned() else {
                continue;
            };
            state = new_row;
            if !row_auto_enabled(&state) {
                continue;
            }
        }
        let obs = scene.observations.get(slug).cloned().unwrap_or_default();
        if let Some(reason) = rewards::unavailable(reward, &obs) {
            if reason == "no_credentials" && obs.unreadable_login {
                // Unreadable secret is not owner-removed: keep consent, send nothing.
                continue;
            }
            let expected = row_enabled_at(&state);
            let _ = lapse_consent(jobs, slug, reason, expected.as_deref(), now)?;
            continue;
        }
        let name = service["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(slug)
            .to_owned();
        let url = reward["url"].as_str().unwrap_or_default().to_owned();
        eligible.push(EligibleItem {
            slug: slug.to_owned(),
            name,
            url,
            reward: reward.clone(),
        });
    }

    for (slug, state) in states {
        if !row_auto_enabled(state) || listed.contains(slug) {
            continue;
        }
        let expected = row_enabled_at(state);
        if !catalog_eligible.contains(slug) || !scene.unknown.contains(slug) {
            let reason = disqualified
                .get(slug)
                .map(String::as_str)
                .unwrap_or("not_listed");
            let _ = lapse_consent(jobs, slug, reason, expected.as_deref(), now)?;
        } else if let Some(reason) = login_gone_reason(
            slug,
            state["login_fp"].as_str(),
            config,
            &settings.unreadable_keys,
        ) {
            let _ = lapse_consent(jobs, slug, reason, expected.as_deref(), now)?;
        }
    }

    Ok(eligible)
}

fn check_consented_config(
    jobs: &ServerJobs,
    slug: &str,
    state: &Value,
    settings: &cashpilot_store_server::store::ConfigSnapshot,
    now: DateTime<Utc>,
) -> Result<Option<BTreeMap<String, String>>, String> {
    let config = &settings.values;
    let stored_fp = state["login_fp"].as_str();
    let expected = row_enabled_at(state);
    if let Some(reason) = login_gone_reason(slug, stored_fp, config, &settings.unreadable_keys) {
        let _ = lapse_consent(jobs, slug, reason, expected.as_deref(), now)?;
        return Ok(None);
    }
    if !has_credentials(slug, config) {
        // Credentials unreadable (not owner-removed): send nothing, keep consent.
        return Ok(None);
    }
    Ok(Some(config.clone()))
}

type MayClaimReady = (BTreeMap<String, String>, Value, String, Value);

fn check_may_claim(
    jobs: &ServerJobs,
    slug: &str,
    window: Window,
    now: DateTime<Utc>,
    locale: &str,
) -> Result<Option<MayClaimReady>, String> {
    let (scene, _accounts, settings) = load_claim_snapshot(jobs, now, locale)?;
    let Some(state) = scene.seed.claim_state.get(slug) else {
        return Ok(None);
    };
    if !row_auto_enabled(state)
        || row_paused(state).is_some()
        || schedule_hold_until(now, state).is_some()
    {
        return Ok(None);
    }
    let Some(config) = check_consented_config(jobs, slug, state, &settings, now)? else {
        return Ok(None);
    };
    // Re-verify catalog offer and in-use state right before POST.
    if !scene.facts.contains_key(slug) {
        return Ok(None);
    }
    let Some(service) = scene
        .services
        .iter()
        .find(|s| s["slug"].as_str() == Some(slug))
    else {
        return Ok(None);
    };
    let Some(reward) = rewards::reward(service) else {
        return Ok(None);
    };
    let obs = scene.observations.get(slug).cloned().unwrap_or_default();
    if rewards::unavailable(reward, &obs).is_some() {
        return Ok(None);
    }
    let marks = rewards::marks(&scene.seed.claim_log, slug, obs.account, now);
    if window.satisfied(now, marks.satisfied) {
        return Ok(None);
    }
    let win_key = window.key(now, marks.satisfied);
    Ok(Some((config, state.clone(), win_key, service.clone())))
}

fn store_status_in_tx(
    tx: &rusqlite::Transaction<'_>,
    slug: &str,
    outcome: &ClaimStepOutcome,
    now: DateTime<Utc>,
    login_fp: Option<&str>,
) -> rusqlite::Result<()> {
    let at = iso(now);
    if outcome.result == "due" {
        tx.execute(
            "UPDATE claim_state
             SET status_due = 1, status_amount = ?2, status_currency = ?3,
                 status_at = ?4, status_fp = ?5, updated_at = datetime('now')
             WHERE slug = ?1",
            params![slug, outcome.amount, outcome.currency, at, login_fp],
        )?;
    } else if matches!(outcome.result.as_str(), "not_due" | "claimed") {
        tx.execute(
            "UPDATE claim_state
             SET status_due = 0, status_amount = NULL, status_currency = NULL,
                 status_at = ?2, status_fp = ?3, updated_at = datetime('now')
             WHERE slug = ?1",
            params![slug, at, login_fp],
        )?;
    }
    Ok(())
}

fn close_claim_reminders_in_tx(
    tx: &rusqlite::Transaction<'_>,
    slug: &str,
    service: &Value,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    let mut state: ObligationState = BTreeMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT slug, rule, done_for, done_at, snoozed_until, muted, anchor_at, anchor_censored, updated_by
             FROM obligation_state WHERE slug = ?1",
        )?;
        let rows = stmt.query_map([slug], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, i64>(5).unwrap_or(0) != 0,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, i64>(7).unwrap_or(0) != 0,
                r.get::<_, Option<i64>>(8)?,
            ))
        })?;
        for row in rows {
            let (s, rule, done_for, done_at, snoozed, muted, anchor_at, anchor_censored, upd) =
                row?;
            state.entry(s).or_default().insert(
                rule,
                json!({
                    "done_for": done_for.unwrap_or_default(),
                    "done_at": done_at,
                    "snoozed_until": snoozed,
                    "muted": muted,
                    "anchor_at": anchor_at,
                    "anchor_censored": anchor_censored,
                    "updated_by": upd,
                }),
            );
        }
    }
    let before = state.clone();
    reminders::close_claim(&mut state, service, now.date_naive(), None);
    if let Some(rules) = state.get(slug) {
        for (rule_id, row) in rules {
            if before.get(slug).and_then(|m| m.get(rule_id)) == Some(row) {
                continue;
            }
            let done_for = row["done_for"].as_str().unwrap_or_default();
            let done_at = row["done_at"].as_str();
            let updated_by = row["updated_by"].as_i64();
            tx.execute(
                "INSERT INTO obligation_state (slug, rule, done_for, done_at, updated_by, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, datetime('now'))
                 ON CONFLICT(slug, rule) DO UPDATE SET
                   done_for = excluded.done_for,
                   done_at = excluded.done_at,
                   updated_by = excluded.updated_by,
                   updated_at = datetime('now')",
                params![slug, rule_id, done_for, done_at, updated_by],
            )?;
        }
    }
    Ok(())
}

fn after_crash(
    jobs: &ServerJobs,
    slug: &str,
    window: Window,
    now: DateTime<Utc>,
    jitter: f64,
) -> Result<(), String> {
    jobs.store
        .with_connection_mut(|conn| -> rusqlite::Result<()> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let failures: i64 = tx
                .query_row(
                    "SELECT COALESCE(failures, 0) FROM claim_state WHERE slug = ?1",
                    [slug],
                    |r| r.get(0),
                )
                .unwrap_or(0)
                + 1;
            let next_at = window
                .next_attempt(now, "error", failures as u32, 0.0, jitter)
                .map(iso);
            tx.execute(
                "UPDATE claim_state
                 SET failures = ?2, next_attempt_at = ?3, updated_at = datetime('now')
                 WHERE slug = ?1",
                params![slug, failures, next_at],
            )?;
            tx.commit()
        })
        .map_err(|e| {
            eprintln!("ClaimsTick: could not persist backoff after error for {slug}: {e}");
            e.to_string()
        })
}

async fn notify_claim_event(
    jobs: &ServerJobs,
    item: &EligibleItem,
    event: &str,
    locale: &str,
    now: DateTime<Utc>,
) -> bool {
    let (title, body) = if event == "claimed" {
        (
            translate(
                locale,
                "claims.push.claimed_title",
                &[("name", json!(&item.name))],
            ),
            translate(
                locale,
                "claims.push.claimed",
                &[("name", json!(&item.name))],
            ),
        )
    } else {
        let key = format!("claims.push.{event}");
        let mut msg = translate(locale, &key, &[("name", json!(&item.name))]);
        if !item.url.is_empty() {
            msg = format!("{msg}\n{}", item.url);
        }
        (
            translate(
                locale,
                "claims.push.needs_you_title",
                &[("name", json!(&item.name))],
            ),
            msg,
        )
    };
    let subject = format!("{}:{event}", item.slug);
    let record_res: Result<Option<i64>, String> = {
        let store = jobs.store.clone();
        let catalog = jobs.catalog.clone();
        let subj = subject.clone();
        let msg = body.clone();
        tokio::task::spawn_blocking(move || {
            let masks = device_masks(&catalog, None);
            store
                .with_connection_mut(|conn| -> Result<Option<i64>, String> {
                    let mut ns = NotificationStore::new(conn, &masks).map_err(|e| e.to_string())?;
                    let mut alert = StoreAlert::new("claim", &subj, &msg);
                    alert.cooldown_hours = 1;
                    ns.record_alert(&alert, now).map_err(|e| e.to_string())
                })
                .map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r)
    };
    let alert_id = match record_res {
        Ok(Some(id)) => id,
        Ok(None) => return true, // Already pushed in the last hour.
        Err(err) => {
            eprintln!(
                "ClaimsTick: could not record alert for {}: {err}",
                item.slug
            );
            return false;
        }
    };
    if !push_alert(jobs, "claim", &subject, &title, &body, alert_id, None, now).await {
        return false;
    }
    let store = jobs.store.clone();
    let catalog = jobs.catalog.clone();
    let ack_res: Result<(), String> = tokio::task::spawn_blocking(move || {
        let masks = device_masks(&catalog, None);
        store
            .with_connection_mut(|conn| -> Result<(), String> {
                let ns = NotificationStore::new(conn, &masks).map_err(|e| e.to_string())?;
                ns.acknowledge_alert_push(alert_id)
                    .map_err(|e| e.to_string())
            })
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);
    if let Err(err) = ack_res {
        eprintln!(
            "ClaimsTick: could not acknowledge alert push for {}: {err}",
            item.slug
        );
        return false;
    }
    true
}

async fn deliver_event(
    jobs: &ServerJobs,
    item: &EligibleItem,
    event: &str,
    locale: &str,
    now: DateTime<Utc>,
) {
    let valid = matches!(event, "claimed" | "captcha" | "auth" | "failures");
    if !valid {
        let store = jobs.store.clone();
        let slug = item.slug.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = store.with_connection(|c| {
                c.execute(
                    "UPDATE claim_state SET notify_pending = NULL WHERE slug = ?1",
                    [&slug],
                )
            });
        })
        .await;
        return;
    }
    if notify_claim_event(jobs, item, event, locale, now).await {
        let store = jobs.store.clone();
        let slug = item.slug.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = store.with_connection(|c| {
                c.execute(
                    "UPDATE claim_state SET notify_pending = NULL WHERE slug = ?1",
                    [&slug],
                )
            });
        })
        .await;
    }
}

fn load_state_row_conn(conn: &Connection, slug: &str) -> rusqlite::Result<Option<Value>> {
    let rows = crate::reward_snapshot::records(conn, "SELECT * FROM claim_state")?;
    Ok(rows.into_iter().find(|r| r["slug"].as_str() == Some(slug)))
}

async fn attempt_one(
    jobs: &ServerJobs,
    item: &EligibleItem,
    clock: &(dyn Fn() -> DateTime<Utc> + Send + Sync),
    locale: &str,
    jitter: f64,
    runner: &dyn ClaimAdapterRunner,
) -> Result<Option<String>, String> {
    let slug = &item.slug;
    let window = Window::from_reward(&item.reward);

    // 1. Re-read full snapshot inside `claim_lock` (fail closed on any DB error).
    let now = clock();
    let (scene, _accounts, settings) = {
        let jobs_c = jobs.clone();
        let loc = locale.to_owned();
        tokio::task::spawn_blocking(move || load_claim_snapshot(&jobs_c, now, &loc))
            .await
            .map_err(|e| e.to_string())??
    };
    let Some(state) = scene.seed.claim_state.get(slug) else {
        return Ok(None);
    };
    if !ready(state, now, window) {
        return Ok(None);
    }
    // Re-check offer & in-use inside the lock before doing any network call.
    if !scene.facts.contains_key(slug) {
        return Ok(None);
    }
    let obs = scene.observations.get(slug).cloned().unwrap_or_default();
    if rewards::unavailable(&item.reward, &obs).is_some() {
        return Ok(None);
    }
    let config = {
        let jobs_c = jobs.clone();
        let slug_c = slug.clone();
        let state_c = state.clone();
        tokio::task::spawn_blocking(move || {
            check_consented_config(&jobs_c, &slug_c, &state_c, &settings, now)
        })
        .await
        .map_err(|e| e.to_string())??
    };
    let Some(config) = config else {
        return Ok(None);
    };

    let marks = rewards::marks(&scene.seed.claim_log, slug, obs.account, now);
    if window.satisfied(now, marks.satisfied) {
        let next_at = window.next_attempt(now, "claimed", 0, 0.0, jitter).map(iso);
        let store = jobs.store.clone();
        let slug_c = slug.clone();
        tokio::task::spawn_blocking(move || {
            store.with_connection(|c| {
                c.execute(
                    "UPDATE claim_state SET next_attempt_at = ?2, updated_at = datetime('now') WHERE slug = ?1",
                    params![slug_c, next_at],
                )
            })
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        return Ok(None);
    }

    let win_key = window.key(now, marks.satisfied);
    let prior_posts = if state["posts_window"].as_str() == Some(win_key.as_str()) {
        state["posts"].as_i64().unwrap_or(0)
    } else {
        0
    };
    let prior_failures = state["failures"].as_i64().unwrap_or(0);
    let mut consent_enabled_at = row_enabled_at(state);
    let mut consent_fp = state["login_fp"].as_str().map(str::to_owned);
    if prior_posts >= MAX_POSTS_PER_WINDOW {
        let store = jobs.store.clone();
        let slug_c = slug.clone();
        tokio::task::spawn_blocking(move || {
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
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        return Ok(Some("failures".to_owned()));
    }

    // 2. Call adapter "status", then persist status read (and 5-min hold on failure).
    let status_out = runner
        .run(slug.clone(), ClaimAction::Status, config.clone())
        .await;
    let status_now = clock();
    let status_fp = login_fingerprint(slug, &config);
    {
        let store = jobs.store.clone();
        let slug_c = slug.clone();
        let out_c = status_out.clone();
        let fp_c = status_fp.clone();
        let hold_str = if is_failed_result(&out_c.result) {
            let wait = COOLDOWN.max(provider_wait(out_c.retry_after_secs.unwrap_or(0.0)));
            Some(iso(status_now + wait))
        } else {
            None
        };
        tokio::task::spawn_blocking(move || {
            store.with_connection_mut(|conn| -> rusqlite::Result<()> {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                store_status_in_tx(&tx, &slug_c, &out_c, status_now, fp_c.as_deref())?;
                if let Some(h) = hold_str {
                    tx.execute(
                        "UPDATE claim_state SET hold_until = ?2, updated_at = datetime('now') WHERE slug = ?1",
                        params![slug_c, h],
                    )?;
                }
                tx.commit()
            })
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    }

    let (
        result,
        outcome,
        final_posts,
        effective_prior_failures,
        effective_win_key,
        write_log,
        service_for_close,
        used_fp,
    ) = if status_out.result == "due" {
        // 3. Re-check consent, offer, in-use, hold, and window right before POST /claim.
        let clear_gen = jobs.fleet.login_clear_generation();
        let pre_claim_now = clock();
        let may = {
            let jobs_c = jobs.clone();
            let slug_c = slug.clone();
            let loc = locale.to_owned();
            tokio::task::spawn_blocking(move || {
                check_may_claim(&jobs_c, &slug_c, window, pre_claim_now, &loc)
            })
            .await
            .map_err(|e| e.to_string())??
        };
        let Some((fresh_config, fresh_state, fresh_win_key, service_val)) = may else {
            return Ok(None);
        };
        let fresh_prior_posts =
            if fresh_state["posts_window"].as_str() == Some(fresh_win_key.as_str()) {
                fresh_state["posts"].as_i64().unwrap_or(0)
            } else {
                0
            };
        let fresh_prior_failures = fresh_state["failures"].as_i64().unwrap_or(0);
        if fresh_prior_posts >= MAX_POSTS_PER_WINDOW {
            return Ok(None);
        }
        consent_enabled_at = row_enabled_at(&fresh_state);
        consent_fp = fresh_state["login_fp"].as_str().map(str::to_owned);
        let claim_fp = login_fingerprint(slug, &fresh_config);

        if jobs.fleet.login_cleared_since(&clear_gen, slug) {
            return Ok(None);
        }

        // 4. Persist pre-send posts + 1 and crash-safe `hold_until` BEFORE sending POST /claim.
        let pre_send_posts = fresh_prior_posts + 1;
        let pre_hold_until = iso(pre_claim_now + ChronoDuration::hours(PRE_SEND_HOLD_HOURS));
        let reserved = {
            let store = jobs.store.clone();
            let slug_c = slug.clone();
            let win_c = fresh_win_key.clone();
            let hold_c = pre_hold_until.clone();
            let exp_en = consent_enabled_at.clone();
            let exp_fp = consent_fp.clone();
            tokio::task::spawn_blocking(move || {
                store.with_connection(|c| {
                    let changed = c.execute(
                        "UPDATE claim_state
                         SET posts = ?2, posts_window = ?3, hold_until = ?4, updated_at = datetime('now')
                         WHERE slug = ?1 AND auto_enabled = 1
                           AND enabled_at IS ?5 AND login_fp IS ?6",
                        params![slug_c, pre_send_posts, win_c, hold_c, exp_en, exp_fp],
                    )?;
                    Ok::<_, rusqlite::Error>(changed == 1)
                })
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| {
                eprintln!("ClaimsTick: pre-send state write failed for {slug}: {e}");
                e.to_string()
            })?
        };
        if !reserved || jobs.fleet.login_cleared_since(&clear_gen, slug) {
            return Ok(None);
        }

        // 5. Send POST /claim.
        let claim_out = runner
            .run(slug.clone(), ClaimAction::Claim, fresh_config)
            .await;
        let res = if claim_out.result == "due" {
            "not_due".to_owned()
        } else {
            claim_out.result.clone()
        };
        let posts_delta = match claim_out.posts {
            Some(p) => p.max(0),
            None if res == "not_due" => 0,
            None => 1,
        };
        (
            res,
            claim_out,
            fresh_prior_posts + posts_delta,
            fresh_prior_failures,
            fresh_win_key,
            true,
            Some(service_val),
            claim_fp,
        )
    } else {
        let res = status_out.result.clone();
        let log_it = is_failed_result(&res);
        (
            res,
            status_out,
            prior_posts,
            prior_failures,
            win_key,
            log_it,
            None,
            status_fp,
        )
    };

    let done_now = clock();

    // 6. Compute next state transition using `cashpilot_claims_api::schedule::Window`.
    let mut new_failures = effective_prior_failures;
    let mut paused: Option<&'static str> = None;
    let mut next_attempt_at: Option<String> = None;
    let mut event: Option<&'static str> = None;
    let mut new_hold_until: Option<String> = None;

    if matches!(result.as_str(), "claimed" | "not_due") {
        new_failures = 0;
        next_attempt_at = window
            .next_attempt(done_now, &result, 0, 0.0, jitter)
            .map(iso);
        if result == "claimed" {
            event = Some("claimed");
        }
    } else if result == "captcha" {
        paused = Some("captcha");
        event = Some("captcha");
        let wait = COOLDOWN.max(provider_wait(outcome.retry_after_secs.unwrap_or(0.0)));
        new_hold_until = Some(iso(done_now + wait));
    } else if result == "auth" {
        paused = Some("auth");
        event = Some("auth");
        let wait = COOLDOWN.max(provider_wait(outcome.retry_after_secs.unwrap_or(0.0)));
        new_hold_until = Some(iso(done_now + wait));
    } else if final_posts >= MAX_POSTS_PER_WINDOW {
        new_failures = effective_prior_failures + 1;
        paused = Some("failures");
        event = Some("failures");
        let wait = COOLDOWN.max(provider_wait(outcome.retry_after_secs.unwrap_or(0.0)));
        new_hold_until = Some(iso(done_now + wait));
    } else {
        new_failures = effective_prior_failures + 1;
        let retry_after = outcome.retry_after_secs.unwrap_or(0.0);
        let sched_res = if result == "rate_limited" {
            "rate_limited"
        } else {
            "error"
        };
        next_attempt_at = window
            .next_attempt(
                done_now,
                sched_res,
                new_failures as u32,
                retry_after,
                jitter,
            )
            .map(iso);
        let wait = COOLDOWN.max(provider_wait(retry_after));
        new_hold_until = Some(iso(done_now + wait));
    }

    // 7. Save claim_log, claim_state (including status read), and closed reminder in ONE
    //    `BEGIN IMMEDIATE` transaction. If it fails after a POST, the pre-send hold remains!
    let state_updated = {
        let store = jobs.store.clone();
        let slug_c = slug.clone();
        let win_c = effective_win_key;
        let res_c = result.clone();
        let out_c = outcome.clone();
        let fp_c = used_fp.clone();
        let svc_c = service_for_close.clone();
        let next_c = next_attempt_at.clone();
        let hold_c = new_hold_until.clone();
        let ev_c = event;
        let paused_c = paused;
        let exp_en = consent_enabled_at;
        let exp_fp = consent_fp;
        tokio::task::spawn_blocking(move || {
            store.with_connection_mut(|conn| -> rusqlite::Result<bool> {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if write_log {
                    let claimed = res_c == "claimed";
                    let amount = if claimed { out_c.amount } else { None };
                    let currency = if claimed { out_c.currency.as_deref() } else { None };
                    let detail = rewards::scrub(&out_c.detail);
                    tx.execute(
                        "INSERT INTO claim_log (slug, at, trigger, result, amount, currency, detail, login_fp)
                         VALUES (?1, ?2, 'auto', ?3, ?4, ?5, ?6, ?7)",
                        params![slug_c, iso(done_now), res_c, amount, currency, detail, fp_c],
                    )?;
                }
                let changed = tx.execute(
                    "UPDATE claim_state
                     SET posts = ?2, posts_window = ?3, failures = ?4,
                         paused = ?5, next_attempt_at = ?6,
                         notify_pending = COALESCE(?7, notify_pending),
                         hold_until = ?8, updated_at = datetime('now')
                     WHERE slug = ?1 AND auto_enabled = 1
                       AND enabled_at IS ?9 AND login_fp IS ?10",
                    params![
                        slug_c,
                        final_posts,
                        win_c,
                        new_failures,
                        paused_c,
                        next_c,
                        ev_c,
                        hold_c,
                        exp_en,
                        exp_fp,
                    ],
                )?;
                if changed == 1 {
                    store_status_in_tx(&tx, &slug_c, &out_c, done_now, fp_c.as_deref())?;
                } else if svc_c.is_some() {
                    // A claim went out: the provider's wait replaces the hold from before the
                    // send, whoever has consented since.
                    tx.execute(
                        "UPDATE claim_state SET hold_until = ?2, updated_at = datetime('now')
                         WHERE slug = ?1",
                        params![slug_c, hold_c],
                    )?;
                }
                if res_c == "claimed"
                    && let Some(svc) = svc_c.as_ref()
                {
                    close_claim_reminders_in_tx(&tx, &slug_c, svc, done_now)?;
                }
                tx.commit()?;
                Ok(changed == 1)
            })
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| {
            eprintln!("ClaimsTick: failed to commit claim result for {slug}: {e}");
            e.to_string()
        })?
    };

    Ok(if state_updated {
        event.map(str::to_owned)
    } else {
        None
    })
}

/// Job: `ClaimsTick` (`app/routers/claims.py:claims_tick`).
pub async fn run_claims_tick(jobs: &ServerJobs) -> Outcome {
    let runner = LiveClaimAdapterRunner { jobs: jobs.clone() };
    run_claims_tick_inner(jobs, &Utc::now, &runner, None).await
}

/// Deterministic entry point for tests with pluggable adapter runner.
pub async fn run_claims_tick_with(
    jobs: &ServerJobs,
    now: DateTime<Utc>,
    runner: &dyn ClaimAdapterRunner,
) -> Outcome {
    run_claims_tick_inner(jobs, &(move || now), runner, Some(0.0)).await
}

/// Deterministic entry point with explicit jitter fraction in `[0.0, 1.0]`.
pub async fn run_claims_tick_with_jitter(
    jobs: &ServerJobs,
    now: DateTime<Utc>,
    runner: &dyn ClaimAdapterRunner,
    fixed_jitter: Option<f64>,
) -> Outcome {
    run_claims_tick_inner(jobs, &(move || now), runner, fixed_jitter).await
}

/// Entry point with a pluggable clock for deterministic tests across provider waits.
pub async fn run_claims_tick_with_clock(
    jobs: &ServerJobs,
    clock: &(dyn Fn() -> DateTime<Utc> + Send + Sync),
    runner: &dyn ClaimAdapterRunner,
    fixed_jitter: Option<f64>,
) -> Outcome {
    run_claims_tick_inner(jobs, clock, runner, fixed_jitter).await
}

async fn run_claims_tick_inner(
    jobs: &ServerJobs,
    clock: &(dyn Fn() -> DateTime<Utc> + Send + Sync),
    runner: &dyn ClaimAdapterRunner,
    fixed_jitter: Option<f64>,
) -> Outcome {
    let locale = background_locale(jobs);
    let list_now = clock();
    let items = {
        let jobs_c = jobs.clone();
        let loc = locale.clone();
        match tokio::task::spawn_blocking(move || list_eligible_items(&jobs_c, list_now, &loc))
            .await
        {
            Ok(Ok(list)) => list,
            Ok(Err(err)) => {
                eprintln!("ClaimsTick: could not list daily rewards: {err}");
                jobs.mark_job_error_logged(cashpilot_scheduler::Job::ClaimsTick);
                return Outcome::Failed;
            }
            Err(err) => {
                eprintln!("ClaimsTick: task error listing daily rewards: {err}");
                jobs.mark_job_error_logged(cashpilot_scheduler::Job::ClaimsTick);
                return Outcome::Failed;
            }
        }
    };

    let mut had_error = false;
    for item in items {
        let window = Window::from_reward(&item.reward);
        let state_row = {
            let store = jobs.store.clone();
            let slug = item.slug.clone();
            match tokio::task::spawn_blocking(move || {
                store.with_connection(|c| load_state_row_conn(c, &slug))
            })
            .await
            {
                Ok(Ok(row)) => row,
                Ok(Err(err)) => {
                    eprintln!(
                        "ClaimsTick: could not read claim_state for {}: {err}",
                        item.slug
                    );
                    had_error = true;
                    continue;
                }
                Err(err) => {
                    eprintln!(
                        "ClaimsTick: claim_state task failed for {}: {err}",
                        item.slug
                    );
                    had_error = true;
                    continue;
                }
            }
        };
        let Some(state_row) = state_row else {
            continue;
        };
        if let Some(pending) = state_row["notify_pending"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            deliver_event(jobs, &item, pending, &locale, clock()).await;
        }
        if !ready(&state_row, clock(), window) {
            continue;
        }

        let jitter = fixed_jitter.unwrap_or_else(random_fraction);
        let event = {
            let _guard = claim_lock(&jobs.store).lock_owned().await;
            match attempt_one(jobs, &item, clock, &locale, jitter, runner).await {
                Ok(ev) => ev,
                Err(err) => {
                    eprintln!("ClaimsTick: attempt failed for {}: {err}", item.slug);
                    had_error = true;
                    let jobs_c = jobs.clone();
                    let slug_c = item.slug.clone();
                    let crash_now = clock();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = after_crash(&jobs_c, &slug_c, window, crash_now, jitter);
                    })
                    .await;
                    None
                }
            }
        };
        if let Some(ev) = event {
            deliver_event(jobs, &item, &ev, &locale, clock()).await;
        }
    }
    if had_error {
        jobs.mark_job_error_logged(cashpilot_scheduler::Job::ClaimsTick);
        Outcome::Failed
    } else {
        Outcome::Success
    }
}
