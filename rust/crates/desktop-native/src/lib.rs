//! B19c native side: earner secrets in a file (K09),
//! the wallet seed file (S09, S10) and native-process earners (R36), ported from
//! CashPilot-Desktop 9aeb83bc.
//!
//! `native/state.json` keeps the Go 4.0 shape: environment values are plaintext under
//! `entries.{slug}.env` as `K=V` records.
#![forbid(unsafe_code)]

pub mod firewall;
pub mod i18n;
pub mod native;
pub mod secretenv;
pub mod seedfile;
pub mod siaseed;
pub mod tar;
pub mod wallet;
pub mod zip;

pub use cashpilot_secret_shim::secretshim;
