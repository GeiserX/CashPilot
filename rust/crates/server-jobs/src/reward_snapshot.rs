//! Shared snapshot of in-use services, obligation facts, claim observations, and
//! persisted claim/obligation state. Used by both the HTTP reward/obligation routes
//! and the scheduled `ClaimsTick` and `Obligations` jobs so pages and background
//! jobs always judge the same facts.

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_catalog::{Catalog, Overlay};
use cashpilot_claims_api::{
    Scene,
    calendar::{Facts, date as parse_calendar_date},
    rewards::{Entry, Observation},
    schedule::parse as parse_schedule_time,
};
use cashpilot_collectors_live::{
    COLLECTOR_SLUGS, collector_args, credential_lifetime, durable_alternative, login_fingerprint,
};
use cashpilot_store_server::store::ConfigSnapshot;
use chrono::{DateTime, Datelike, FixedOffset, Utc};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value, json};

use crate::LiveRates;

type Config = BTreeMap<String, String>;

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn json_object(text: &str) -> Option<Value> {
    serde_json::from_str::<Map<String, Value>>(text)
        .ok()
        .map(Value::Object)
}

fn json_array(text: &str) -> Option<Value> {
    serde_json::from_str::<Vec<Value>>(text)
        .ok()
        .map(Value::Array)
}

/// Resolve the owner's local wall-clock time (`user_preferences.timezone` -> `TZ` -> UTC).
pub fn owner_local_datetime(
    db: &Connection,
    now: DateTime<Utc>,
) -> rusqlite::Result<DateTime<FixedOffset>> {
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

pub fn records(db: &Connection, sql: &str) -> rusqlite::Result<Vec<Value>> {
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

/// Account numbers are local to a snapshot. Consent and history always use full
/// login fingerprints on disk, and neither crosses the response boundary.
#[derive(Default)]
pub struct Accounts(Vec<String>);

impl Accounts {
    pub fn id(&mut self, fp: Option<&str>) -> Option<u64> {
        let fp = fp?;
        if let Some(i) = self.0.iter().position(|v| v == fp) {
            return Some(i as u64);
        }
        self.0.push(fp.to_owned());
        Some((self.0.len() - 1) as u64)
    }

    pub fn fp(&self, id: Option<u64>) -> Option<&str> {
        self.0.get(id? as usize).map(String::as_str)
    }
}

fn decode_base64url_no_pad(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            b'=' => break,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn jwt_times(value: &str) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
    let parts: Vec<&str> = value.trim().split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty()) {
        return (None, None);
    }
    let Some(raw) = decode_base64url_no_pad(parts[1]) else {
        return (None, None);
    };
    let Ok(Value::Object(claims)) = serde_json::from_slice::<Value>(&raw) else {
        return (None, None);
    };
    let stamp = |k: &str| -> Option<DateTime<Utc>> {
        let secs = claims.get(k)?.as_f64()?;
        if !secs.is_finite() {
            return None;
        }
        let whole = secs.floor();
        let micros = ((secs - whole) * 1e6).round() as u32;
        // A date past year 9999 is no expiry, for example one written in milliseconds.
        DateTime::from_timestamp(whole as i64, micros.min(999_999) * 1000)
            .filter(|at| (1..=9999).contains(&at.year()))
    };
    let exp = stamp("exp");
    if exp.is_none() {
        return (None, None);
    }
    (stamp("iat"), exp)
}

fn add_credentials(
    db: &Connection,
    facts: &mut BTreeMap<String, Facts>,
    config: &Config,
    now: DateTime<Utc>,
    local: DateTime<FixedOffset>,
    rejected: &BTreeSet<String>,
) -> rusqlite::Result<()> {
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
            let (issued, expires) = jwt_times(value);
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
                let Some(at) = parse_schedule_time(&json!(stamp)) else {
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
            facts
                .entry(slug.into())
                .or_default()
                .credentials
                .push(json!({
                    "field": field,
                    "status": status,
                    "occurrence": stamp,
                    "due": due,
                    "rejected": rejected.contains(slug),
                }));
        }
    }
    Ok(())
}

/// Reload persisted `obligation_state` (and `claim_state` + `claim_log` when `!reminders`)
/// into `scene.seed`.
pub fn reload_seed(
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

/// Build the full `Scene` and local `Accounts` table from the live database,
/// matching the HTTP reward and obligation routes identically.
#[allow(clippy::too_many_arguments)]
pub fn build_reward_snapshot(
    db: &Connection,
    settings: &ConfigSnapshot,
    catalog: &Catalog,
    overlay: &Overlay,
    rates: &LiveRates,
    now: DateTime<Utc>,
    reminders: bool,
    rejected: &BTreeSet<String>,
) -> rusqlite::Result<(Scene, Accounts)> {
    let config = &settings.values;
    let mut scene = Scene {
        now: Some(now.fixed_offset()),
        local_now: reminders
            .then(|| owner_local_datetime(db, now))
            .transpose()?,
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
        let Some(info) = json_object(s(&w["system_info"])) else {
            uncertain_all = true;
            continue;
        };
        let phone = info["device_type"] == "android"
            || s(&info["os"]).trim().eq_ignore_ascii_case("android");
        let inventory =
            json_array(s(&w[if phone { "apps" } else { "containers" }])).unwrap_or(Value::Null);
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
                && let Some(day) = parse_calendar_date(&p["day"])
            {
                f.payouts.push(day);
            }
        }
        add_credentials(
            db,
            &mut facts,
            config,
            now,
            scene.local_now.unwrap(),
            rejected,
        )?;
    }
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
    let rate_snap = rates.snapshot();
    scene.fiat_per_usd = rate_snap.fiat;
    scene.usd_per_token = rate_snap.crypto_usd;
    reload_seed(db, &mut scene, &mut accounts, reminders)?;
    Ok((scene, accounts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reminder_reads_only_a_real_expiry_from_a_token() {
        let token = |claims: &str| {
            // URL-safe base64 without padding, as in a real token.
            const ALPHABET: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut text = String::new();
            for chunk in claims.as_bytes().chunks(3) {
                let word = chunk
                    .iter()
                    .chain(&[0, 0])
                    .take(3)
                    .fold(0, |word, b| word << 8 | usize::from(*b));
                for i in 0..=chunk.len() {
                    text.push(ALPHABET[word >> (18 - 6 * i) & 63] as char);
                }
            }
            format!("h.{text}.s")
        };
        let at = |secs| DateTime::from_timestamp(secs, 0);
        let day = 1_798_761_600;
        assert_eq!(
            jwt_times(&token(r#"{"iat":1798675200,"exp":1798761600}"#)),
            (at(day - 86_400), at(day))
        );
        // A normal expiry, one ten years away, and the last second of year 9999.
        for exp in [day, 2_114_121_600, 253_402_300_799] {
            let claims = format!(r#"{{"exp":{exp}}}"#);
            assert_eq!(jwt_times(&token(&claims)), (None, at(exp)), "{exp}");
        }
        for claims in [
            r#"{"sub":"x"}"#,
            r#"{"exp":true}"#,
            r#"{"exp":"2027-01-01"}"#,
            r#"{"exp":1e20}"#,
            r#"{"exp":253402300800}"#,
            // Milliseconds are no expiry 57,000 years away.
            r#"{"exp":1798761600000}"#,
            "[1,2,3]",
        ] {
            assert_eq!(jwt_times(&token(claims)), (None, None), "{claims}");
        }
        for plain in ["", "opaque", "a.b", "a.b.c.d", "a.!.c"] {
            assert_eq!(jwt_times(plain), (None, None), "{plain}");
        }
    }
}
