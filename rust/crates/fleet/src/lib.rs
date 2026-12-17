//! Offline fleet operations. The caller supplies inventories, time and transport outcomes.
#![forbid(unsafe_code)]

pub mod desktop;
pub mod history;
pub mod worker;

pub const COMMAND_FEATURE: &str = "desktop_commands";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    EmptyIdentity,
    InvalidBody,
    MergeRefused,
}

impl Rejection {
    pub fn http(self) -> u16 {
        match self {
            Self::EmptyIdentity => 400,
            Self::InvalidBody => 422,
            Self::MergeRefused => 409,
        }
    }
}
