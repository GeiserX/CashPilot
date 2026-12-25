use crate::{DeviceMasks, LocalTime, Preferences, PushDecision};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Ntfy,
    Webhook,
    Telegram,
}

/// Only configuration presence crosses the boundary into the planner.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Channels {
    pub ntfy: bool,
    pub webhook: bool,
    pub telegram: bool,
}

impl Channels {
    /// The caller supplies a lookup. No values are retained, logged or sent.
    pub fn from_lookup<'a>(lookup: impl Fn(&str) -> Option<&'a str>) -> Self {
        let present = |name| lookup(name).is_some_and(|value| !value.trim().is_empty());
        Self {
            ntfy: present("CASHPILOT_NTFY_URL"),
            webhook: present("CASHPILOT_WEBHOOK_URL"),
            telegram: present("CASHPILOT_TELEGRAM_BOT_TOKEN")
                && present("CASHPILOT_TELEGRAM_CHAT_ID"),
        }
    }

    pub fn targets(self) -> Vec<Channel> {
        let mut targets = Vec::new();
        if self.ntfy {
            targets.push(Channel::Ntfy);
        }
        if self.webhook {
            targets.push(Channel::Webhook);
        }
        if self.telegram {
            targets.push(Channel::Telegram);
        }
        targets
    }

    pub fn is_enabled(self) -> bool {
        self.ntfy || self.webhook || self.telegram
    }
}

/// kind and subject are public routing metadata, passed through to webhooks.
pub struct Alert<'a> {
    pub title: &'a str,
    pub message: &'a str,
    pub kind: &'a str,
    pub subject: &'a str,
}

/// Each adapter supplies its own destination. Telegram uses plain text and
/// adds the chat ID at delivery. Serialize JSON values once at the boundary.
#[derive(Debug, Eq, PartialEq)]
pub enum Payload {
    Ntfy { title: String, body: Vec<u8> },
    Webhook(Value),
    Telegram(Value),
}

#[derive(Debug, Eq, PartialEq)]
pub enum RowAction {
    Keep,
    /// Release only the row owned by this attempt, never a newer alert.
    Release,
    /// Account-disabled evidence survives a failed push and remains pending.
    KeepPending,
}

pub struct Plan<'a> {
    kind: &'a str,
    decision: PushDecision,
    payloads: Vec<Payload>,
}

impl Preferences {
    /// Select channels and prepare independent payloads, without performing I/O.
    /// None for urgency uses the kind's default. A collector login refusal, for
    /// example, is marked urgent explicitly by the caller.
    pub fn plan<'a>(
        &self,
        alert: Alert<'a>,
        now: Option<LocalTime>,
        urgent: Option<bool>,
        channels: Channels,
        masks: &DeviceMasks,
    ) -> Plan<'a> {
        let decision = self.decision(alert.kind, now, urgent);
        let mut payloads = Vec::new();
        if decision == PushDecision::Send && channels.is_enabled() {
            let title = masks.redact(alert.title);
            let message = masks.redact(alert.message);
            for target in channels.targets() {
                payloads.push(match target {
                    Channel::Ntfy => Payload::Ntfy {
                        title: title.replace(char::is_control, " "),
                        body: message.as_bytes().to_vec(),
                    },
                    Channel::Webhook => Payload::Webhook(json!({
                        "title": title, "message": message, "kind": alert.kind, "subject": alert.subject,
                    })),
                    Channel::Telegram => Payload::Telegram(json!({"text": format!("{title}\n\n{message}")})),
                });
            }
        }
        Plan {
            kind: alert.kind,
            decision,
            payloads,
        }
    }
}

/// Alert kinds backed by the `alerts` table in the UI bell that must remain
/// visible (including across restarts) when an out-of-band push fails,
/// retrying via `push_pending = 1` instead of deleting the row.
const KEEP_PENDING_ON_FAILURE: &[&str] = &[
    "account_disabled",
    "container",
    "worker",
    "docker",
    "stall",
    "proxied",
    "missing",
    "activity_mail",
    "activity_lan",
];

impl Plan<'_> {
    /// Try every payload even after a transport failure. Count successes only.
    pub fn payloads(&self) -> &[Payload] {
        &self.payloads
    }

    pub fn decision(&self) -> PushDecision {
        self.decision
    }

    pub fn row_action(&self, delivered: usize) -> RowAction {
        match self.decision {
            PushDecision::Defer => RowAction::Release,
            PushDecision::Send if !self.payloads.is_empty() && delivered == 0 => {
                if KEEP_PENDING_ON_FAILURE.contains(&self.kind) {
                    RowAction::KeepPending
                } else {
                    RowAction::Release
                }
            }
            _ => RowAction::Keep,
        }
    }

    /// Evaluate after applying row_action. A claim can retry through its
    /// pending flag even if the store could not remove the original row.
    pub fn should_retry(&self, delivered: usize, row_released: bool) -> bool {
        match self.row_action(delivered) {
            RowAction::Keep => false,
            RowAction::KeepPending => row_released || self.kind == "account_disabled",
            RowAction::Release => {
                self.decision == PushDecision::Defer || row_released || self.kind == "claim"
            }
        }
    }

    /// The worker's cooldown is armed before delivery. Undo it for muted
    /// pushes and total failures, so a subsequent outage can notify again.
    pub fn release_worker_floor(&self, delivered: usize) -> bool {
        self.kind == "worker"
            && (self.decision == PushDecision::Suppress
                || matches!(
                    self.row_action(delivered),
                    RowAction::Release | RowAction::KeepPending
                ))
    }
}
