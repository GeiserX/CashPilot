//! Live projection and write-through adapter for the claims and reminder engines.
use crate::{
    live_routes::{catalog_overlay, load_catalog, loaded_catalog},
    net_earnings_routes::add_audit_event_in,
    outside::Client,
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::on,
};
use cashpilot_claims_api::{self as engine, Caller, Memory, Op, Scene, rewards::Entry};
use cashpilot_server_auth::{GuardDeferred, Principal, request_messages};
use cashpilot_server_jobs::reward_snapshot::{Accounts, build_reward_snapshot, reload_seed};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Clone)]
struct Rewards {
    store: Arc<ServerStore>,
    fixed: Option<DateTime<Utc>>,
    client: Arc<dyn Client>,
    rates: cashpilot_server_jobs::LiveRates,
    lock: Arc<tokio::sync::Mutex<()>>,
}
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn snapshot(
    db: &Connection,
    settings: &cashpilot_store_server::store::ConfigSnapshot,
    op: Op,
    now: DateTime<Utc>,
    rates: &cashpilot_server_jobs::LiveRates,
    locale: &str,
    rejected: &BTreeSet<String>,
) -> rusqlite::Result<(Scene, Accounts)> {
    let reminders = matches!(op, Op::Act | Op::Reminders);
    let (catalog, catalog_source) = loaded_catalog();
    let overlay = catalog_overlay(catalog_source.as_deref(), locale);
    build_reward_snapshot(
        db, settings, catalog, &overlay, rates, now, reminders, rejected,
    )
}
fn insert_log(db: &Connection, entry: &Entry, accounts: &Accounts) -> rusqlite::Result<()> {
    let count = db.execute(
        "INSERT INTO claim_log(slug,at,trigger,result,amount,currency,detail,actor,login_fp)
             VALUES (?,?,?,?,?,?,?,?,?)",
        params![
            entry.slug,
            entry.at,
            entry.trigger,
            entry.result,
            entry.amount,
            entry.currency,
            entry.detail,
            entry.actor,
            accounts.fp(entry.account)
        ],
    )?;
    if count != 1 {
        return Err(rusqlite::Error::StatementChangedRows(count));
    }
    Ok(())
}
fn auto_is_on(row: Option<&Value>) -> bool {
    let Some(v) = row.and_then(|r| r.get("auto_enabled")) else {
        return false;
    };
    v.as_bool() == Some(true) || v.as_i64() == Some(1)
}

