//! Shared daily reward observations, account-scoped marks and panel rules.
use crate::{
    flag, name, s,
    schedule::{SKEW, TTL, Time, Window, iso, parse},
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub fn scrub(detail: &str) -> String {
    static HEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"0x[0-9a-fA-F]{40,}").unwrap());
    static EMAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\w.+-]+@[\w-]+(?:\.[\w-]+)+").unwrap());
    EMAIL
        .replace_all(&HEX.replace_all(detail, "0x…"), "…@…")
        .trim()
        .chars()
        .take(200)
        .collect()
}

#[derive(Default, Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Observation {
    pub adapter: bool,
    /// Loss of access to a saved secret does not confirm the owner removed it.
    pub unreadable_login: bool,
    /// Synthetic account generation. No login data or fingerprint.
    pub account: Option<u64>,
    pub status: Option<Value>,
    pub claim: Option<Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub slug: String,
    pub at: String,
    pub trigger: String,
    pub result: String,
    pub amount: Option<f64>,
    pub currency: Option<String>,
    pub detail: String,
    pub account: Option<u64>,
    pub actor: Option<i64>,
}

impl Entry {
    /// Only an observed successful claim may put an amount in the log.
    pub fn record(
        slug: &str,
        now: Time,
        trigger: &str,
        actor: Option<i64>,
        account: Option<u64>,
        out: &Outcome,
    ) -> Self {
        let claimed = out.result == "claimed";
        Self {
            slug: slug.into(),
            at: iso(now),
            trigger: trigger.into(),
            actor,
            account,
            result: out.result.into(),
            amount: if claimed { out.amount } else { None },
            currency: if claimed { out.currency.clone() } else { None },
            detail: scrub(&out.detail),
        }
    }

    pub fn public(&self) -> Value {
        json!({"at":self.at,"trigger":self.trigger,"result":self.result,
            "amount":self.amount,"currency":self.currency,"detail":scrub(&self.detail)})
    }
}

pub fn log(entries: &[Entry], slug: &str, limit: i64) -> Vec<Value> {
    let mut rows: Vec<_> = entries.iter().rev().filter(|e| e.slug == slug).collect();
    rows.sort_by(|a, b| b.at.cmp(&a.at));
    rows.into_iter()
        .take(limit.clamp(1, 500) as usize)
        .map(Entry::public)
        .collect()
}

#[derive(Debug, Default)]
pub struct Marks {
    pub last: Option<Value>,
    pub satisfied: Option<Time>,
    pub opened: Option<Time>,
}

pub fn marks(entries: &[Entry], slug: &str, account: Option<u64>, now: Time) -> Marks {
    let mut marks = Marks::default();
    let mut latest = None;
    for e in entries.iter().filter(|e| e.slug == slug) {
        let Some(at) = parse(&json!(e.at)).filter(|at| *at <= now + SKEW) else {
            continue;
        };
        if latest.is_none_or(|t| at >= t) {
            latest = Some(at);
            marks.last = Some(e.public());
        }
        match e.result.as_str() {
            "opened" => marks.opened = marks.opened.max(Some(at)),
            "skipped" | "claimed"
                if account.is_none() || e.account.is_none() || account == e.account =>
            {
                marks.satisfied = marks.satisfied.max(Some(at))
            }
            _ => {}
        }
    }
    marks
}

pub fn reward(service: &Value) -> Option<&Value> {
    let r = &service["daily_reward"];
    (r["exists"] == true).then_some(r)
}

fn verdict(reward: &Value) -> &str {
    reward["auto_claim"]["verdict"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
}

pub fn unavailable<'a>(reward: &'a Value, obs: &Observation) -> Option<&'a str> {
    match verdict(reward) {
        "allowed" if !obs.adapter => Some("no_adapter"),
        "allowed" if obs.account.is_none() => Some("no_credentials"),
        "allowed" => None,
        other => Some(other),
    }
}

pub fn status_at(row: &Value, obs: &Observation, now: Time) -> Option<Time> {
    if row["status_account"].as_u64() != obs.account {
        return None;
    }
    parse(&row["status_at"]).filter(|t| *t <= now + SKEW)
}

