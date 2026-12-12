//! Pure decisions for synthetic, host-attested observations.
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Default)]
pub struct Fixture(pub Value);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    ChangeOwn,
    /// None means that the supplied path ID failed integer validation.
    SetFor(Option<i64>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denial {
    Anonymous,
    Reader,
    Fleet,
    OwnerRequired,
    InvalidId,
    Unsupported,
    InvalidFacts,
    ZeroCaller,
    UserMissing,
    CurrentRejected,
    TooShort,
    Unchanged,
    OwnerProtected,
}

/// In-process decision only. Neither pinned handler writes an audit event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditDecision {
    pub actor_id: Option<i64>,
    pub action: Action,
    pub outcome: Result<(), Denial>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Role {
    Owner,
    Writer,
    Viewer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    id: i64,
    role: Role,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Applied,
    Missing,
    Refused,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Facts {
    target: Option<Target>,
    current_ok: Option<bool>,
    length: Option<u64>,
    differs: Option<bool>,
    status: Option<Status>,
}

pub fn decide(action: Action, caller: Option<&Caller>, fixture: Option<&Fixture>) -> AuditDecision {
    AuditDecision {
        action,
        actor_id: caller.map(|c| c.uid),
        outcome: check(action, caller, fixture),
    }
}

fn check(action: Action, caller: Option<&Caller>, fixture: Option<&Fixture>) -> Result<(), Denial> {
    use Denial::*;
    let caller = caller.ok_or(Anonymous)?;
    match caller.role.as_str() {
        "reader" => return Err(Reader),
        "fleet" => return Err(Fleet),
        "owner" => (),
        _ if matches!(action, Action::SetFor(_)) => return Err(OwnerRequired),
        "viewer" | "writer" => (),
        _ => return Err(Unsupported),
    }
    let id = match action {
        Action::ChangeOwn if caller.uid == 0 => return Err(ZeroCaller),
        Action::ChangeOwn => caller.uid,
        Action::SetFor(id) => id.ok_or(InvalidId)?,
    };

    let Fixture(value) = fixture.ok_or(Unsupported)?;
    // Only an explicit null means the lookup found no row.
    let target = value.get("target").ok_or(Unsupported)?;
    // Serde also accepts externally tagged objects for unit enum variants.
    // The public fixture contract permits only literal strings.
    if (!target.is_null() && !target["role"].is_string())
        || value.get("status").is_some_and(|s| !s.is_string())
    {
        return Err(InvalidFacts);
    }
    if action != Action::ChangeOwn
        && (value.get("current_ok").is_some() || value.get("differs").is_some())
    {
        return Err(InvalidFacts);
    }
    let facts = Facts::deserialize(value).map_err(|_| InvalidFacts)?;
    let target = facts.target.ok_or(UserMissing)?;
    if target.id != id || id <= 0 {
        return Err(InvalidFacts);
    }
    if action == Action::ChangeOwn {
        if !facts.current_ok.ok_or(Unsupported)? {
            return Err(CurrentRejected);
        }
    } else if caller.uid <= 0 && target.role == Role::Owner {
        return Err(OwnerProtected);
    }
    if facts.length.ok_or(Unsupported)? < 10 {
        return Err(TooShort);
    }
    if action == Action::ChangeOwn && !facts.differs.ok_or(Unsupported)? {
        return Err(Unchanged);
    }

    // The guarded update can lose a race with removal or promotion.
    match facts.status {
        Some(Status::Applied) => Ok(()),
        Some(Status::Missing) => Err(UserMissing),
        Some(Status::Refused) if action != Action::ChangeOwn => Err(OwnerProtected),
        _ => Err(Unsupported),
    }
}
