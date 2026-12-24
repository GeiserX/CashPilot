//! B19c proxy rows, ported from CashPilot-Desktop 9aeb83bc: the rules of Go
//! `internal/proxies` that every proxy binding (S32-S43) applies, and the routes of
//! `internal/services/routes.go` (S06 DeployServiceRouted, R38 HoldDirect).
#![forbid(unsafe_code)]

pub mod bindings;
mod db;
mod import;
pub mod ledger;
mod policy;
pub mod probe;
pub mod routes;
mod scrub;
mod tick;

pub use import::{ImportView, ProxyImportAdded, ProxyImportCounts, ProxyImportResult};
pub use policy::{ProxyCandidate, tunnel_image};

#[cfg(test)]
mod tests;
