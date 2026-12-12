//! In-memory directory rules, independent of the HTTP adapter.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

/// The four columns selected by database.list_users.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denial {
    Anonymous,
    Reader,
    Fleet,
    OwnerRequired,
    InvalidRole,
    MissingUser,
    PositiveUidRequired,
    SelfDemotion,
    LastOwner,
    SelfDeletion,
}

/// A trusted owner need not have a row in the observed directory.
#[derive(Clone, Copy, Debug)]
pub struct Owner(i64);

impl Caller {
    pub fn owner(&self) -> Result<Owner, Denial> {
        match self.role.as_str() {
            "owner" => Ok(Owner(self.uid)),
            "reader" => Err(Denial::Reader),
            "fleet" => Err(Denial::Fleet),
            _ => Err(Denial::OwnerRequired),
        }
    }
}

#[derive(Default)]
pub struct Directory {
    users: BTreeMap<i64, User>,
}

impl Directory {
    pub fn new(users: impl IntoIterator<Item = User>) -> Self {
        Self {
            users: users.into_iter().map(|user| (user.id, user)).collect(),
        }
    }

    pub fn list(&self, _owner: Owner) -> impl Iterator<Item = &User> {
        self.users.values()
    }

    /// Check an intended role change without applying it.
    pub fn check_role_change(&self, owner: Owner, id: i64, role: &str) -> Result<(), Denial> {
        if !matches!(role, "viewer" | "writer" | "owner") {
            return Err(Denial::InvalidRole);
        }
        let target = self.users.get(&id).ok_or(Denial::MissingUser)?;
        if role == "owner" {
            if owner.0 <= 0 {
                return Err(Denial::PositiveUidRequired);
            }
        } else {
            if id == owner.0 {
                return Err(Denial::SelfDemotion);
            }
            if target.role == "owner"
                && !self
                    .users
                    .values()
                    .any(|user| user.id != id && user.role == "owner")
            {
                return Err(Denial::LastOwner);
            }
        }
        Ok(())
    }

    pub fn set_role(&mut self, owner: Owner, id: i64, role: &str) -> Result<(), Denial> {
        self.check_role_change(owner, id, role)?;
        self.users.get_mut(&id).ok_or(Denial::MissingUser)?.role = role.to_owned();
        Ok(())
    }

    pub fn delete(&mut self, owner: Owner, id: i64) -> Result<(), Denial> {
        if id == owner.0 {
            return Err(Denial::SelfDeletion);
        }
        // The pinned DELETE handler does not apply PATCH's last-owner rule.
        self.users.remove(&id).ok_or(Denial::MissingUser)?;
        Ok(())
    }
}