fn persist_with_audits(
    db: &Connection,
    scene: &Scene,
    after: &Memory,
    accounts: &Accounts,
    audits: &[Value],
    user: &Principal,
) -> rusqlite::Result<()> {
    let before = &scene.seed;
    // Order of steps for consent lapses, provider outcomes, and fresh auto-on:
    // 1. Collect every slug whose old consent lapsed in this evaluation (`reward_auto_off`
    //    with `result == "not_offered"`), even if the same request also turns auto-claim
    //    back on with a fresh "yes".
    // 2. For each lapsed slug, run the conditional UPDATE keyed on the snapshot's
    //    `enabled_at` (`WHERE slug = ?1 AND auto_enabled = 1 AND enabled_at IS ?2`).
    //    Only if that UPDATE changes 1 row will the `turned_off` log and `reward_auto_off`
    //    audit rows be inserted.
    // 3. Still persist the remaining changed columns of that slug:
    //    - If the request turned auto-claim back on (fresh "yes"), always write
    //      `auto_enabled` and all fresh consent columns even after step 2.
    //    - Otherwise (e.g. a claim/check whose provider answered captcha/due while an old
    //      consent lapsed), write all changed columns except `auto_enabled` and
    //      `next_attempt_at` so `hold_until`, `status_*`, `failures`, and `paused` are
    //      saved without overwriting a concurrent fresh "yes".
    let mut lapse_slugs = std::collections::BTreeSet::new();
    for audit in audits {
        if s(&audit["action"]) == "reward_auto_off" && s(&audit["result"]) == "not_offered" {
            let slug = s(&audit["subject"]);
            if auto_is_on(before.claim_state.get(slug)) {
                lapse_slugs.insert(slug.to_owned());
            }
        }
    }
    let mut applied_lapses = std::collections::BTreeSet::new();
    for (slug, row) in &after.claim_state {
        if row.is_null() || before.claim_state.get(slug) == Some(row) {
            continue;
        }
        let lapsed = lapse_slugs.contains(slug);
        if lapsed {
            let enabled_at = before
                .claim_state
                .get(slug)
                .and_then(|r| r.get("enabled_at"))
                .and_then(Value::as_str);
            let changed = db.execute(
                "UPDATE claim_state SET auto_enabled = 0, next_attempt_at = NULL, updated_at = datetime('now') \
                 WHERE slug = ?1 AND auto_enabled = 1 AND enabled_at IS ?2",
                params![slug, enabled_at],
            )?;
            if changed > 0 {
                applied_lapses.insert(slug.clone());
            }
        }
        let mut row = row.clone();
        row["login_fp"] = json!(accounts.fp(row["account"].as_u64()));
        row["status_fp"] = json!(accounts.fp(row["status_account"].as_u64()));
        db.execute(
            "INSERT INTO claim_state(slug) VALUES (?) ON CONFLICT DO NOTHING",
            [slug],
        )?;
        let fresh_yes =
            auto_is_on(Some(&row)) && (!auto_is_on(before.claim_state.get(slug)) || lapsed);
        if lapsed && !fresh_yes {
            let other_columns = [
                "failures",
                "posts",
                "posts_window",
                "status_due",
                "status_amount",
                "status_currency",
                "status_at",
                "hold_until",
                "notify_pending",
                "status_fp",
            ];
            update(
                db,
                "claim_state",
                slug,
                None,
                &other_columns,
                &row,
                before.claim_state.get(slug),
            )?;
        } else if fresh_yes {
            // Fresh auto-claim consent (`app/routers/claims.py:574-586`): always write all
            // 10 consent columns so no stale pause, count, or wait survives, and write the
            // remaining columns only when they changed.
            let consent_columns = [
                "auto_enabled",
                "login_fp",
                "enabled_by",
                "enabled_at",
                "paused",
                "failures",
                "posts",
                "posts_window",
                "next_attempt_at",
                "notify_pending",
            ];
            let status_columns = [
                "status_due",
                "status_amount",
                "status_currency",
                "status_at",
                "hold_until",
                "status_fp",
            ];
            update(db, "claim_state", slug, None, &consent_columns, &row, None)?;
            update(
                db,
                "claim_state",
                slug,
                None,
                &status_columns,
                &row,
                before.claim_state.get(slug),
            )?;
        } else {
            let columns = [
                "auto_enabled",
                "enabled_by",
                "enabled_at",
                "paused",
                "failures",
                "posts",
                "posts_window",
                "next_attempt_at",
                "status_due",
                "status_amount",
                "status_currency",
                "status_at",
                "hold_until",
                "notify_pending",
                "login_fp",
                "status_fp",
            ];
            update(
                db,
                "claim_state",
                slug,
                None,
                &columns,
                &row,
                before.claim_state.get(slug),
            )?;
        }
    }
    for entry in after.claim_log.iter().skip(before.claim_log.len()) {
        if entry.result == "turned_off"
            && entry.trigger == "system"
            && lapse_slugs.contains(&entry.slug)
            && !applied_lapses.contains(&entry.slug)
        {
            continue;
        }
        insert_log(db, entry, accounts)?;
    }
    // Match the catalog order used when 3.x inserts newly observed anchors.
    for service in &scene.services {
        let slug = s(&service["slug"]);
        let Some(rules) = after.obligation_state.get(slug) else {
            continue;
        };
        let mut ordered: Vec<_> = rules.iter().collect();
        ordered.sort_by_key(|(key, _)| {
            list(&service["obligations"])
                .position(|r| r["id"] == key.as_str())
                .unwrap_or(usize::MAX)
        });
        for (rule, row) in ordered {
            let old = before.obligation_state.get(slug).and_then(|r| r.get(rule));
            if row.is_null() || old == Some(row) {
                continue;
            }
            db.execute(
                "INSERT INTO obligation_state(slug,rule) VALUES (?,?) ON CONFLICT DO NOTHING",
                [slug, rule],
            )?;
            update(
                db,
                "obligation_state",
                slug,
                Some(rule),
                &[
                    "anchor_at",
                    "anchor_censored",
                    "done_for",
                    "done_at",
                    "snoozed_until",
                    "muted",
                    "updated_by",
                ],
                row,
                old,
            )?;
        }
    }
    for audit in audits {
        let action = s(&audit["action"]);
        let subject = s(&audit["subject"]);
        let result = s(&audit["result"]);
        if action == "reward_auto_off"
            && result == "not_offered"
            && lapse_slugs.contains(subject)
            && !applied_lapses.contains(subject)
        {
            continue;
        }
        let actor = audit["actor"].as_i64().map(|_| user);
        add_audit_event_in(
            db,
            action,
            subject,
            result,
            actor,
            None,
            s(&audit["detail"]),
        )?;
    }
    Ok(())
}
// Only compile column names from the fixed column lists above, never request data.
fn update(
    db: &Connection,
    table: &str,
    slug: &str,
    rule: Option<&str>,
    columns: &[&str],
    row: &Value,
    old: Option<&Value>,
) -> rusqlite::Result<()> {
    let changes = columns
        .iter()
        .filter(|&&k| row.get(k).is_some() && old.and_then(|v| v.get(k)) != row.get(k))
        .map(|k| format!("{k}=json_extract(?1,'$.{k}')"))
        .collect::<Vec<_>>();
    if changes.is_empty() {
        return Ok(());
    }
    let sql = format!(
        "UPDATE {table} SET {},updated_at=datetime('now') WHERE slug=?2",
        changes.join(",")
    );
    if let Some(rule) = rule {
        db.execute(
            &(sql + " AND rule=?3"),
            params![row.to_string(), slug, rule],
        )?;
    } else {
        db.execute(&sql, params![row.to_string(), slug])?;
    }
    Ok(())
}

