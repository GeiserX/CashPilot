use crate::Channels;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const CONFIG_KEY: &str = "notifications";

pub struct Group {
    pub id: &'static str,
    pub family: &'static str,
    pub kinds: &'static [&'static str],
}

pub const GROUPS: &[Group] = &[
    Group {
        id: "reminders",
        family: "money",
        kinds: &["obligation", "reminder", "claim"],
    },
    Group {
        id: "payouts",
        family: "money",
        kinds: &["payout"],
    },
    Group {
        id: "collection",
        family: "problems",
        kinds: &["collector", "notice", "account_disabled", "retention"],
    },
    Group {
        id: "slowed",
        family: "problems",
        kinds: &["flatline", "stall"],
    },
    Group {
        id: "fleet",
        family: "problems",
        kinds: &[
            "container",
            "missing",
            "proxied",
            "proxy_cap",
            "docker",
            "worker",
            "image_update",
        ],
    },
    Group {
        id: "activity",
        family: "problems",
        kinds: &["activity_mail", "activity_lan", "activity_spike"],
    },
];

pub fn group_of(kind: &str) -> Option<&'static Group> {
    GROUPS.iter().find(|group| group.kinds.contains(&kind))
}

fn waits(kind: &str) -> bool {
    matches!(kind, "obligation" | "reminder" | "claim")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PushDecision {
    Send,
    Suppress,
    Defer,
}

/// Owner's local time. Monday = 0 through Sunday = 6.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalTime {
    day: u8,
    minute: u16,
}

