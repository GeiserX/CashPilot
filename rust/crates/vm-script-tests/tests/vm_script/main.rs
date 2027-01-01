//! The tests of `scripts/cashpilot-vm`. It runs on Linux hosts only: it reads `/proc`
//! and needs bash 4, flock and the GNU tools.
#![cfg(target_os = "linux")]
#![expect(
    dead_code,
    reason = "the modules that use the other stubs are not ported yet"
)]

mod fence;
mod guard;
mod kill_guard;
mod lab;
mod mutants;
mod network;
mod stubs;
