//! Desktop backup and import bindings (`DESKTOP.md` B19h): B01–B04, B06, B07, B10, B14.
//!
//! Ported line by line from CashPilot-Desktop 9aeb83bc:
//!
//! | Row | Binding | Go source | Here |
//! | --- | --- | --- | --- |
//! | B01 | `ConfirmStateBackup` | `state_backup_binding.go` | [`state::confirm_state_backup`] |
//! | B02 | `UndoStateBackup` | `state_backup_binding.go` | [`state::undo_state_backup`] |
//! | B03 | `ExportStateBackup` | `state_backup_binding.go`, `internal/statebackup` | [`state::export_state_backup`] |
//! | B04 | `ChooseRestoreFile` | `restore_binding.go` | [`restore::choose_restore_file`] |
//! | B06 | `UnfinishedRestores` | `restore_binding.go` | [`restore::unfinished_restores`] |
//! | B07 | `DiscardPartialRestore` | `restore_binding.go` | [`restore::discard_partial_restore`] |
//! | B10 | `ExportIncomeCSV` | `income_export.go` | [`income::export_income_csv`] |
//! | S25 | `ExportCompose` | `app.go` | [`compose::export_compose`] |
//! | B14 | `cpbackup decrypt`, `keygen` | `cmd/cpbackup` | [`cpbackup::run`], `cpbackup` binary |
//!
//! The `.cpbackup` bundle itself (seal, open, header) is the shared `cashpilot-backup`
//! crate. The Docker side of a backup (read the state, the restore checks) comes
//! through [`host::BackupServices`], which B19b's container engine implements.

#![deny(unsafe_code)]

pub mod compose;
pub mod cpbackup;
pub mod host;
pub mod importers;
pub mod income;
pub mod live;
pub mod restore;
pub mod split;
pub mod state;
pub mod status;
pub mod store;
