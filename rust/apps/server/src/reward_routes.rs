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
use cashpilot_claims_api::{
    self as engine, Caller, Memory, Op, Scene,
    calendar::Facts,
    rewards::{Entry, Observation},
};
use cashpilot_collectors_live::{collector_args, login_fingerprint};
use cashpilot_server_auth::{GuardDeferred, Principal, request_messages};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, FixedOffset, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

type Config = BTreeMap<String, String>;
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
fn local(db: &Connection, now: DateTime<Utc>) -> rusqlite::Result<DateTime<FixedOffset>> {
    // Like _obligations_now, a missing preference or timezone lookup failure falls back to TZ.
    let zone = db
        .query_row(
            "SELECT p.timezone FROM users u JOIN user_preferences p ON p.user_id=u.id
         WHERE u.role='owner' ORDER BY u.id LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let offset = zone
        .into_iter()
        .chain(std::env::var("TZ"))
        .find_map(|name| {
            if name.trim().eq_ignore_ascii_case("UTC") {
                return None;
            }
            let tz = jiff::tz::TimeZone::get(name.trim()).ok()?;
            FixedOffset::east_opt(
                tz.to_offset(jiff::Timestamp::from_second(now.timestamp()).ok()?)
                    .seconds(),
            )
        })
        .unwrap_or_else(|| FixedOffset::east_opt(0).unwrap());
    Ok(now.with_timezone(&offset))
}
fn records(db: &Connection, sql: &str) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare(sql)?;
    let names = stmt
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    stmt.query_map([], |row| {
        let mut v = json!({});
        for (i, k) in names.iter().enumerate() {
            use rusqlite::types::ValueRef::*;
            v[k] = match row.get_ref(i)? {
                Null => Value::Null,
                Integer(n) => json!(n),
                Real(n) => json!(n),
                Text(_) => json!(row.get::<_, String>(i)?),
                Blob(_) => return Err(rusqlite::Error::InvalidQuery),
            };
        }
        Ok(v)
    })?
    .collect()
}
// Account numbers are local to this snapshot. Consent and history always use full
// 3.x login fingerprints on disk, and neither crosses the response boundary.
#[derive(Default)]
struct Accounts(Vec<String>);
impl Accounts {
    fn id(&mut self, fp: Option<&str>) -> Option<u64> {
        let fp = fp?;
        if let Some(i) = self.0.iter().position(|v| v == fp) {
            return Some(i as u64);
        }
        self.0.push(fp.to_owned());
        Some((self.0.len() - 1) as u64)
    }
    fn fp(&self, id: Option<u64>) -> Option<&str> {
        self.0.get(id? as usize).map(String::as_str)
    }
}
fn add_credentials(
    db: &Connection,
    facts: &mut BTreeMap<String, Facts>,
    config: &Config,
    now: DateTime<Utc>,
    local: DateTime<FixedOffset>,
    rejected: &BTreeSet<String>,
) -> rusqlite::Result<()> {
    use cashpilot_collectors_live::{COLLECTOR_SLUGS, credential_lifetime, durable_alternative};
    let rows = records(
        db,
        "SELECT key,updated_at FROM config WHERE updated_at IS NOT NULL AND value!=''",
    )?;
    let stamps: BTreeMap<_, _> = rows
        .iter()
        .map(|r| (s(&r["key"]), s(&r["updated_at"])))
        .collect();
    for &slug in COLLECTOR_SLUGS {
        if config.contains_key(&format!("_import_waiting:{slug}")) {
            continue;
        }
        let durable = durable_alternative(slug);
        let covered = !durable.is_empty()
            && durable
                .iter()
                .all(|k| stamps.contains_key(format!("{slug}_{k}").as_str()));
        for arg in collector_args(slug).unwrap_or_default() {
            let field = arg.trim_start_matches('?');
            let k = format!("{slug}_{field}");
            let Some(&stamp) = stamps.get(k.as_str()) else {
                continue;
            };
            let Some(value) = config.get(&k) else {
                continue;
            };
            let (issued, expires) = crate::fleet_insights_routes::jwt_times(value);
            let (deadline, warn) = if let Some(d) = expires {
                (
                    d,
                    issued
                        .filter(|i| i < &d)
                        .map(|i| ((d - i) / 4).max(chrono::Duration::hours(48)))
                        .unwrap_or(chrono::Duration::hours(48)),
                )
            } else {
                let Some(meta) = credential_lifetime(slug, field) else {
                    continue;
                };
                if covered && !meta.durable {
                    continue;
                }
                let Some(hours) = meta.hours else { continue };
                let Some(at) = engine::schedule::parse(&json!(stamp)) else {
                    continue;
                };
                let span = chrono::Duration::hours(hours.into());
                (at + span, span / 4)
            };
            if deadline - now > warn {
                continue;
            }
            let status = if deadline <= now {
                "likely_expired"
            } else {
                "expiring_soon"
            };
            let due = deadline.with_timezone(local.offset()).date_naive();
            facts.entry(slug.into()).or_default().credentials.push(json!({"field":field,"status":status,"occurrence":stamp,"due":due,"rejected":rejected.contains(slug)}));
        }
    }
    Ok(())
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
    let config = &settings.values;
    let reminders = matches!(op, Op::Act | Op::Reminders);
    let mut scene = Scene {
        now: Some(now.fixed_offset()),
        local_now: reminders.then(|| local(db, now)).transpose()?,
        ..Default::default()
    };
    let mut accounts = Accounts::default();
    let mut used = BTreeSet::new();
    let mut tracking = BTreeSet::new();
    for d in records(db, "SELECT slug,status FROM deployments")? {
        if d["status"] == "external" && !reminders {
            tracking.insert(s(&d["slug"]).to_string());
        } else {
            used.insert(s(&d["slug"]).to_string());
        }
    }
    // Partial or stale inventories do not prove that an account is gone.
    // Keep the uncertainty until a deployment or a balance proves presence.
    let mut uncertain_docker = false;
    let mut uncertain_android = false;
    let mut uncertain_all = false;
    for w in records(db, "SELECT containers,apps,system_info,status FROM workers")? {
        let Some(info) = crate::stored_json::object(s(&w["system_info"])) else {
            uncertain_all = true;
            continue;
        };
        let phone = info["device_type"] == "android"
            || s(&info["os"]).trim().eq_ignore_ascii_case("android");
        let inventory = crate::stored_json::array(s(&w[if phone { "apps" } else { "containers" }]))
            .unwrap_or(Value::Null);
        let malformed =
            |v: &Value| !v.is_object() || !(v["slug"].is_null() || v["slug"].is_string());
        let broken = !inventory.is_array() || list(&inventory).any(malformed);
        let routed = &info["proxied"];
        if phone {
            uncertain_android |= broken || info["apps_listed"] == false;
        } else {
            uncertain_docker |= broken
                || info["routes_read"] == false
                || info["containers_listed"] == false
                || info["proxied_listed"] == false
                || (info.get("proxied").is_some()
                    && (!routed.is_array() || list(routed).any(malformed)))
                || (info["device_type"] != "desktop"
                    && (info["docker_available"] != true
                        || (info["containers_listed"] != true
                            && list(&inventory).next().is_none())));
        }
        for c in
            list(&inventory).chain(list(routed).filter(|entry| !phone && entry["routed"] == true))
        {
            if !phone && c["status"] == "missing" {
                continue;
            }
            let slug = s(&c["slug"]);
            if slug.trim().is_empty() {
                continue;
            }
            if w["status"] == "online" {
                used.insert(slug.to_owned());
            } else {
                scene.unknown.insert(slug.to_owned());
            }
        }
    }
    let mut facts: BTreeMap<String, Facts> = BTreeMap::new();
    // The same account rules and retired streams used by the earnings dashboard.
    let ledger = cashpilot_account_history::load(db).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let through = now.timestamp().div_euclid(86400);
    for row in records(db, "SELECT DISTINCT platform FROM earnings")? {
        let slug = s(&row["platform"]);
        let report = ledger.report(slug, through);
        if report.total.balances.is_empty() {
            continue;
        }
        if tracking.contains(slug)
            || (report.total.balances.values().any(|b| *b > 0.)
                && (reminders || !config.contains_key(&format!("_removed_deployment:{slug}"))))
        {
            used.insert(slug.into());
        }
        let Some((currency, &balance)) = report.total.balances.iter().next_back() else {
            continue;
        };
        let mut f = Facts {
            currency: Some(currency.to_uppercase()),
            balance: Some(balance),
            balance_usd: rates.to_usd(balance, currency),
            ..Facts::default()
        };
        for (day, figures) in report.days {
            if let Some(v) = figures.balances.get(currency)
                && let Some(d) = chrono::NaiveDate::from_epoch_days(
                    i32::try_from(day).map_err(|_| rusqlite::Error::InvalidQuery)?,
                )
            {
                f.readings.push((d, *v))
            }
        }
        facts.insert(slug.to_string(), f);
    }
    if reminders {
        for p in records(
            db,
            "SELECT platform,substr(detected_at,1,10) AS day FROM payouts ORDER BY detected_at",
        )? {
            if let Some(f) = facts.get_mut(s(&p["platform"]))
                && let Some(day) = engine::calendar::date(&p["day"])
            {
                f.payouts.push(day)
            }
        }
    }
    if reminders {
        add_credentials(
            db,
            &mut facts,
            config,
            now,
            scene.local_now.unwrap(),
            rejected,
        )?;
    }
    let (catalog, catalog_source) = loaded_catalog();
    let overlay = catalog_overlay(catalog_source.as_deref(), locale);
    for svc in catalog.services() {
        let slug = svc.slug();
        let data = svc.data();
        if !used.contains(slug)
            && (uncertain_all
                || (uncertain_docker && !s(&data["docker"]["image"]).is_empty())
                || (uncertain_android && list(&data["platforms"]).any(|v| v == "android")))
        {
            scene.unknown.insert(slug.to_owned());
        }
        // As in _off_account, a definitely missing field takes precedence
        // over an unreadable one. Only the latter leaves eligibility unknown.
        let mut account_unreadable = false;
        let account_present = list(&data["referral"]["account_fields"]).all(|field| {
            let key = format!("{slug}_{}", s(field));
            if settings.unreadable_keys.contains(&key) {
                account_unreadable = true;
                return true;
            }
            config.get(&key).is_some_and(|v| !v.trim().is_empty())
        });
        let on_account = account_present && !account_unreadable;
        if used.contains(slug) && account_present && account_unreadable {
            scene.unknown.insert(slug.to_owned());
        }
        if used.contains(slug)
            && (on_account
                || reminders
                    && (account_present
                        || facts
                            .get(slug)
                            .and_then(|f| f.balance)
                            .is_some_and(|v| v > 0.)))
        {
            let mut f = facts.remove(slug).unwrap_or_default();
            f.collected = collector_args(slug).is_some();
            scene.facts.insert(slug.into(), f);
        }
        if data["daily_reward"]["exists"] == true {
            let fp = login_fingerprint(slug, config);
            scene.observations.insert(
                slug.into(),
                Observation {
                    adapter: cashpilot_collectors_live::providers::has_claim_adapter(slug),
                    unreadable_login: settings.unreadable_keys.iter().any(|key| {
                        key.strip_prefix(slug)
                            .is_some_and(|field| field.starts_with('_'))
                    }),
                    account: accounts.id(fp.as_deref()),
                    ..Default::default()
                },
            );
        }
        scene.services.push(overlay.localized(svc));
    }
    if !reminders {
        let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for service in &scene.services {
            let group = s(&service["referral"]["account_group"]);
            if !group.is_empty() {
                groups.entry(group).or_default().push(s(&service["slug"]));
            }
        }
        for members in groups.values() {
            if members.iter().any(|slug| scene.facts.contains_key(*slug)) {
                for slug in members {
                    scene.facts.entry((*slug).to_owned()).or_default();
                }
            } else if members.iter().any(|slug| scene.unknown.contains(*slug)) {
                scene
                    .unknown
                    .extend(members.iter().map(|s| (*s).to_owned()));
            }
        }
        scene.unknown.retain(|slug| !scene.facts.contains_key(slug));
    }
    reload_seed(db, &mut scene, &mut accounts, reminders)?;
    Ok((scene, accounts))
}

