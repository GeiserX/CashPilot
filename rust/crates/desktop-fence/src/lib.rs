//! B19c isolation rows, ported from CashPilot-Desktop 9aeb83bc: the session-risk
//! consent (S26, S27), the set-aside recovery (R40) and the retry of earners Docker
//! could not start (R39) with the fence-gated starts and their guard, the hourly IP
//! checks job (R43), and the LAN fence's decision layer (R37). Docker calls go through the [`docker::Docker`] seam.
#![forbid(unsafe_code)]

pub mod consent;
pub mod docker;
pub mod failed_starts;
pub mod gated;
pub mod ipquality_job;
pub mod lanfence;
pub mod setaside;
