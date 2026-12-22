//! B19c proxy rows, ported from CashPilot-Desktop 9aeb83bc: the rules of Go
//! `internal/proxies` that every proxy binding (S32-S43) applies, and the routes of
//! `internal/services/routes.go` (S06 DeployServiceRouted, R38 HoldDirect).
#![forbid(unsafe_code)]

pub mod ledger;
pub mod routes;