fn reload_seed(
    db: &Connection,
    scene: &mut Scene,
    accounts: &mut Accounts,
    reminders: bool,
) -> rusqlite::Result<()> {
    scene.seed.obligation_state.clear();
    for row in records(db, "SELECT * FROM obligation_state")? {
        scene
            .seed
            .obligation_state
            .entry(s(&row["slug"]).into())
            .or_default()
            .insert(s(&row["rule"]).into(), row);
    }
    if !reminders {
        scene.seed.claim_state.clear();
        for mut row in records(db, "SELECT * FROM claim_state")? {
            row["account"] = json!(accounts.id(row["login_fp"].as_str()));
            row["status_account"] = json!(accounts.id(row["status_fp"].as_str()));
            scene.seed.claim_state.insert(s(&row["slug"]).into(), row);
        }
        scene.seed.claim_log.clear();
        for row in records(db, "SELECT * FROM claim_log ORDER BY id")? {
            let mut entry: Entry =
                serde_json::from_value(row.clone()).map_err(|_| rusqlite::Error::InvalidQuery)?;
            entry.account = accounts.id(row["login_fp"].as_str());
            scene.seed.claim_log.push(entry);
        }
    }
    Ok(())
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
        let fresh_yes = lapsed && auto_is_on(Some(&row));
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
            // After a conditional lapse UPDATE on the same slug, pass `None` as `old`
            // so a fresh "yes" always writes `auto_enabled = 1` and its clean fields.
            let old = if fresh_yes {
                None
            } else {
                before.claim_state.get(slug)
            };
            update(db, "claim_state", slug, None, &columns, &row, old)?;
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
// Only compile column names from the two fixed lists above, never request data.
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
            let elig = crate::eligibility::compute_eligibility_from_store(store, catalog);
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
                let is_on = store
                    .with_connection(|db| {
                        db.query_row(
                            "SELECT auto_enabled FROM claim_state WHERE slug = ?1",
                            [&slug],
                            |r| r.get::<_, i64>(0),
                        )
                        .optional()
                    })
                    .unwrap_or(None)
                    == Some(1);
                if is_on {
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
    r.with_state(Rewards {
        store,
        fixed,
        client,
        rates,
        lock: Default::default(),
    })
}