fn failed(op: Op, msgs: &cashpilot_i18n::Catalog<'_>) -> Response {
    if matches!(op, Op::Claims | Op::Reminders | Op::Act) {
        engine::Failure(
            StatusCode::SERVICE_UNAVAILABLE,
            json!(msgs.t("api.could_not_check", &Value::Null)),
        )
        .into_response()
    } else {
        (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
    }
}

async fn parse_request_body(op: Op, req: Request) -> Result<Value, Response> {
    use crate::pycompat::{self, PyVal};
    if !matches!(op, Op::Mark | Op::Auto | Op::Act) {
        return engine::validation::parse(op, req)
            .await
            .map_err(IntoResponse::into_response);
    }
    let headers = req.headers().clone();
    let bytes = axum::body::to_bytes(req.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| {
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({"detail": "Request body too large"})),
            )
                .into_response()
        })?;
    let mut errs = pycompat::Errors::new();
    let dict = match pycompat::json_body(&headers, &bytes, &mut errs) {
        pycompat::Body::Object(d) => d,
        pycompat::Body::Invalid => return Err(errs.into_response()),
        pycompat::Body::Reject(resp) => return Err(resp),
    };
    let model = pycompat::Model::new(&dict);
    let out = match op {
        Op::Mark => {
            let result = model.str("result", &mut errs);
            json!({"result": result})
        }
        Op::Auto => {
            let enabled = model.strict_bool("enabled", &mut errs);
            json!({"enabled": enabled})
        }
        Op::Act => {
            let action = model.str("action", &mut errs);
            let mut obj = json!({"action": action});
            if let Some(raw_days) = model.raw("days")
                && !matches!(raw_days, PyVal::Null)
                && let Some(days) = pycompat::int_at(raw_days, &["body", "days"], &mut errs)
            {
                // Clamp huge integers outside i64 so downstream 1..=7 check rejects cleanly.
                obj["days"] = json!(days.clamp(i64::MIN, i64::MAX));
            }
            if let Some(raw_occ) = model.raw("occurrence")
                && !matches!(raw_occ, PyVal::Null)
                && let Some(occ) = pycompat::str_at(raw_occ, &["body", "occurrence"], &mut errs)
            {
                obj["occurrence"] = json!(occ);
            }
            obj
        }
        _ => unreachable!(),
    };
    if !errs.is_empty() {
        return Err(errs.into_response());
    }
    Ok(out)
}

