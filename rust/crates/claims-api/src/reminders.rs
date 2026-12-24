//! Money waiting. Evaluation updates only anchor fields in the supplied working state.
use crate::calendar::{Clock, Facts, clock_start, date, merge_anchor, open_occurrences, stage_for};
use crate::{array, flag, name, s, tr};
use chrono::{Duration, NaiveDate as Date};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub type State = BTreeMap<String, BTreeMap<String, Value>>;
pub const PREFIX: &str = "credential:";
const CASH: &str = "cash-out";

#[derive(Default)]
pub struct Evaluation {
    pub items: Vec<Value>,
    pub muted: Vec<Value>,
}

pub fn known(service: &Value, rule: &str) -> bool {
    if service.is_null() || service["status"] == "dead" {
        return false;
    }
    if let Some(field) = rule.strip_prefix(PREFIX) {
        return !field.is_empty();
    }
    matches!(rule, "*" | CASH)
        || array(&service["obligations"])
            .iter()
            .any(|r| r["id"] == rule)
}

fn done(row: &Value) -> impl Iterator<Item = &str> {
    s(&row["done_for"]).split(',').filter(|o| !o.is_empty())
}

pub fn finish(row: &mut Value, rule: &Value, occurrence: &str, today: Date, uid: Option<i64>) {
    let mut kept = BTreeSet::new();
    if !rule.is_null() && rule["when"].get("since").is_none() {
        let open: BTreeSet<_> = open_occurrences(rule, today)
            .into_iter()
            .map(|(d, _)| d.to_string())
            .collect();
        kept.extend(done(row).filter(|o| open.contains(*o)).map(str::to_owned));
    }
    kept.insert(occurrence.to_owned());
    row["done_for"] = json!(kept.into_iter().collect::<Vec<_>>().join(","));
    row["done_at"] = json!(today);
    row["updated_by"] = json!(uid);
}

pub fn close_claim(state: &mut State, service: &Value, utc_day: Date, uid: Option<i64>) {
    for rule in array(&service["obligations"]) {
        if rule["action"] != "claim" || rule["when"].get("since").is_some() {
            continue;
        }
        if let Some(start) = open_occurrences(rule, utc_day)
            .into_iter()
            .map(|(d, _)| d)
            .filter(|d| *d <= utc_day)
            .max()
        {
            let row = state
                .entry(s(&service["slug"]).into())
                .or_default()
                .entry(s(&rule["id"]).into())
                .or_default();
            finish(row, rule, &start.to_string(), utc_day, uid);
        }
    }
}

fn settle(
    mut item: Value,
    row: &Value,
    today: Date,
    last_warning: Option<i64>,
    recheck: bool,
) -> Option<Value> {
    if item["can_done"] == true && done(row).any(|o| item["occurrence"] == o) {
        if !recheck || date(&row["done_at"]).is_none_or(|d| (today - d).num_days() < 14) {
            return None;
        }
        item["stage"] = json!("recheck");
    }
    let limit = date(&item["due"])
        .zip(last_warning)
        .and_then(|(d, w)| d.checked_sub_signed(Duration::try_days(w)?));
    let snooze = limit.is_none_or(|d| today < d);
    item["can_snooze"] = json!(snooze);
    if snooze && date(&row["snoozed_until"]).is_some_and(|d| today < d) {
        return None;
    }
    Some(item)
}

fn base(service: &Value, rule: &str, kind: &str, action: &str) -> Value {
    json!({"slug":service["slug"],"name":name(service),"rule":rule,"kind":kind,"action":action,
        "title":"","loss":"","occurrence":"","stage":"","due":null,"days_left":null,
        "censored":false,"closes":null,"how":"","url":"","source":"","checked":"",
        "can_done":true,"can_snooze":true})
}

fn url(service: &Value) -> &str {
    s(&service["cashout"]["dashboard_url"])
}

fn clear_anchor(row: &mut Value) {
    if !row["anchor_at"].is_null() {
        row["anchor_at"] = Value::Null;
        row["anchor_censored"] = json!(false);
    }
}

