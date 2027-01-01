//! The macOS Secure VM's root side (`internal/macvm`): the LaunchDaemon that
//! guards the guest (`--macvm daemon`), the admin step that installs it
//! (`--macvm install`) and the one that removes it (`--macvm remove`).
//!
//! Every OS call goes through [`host::MacHost`], so tests drive the daemon,
//! Install and Remove with a fake that records the exact commands. The
//! default [`cashpilot_securevm_core::InstanceId`] keeps every Go name and
//! path byte for byte ([`names::MacNames::product`]).
#![deny(unsafe_code)]

pub mod bridge;
pub mod cli;
pub mod daemon;
pub mod engine;
pub mod host;
pub mod image;
pub mod install;
pub mod names;
pub mod pf;
pub mod proof;
#[cfg(target_os = "macos")]
pub mod real;
pub mod remove;
pub mod run_loop;
pub mod start;
pub mod status;

// The fixtures are macOS paths, as Go's are (guard_test.go is !windows).
#[cfg(all(test, unix))]
mod fake;
#[cfg(all(test, unix))]
mod guard_tests;
#[cfg(all(test, unix))]
mod pf_leftover_tests;

pub use cli::{macvm_main, main_with};
pub use daemon::{DErr, Daemon};
pub use host::MacHost;
pub use install::InstallRequest;
pub use names::MacNames;
pub use remove::{RemoveReport, RemoveRequest};
