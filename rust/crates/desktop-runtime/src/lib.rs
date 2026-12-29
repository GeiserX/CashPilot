//! Desktop 3.0 takeover runtime: Go-compatible app folder, keychain + no-mint
//! rule, AES-256-GCM credential & native env crypto, config.json carry-over and
//! Desktop 1.x refusal, persisted UUID client_id, 2.x helper replacement,
//! upgrade lock/preflight/backup, uninstall cleanup, Secure VM root roles, and
//! authenticated hub `/metrics`.

#![deny(unsafe_code)]

pub mod client_id;
pub mod config;
pub mod crypto;
pub mod fault;
pub mod final_backup;
pub mod fleet_times;
pub mod handover;
pub mod helper;
pub mod hub_metrics;
pub mod keychain;
pub mod lock_wait;
pub mod native_registry;
pub mod paths;
pub mod process_probe;
pub mod process_usage;
pub mod service_lock;
pub mod start_program;
pub mod takeover;
pub mod task_read;
pub mod trace;
pub mod turn;
pub mod uninstall;
pub mod upgrade;
pub mod vm_roles;
