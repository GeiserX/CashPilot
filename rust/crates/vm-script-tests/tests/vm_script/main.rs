//! Tests for `scripts/cashpilot-vm` run on Linux and read `/proc`.
//! They require Bash 4, `flock`, `jq` and the GNU tools.
#![cfg(target_os = "linux")]
#![expect(
    dead_code,
    reason = "the modules that use the other stubs are not ported yet"
)]

mod fence;
mod guard;
mod install;
mod kill_guard;
mod lab;
mod mutants;
mod network;
mod sleep;
mod start_stop;
mod stubs;
mod undo;
