//! The steps of a takeover, each on its own: what may be touched, what is copied, and what
//! the user reads when it stops. [`crate::takeover`] says what they guarantee together.

pub mod check;
pub mod failure;
pub mod flow;
pub mod folder;
pub mod guard;
pub mod helpers;
pub mod native_node;
pub mod old_vm;
pub mod preflight;
pub mod start;
pub mod texts;
pub mod update;
pub mod work;

/// Why a step stopped: a code for programs, and for the user the cause and what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    pub reason: &'static str,
    pub cause: String,
    pub next: String,
}

impl Stop {
    pub fn new(reason: &'static str, cause: impl Into<String>, next: impl Into<String>) -> Self {
        Self {
            reason,
            cause: texts::with_plain_paths(&cause.into()),
            next: texts::with_plain_paths(&next.into()),
        }
    }
}
