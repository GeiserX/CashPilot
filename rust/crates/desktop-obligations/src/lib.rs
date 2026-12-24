//! E07/E08 engine: Go `internal/obligations/obligations.go` at `9aeb83bc`, line
//! by line, plus the `obligation_state` and `obligation_anchors` statements of
//! `internal/store/obligations.go`.
//!
//! The engine is pure: no I/O and no clock. The caller reads the facts and the
//! stored state, passes today in, and stores the clock starts that come back.
//! Unknown is never shown as safe.

#![deny(unsafe_code)]

pub mod store;

use cashpilot_desktop_app::ReminderItem;
use cashpilot_desktop_app::i18n;
use chrono::{Datelike, Duration, NaiveDate};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Go `CashoutFloorUSD`.
pub const CASHOUT_FLOOR_USD: f64 = 5.0;
/// Go `CashoutStillReadyDays`.
pub const CASHOUT_STILL_READY_DAYS: i64 = 30;
/// Go `RecheckDays`.
pub const RECHECK_DAYS: i64 = 14;
/// Go `CashOut`.
pub const CASH_OUT: &str = "cash-out";
/// Go `WholeService`.
pub const WHOLE_SERVICE: &str = "*";
pub const KIND_RULE: &str = "rule";
pub const KIND_CASH_OUT: &str = "cash-out";
/// Go `Closing`.
pub const CLOSING: &str = "closing";
/// Go `DefaultWarnDays`.
pub const DEFAULT_WARN_DAYS: &[i64] = &[30, 7, 1];
/// Go `SnoozeDays`.
pub const SNOOZE_DAYS: &[i64] = &[1, 7];

/// Go's refusals (`obligations.go:731-738`), English in Go too.
pub const ERR_UNKNOWN_REMINDER: &str = "no such reminder";
pub const ERR_NOT_DUE: &str = "this reminder is not due now";
pub const ERR_CLEARS_ITSELF: &str = "this one clears by itself once it is fixed";
pub const ERR_SNOOZE_DAYS: &str = "a snooze is a day or a week";
pub const ERR_TOO_CLOSE: &str = "too close to its deadline to snooze";
pub const ERR_UNKNOWN_ACTION: &str = "the action must be done, snooze, mute or unmute";

/// Go `catalog.ObligationWhen`. The window reads camelCase names, and the service files
/// write snake_case.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct When {
    pub date: String,
    pub every: String,
    pub on: i64,
    #[serde(alias = "due_days")]
    pub due_days: i64,
    pub since: String,
    pub days: i64,
}

/// Go `catalog.Obligation`, with the names of [`When`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Rule {
    pub id: String,
    pub action: String,
    pub title: String,
    pub loss: String,
    pub how: String,
    pub url: String,
    pub when: When,
    #[serde(alias = "warn_days")]
    pub warn_days: Vec<i64>,
    pub source: String,
    pub checked: String,
}

/// The catalog fields of one service the engine reads.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Service {
    pub slug: String,
    pub name: String,
    pub status: String,
    pub custom: bool,
    pub website: String,
    pub signup_url: String,
    pub cashout_method: String,
    pub cashout_dashboard_url: String,
    pub cashout_notes: String,
    pub obligations: Vec<Rule>,
}

/// Go `Reading`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    pub day: NaiveDate,
    pub balance: f64,
}

/// Go `Facts`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    pub readings: Vec<Reading>,
    pub balance: Option<f64>,
    pub currency: String,
    pub balance_usd: Option<f64>,
    pub minimum: Option<f64>,
    pub payouts: Vec<NaiveDate>,
    pub collected: bool,
}

/// Go `State`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub anchor_at: String,
    pub anchor_censored: bool,
    pub done_for: String,
    pub done_at: String,
    pub snoozed_until: String,
    pub muted: bool,
}

/// Go `Key`.
pub type Key = (String, String);

/// Go `Muted`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Muted {
    pub slug: String,
    pub rule: String,
    pub name: String,
    pub title: String,
}

