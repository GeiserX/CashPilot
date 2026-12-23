use super::{Desk, Failure, Op, array, fail_in, flag, s, tr};
use crate::{
    reminders,
    rewards::{self, Entry, Observation, Outcome},
    schedule::{self, COOLDOWN, Time, Window, iso},
};
use axum::http::StatusCode;
use chrono::Duration;
use serde_json::{Value, json};
use std::collections::BTreeSet;

type Answer = Result<Value, Failure>;
pub fn no_reward_in(catalog: Option<&cashpilot_i18n::Catalog<'_>>) -> Failure {
    fail_in(catalog, StatusCode::NOT_FOUND, "claims.api.no_reward")
}
pub fn no_reward() -> Failure {
    no_reward_in(None)
}

impl Desk<'_> {
    fn fail(&self, status: StatusCode, key: &str) -> Failure {
        fail_in(self.catalog, status, key)
    }
    fn conflict(&self, key: &str) -> Failure {
        self.fail(StatusCode::CONFLICT, key)
    }
    fn no_reward(&self) -> Failure {
        no_reward_in(self.catalog)
    }
    fn t(&self, key: &str, params: Value) -> String {
        tr(self.catalog, key, params)
    }
    fn audit(
        &mut self,
        action: &str,
        subject: &str,
        result: &str,
        detail: &str,
        actor: Option<i64>,
    ) {
        self.intents.audits.push(json!({"action":action,"subject":subject,"result":result,"detail":detail,"actor":actor}));
    }

    pub(super) fn reminders(&mut self) -> Answer {
        let (today, now) = self.scene.local_in(self.catalog)?;
        let mut evaluation = reminders::evaluate_in(
            &self.scene.services,
            &self.scene.facts,
            &mut self.memory.obligation_state,
            today,
            self.catalog,
        );
        for item in &mut evaluation.items {
            let slug = s(&item["slug"]);
            let referral = &self.scene.service(slug)["referral"];
            if self.scene.no_account_link.contains(slug)
                || (self.scene.unknown.contains(slug)
                    && !s(&referral["code"]).is_empty()
                    && !s(&referral["signup_url"]).is_empty())
            {
                item["url"] = json!("");
            }
        }
        if self.user.role != "owner" {
            evaluation.items.retain(|i| i["kind"] != "credential");
            evaluation
                .muted
                .retain(|i| !s(&i["rule"]).starts_with(reminders::PREFIX));
        }
        Ok(json!({"evaluated_at":now,"items":evaluation.items,"muted":evaluation.muted}))
    }

    pub(super) fn act(&mut self, slug: &str, rule: &str, body: &Value) -> Answer {
        let action = s(&body["action"]);
        if !matches!(action, "done" | "snooze" | "mute" | "unmute") {
            return Err(Failure(
                StatusCode::BAD_REQUEST,
                json!(self.t(
                    "api.action_must_one",
                    json!({"actions":"done, snooze, mute, unmute"})
                )),
            ));
        }
        let service = self.scene.service(slug);
        if (rule.starts_with(reminders::PREFIX) && self.user.role != "owner")
            || !reminders::known(service, rule)
        {
            return Err(self.fail(StatusCode::NOT_FOUND, "api.no_such_reminder"));
        }
        let mut result = json!({"slug":slug,"rule":rule,"action":action});
        let cat = self.catalog;
        let state = &mut self.memory.obligation_state;
        let uid = self.user.uid;
        if matches!(action, "mute" | "unmute") {
            let row = state
                .entry(slug.into())
                .or_default()
                .entry(rule.into())
                .or_default();
            row["muted"] = json!(action == "mute");
            row["updated_by"] = json!(uid);
        } else {
            let (today, _) = self.scene.local_in(self.catalog)?;
            let evaluation =
                reminders::evaluate(&self.scene.services, &self.scene.facts, state, today);
            let item = evaluation
                .items
                .into_iter()
                .find(|i| {
                    i["slug"] == slug
                        && i["rule"] == rule
                        && (body["occurrence"].is_null() || i["occurrence"] == body["occurrence"])
                })
                .ok_or_else(|| fail_in(cat, StatusCode::NOT_FOUND, "api.reminder_not_due_now"))?;
            let row = state
                .entry(slug.into())
                .or_default()
                .entry(rule.into())
                .or_default();
            if action == "done" {
                if item["can_done"] != true {
                    return Err(
                        self.fail(StatusCode::BAD_REQUEST, "api.one_clears_itself_once_fixed")
                    );
                }
                let spec = array(&service["obligations"])
                    .iter()
                    .find(|r| r["id"] == rule)
                    .unwrap_or(&Value::Null);
                reminders::finish(row, spec, s(&item["occurrence"]), today, Some(uid));
                result["occurrence"] = item["occurrence"].clone();
            } else {
                let days = body["days"]
                    .as_i64()
                    .filter(|d| matches!(d, 1 | 7))
                    .ok_or_else(|| fail_in(cat, StatusCode::BAD_REQUEST, "api.days_must_1_7"))?;
                if item["can_snooze"] != true {
                    return Err(self.conflict("api.too_close_deadline_snooze"));
                }
                let until = json!(today + Duration::days(days));
                row["snoozed_until"] = until.clone();
                row["updated_by"] = json!(uid);
                result["snoozed_until"] = until;
            }
        }
        self.audit(
            &format!("obligation_{action}"),
            &format!("{slug}:{rule}"),
            "ok",
            s(&result["occurrence"]),
            Some(uid),
        );
        Ok(result)
    }

    pub(super) fn log(&self, slug: &str, limit: i64) -> Answer {
        rewards::reward(self.scene.service(slug)).ok_or_else(|| self.no_reward())?;
        Ok(json!({"slug":slug,"entries":rewards::log(&self.memory.claim_log,slug,limit)}))
    }

    fn record(&mut self, slug: &str, now: Time, trigger: &str, actor: Option<i64>, out: &Outcome) {
        let account = self.scene.observations.get(slug).and_then(|o| o.account);
        self.memory
            .claim_log
            .push(Entry::record(slug, now, trigger, actor, account, out));
        if out.result == "claimed" {
            reminders::close_claim(
                &mut self.memory.obligation_state,
                self.scene.service(slug),
                now.date_naive(),
                actor,
            );
        }
    }

    fn lapse(&mut self, slug: &str, now: Time, reason: &str) {
        let row = self.memory.claim_state.entry(slug.into()).or_default();
        row["auto_enabled"] = json!(false);
        row["next_attempt_at"] = Value::Null;
        self.record(
            slug,
            now,
            "system",
            None,
            &Outcome {
                result: "turned_off",
                detail: reason.into(),
                ..Default::default()
            },
        );
        self.audit("reward_auto_off", slug, "not_offered", reason, None);
    }

    fn items(&mut self, now: Time) -> Vec<Value> {
        let scene = self.scene;
        let mut items = vec![];
        let mut listed = BTreeSet::new();
        let empty = Observation::default();
        for service in &scene.services {
            let slug = s(&service["slug"]);
            if !scene.used(slug)
                || matches!(s(&service["status"]), "dead" | "dropped" | "broken")
                || rewards::reward(service).is_none()
            {
                continue;
            }
            listed.insert(slug);
            let obs = scene.observations.get(slug).unwrap_or(&empty);
            let marks = rewards::marks(&self.memory.claim_log, slug, obs.account, now);
            let row = self.memory.claim_state.entry(slug.into()).or_default();
            if flag(&row["auto_enabled"])
                && obs.account.is_some()
                && row["account"].as_u64() != obs.account
            {
                self.lapse(slug, now, "login_changed");
            }
            let row = &self.memory.claim_state[slug];
            if let Some(item) = rewards::evaluate(service, now, row, &marks, obs) {
                if flag(&row["auto_enabled"]) && item["auto"]["offered"] != true {
                    self.lapse(slug, now, s(&item["auto"]["reason"]));
                }
                items.push(item);
            }
        }
        let removed: Vec<_> = self
            .memory
            .claim_state
            .iter()
            .filter(|(slug, row)| flag(&row["auto_enabled"]) && !listed.contains(slug.as_str()))
            .filter_map(|(slug, row)| {
                let service = scene.service(slug);
                let obs = scene.observations.get(slug).unwrap_or(&empty);
                let reason = match rewards::reward(service) {
                    None => "not_listed",
                    Some(_) if matches!(s(&service["status"]), "dead" | "dropped" | "broken") => {
                        "not_listed"
                    }
                    Some(reward) => match rewards::unavailable(reward, obs) {
                        Some("no_credentials") if !scene.unknown.contains(slug) => "not_listed",
                        Some("no_credentials") if obs.unreadable_login => return None,
                        Some(reason) => reason,
                        None if !scene.unknown.contains(slug) => "not_listed",
                        None if row["account"].as_u64() != obs.account => "login_changed",
                        None => return None,
                    },
                };
                Some((slug.clone(), reason.to_owned()))
            })
            .collect();
        for (slug, reason) in removed {
            self.lapse(&slug, now, &reason)
        }
        items
    }

    fn item(&mut self, slug: &str, now: Time) -> Answer {
        self.items(now)
            .into_iter()
            .find(|i| i["slug"] == slug)
            .ok_or_else(|| self.no_reward())
    }

    pub(super) fn reward(&mut self, op: Op, slug: &str, body: &Value) -> Answer {
        if matches!(op, Op::Mark) && !matches!(s(&body["result"]), "claimed" | "skipped") {
            return Err(self.fail(StatusCode::BAD_REQUEST, "claims.api.bad_mark"));
        }
        let now = self.scene.now_in(self.catalog)?;
        if matches!(op, Op::Claims) {
            return Ok(json!({"evaluated_at":iso(now),"items":self.items(now)}));
        }
        if self.live && matches!(op, Op::Auto) && body["enabled"] == false {
            let enabled = self
                .memory
                .claim_state
                .get(slug)
                .is_some_and(|row| flag(&row["auto_enabled"]));
            let service = self.scene.service(slug);
            if !enabled
                && (matches!(s(&service["status"]), "dead" | "dropped" | "broken")
                    || rewards::reward(service).is_none())
            {
                return Err(self.no_reward());
            }
            if enabled {
                let row = self.memory.claim_state.entry(slug.into()).or_default();
                row["auto_enabled"] = json!(false);
                row["next_attempt_at"] = Value::Null;
                row["notify_pending"] = Value::Null;
                self.audit("reward_auto_off", slug, "ok", "", Some(self.user.uid));
            }
            return Ok(json!({"slug":slug,"auto":{"enabled":false}}));
        }
        let item = self.item(slug, now)?;
        let uid = Some(self.user.uid);
        match op {
            Op::Claim if item["manual"] == "open" => {
                self.record(
                    slug,
                    now,
                    "manual",
                    uid,
                    &Outcome {
                        result: "opened",
                        ..Default::default()
                    },
                );
                Ok(
                    json!({"slug":slug,"manual":"open","url":item["url"],"claim":item["claim"],"how":item["how"]}),
                )
            }
            Op::Mark => {
                if item["manual"] == "call" {
                    return Err(self.conflict("claims.api.not_offered"));
                }
                let result = if body["result"] == "claimed" {
                    "claimed"
                } else {
                    "skipped"
                };
                self.record(
                    slug,
                    now,
                    "user",
                    uid,
                    &Outcome {
                        result,
                        ..Default::default()
                    },
                );
                self.audit(&format!("reward_{result}"), slug, "ok", "", uid);
                Ok(json!({"slug":slug,"result":result}))
            }
            Op::Auto => self.toggle(slug, now, &item, body["enabled"] == true),
            Op::Resume => self.resume(slug, now, &item),
            Op::Claim | Op::Check => self.simulate(slug, now, &item, matches!(op, Op::Check)),
            _ => unreachable!("only claim actions reach this branch"),
        }
    }

    fn toggle(&mut self, slug: &str, now: Time, item: &Value, enable: bool) -> Answer {
        if enable && item["auto"]["offered"] != true {
            let reason = match s(&item["auto"]["reason"]) {
                known @ ("forbidden" | "no_adapter" | "no_credentials") => known,
                _ => "unknown",
            };
            return Err(Failure(
                StatusCode::CONFLICT,
                json!(self.t(
                    &format!("claims.auto.{reason}"),
                    json!({"name":item["name"]})
                )),
            ));
        }
        let row = self.memory.claim_state.entry(slug.into()).or_default();
        if flag(&row["auto_enabled"]) != enable {
            row["auto_enabled"] = json!(enable);
            row["notify_pending"] = Value::Null;
            row["next_attempt_at"] = json!(enable.then(|| iso(now)));
            if enable {
                row["account"] = json!(self.scene.observations[slug].account);
                row["enabled_by"] = json!(self.user.uid);
                row["enabled_at"] = json!(iso(now));
                row["paused"] = Value::Null;
                row["failures"] = json!(0);
                row["posts"] = json!(0);
                row["posts_window"] = Value::Null;
            }
            self.audit(
                if enable {
                    "reward_auto_on"
                } else {
                    "reward_auto_off"
                },
                slug,
                "ok",
                "",
                Some(self.user.uid),
            );
        }
        self.item(slug, now)
    }

    fn resume(&mut self, slug: &str, now: Time, item: &Value) -> Answer {
        let reason = item["auto"]["paused"]
            .as_str()
            .ok_or_else(|| self.conflict("claims.api.not_paused"))?;
        let obs = self.scene.observations.get(slug).and_then(|o| o.account);
        let marks = rewards::marks(&self.memory.claim_log, slug, obs, now);
        let win = Window::from_reward(&self.scene.service(slug)["daily_reward"]);
        let row = self.memory.claim_state.entry(slug.into()).or_default();
        row["paused"] = Value::Null;
        row["failures"] = json!(0);
        row["posts"] = json!(0);
        row["posts_window"] = json!(win.key(now, marks.satisfied));
        row["next_attempt_at"] = json!(iso(now));
        row["notify_pending"] = Value::Null;
        self.audit("reward_auto_resume", slug, reason, "", Some(self.user.uid));
        self.item(slug, now)
    }

    fn simulate(&mut self, slug: &str, now: Time, item: &Value, check: bool) -> Answer {
        if item["manual"] != "call" {
            return Err(self.conflict("claims.api.not_offered"));
        }
        if self.user.role != "owner" {
            return Err(self.fail(StatusCode::FORBIDDEN, "claims.api.owner_only"));
        }
        if !item["auto"]["paused"].is_null() {
            return Err(self.conflict("claims.api.paused"));
        }
        if !check && item["due"] == false {
            return Err(self.conflict("claims.api.not_due"));
        }
        let obs = &self.scene.observations[slug];
        let cat = self.catalog;
        let row = self.memory.claim_state.entry(slug.into()).or_default();
        let held = schedule::hold_until(now, row).is_some();
        if check
            && (held || rewards::status_at(row, obs, now).is_some_and(|last| now - last < COOLDOWN))
        {
            return self.item(slug, now);
        }
        if held {
            return Err(self.conflict("claims.api.wait"));
        }
        if self.scene.busy {
            return Err(self.conflict("claims.api.busy"));
        }
        let op = if check { "status" } else { "claim" };
        self.intents
            .operations
            .push(json!({"slug":slug,"action":op,"uid":self.user.uid}));
        let observed = if check { &obs.status } else { &obs.claim };
        let mut out = rewards::outcome(
            observed
                .as_ref()
                .ok_or_else(|| fail_in(cat, StatusCode::CONFLICT, "claims.api.not_offered"))?,
            check,
        );
        match out.result {
            "due" | "not_due" | "claimed" => {
                let due = out.result == "due";
                row["status_due"] = json!(due);
                row["status_at"] = json!(iso(now));
                row["status_account"] = json!(obs.account);
                row["status_amount"] = json!(due.then_some(out.amount).flatten());
                row["status_currency"] = json!(due.then_some(out.currency.as_deref()).flatten());
            }
            _ => {
                row["hold_until"] = json!(iso(
                    now + COOLDOWN.max(schedule::provider_wait(out.retry_after))
                ));
                if matches!(out.result, "captcha" | "auth") && flag(&row["auto_enabled"]) {
                    row["paused"] = json!(out.result);
                    row["next_attempt_at"] = Value::Null;
                }
            }
        }
        if check {
            if !matches!(out.result, "due" | "not_due") {
                self.record(slug, now, "manual", None, &out)
            }
            return self.item(slug, now);
        }
        if out.result == "due" {
            out.result = "not_due"
        }
        if out.result == "claimed" {
            row["paused"] = Value::Null;
            row["failures"] = json!(0);
            if matches!(s(&row["notify_pending"]), "captcha" | "auth" | "failures") {
                row["notify_pending"] = Value::Null
            }
        } else {
            out.amount = None;
            out.currency = None;
        }
        self.record(slug, now, "manual", Some(self.user.uid), &out);
        self.audit("reward_claim", slug, out.result, "", Some(self.user.uid));
        Ok(
            json!({"slug":slug,"manual":"call","result":out.result,"amount":out.amount,"currency":out.currency,"url":item["url"]}),
        )
    }
}