fn candidates(
    rule: &Value,
    facts: &Facts,
    row: &mut Value,
    today: Date,
) -> Vec<(Date, Date, bool)> {
    let when = &rule["when"];
    let Some(since) = when["since"].as_str() else {
        return open_occurrences(rule, today)
            .into_iter()
            .map(|(o, d)| (o, d, false))
            .collect();
    };
    let (start, censored) = match clock_start(since, facts) {
        Clock::Unknown => return vec![],
        Clock::Inactive => {
            clear_anchor(row);
            return vec![];
        }
        Clock::Active { start, censored } => merge_anchor(
            start,
            censored,
            date(&row["anchor_at"]),
            flag(&row["anchor_censored"]),
        ),
    };
    row["anchor_at"] = json!(start);
    row["anchor_censored"] = json!(censored);
    when["days"]
        .as_i64()
        .and_then(Duration::try_days)
        .and_then(|span| start.checked_add_signed(span))
        .map(|due| (start, due, censored))
        .into_iter()
        .collect()
}

fn rule_items(
    service: &Value,
    rule: &Value,
    facts: &Facts,
    row: &mut Value,
    today: Date,
    muted: bool,
) -> Vec<Value> {
    let windows = candidates(rule, facts, row, today);
    if muted || flag(&row["muted"]) {
        return vec![];
    }
    let mut warn: Vec<_> = array(&rule["warn_days"])
        .iter()
        .filter_map(Value::as_i64)
        .collect();
    if warn.is_empty() {
        warn = vec![30, 7, 1]
    }
    let fixed = rule["when"].get("date").is_some();
    windows
        .into_iter()
        .filter_map(|(occ, due, censored)| {
            let left = (due - today).num_days();
            let stage = stage_for(left, &warn)?;
            let mut item = base(service, s(&rule["id"]), "rule", s(&rule["action"]));
            for key in ["title", "loss", "how", "source", "checked"] {
                item[key] = json!(s(&rule[key]))
            }
            item["url"] = json!(
                rule["url"]
                    .as_str()
                    .filter(|u| !u.is_empty())
                    .unwrap_or_else(|| url(service))
            );
            item["occurrence"] = json!(occ);
            item["stage"] = json!(if fixed && occ == today {
                "closing"
            } else {
                stage.as_str()
            });
            item["due"] = json!(due);
            item["days_left"] = json!(left);
            item["censored"] = json!(censored);
            item["closes"] = json!(fixed.then_some(occ));
            settle(
                item,
                row,
                today,
                warn.iter().copied().min(),
                rule["when"].get("since").is_some(),
            )
        })
        .collect()
}

fn cashout(
    service: &Value,
    facts: &Facts,
    row: &mut Value,
    today: Date,
    muted: bool,
    catalog: Option<&cashpilot_i18n::Catalog<'_>>,
) -> Option<Value> {
    if !facts.collected || service["cashout"]["method"] == "auto" {
        return None;
    }
    let (balance, minimum, usd) = (facts.balance?, facts.minimum?, facts.balance_usd?);
    if balance <= 0. || balance < minimum || usd < 5. {
        clear_anchor(row);
        return None;
    }
    let start = date(&row["anchor_at"])
        .filter(|d| *d <= today)
        .unwrap_or(today);
    row["anchor_at"] = json!(start);
    row["anchor_censored"] = json!(false);
    if muted || flag(&row["muted"]) {
        return None;
    }
    let mut item = base(service, CASH, CASH, "withdraw");
    item["title"] = json!(tr(
        catalog,
        "obligations.cash_out.title",
        json!({"name":name(service)})
    ));
    item["loss"] = json!(tr(catalog, "obligations.cash_out.loss", Value::Null));
    item["how"] = json!(s(&service["cashout"]["notes"]).trim());
    item["url"] = json!(url(service));
    item["occurrence"] = json!(start);
    item["stage"] = json!(if (today - start).num_days() < 30 {
        "ready"
    } else {
        "still-ready"
    });
    item["balance"] = json!(balance);
    item["balance_usd"] = json!(usd);
    item["currency"] = json!(facts.currency);
    settle(item, row, today, None, true)
}

fn expiry(
    service: &Value,
    fact: &Value,
    row: &Value,
    today: Date,
    catalog: Option<&cashpilot_i18n::Catalog<'_>>,
) -> Option<Value> {
    let status = s(&fact["status"]);
    if flag(&row["muted"])
        || flag(&fact["rejected"])
        || !matches!(status, "expiring_soon" | "likely_expired")
    {
        return None;
    }
    let field = s(&fact["field"]);
    let mut item = base(service, &format!("{PREFIX}{field}"), "credential", "renew");
    let due = date(&fact["due"]);
    let expired = status == "likely_expired" || due.is_some_and(|d| d < today);
    item["title"] = json!(tr(
        catalog,
        "obligations.credential.title",
        json!({"name":name(service),"field":field})
    ));
    item["loss"] = json!(tr(catalog, "obligations.credential.loss", Value::Null));
    item["how"] = json!(tr(catalog, "obligations.credential.how", Value::Null));
    item["occurrence"] = json!(s(&fact["occurrence"]));
    item["stage"] = json!(if expired { "expired" } else { "expiring" });
    item["due"] = json!(due);
    item["days_left"] = json!(due.map(|d| (d - today).num_days()));
    item["can_done"] = json!(false);
    settle(item, row, today, Some(0), false)
}

