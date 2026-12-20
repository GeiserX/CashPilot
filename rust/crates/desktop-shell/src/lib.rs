//! The Desktop shell and release parts of B19j (`cashpilot-desktop-shell`).
//!
//! Ledger rows, each ported from CashPilot-Desktop at `9aeb83bc`:
//! - L20–L22 [`helper`]: the `InstallBackgroundHelper`, `RemoveBackgroundHelper` and
//!   `BackgroundHelperStatus` bindings (Go `app.go:2788-2829`).
//! - L23 [`helper`]: keep the helper on the copy that was opened (Go `helper_follow.go`).
//! - L24–L25 [`release`]: the daily release check and `DismissReleaseNotice`
//!   (Go `app_release_check.go`, `internal/releasecheck`), reading CashPilot's lockstep
//!   release instead of the old Desktop repository.
//! - L27 [`nsis`]: the Windows installer's strings from the locale file (Go `cmd/i18nnsis`).
//! - L28 [`provenance`]: the release provenance check (Go `cmd/provenancecheck`).
//!
//! The OS service manager work itself is B17c's `desktop-runtime::helper`; this crate
//! only binds it, so every rule here is testable on any CI runner.

#![deny(unsafe_code)]

pub mod helper;
pub mod nsis;
pub mod provenance;
pub mod release;

/// The version a build reports, from its compile-time tag: `v4.0.0` and `4.0.0` both
/// read as `4.0.0`, and an unstamped build reports `""` (Go `AppVersion()`, which a
/// development build leaves empty). Same rule as `cashpilot_contracts::desktop_version`.
pub fn version_from_tag(tag: Option<&str>) -> &str {
    let tag = tag.unwrap_or_default().trim();
    tag.strip_prefix('v').unwrap_or(tag)
}