/// Go `Anchor`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Anchor {
    pub slug: String,
    pub rule: String,
    pub at: String,
    pub censored: bool,
}

/// One item with Go's hidden due date.
#[derive(Debug, Clone, PartialEq)]
pub struct Due {
    pub item: ReminderItem,
    due: Option<NaiveDate>,
}

/// Go `Evaluation`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Evaluation {
    pub items: Vec<ReminderItem>,
    pub muted: Vec<Muted>,
    pub anchors: Vec<Anchor>,
}

/// Go `Change`: `None` keeps the stored value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    pub done_for: Option<String>,
    pub done_at: Option<String>,
    pub snoozed_until: Option<String>,
    pub muted: Option<bool>,
}

/// Go `ParseDay`: the `YYYY-MM-DD` at the start of `s`.
pub fn parse_day(s: &str) -> Option<NaiveDate> {
    let head = s.get(..10)?;
    let b = head.as_bytes();
    if b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<u32> {
        let p = &head[r];
        if p.bytes().all(|c| c.is_ascii_digit()) {
            p.parse().ok()
        } else {
            None
        }
    };
    NaiveDate::from_ymd_opt(num(0..4)? as i32, num(5..7)?, num(8..10)?)
}

pub fn iso(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

fn add_days(d: NaiveDate, n: i64) -> NaiveDate {
    d.checked_add_signed(Duration::days(n)).unwrap_or(d)
}

fn days_between(from: NaiveDate, to: NaiveDate) -> i64 {
    (to - from).num_days()
}

/// Go `StageFor`.
pub fn stage_for(days_left: i64, warn_days: &[i64]) -> String {
    if days_left < 0 {
        return "overdue".to_owned();
    }
    let mut best = -1;
    for &w in warn_days {
        if days_left <= w && (best < 0 || w < best) {
            best = w;
        }
    }
    if best < 0 {
        return String::new();
    }
    if days_left == 0 {
        return "d0".to_owned();
    }
    format!("d{best}")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Activity {
    Unknown,
    Inactive,
    Active,
}

fn last_payout(f: &Facts) -> Option<NaiveDate> {
    let mut iter = f.payouts.iter();
    let mut last = *iter.next()?;
    for &p in iter {
        if p > last {
            last = p;
        }
    }
    Some(last)
}

/// Go `clockStart`.
fn clock_start(since: &str, f: &Facts) -> (Option<NaiveDate>, bool, Activity) {
    let readings = &f.readings;
    let (Some(first), Some(balance)) = (readings.first(), f.balance) else {
        return (None, false, Activity::Unknown);
    };
    let first = first.day;
    let paid = last_payout(f);
    if since == "over_minimum" {
        let Some(minimum) = f.minimum else {
            return (None, false, Activity::Unknown);
        };
        if !(balance >= minimum && balance > 0.0) {
            return (None, false, Activity::Inactive);
        }
        for (i, r) in readings.iter().enumerate() {
            if paid.is_some_and(|p| r.day < p) {
                continue;
            }
            if r.balance >= minimum {
                return (Some(r.day), i == 0, Activity::Active);
            }
        }
        return (
            Some(readings[readings.len() - 1].day),
            false,
            Activity::Active,
        );
    }
    if balance <= 0.0 {
        return (None, false, Activity::Inactive);
    }
    if since == "last_payout" {
        return match paid {
            Some(p) => (Some(p), false, Activity::Active),
            None => (Some(first), true, Activity::Active),
        };
    }
    let mut increased = None;
    for i in 1..readings.len() {
        if readings[i].balance > readings[i - 1].balance {
            increased = Some(readings[i].day);
        }
    }
    if since == "last_increase" {
        return match increased {
            Some(d) => (Some(d), false, Activity::Active),
            None => (Some(first), true, Activity::Active),
        };
    }
    match (increased, paid) {
        (Some(inc), Some(p)) => {
            if p > inc {
                (Some(p), false, Activity::Active)
            } else {
                (Some(inc), false, Activity::Active)
            }
        }
        (Some(inc), None) => (Some(inc), false, Activity::Active),
        (None, Some(p)) => (Some(p), false, Activity::Active),
        (None, None) => (Some(first), true, Activity::Active),
    }
}

/// Go `mergeAnchor`.
fn merge_anchor(live: NaiveDate, censored: bool, stored: Option<&State>) -> (NaiveDate, bool) {
    let Some(stored) = stored else {
        return (live, censored);
    };
    let Some(stored_at) = parse_day(&stored.anchor_at) else {
        return (live, censored);
    };
    if censored {
        if stored_at <= live {
            return (stored_at, stored.anchor_censored);
        }
        return (live, censored);
    }
    if !stored.anchor_censored && stored_at > live {
        return (stored_at, false);
    }
    (live, false)
}

/// Go `Occurrence`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Occurrence {
    pub opened: NaiveDate,
    pub due: NaiveDate,
}

/// Go `SafeDay`.
pub fn safe_day(closes: NaiveDate) -> NaiveDate {
    add_days(closes, -1)
}

/// Go `OpenOccurrences`.
pub fn open_occurrences(when: &When, today: NaiveDate) -> Vec<Occurrence> {
    if !when.date.is_empty() {
        return match parse_day(&when.date) {
            Some(closes) if closes >= today => vec![Occurrence {
                opened: closes,
                due: safe_day(closes),
            }],
            _ => Vec::new(),
        };
    }
    if when.every != "month" {
        return Vec::new();
    }
    let mut out = Vec::new();
    let (mut year, mut month) = (today.year(), today.month());
    for _ in 0..(when.due_days / 28 + 2) {
        // time.Date normalizes; `on` is 1..=28 once validWhen passed.
        if let Some(opened) = NaiveDate::from_ymd_opt(year, month, when.on.clamp(1, 28) as u32) {
            let due = add_days(opened, when.due_days);
            if opened <= today && today <= due {
                out.push(Occurrence { opened, due });
            }
        }
        if month == 1 {
            year -= 1;
            month = 12;
        } else {
            month -= 1;
        }
    }
    out.sort_by_key(|o| o.opened);
    out
}

/// Go `validWhen`.
fn valid_when(w: &When) -> bool {
    let mut forms = 0;
    let mut ok = true;
    if !w.date.is_empty() {
        forms += 1;
        ok = parse_day(&w.date).is_some();
    }
    if !w.every.is_empty() {
        forms += 1;
        ok = ok && w.every == "month" && w.on >= 1 && w.on <= 28 && w.due_days > 0;
    }
    if !w.since.is_empty() {
        forms += 1;
        if !matches!(
            w.since.as_str(),
            "over_minimum" | "last_activity" | "last_increase" | "last_payout"
        ) {
            ok = false;
        }
        ok = ok && w.days > 0;
    }
    forms == 1 && ok
}

/// Go `registrableDomain`.
pub fn registrable_domain(raw: &str) -> String {
    if !raw.starts_with("https://") {
        return String::new();
    }
    let Ok(u) = url::Url::parse(raw) else {
        return String::new();
    };
    let host = u.host_str().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let lower = host.to_lowercase();
    let labels: Vec<&str> = lower
        .trim_end_matches('.')
        .split('.')
        .filter(|l| !l.is_empty())
        .collect();
    if labels.len() < 2 {
        return String::new();
    }
    let (sld, tld) = (labels[labels.len() - 2], labels[labels.len() - 1]);
    // A country code under a shared second level (`co.uk`, `com.au`) is a public
    // suffix, not a site: it matches nothing, so the check fails closed as Go's
    // comment says (`obligations.go:417-419`).
    if tld.len() == 2 && SHARED_SECOND_LEVELS.contains(&sld) {
        return String::new();
    }
    format!("{sld}.{tld}")
}

/// Whether a rule URL belongs to the service: its host is one of the
/// service's own hosts or a subdomain of one. Go compares the last two labels
/// (`obligations.go:395-401`), which lets `unrelated.github.io` pass for a
/// `service.github.io` site; without the public suffix list a shared suffix
/// cannot be told apart from a site, so a sibling host fails closed.
pub fn owns_rule_url(rule_url: &str, sites: &[&str]) -> bool {
    if registrable_domain(rule_url).is_empty() {
        return false;
    }
    let Some(host) = https_host(rule_url) else {
        return false;
    };
    sites.iter().any(|site| {
        !registrable_domain(site).is_empty()
            && https_host(site).is_some_and(|own| {
                host == own
                    || host
                        .strip_suffix(own.as_str())
                        .is_some_and(|sub| sub.ends_with('.'))
            })
    })
}

/// The lowercased host of an https URL, without a trailing dot.
fn https_host(raw: &str) -> Option<String> {
    if !raw.starts_with("https://") {
        return None;
    }
    let u = url::Url::parse(raw).ok()?;
    let host = u.host_str()?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = host.to_lowercase();
    let host = host.trim_end_matches('.');
    (!host.is_empty()).then(|| host.to_owned())
}

/// Second levels that country registries share between unrelated sites.
const SHARED_SECOND_LEVELS: &[&str] = &[
    "ac", "co", "com", "edu", "gob", "gov", "gv", "ltd", "me", "mil", "ne", "net", "nom", "or",
    "org", "plc", "sch",
];

/// Go `validRule`.
fn valid_rule(svc: &Service, rule: &Rule) -> bool {
    if rule.id.is_empty() || !valid_when(&rule.when) {
        return false;
    }
    if !rule.url.is_empty() {
        let sites = [
            svc.website.as_str(),
            svc.cashout_dashboard_url.as_str(),
            svc.signup_url.as_str(),
        ];
        if !owns_rule_url(&rule.url, &sites) {
            return false;
        }
    }
    for (i, &w) in rule.warn_days.iter().enumerate() {
        if w < 0 || (i > 0 && w >= rule.warn_days[i - 1]) {
            return false;
        }
    }
    true
}

fn key(slug: &str, rule: &str) -> Key {
    (slug.to_owned(), rule.to_owned())
}

fn is_muted(state: &BTreeMap<Key, State>, slug: &str, rule: &str) -> bool {
    state
        .get(&key(slug, WHOLE_SERVICE))
        .is_some_and(|s| s.muted)
        || state.get(&key(slug, rule)).is_some_and(|s| s.muted)
}

/// Go `DoneOccurrences`.
pub fn done_occurrences(row: &State) -> BTreeSet<String> {
    row.done_for
        .split(',')
        .filter(|o| !o.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Go `settle`.
fn settle(item: &mut Due, row: &State, today: NaiveDate, warn_days: &[i64], recheck: bool) -> bool {
    if item.item.can_done && done_occurrences(row).contains(&item.item.occurrence) {
        let done_at = parse_day(&row.done_at);
        match done_at {
            Some(d) if recheck && today >= add_days(d, RECHECK_DAYS) => {
                item.item.stage = "recheck".to_owned();
            }
            _ => return false,
        }
    }
    let limit = match (item.due, warn_days.iter().min()) {
        (Some(due), Some(&min)) => Some(add_days(due, -min)),
        _ => None,
    };
    item.item.can_snooze = limit.is_none_or(|l| l > today);
    if let Some(mut until) = parse_day(&row.snoozed_until) {
        if let Some(l) = limit
            && l < until
        {
            until = l;
        }
        if today < until {
            return false;
        }
    }
    true
}

fn default_url(svc: &Service) -> String {
    if !svc.cashout_dashboard_url.is_empty() {
        svc.cashout_dashboard_url.clone()
    } else {
        svc.website.clone()
    }
}

fn service_name(svc: &Service) -> String {
    if svc.name.is_empty() {
        svc.slug.clone()
    } else {
        svc.name.clone()
    }
}

/// Go `ruleItems`.
fn rule_items(
    svc: &Service,
    f: &Facts,
    state: &BTreeMap<Key, State>,
    today: NaiveDate,
    out: &mut Evaluation,
) -> Vec<ReminderItem> {
    let (slug, name) = (svc.slug.as_str(), service_name(svc));
    let mut items = Vec::new();
    for rule in &svc.obligations {
        if !valid_rule(svc, rule) {
            continue;
        }
        let warn: Vec<i64> = if rule.warn_days.is_empty() {
            DEFAULT_WARN_DAYS.to_vec()
        } else {
            rule.warn_days.clone()
        };
        let url = if rule.url.is_empty() {
            default_url(svc)
        } else {
            rule.url.clone()
        };
        let mut candidates: Vec<(NaiveDate, NaiveDate, bool)> = Vec::new();
        let stored = state.get(&key(slug, &rule.id));
        let is_clock = !rule.when.since.is_empty();
        if is_clock {
            let (live, censored, act) = clock_start(&rule.when.since, f);
            if act == Activity::Inactive {
                if stored.is_some_and(|s| !s.anchor_at.is_empty()) {
                    out.anchors.push(Anchor {
                        slug: slug.to_owned(),
                        rule: rule.id.clone(),
                        ..Default::default()
                    });
                }
                continue;
            }
            let Some(live) = live.filter(|_| act == Activity::Active) else {
                continue;
            };
            let (start, censored) = merge_anchor(live, censored, stored);
            let stored_at = stored.and_then(|s| parse_day(&s.anchor_at));
            let unchanged = stored.is_some_and(|s| {
                !s.anchor_at.is_empty() && stored_at == Some(start) && s.anchor_censored == censored
            });
            if !unchanged {
                out.anchors.push(Anchor {
                    slug: slug.to_owned(),
                    rule: rule.id.clone(),
                    at: iso(start),
                    censored,
                });
            }
            candidates.push((start, add_days(start, rule.when.days), censored));
        } else {
            for o in open_occurrences(&rule.when, today) {
                candidates.push((o.opened, o.due, false));
            }
        }
        if is_muted(state, slug, &rule.id) {
            continue;
        }
        let empty = State::default();
        let row = stored.unwrap_or(&empty);
        for (occurrence, due, censored) in candidates {
            let days_left = days_between(today, due);
            let mut stage = stage_for(days_left, &warn);
            if stage.is_empty() {
                continue;
            }
            let mut closes = String::new();
            if !rule.when.date.is_empty() {
                closes = iso(occurrence);
                if occurrence == today {
                    stage = CLOSING.to_owned();
                }
            }
            let mut item = Due {
                item: ReminderItem {
                    slug: slug.to_owned(),
                    name: name.clone(),
                    rule: rule.id.clone(),
                    kind: KIND_RULE.to_owned(),
                    action: rule.action.clone(),
                    title: rule.title.clone(),
                    loss: rule.loss.clone(),
                    how: rule.how.clone(),
                    url: url.clone(),
                    source: rule.source.clone(),
                    checked: rule.checked.clone(),
                    occurrence: iso(occurrence),
                    stage,
                    due: iso(due),
                    days_left: Some(days_left as i32),
                    censored,
                    closes,
                    can_done: true,
                    can_snooze: true,
                    ..Default::default()
                },
                due: Some(due),
            };
            if settle(&mut item, row, today, &warn, is_clock) {
                items.push(item.item);
            }
        }
    }
    items
}

/// Go `cashoutItem`.
fn cashout_item(
    svc: &Service,
    f: &Facts,
    state: &BTreeMap<Key, State>,
    today: NaiveDate,
    out: &mut Evaluation,
    locale: &str,
) -> Option<ReminderItem> {
    let slug = svc.slug.as_str();
    if !f.collected || svc.cashout_method == "auto" {
        return None;
    }
    let (Some(balance), Some(minimum), Some(usd)) = (f.balance, f.minimum, f.balance_usd) else {
        return None;
    };
    let empty = State::default();
    let stored = state.get(&key(slug, CASH_OUT)).unwrap_or(&empty);
    let ready = balance >= minimum && usd >= CASHOUT_FLOOR_USD && balance > 0.0;
    if !ready {
        if !stored.anchor_at.is_empty() {
            out.anchors.push(Anchor {
                slug: slug.to_owned(),
                rule: CASH_OUT.to_owned(),
                ..Default::default()
            });
        }
        return None;
    }
    let start = match parse_day(&stored.anchor_at) {
        Some(s) if s <= today => s,
        _ => {
            out.anchors.push(Anchor {
                slug: slug.to_owned(),
                rule: CASH_OUT.to_owned(),
                at: iso(today),
                censored: false,
            });
            today
        }
    };
    if is_muted(state, slug, CASH_OUT) {
        return None;
    }
    let name = service_name(svc);
    let stage = if days_between(start, today) >= CASHOUT_STILL_READY_DAYS {
        "still-ready"
    } else {
        "ready"
    };
    let mut item = Due {
        item: ReminderItem {
            slug: slug.to_owned(),
            name: name.clone(),
            rule: CASH_OUT.to_owned(),
            kind: KIND_CASH_OUT.to_owned(),
            action: "withdraw".to_owned(),
            title: i18n::t(locale, "go.obligations.cashOut.title", &[("name", &name)]),
            loss: i18n::t(locale, "go.obligations.cashOut.loss", &[]),
            how: svc.cashout_notes.trim().to_owned(),
            url: default_url(svc),
            occurrence: iso(start),
            stage: stage.to_owned(),
            can_done: true,
            can_snooze: true,
            balance: Some(balance),
            currency: f.currency.clone(),
            balance_usd: Some(usd),
            ..Default::default()
        },
        due: None,
    };
    if !settle(&mut item, stored, today, &[], true) {
        return None;
    }
    Some(item.item)
}

fn sort_key(it: &ReminderItem) -> (i32, f64, i64) {
    let group = if it.stage == "overdue" || it.stage == CLOSING {
        0
    } else if it.days_left.is_some_and(|d| d <= 7) {
        1
    } else if it.kind == KIND_CASH_OUT {
        2
    } else {
        3
    };
    let money = match (it.kind.as_str(), it.balance_usd) {
        (KIND_CASH_OUT, Some(usd)) => -usd,
        _ => 0.0,
    };
    let left = it.days_left.map(i64::from).unwrap_or(1_000_000);
    (group, money, left)
}

/// Go `less`.
fn less(a: &ReminderItem, b: &ReminderItem) -> bool {
    let (ga, ma, la) = sort_key(a);
    let (gb, mb, lb) = sort_key(b);
    if ga != gb {
        return ga < gb;
    }
    if ma != mb {
        return ma < mb;
    }
    if la != lb {
        return la < lb;
    }
    let (na, nb) = (a.name.to_lowercase(), b.name.to_lowercase());
    if na != nb {
        return na < nb;
    }
    a.rule < b.rule
}

/// Go `InUse`.
pub fn in_use(svc: &Service) -> bool {
    !svc.slug.is_empty() && svc.status != "dead" && !svc.custom && !svc.slug.starts_with("custom-")
}

/// Go `Evaluate`. `services` is the catalog in its list order.
pub fn evaluate(
    services: &[Service],
    facts: &BTreeMap<String, Facts>,
    state: &BTreeMap<Key, State>,
    today: NaiveDate,
    locale: &str,
) -> Evaluation {
    let mut out = Evaluation::default();
    let mut by_slug: BTreeMap<&str, &Service> = BTreeMap::new();
    for svc in services {
        let Some(f) = facts.get(&svc.slug) else {
            continue;
        };
        if !in_use(svc) {
            continue;
        }
        by_slug.insert(&svc.slug, svc);
        let rules = rule_items(svc, f, state, today, &mut out);
        let cash = cashout_item(svc, f, state, today, &mut out, locale);
        let has_withdraw = rules.iter().any(|r| r.action == "withdraw");
        out.items.extend(rules);
        if let Some(cash) = cash
            && !has_withdraw
        {
            out.items.push(cash);
        }
    }
    // sort.SliceStable with `less`.
    out.items.sort_by(|a, b| {
        if less(a, b) {
            std::cmp::Ordering::Less
        } else if less(b, a) {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    for ((slug, rule), row) in state {
        let Some(svc) = by_slug.get(slug.as_str()) else {
            continue;
        };
        if !row.muted {
            continue;
        }
        let title = match rule.as_str() {
            WHOLE_SERVICE => i18n::t(locale, "go.obligations.muted.all", &[]),
            CASH_OUT => i18n::t(locale, "go.obligations.muted.cashOut", &[]),
            _ => svc
                .obligations
                .iter()
                .rfind(|r| &r.id == rule)
                .map(|r| r.title.clone())
                .unwrap_or_default(),
        };
        if !title.is_empty() {
            out.muted.push(Muted {
                slug: slug.clone(),
                rule: rule.clone(),
                name: service_name(svc),
                title,
            });
        }
    }
    out
}

/// Go `KnownRule`.
pub fn known_rule(svc: &Service, rule: &str) -> bool {
    if !in_use(svc) {
        return false;
    }
    rule == WHOLE_SERVICE || rule == CASH_OUT || svc.obligations.iter().any(|r| r.id == rule)
}

/// Go `doneFor`.
fn done_for(svc: &Service, rule: &str, row: &State, occurrence: &str, today: NaiveDate) -> String {
    let spec = svc.obligations.iter().rfind(|r| r.id == rule);
    let Some(spec) = spec.filter(|s| s.when.since.is_empty()) else {
        return occurrence.to_owned();
    };
    let open: BTreeSet<String> = open_occurrences(&spec.when, today)
        .into_iter()
        .map(|o| iso(o.opened))
        .collect();
    let mut kept: BTreeSet<String> = BTreeSet::from([occurrence.to_owned()]);
    for o in done_occurrences(row) {
        if open.contains(&o) {
            kept.insert(o);
        }
    }
    kept.into_iter().collect::<Vec<_>>().join(",")
}

/// Go `Decide`.
#[allow(clippy::too_many_arguments)]
pub fn decide(
    svc: &Service,
    ev: &Evaluation,
    row: &State,
    rule: &str,
    action: &str,
    occurrence: &str,
    days: i64,
    today: NaiveDate,
) -> Result<Change, &'static str> {
    if !known_rule(svc, rule) {
        return Err(ERR_UNKNOWN_REMINDER);
    }
    match action {
        "mute" | "unmute" => {
            return Ok(Change {
                muted: Some(action == "mute"),
                ..Default::default()
            });
        }
        "done" | "snooze" => {}
        _ => return Err(ERR_UNKNOWN_ACTION),
    }
    let item = ev.items.iter().find(|it| {
        it.slug == svc.slug
            && it.rule == rule
            && (occurrence.is_empty() || it.occurrence == occurrence)
    });
    let Some(item) = item else {
        return Err(ERR_NOT_DUE);
    };
    if action == "done" {
        if !item.can_done {
            return Err(ERR_CLEARS_ITSELF);
        }
        return Ok(Change {
            done_for: Some(done_for(svc, rule, row, &item.occurrence, today)),
            done_at: Some(iso(today)),
            ..Default::default()
        });
    }
    if !SNOOZE_DAYS.contains(&days) {
        return Err(ERR_SNOOZE_DAYS);
    }
    if !item.can_snooze {
        return Err(ERR_TOO_CLOSE);
    }
    Ok(Change {
        snoozed_until: Some(iso(add_days(today, days))),
        ..Default::default()
    })
}