fn muted_title(
    service: &Value,
    rule: &str,
    catalog: Option<&cashpilot_i18n::Catalog<'_>>,
) -> Option<String> {
    match rule {
        "*" => Some(tr(catalog, "obligations.muted.every", Value::Null)),
        CASH => Some(tr(catalog, "obligations.muted.cash_out", Value::Null)),
        _ if rule.starts_with(PREFIX) => Some(tr(
            catalog,
            "obligations.muted.credential",
            json!({"field":&rule[PREFIX.len()..]}),
        )),
        _ => array(&service["obligations"])
            .iter()
            .find(|r| r["id"] == rule)
            .and_then(|r| r["title"].as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_owned),
    }
}

fn group(item: &Value) -> u8 {
    if matches!(s(&item["stage"]), "overdue" | "expired" | "closing") {
        0
    } else if item["days_left"].as_i64().is_some_and(|n| n <= 7) {
        1
    } else if item["kind"] == CASH {
        2
    } else {
        3
    }
}

pub fn evaluate(
    services: &[Value],
    facts: &BTreeMap<String, Facts>,
    state: &mut State,
    today: Date,
) -> Evaluation {
    evaluate_in(services, facts, state, today, None)
}

pub fn evaluate_in(
    services: &[Value],
    facts: &BTreeMap<String, Facts>,
    state: &mut State,
    today: Date,
    catalog: Option<&cashpilot_i18n::Catalog<'_>>,
) -> Evaluation {
    let mut out = Evaluation::default();
    for service in services {
        let slug = s(&service["slug"]);
        let Some(f) = facts.get(slug) else { continue };
        if slug.is_empty() || slug.starts_with("custom-") || service["status"] == "dead" {
            continue;
        }
        let rows = state.entry(slug.into()).or_default();
        let muted = rows.get("*").is_some_and(|r| flag(&r["muted"]));
        let mut withdraw = false;
        for rule in array(&service["obligations"]) {
            let row = rows.entry(s(&rule["id"]).into()).or_default();
            let items = rule_items(service, rule, f, row, today, muted);
            withdraw |= rule["action"] == "withdraw" && !items.is_empty();
            out.items.extend(items);
        }
        out.items.extend(cashout(
            service,
            f,
            rows.entry(CASH.into()).or_default(),
            today,
            muted || withdraw,
            catalog,
        ));
        if !muted {
            for fact in &f.credentials {
                let key = format!("{PREFIX}{}", s(&fact["field"]));
                out.items.extend(expiry(
                    service,
                    fact,
                    rows.get(&key).unwrap_or(&Value::Null),
                    today,
                    catalog,
                ));
            }
        }
        for (rule, row) in rows.iter() {
            if flag(&row["muted"])
                && let Some(title) = muted_title(service, rule, catalog)
            {
                out.muted
                    .push(json!({"slug":slug,"rule":rule,"name":name(service),"title":title}));
            }
        }
    }
    out.muted.sort_by(|a, b| s(&a["slug"]).cmp(s(&b["slug"])));
    out.items.sort_by(|a, b| {
        let amount = |i: &Value| i["balance_usd"].as_f64().unwrap_or(0.);
        let left = |i: &Value| i["days_left"].as_i64().unwrap_or(1_000_000);
        group(a)
            .cmp(&group(b))
            .then_with(|| amount(b).total_cmp(&amount(a)))
            .then_with(|| left(a).cmp(&left(b)))
            .then_with(|| {
                s(&a["name"])
                    .to_lowercase()
                    .cmp(&s(&b["name"]).to_lowercase())
            })
            .then_with(|| s(&a["rule"]).cmp(s(&b["rule"])))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_url_never_falls_back_to_website() {
        let with_dash = json!({
            "website": "https://ref.example/signup",
            "cashout": {"dashboard_url": "https://dash.example/account"}
        });
        assert_eq!(url(&with_dash), "https://dash.example/account");

        let website_only = json!({
            "website": "https://ref.example/signup",
            "cashout": {}
        });
        assert_eq!(url(&website_only), "");
    }
}
