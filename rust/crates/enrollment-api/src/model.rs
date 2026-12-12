//! Public observations and deterministic decisions. All clocks use UTC.
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const TTL_SECONDS: i64 = 3600;
pub const MAX_LIVE: usize = 20;

pub fn key_status(configured: bool, from_env: bool) -> Value {
    let source = if from_env {
        "env"
    } else if configured {
        "file"
    } else {
        "none"
    };
    json!({"is_set": configured, "source": source})
}

pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn enrollment(confirmed: bool, issued_at: Option<i64>, now: i64) -> &'static str {
    if confirmed {
        "confirmed"
    } else if issued_at.is_some_and(|at| now.saturating_sub(at) > 86_400) {
        "incomplete"
    } else {
        "pending"
    }
}

fn timestamp(seconds: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp(seconds, 0).map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
}

// The source attaches UTC to the displayed time, even for an offset-bearing value.
fn expiry(raw: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f")
        .or_else(|_| raw.parse::<NaiveDateTime>())
        .or_else(|_| DateTime::parse_from_rfc3339(raw).map(|date| date.naive_local()))
        .ok()
}

pub fn record_state(revoked: bool, used: bool, expires_at: &str, now: i64) -> &'static str {
    if revoked {
        "revoked"
    } else if used {
        "used"
    } else if expiry(expires_at)
        .zip(DateTime::<Utc>::from_timestamp(now, 0))
        .is_some_and(|(end, clock)| end > clock.naive_utc())
    {
        "live"
    } else {
        "expired"
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
    #[default]
    Announce,
    Managed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub upgrade_mode: Mode,
    pub created_at: i64,
    pub expires_at: Option<String>,
    pub used_at: Option<i64>,
    pub client_id: Option<i64>,
    #[serde(default)]
    pub revoked: bool,
}

impl Record {
    pub fn new(id: i64, name: String, upgrade_mode: Mode, now: i64) -> Option<Self> {
        Some(Self {
            id,
            name,
            upgrade_mode,
            created_at: now,
            expires_at: Some(timestamp(now.checked_add(TTL_SECONDS)?)?),
            used_at: None,
            client_id: None,
            revoked: false,
        })
    }

    pub fn valid(&self) -> bool {
        self.id > 0
            && valid_name(&self.name)
            && timestamp(self.created_at).is_some()
            && self.used_at.is_none_or(|at| timestamp(at).is_some())
            && self.client_id.is_none_or(|id| id > 0)
    }

    pub fn state(&self, now: i64) -> &'static str {
        record_state(
            self.revoked,
            self.used_at.is_some(),
            self.expires_at.as_deref().unwrap_or_default(),
            now,
        )
    }

    pub fn view(&self, now: i64) -> Value {
        // Never reflect unparseable fixture text.
        let expires_at = self.expires_at.as_deref().filter(|s| expiry(s).is_some());
        json!({
            "id": self.id, "name": self.name, "upgrade_mode": self.upgrade_mode,
            "created_at": timestamp(self.created_at), "expires_at": expires_at,
            "used_at": self.used_at.and_then(timestamp),
            "client_id": self.client_id.map(|id| format!("client-{id}")),
            "state": self.state(now)
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Worker {
    pub id: i64,
    pub client_id: i64,
    pub online: bool,
    pub confirmed: bool,
    pub issued_at: Option<i64>,
    pub probe_ok: Option<bool>,
}

impl Worker {
    pub fn view(&self, now: i64, probe: bool) -> Option<Value> {
        let mut view = json!({
            "id":self.id,
            "name":format!("worker-{}", self.id),
            "status":if self.online { "online" } else { "offline" },
            "enrollment":enrollment(self.confirmed, self.issued_at, now)
        });
        if probe && self.confirmed {
            let reachable = self.probe_ok?;
            view["reachable"] = json!(reachable);
            if !reachable {
                view["error"] = json!("Worker communication failed");
            }
        }
        Some(view)
    }
}