pub fn evaluate(
    service: &Value,
    now: Time,
    row: &Value,
    marks: &Marks,
    obs: &Observation,
) -> Option<Value> {
    let r = reward(service)?;
    let window = Window::from_reward(r);
    let reason = unavailable(r, obs);
    let offered = reason.is_none();
    let done = window.satisfied(now, marks.satisfied);
    let due = if done || !offered {
        Some(!done)
    } else if status_at(row, obs, now).is_some_and(|at| now - at <= TTL)
        && !row["status_due"].is_null()
    {
        Some(flag(&row["status_due"]))
    } else {
        None
    };
    let show = offered && due == Some(true);
    let enabled = flag(&row["auto_enabled"]);
    let paused = row["paused"].as_str().filter(|p| enabled && !p.is_empty());
    let state = match (paused, due) {
        (Some(_), _) => "needs_you",
        (_, None) => "unknown",
        (_, Some(true)) => "due",
        _ if done => "done",
        _ => "waiting",
    };
    let opened = marks.opened.filter(|at| {
        !done
            && *at <= now + SKEW
            && window.start(now).is_none_or(|d| *at >= d)
            && marks.satisfied.is_none_or(|d| d > now + SKEW || *at > d)
    });
    let terms = &r["auto_claim"];
    let next = if enabled && offered {
        window.next_try(now, row).map(iso)
    } else {
        None
    };
    Some(json!({
        "slug":service["slug"],"name":name(service),"what":s(&r["what"]),"how":s(&r["how"]),
        "window":r["window"],"hours":r["hours"],"claim":r["claim"],"url":s(&r["url"]),
        "manual":if offered {"call"} else {"open"},"due":due,"state":state,
        "next_window_at":if done {window.next(now,marks.satisfied).map(iso)} else {None},
        "amount":show.then_some(&row["status_amount"]),"currency":show.then_some(&row["status_currency"]),
        "last":marks.last,"opened_at":opened.map(iso),
        "auto":{"offered":offered,"reason":reason.unwrap_or_default(),"enabled":enabled && offered,
            "paused":paused,"verdict":verdict(r),"clause":terms["clause"],"source":terms["source"],
            "checked":terms["checked"],"next_attempt_at":next}
    }))
}

#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub result: &'static str,
    pub detail: String,
    pub amount: Option<f64>,
    pub currency: Option<String>,
    pub retry_after: f64,
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}

/// Interpret only inert status/amount data. Unknown words never become log text.
pub fn award(value: &Value) -> Outcome {
    let idle = |detail: &str| Outcome {
        result: "not_due",
        detail: detail.into(),
        ..Default::default()
    };
    if !value.is_object() {
        return idle("");
    }
    match s(&value["status"]).to_lowercase().as_str() {
        "claimed" => idle("status claimed"),
        "awarded" => {
            let raw = &value["amount"];
            if raw.is_null() || raw == "" || raw == false {
                return idle("not awarded");
            }
            match raw.as_bool().map(f64::from).or_else(|| number(raw)) {
                Some(n) if n > 0. => Outcome {
                    result: "due",
                    amount: Some(n),
                    currency: Some("MYST".into()),
                    ..Default::default()
                },
                Some(0.) => idle("not awarded"),
                _ => unexpected(),
            }
        }
        "" | "none" | "pending" | "not_awarded" => idle("not awarded"),
        _ => idle("unknown status"),
    }
}

fn unexpected() -> Outcome {
    Outcome {
        result: "error",
        detail: "unexpected answer".into(),
        ..Default::default()
    }
}

/// Synthetic adapter observations use an allowlist and never imply a successful claim.
pub fn outcome(value: &Value, check: bool) -> Outcome {
    if check && value.get("status").is_some() {
        return award(value);
    }
    let result = match s(&value["result"]) {
        "due" => "due",
        "not_due" => "not_due",
        "claimed" if !check => "claimed",
        "captcha" => "captcha",
        "auth" => "auth",
        "rate_limited" => "rate_limited",
        "error" => "error",
        _ => return unexpected(),
    };
    let mut out = Outcome {
        result,
        detail: scrub(s(&value["detail"])),
        retry_after: number(&value["retry_after"]).unwrap_or(0.),
        ..Default::default()
    };
    if matches!(result, "claimed" | "due") {
        if !value["amount"].is_null() {
            let Some(amount) = number(&value["amount"]).filter(|n| *n > 0.) else {
                return unexpected();
            };
            out.amount = Some(amount);
        }
        out.currency = value["currency"].as_str().map(str::to_owned);
    }
    out
}