impl LocalTime {
    pub fn new(day: u8, hour: u8, minute: u8) -> Option<Self> {
        if day > 6 || hour > 23 || minute > 59 {
            return None;
        }
        Some(Self {
            day,
            minute: u16::from(hour) * 60 + u16::from(minute),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Choice {
    push: bool,
    badge: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum LetThrough {
    Alerts,
    Urgent,
    None,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Quiet {
    on: bool,
    from: String,
    to: String,
    days: BTreeSet<u8>,
    let_through: LetThrough,
}

fn minutes(value: &str) -> Option<u16> {
    // Python's HH:MM regex accepts a single final newline.
    let value = value.strip_suffix('\n').unwrap_or(value);
    match *value.as_bytes() {
        [h, i, b':', m, n] if [h, i, m, n].iter().all(u8::is_ascii_digit) => {
            let hour = (h - b'0') * 10 + (i - b'0');
            let minute = (m - b'0') * 10 + (n - b'0');
            LocalTime::new(0, hour, minute).map(|time| time.minute)
        }
        _ => None,
    }
}

/// Construct through normalize for a save, or load for a stored configuration.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Preferences {
    version: u8,
    kinds: BTreeMap<&'static str, Choice>,
    quiet: Quiet,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            version: 1,
            kinds: GROUPS
                .iter()
                .map(|g| {
                    (
                        g.id,
                        Choice {
                            push: true,
                            badge: true,
                        },
                    )
                })
                .collect(),
            quiet: Quiet {
                on: true,
                from: "21:00".into(),
                to: "09:00".into(),
                days: (0..7).collect(),
                let_through: LetThrough::Alerts,
            },
        }
    }
}

impl Preferences {
    pub fn load(stored: Option<&str>) -> Self {
        stored
            .and_then(|s| serde_json::from_str(s).ok())
            .and_then(|raw| Self::normalize(&raw).ok())
            .unwrap_or_default()
    }

    /// A missing group inherits both defaults. Ignore unknown fields for upgrades.
    pub fn normalize(raw: &Value) -> Result<Self, String> {
        let object = raw.as_object().ok_or("settings must be an object")?;
        let mut out = Self::default();
        if let Some(kinds) = object.get("kinds") {
            let kinds = kinds.as_object().ok_or("kinds must be an object")?;
            for g in GROUPS {
                let Some(choice) = kinds.get(g.id).filter(|v| !v.is_null()) else {
                    continue;
                };
                let choice = choice
                    .as_object()
                    .ok_or_else(|| format!("kinds.{} must be an object", g.id))?;
                let dst = out.kinds.get_mut(g.id).unwrap();
                for (field, target) in [("push", &mut dst.push), ("badge", &mut dst.badge)] {
                    if let Some(value) = choice.get(field) {
                        *target = value.as_bool().ok_or_else(|| {
                            format!("kinds.{}.{field} must be true or false", g.id)
                        })?;
                    }
                }
            }
        }
        let Some(quiet) = object.get("quiet") else {
            return Ok(out);
        };
        let quiet = quiet.as_object().ok_or("quiet must be an object")?;
        let q = &mut out.quiet;
        if let Some(on) = quiet.get("on") {
            q.on = on.as_bool().ok_or("quiet.on must be true or false")?;
        }
        for (field, target) in [("from", &mut q.from), ("to", &mut q.to)] {
            if let Some(value) = quiet.get(field) {
                *target = value
                    .as_str()
                    .filter(|s| minutes(s).is_some())
                    .ok_or_else(|| format!("quiet.{field} must be HH:MM"))?
                    .to_owned();
            }
        }
        if q.from == q.to {
            return Err("quiet hours must start and end at different times".into());
        }
        if let Some(days) = quiet.get("days") {
            let invalid = "quiet.days must be a list of weekday numbers";
            let days = days.as_array().ok_or(invalid)?;
            if days.iter().any(|d| !d.is_u64() && !d.is_i64()) {
                return Err(invalid.into());
            }
            q.days = days
                .iter()
                .map(|d| {
                    d.as_u64()
                        .filter(|n| *n <= 6)
                        .map(|n| n as u8)
                        .ok_or("quiet.days must be 0 (Monday) to 6 (Sunday)")
                })
                .collect::<Result<_, _>>()?;
        }
        if let Some(policy) = quiet.get("let_through") {
            q.let_through = match policy.as_str() {
                Some("alerts") => LetThrough::Alerts,
                Some("urgent") => LetThrough::Urgent,
                Some("none") => LetThrough::None,
                _ => return Err("quiet.let_through must be one of alerts, urgent, none".into()),
            };
        }
        Ok(out)
    }

    pub fn in_quiet_hours(&self, now: LocalTime) -> bool {
        let q = &self.quiet;
        if !q.on {
            return false;
        }
        let start = minutes(&q.from).unwrap();
        let end = minutes(&q.to).unwrap();
        let day = if start >= end && now.minute < end {
            // The morning part belongs to the previous evening.
            (now.day + 6) % 7
        } else if now.minute >= start && (start >= end || now.minute < end) {
            now.day
        } else {
            return false;
        };
        q.days.contains(&day)
    }

    pub fn needs_clock(&self, kind: &str) -> bool {
        self.quiet.on && (waits(kind) || self.quiet.let_through != LetThrough::Alerts)
    }

    /// Supply local time whenever needs_clock returns true. As in the server,
    /// an absent clock skips the quiet check but still respects a muted group.
    pub fn decision(
        &self,
        kind: &str,
        now: Option<LocalTime>,
        urgent: Option<bool>,
    ) -> PushDecision {
        let quiet = now.is_some_and(|time| self.in_quiet_hours(time));
        if quiet && waits(kind) {
            return PushDecision::Defer;
        }
        if group_of(kind).is_some_and(|g| !self.kinds[g.id].push) {
            return PushDecision::Suppress;
        }
        let urgent = urgent.unwrap_or(matches!(
            kind,
            "account_disabled" | "container" | "missing" | "worker" | "docker" | "proxied"
        ));
        if !quiet
            || self.quiet.let_through == LetThrough::Alerts
            || (self.quiet.let_through == LetThrough::Urgent && urgent)
        {
            PushDecision::Send
        } else {
            PushDecision::Suppress
        }
    }

    pub fn badge_off_kinds(&self) -> Vec<&'static str> {
        let mut kinds: Vec<_> = GROUPS
            .iter()
            .filter(|g| !self.kinds[g.id].badge)
            .flat_map(|g| g.kinds.iter().copied())
            .collect();
        kinds.sort_unstable();
        kinds
    }

    /// GET/PUT response for the authenticated owner. The router must authorize
    /// access before reading or replacing settings. No addresses are accepted.
    pub fn view(
        &self,
        channels: Channels,
        local: Option<(LocalTime, &str)>,
        translate: impl Fn(&str) -> String,
    ) -> Value {
        let groups: Vec<_> = GROUPS
            .iter()
            .map(|g| {
                json!({
                    "id": g.id, "family": g.family, "bell": true,
                    "label": translate(&format!("settings.notify.kind.{}", g.id)),
                    "example": translate(&format!("settings.notify.ex.{}", g.id)),
                })
            })
            .collect();
        json!({
            "settings": self, "groups": groups, "channels": channels.targets(),
            "timezone": local.map_or("UTC", |(_, zone)| zone),
            "quiet_now": local.is_some_and(|(time, _)| self.in_quiet_hours(time)),
        })
    }
}