async fn handle(
    ctx: Rewards,
    user: Option<Extension<Principal>>,
    deferred: Option<Extension<GuardDeferred>>,
    op: Op,
    params: BTreeMap<String, String>,
    req: Request,
) -> Response {
    let msgs = request_messages(req.headers());
    let body = match parse_request_body(op, req).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let Some(Extension(user)) = user else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let caller = Caller {
        uid: user.uid,
        role: user.role.as_str().into(),
    };
    let slug = params.get("slug").map_or("", String::as_str);
    let rule = params.get("rule").map_or("", String::as_str);
    if matches!(op, Op::Log) {
        if !load_catalog()
            .get(slug)
            .is_some_and(|service| engine::rewards::reward(service.data()).is_some())
        {
            return engine::no_reward_in(Some(msgs)).into_response();
        }
        let limit = body["limit"].as_i64().unwrap_or(50).clamp(1, 500);
        let entries = ctx.store.with_connection(|db| -> rusqlite::Result<Vec<_>> {
            let mut stmt = db.prepare(
                "SELECT at,trigger,result,amount,currency,detail FROM claim_log
                WHERE slug=? ORDER BY at DESC,id DESC LIMIT ?",
            )?;
            stmt.query_map(params![slug, limit], |r| {
                Ok(json!({
                    "at":r.get::<_,String>(0)?,"trigger":r.get::<_,String>(1)?,
                    "result":r.get::<_,String>(2)?,"amount":r.get::<_,Option<f64>>(3)?,
                    "currency":r.get::<_,Option<String>>(4)?,"detail":r.get::<_,String>(5)?
                }))
            })?
            .collect()
        });
        return match entries {
            Ok(rows) => Json(json!({"slug":slug,"entries":rows})).into_response(),
            Err(_) => failed(op, msgs),
        };
    }
    if matches!(op, Op::Claims | Op::Reminders) {
        let store = &ctx.store;
        let Ok(settings) = store.config_snapshot() else {
            return failed(op, msgs);
        };
        let now = ctx.fixed.unwrap_or_else(Utc::now);
        let rejected = crate::deployed::rejected_credentials(store, now);
        let Ok((mut scene, accounts)) = store.with_connection(|db| {
            snapshot(db, &settings, op, now, &ctx.rates, msgs.locale(), &rejected)
        }) else {
            return failed(op, msgs);
        };
        if matches!(op, Op::Reminders) {
            let (catalog, _) = loaded_catalog();
            let elig = crate::eligibility::compute_eligibility_from_store(
                store,
                catalog,
                &ctx.rates.snapshot(),
            );
            for svc in catalog.services() {
                if !elig.link_shown(svc.slug(), catalog) {
                    scene.no_account_link.insert(svc.slug().to_owned());
                }
            }
        }
        if let Err(e) = scene.prepare() {
            return e.into_response();
        }
        let mut memory = scene.seed.clone();
        let (result, intents) = engine::evaluate_in(
            &scene,
            &mut memory,
            &caller,
            op,
            slug,
            rule,
            &body,
            Some(msgs),
        );
        if memory.claim_state != scene.seed.claim_state
            || memory.obligation_state != scene.seed.obligation_state
            || memory.claim_log.len() != scene.seed.claim_log.len()
            || !intents.audits.is_empty()
        {
            let write = store.with_connection_mut(|db| -> rusqlite::Result<_> {
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                persist_with_audits(&tx, &scene, &memory, &accounts, &intents.audits, &user)?;
                tx.commit()
            });
            if write.is_err() {
                return failed(op, msgs);
            }
        }
        return match result {
            Ok(v) => Json(v).into_response(),
            Err(e) => e.into_response(),
        };
    }
    #[derive(Clone, Copy)]
    enum LockMode {
        Try,
        Wait,
        None,
    }
    let lock_mode = match op {
        Op::Claim | Op::Check => LockMode::Try,
        Op::Auto if body["enabled"] == json!(false) => LockMode::Wait,
        Op::Mark | Op::Act | Op::Resume | Op::Auto => LockMode::None,
        Op::Claims | Op::Reminders | Op::Log => unreachable!(),
    };
    let slug = slug.to_owned();
    let rule = rule.to_owned();
    // Order of steps inside the detached task (MINOR 3, 4, 5 & NIT 1):
    // 1. Spawn before any lock wait so a disconnect never drops writes.
    // 2. For auto-off (`LockMode::Wait`), read `claim_state.auto_enabled` first;
    //    wait for `claim_lock` only if it is currently on, then re-read a fresh
    //    snapshot under the lock. Already-off and unknown services answer at once.
    // 3. If a provider call runs, reload `scene.seed` (`claim_state`, `obligation_state`,
    //    `claim_log`) from SQLite after the call while keeping the pre-call login
    //    observations, so mid-call auto-on is paused on captcha/auth and mid-call
    //    obligation actions are never overwritten.
    // 4. Commit via `persist_with_audits` in one IMMEDIATE transaction.
    let job = crate::detached::spawn(async move {
        let store = &ctx.store;
        let guard = match lock_mode {
            LockMode::Try => ctx.lock.clone().try_lock_owned().ok(),
            LockMode::Wait => {
                let Ok(is_on) = store.with_connection(|db| {
                    db.query_row(
                        "SELECT auto_enabled FROM claim_state WHERE slug = ?1",
                        [&slug],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()
                }) else {
                    return failed(op, msgs);
                };
                if is_on == Some(1) {
                    Some(ctx.lock.clone().lock_owned().await)
                } else {
                    None
                }
            }
            LockMode::None => None,
        };
        let Ok(settings) = store.config_snapshot() else {
            return failed(op, msgs);
        };
        let now = ctx.fixed.unwrap_or_else(Utc::now);
        let rejected = crate::deployed::rejected_credentials(store, now);
        let Ok((mut scene, mut accounts)) = store.with_connection(|db| {
            snapshot(db, &settings, op, now, &ctx.rates, msgs.locale(), &rejected)
        }) else {
            return failed(op, msgs);
        };
        scene.busy = matches!(lock_mode, LockMode::Try) && guard.is_none();
        if let Err(e) = scene.prepare() {
            return e.into_response();
        }
        let mut memory = scene.seed.clone();
        let (mut result, mut intents) = engine::evaluate_in(
            &scene,
            &mut memory,
            &caller,
            op,
            &slug,
            &rule,
            &body,
            Some(msgs),
        );
        if !intents.operations.is_empty() {
            // The policy has already checked ownership, consent, pause, hold, cooldown,
            // and the reward window. Reuse the same login snapshot for both calls, while
            // reloading DB state after the provider returns so concurrent auto-on or
            // obligation actions are respected.
            let check = matches!(op, Op::Check);
            let Ok(out) = ctx.client.reward(&slug, &settings.values, check).await else {
                return failed(op, msgs);
            };
            if store
                .with_connection(|db| reload_seed(db, &mut scene, &mut accounts, false))
                .is_err()
            {
                return failed(op, msgs);
            }
            let Some(obs) = scene.observations.get_mut(&slug) else {
                return failed(op, msgs);
            };
            let value = json!({"result":out.result.as_str(),"amount":out.amount,"currency":out.currency,"retry_after":out.retry_after,"detail":out.detail});
            if check {
                obs.status = Some(value)
            } else {
                obs.claim = Some(value)
            }
            memory = scene.seed.clone();
            (result, intents) = engine::evaluate_in(
                &scene,
                &mut memory,
                &caller,
                op,
                &slug,
                &rule,
                &body,
                Some(msgs),
            );
        }
        // A browser open is independent of the adapter lock (claims.py:450).
        // During a live call append only this event, never replay a stale snapshot
        // of the provider's consent, cooldown or status.
        if matches!(lock_mode, LockMode::Try)
            && guard.is_none()
            && matches!(op, Op::Claim)
            && result.as_ref().is_ok_and(|v| v["manual"] == "open")
        {
            let Some(entry) = memory
                .claim_log
                .get(scene.seed.claim_log.len()..)
                .and_then(|rows| rows.last())
                .filter(|row| {
                    row.slug == slug && row.result == "opened" && row.trigger == "manual"
                })
            else {
                return failed(op, msgs);
            };
            if store
                .with_connection(|db| insert_log(db, entry, &accounts))
                .is_err()
            {
                return failed(op, msgs);
            }
        } else if !matches!(lock_mode, LockMode::Try) || guard.is_some() {
            let write = store.with_connection_mut(|db| -> rusqlite::Result<_> {
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                persist_with_audits(&tx, &scene, &memory, &accounts, &intents.audits, &user)?;
                tx.commit()
            });
            if write.is_err() {
                return failed(op, msgs);
            }
        }
        drop(guard);
        match result {
            Ok(v) => Json(v).into_response(),
            Err(e) => e.into_response(),
        }
    });
    job.await.unwrap_or_else(|_| failed(op, msgs))
}
pub fn routes(
    store: Arc<ServerStore>,
    fixed: Option<DateTime<Utc>>,
    client: Arc<dyn Client>,
    rates: cashpilot_server_jobs::LiveRates,
) -> Router {
    let mut r = Router::new();
    for (path, op) in [
        ("/api/obligations", Op::Reminders),
        ("/api/obligations/{slug}/{rule}", Op::Act),
        ("/api/claims", Op::Claims),
        ("/api/claims/{slug}/log", Op::Log),
        ("/api/claims/{slug}/mark", Op::Mark),
        ("/api/claims/{slug}/auto", Op::Auto),
        ("/api/claims/{slug}/resume", Op::Resume),
        ("/api/claims/{slug}/claim", Op::Claim),
        ("/api/claims/{slug}/check", Op::Check),
    ] {
        r = r.route(
            path,
            on(
                op.method().try_into().unwrap(),
                move |State(ctx): State<Rewards>,
                      user: Option<Extension<Principal>>,
                      deferred: Option<Extension<GuardDeferred>>,
                      Path(params): Path<BTreeMap<String, String>>,
                      req: Request| handle(ctx, user, deferred, op, params, req),
            ),
        );
    }
    let lock = cashpilot_server_jobs::jobs::claims_tick::claim_lock(&store);
    r.with_state(Rewards {
        store,
        fixed,
        client,
        rates,
        lock,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_server_auth::{AuthMethod, Role};
    use cashpilot_store_server::OpenOptions;

    #[test]
    fn fresh_yes_writes_all_ten_consent_columns_without_clobbering_status() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        // Live DB row has stale values in all 10 consent columns AND a concurrent hold_until.
        store
            .with_connection(|db| {
                db.execute(
                    "INSERT INTO claim_state
                     (slug, auto_enabled, login_fp, enabled_by, enabled_at, paused, failures,
                      posts, posts_window, next_attempt_at, hold_until, notify_pending)
                     VALUES
                     ('mysterium', 0, 'stale-fp', 99, '2025-01-01T00:00:00Z', 'captcha', 3,
                      2, '2026-12-24', '2025-01-02T00:00:00Z', '2026-12-26T00:00:00Z', 'paused')",
                    [],
                )
            })
            .unwrap();

        // Snapshot `before` already matches `after` on every consent column except `auto_enabled`,
        // proving that a diff-only update would miss them and that `fresh_yes` writes all 10.
        let mut accounts = Accounts::default();
        let acct_id = accounts.id(Some("fixture-fp-new")).unwrap();
        let mut scene = Scene::default();
        scene.seed.claim_state.insert(
            "mysterium".into(),
            json!({
                "auto_enabled": 0,
                "account": acct_id,
                "login_fp": "fixture-fp-new",
                "enabled_by": 1,
                "enabled_at": "2026-12-25T00:00:00Z",
                "paused": null,
                "failures": 0,
                "posts": 0,
                "posts_window": "2026-12-25",
                "next_attempt_at": "2026-12-25T01:00:00Z",
                "hold_until": null,
                "notify_pending": null,
            }),
        );
        let mut after = scene.seed.clone();
        after.claim_state.insert(
            "mysterium".into(),
            json!({
                "auto_enabled": 1,
                "account": acct_id,
                "login_fp": "fixture-fp-new",
                "enabled_by": 1,
                "enabled_at": "2026-12-25T00:00:00Z",
                "paused": null,
                "failures": 0,
                "posts": 0,
                "posts_window": "2026-12-25",
                "next_attempt_at": "2026-12-25T01:00:00Z",
                "hold_until": null,
                "notify_pending": null,
            }),
        );
        let user = Principal {
            uid: 1,
            username: "owner".into(),
            role: Role::Owner,
            method: AuthMethod::Session,
        };
        store
            .with_connection(|db| persist_with_audits(db, &scene, &after, &accounts, &[], &user))
            .unwrap();

        type ConsentAndHold = (
            i64,
            Option<String>,
            Option<i64>,
            Option<String>,
            Option<String>,
            i64,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let row: ConsentAndHold = store
            .with_connection(|db| {
                db.query_row(
                    "SELECT auto_enabled, login_fp, enabled_by, enabled_at, paused, failures,
                            posts, posts_window, next_attempt_at, notify_pending, hold_until
                     FROM claim_state WHERE slug = 'mysterium'",
                    [],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                            r.get(9)?,
                            r.get(10)?,
                        ))
                    },
                )
            })
            .unwrap();
        assert_eq!(row.0, 1, "auto_enabled");
        assert_eq!(row.1.as_deref(), Some("fixture-fp-new"), "login_fp");
        assert_eq!(row.2, Some(1), "enabled_by");
        assert_eq!(row.3.as_deref(), Some("2026-12-25T00:00:00Z"), "enabled_at");
        assert_eq!(row.4, None, "paused");
        assert_eq!(row.5, 0, "failures");
        assert_eq!(row.6, 0, "posts");
        assert_eq!(row.7.as_deref(), Some("2026-12-25"), "posts_window");
        assert_eq!(
            row.8.as_deref(),
            Some("2026-12-25T01:00:00Z"),
            "next_attempt_at"
        );
        assert_eq!(row.9, None, "notify_pending");
        assert_eq!(
            row.10.as_deref(),
            Some("2026-12-26T00:00:00Z"),
            "fresh yes must NOT clobber unchanged non-consent hold_until in DB"
        );
    }
}
