//! Desktop 3.0 takeover runtime: Go-compatible app folder, keychain + no-mint
//! rule, AES-256-GCM credential & native env crypto, config.json carry-over and
//! Desktop 1.x refusal, persisted UUID client_id, 2.x helper replacement,
//! upgrade lock/preflight/backup, uninstall cleanup, Secure VM root roles, and
//! authenticated hub `/metrics`.

#![deny(unsafe_code)]

// The hooks can make any private write fail, so no release build may hold them.
#[cfg(all(feature = "fault-injection", not(test), not(debug_assertions)))]
compile_error!("the feature `fault-injection` is for tests and cannot be in a release build");

pub mod client_id;
pub mod config;
pub mod crypto;
#[cfg(any(test, feature = "fault-injection"))]
pub mod fault;
pub mod final_backup;
pub mod helper;
pub mod hub_metrics;
pub mod keychain;
pub mod paths;
pub mod process_probe;
pub mod takeover;
pub mod uninstall;
pub mod upgrade;
pub mod vm_roles;
