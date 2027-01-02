//! Offline fleet operations. The caller supplies inventories, time and transport outcomes.
#![forbid(unsafe_code)]

pub mod desktop;
pub mod history;
pub mod worker;

pub const COMMAND_FEATURE: &str = "desktop_commands";

/// What a server says when it refuses a heartbeat. The Desktop app reads these sentences to tell
/// the person what to do. Released apps compare these words, so a change here needs a new app too.
/// The first two are the words of a 4.0 server. A 3.x or 4.1 server answers with the texts of the
/// locale files, and the app knows those too.
pub mod refusal {
    /// This worker has a key of its own, and the request did not bring it.
    pub const WORKER_KEY: &str = "Invalid or missing per-worker API key";
    /// The worker never used the key that it got, and its time for the shared key is over.
    pub const ENROLLMENT: &str =
        "Enrollment never completed; worker shared key is no longer accepted";
    pub const NO_FLEET_KEY: &str = "Fleet key not configured";
}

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
