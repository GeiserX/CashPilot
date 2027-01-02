//! Tests for `scripts/cashpilot-vm` run on Linux and read `/proc`.
//! They require Bash 4, `flock`, `jq` and the GNU tools.
#![cfg(target_os = "linux")]

mod fence;
mod guard;
mod guest;
mod install;
mod kill_guard;
mod lab;
mod mutants;
mod network;
mod proof;
mod sleep;
mod start_stop;
mod stubs;
mod undo;
