//! Whether the user still has a backup of a service's irreplaceable state. Port of
//! Go `internal/statebackup/status.go` (CashPilot-Desktop 9aeb83bc).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// How long a confirmed backup counts before the app asks again: 183 days.
pub const MAX_AGE_SECS: i64 = 183 * 24 * 3600;

pub const STATE_NONE: &str = "none";
pub const STATE_CONFIRMED: &str = "confirmed";
pub const STATE_CHANGED: &str = "changed";
pub const STATE_RECHECK: &str = "recheck";
pub const STATE_EXPIRED: &str = "expired";

/// The user's word that a service's state is backed up (Go `Confirmation`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmation {
    pub slug: String,
    /// The fingerprint when it was confirmed; "" when it could not be read.
    pub state_id: String,
    /// "manual", "export" or "restore".
    pub method: String,
    /// Seconds since 1970; `None` when the stored time does not read (judged expired).
    pub confirmed_at: Option<i64>,
}

/// One mount the catalog marks irreplaceable (Go `Volume`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Volume {
    pub target: String,
    pub holds: String,
}

/// One deployed service with irreplaceable state, as the card shows it (Go `Row`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub slug: String,
    pub name: String,
    pub volumes: Vec<Volume>,
    pub state: String,
    pub confirmed_at: String,
    pub method: String,
    pub tracks_changes: bool,
}

/// Decide a service's backup state from its confirmation and the fingerprint it has
/// now ("" when unknown). Go `Judge`.
pub fn judge(found: Option<&Confirmation>, live: &str, now: i64) -> &'static str {
    let Some(found) = found else {
        return STATE_NONE;
    };
    if found.confirmed_at.is_some_and(|at| at > now) {
        // The clock moved backward after the confirmation. Its age is unknown.
        return STATE_NONE;
    }
    if !live.is_empty() && found.state_id.is_empty() {
        return STATE_RECHECK;
    }
    if !live.is_empty() && found.state_id != live {
        return STATE_CHANGED;
    }
    match found.confirmed_at {
        None => STATE_EXPIRED,
        Some(at) if now - at > MAX_AGE_SECS => STATE_EXPIRED,
        Some(_) => STATE_CONFIRMED,
    }
}

/// What Docker says about the mount at one critical target (Go `MountFact`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MountFact {
    pub mounted: bool,
    pub kind: String,
    pub name: String,
    pub source: String,
    pub created: String,
}

/// A short hash of where a service's irreplaceable state lives (Go `Fingerprint`).
pub fn fingerprint(facts: &BTreeMap<String, MountFact>, container_id: &str) -> String {
    if facts.is_empty() {
        return String::new();
    }
    let mut parts = Vec::with_capacity(facts.len());
    for (t, f) in facts {
        if !f.mounted {
            parts.push(format!("{t}|container|{container_id}"));
        } else if f.kind == "volume" {
            if f.created.is_empty() {
                return String::new();
            }
            parts.push(format!("{t}|volume|{}|{}", f.name, f.created));
        } else {
            parts.push(format!("{t}|{}|{}", f.kind, f.source));
        }
    }
    let sum = Sha256::digest(parts.join("\n").as_bytes());
    hex(&sum)[..16].to_owned()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Days since 1970 to (year, month, day), proleptic Gregorian.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Go `t.UTC().Format(time.RFC3339)` for whole seconds.
pub fn rfc3339(secs: i64) -> String {
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let s = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        (s / 60) % 60,
        s % 60
    )
}

/// UTC calendar day of `secs` as `YYYYMMDD` (Go `Format("20060102")`).
pub fn yyyymmdd(secs: i64) -> String {
    let (y, m, d) = civil(secs.div_euclid(86_400));
    format!("{y:04}{m:02}{d:02}")
}

/// Go `time.Parse(time.RFC3339, s)` to seconds since 1970; `None` when it does not read.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())?
    };
    let (y, mo, d, h, mi, se) = (
        num(0..4)?,
        num(5..7)?,
        num(8..10)?,
        num(11..13)?,
        num(14..16)?,
        num(17..19)?,
    );
    if !(1..=12).contains(&mo) || d < 1 || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    let mo = mo as u32;
    let d = d as u32;
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ][mo as usize - 1];
    if d > dim {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(frac) = rest.strip_prefix('.') {
        let n = frac.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        rest = &frac[n..];
    }
    let offset = match rest {
        "Z" => 0,
        _ => {
            let rb = rest.as_bytes();
            if rb.len() != 6 || !(rb[0] == b'+' || rb[0] == b'-') || rb[3] != b':' {
                return None;
            }
            let oh: i64 = rest.get(1..3)?.parse().ok()?;
            let om: i64 = rest.get(4..6)?.parse().ok()?;
            if oh > 23 || om > 59 {
                return None;
            }
            let o = oh * 3600 + om * 60;
            if rb[0] == b'-' { -o } else { o }
        }
    };
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - offset)
}
