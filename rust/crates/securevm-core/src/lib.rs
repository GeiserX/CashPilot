//! Shared pieces of the Secure VM port (B19f): instance identity, a Go-style
//! context and clock, the command runner seam, Go's JSON and atomic file
//! writes, and the `internal/securevm` vocabulary. Platform crates
//! (`securevm-macos`, `securevm-windows`, `securevm-linux`) build on these.
#![deny(unsafe_code)]

pub mod ctx;
pub mod goflag;
pub mod gojson;
pub mod instance;
pub mod run;
pub mod types;

pub use ctx::{Clock, Ctx, CtxError, FakeClock, SystemClock, WallTime};
pub use gojson::{GoTime, read_json, write_atomic, write_atomic_with, write_json};
pub use instance::{DEFAULT_ID, InstanceId, InstanceIdError, MAX_SLUG_LEN, valid_slug};
pub use run::{Exec, RunError, Runner, output};

/// The flag that picks an instance. A role registers it in its flag set, so
/// it has the same value and operand boundaries as the role's other flags.
pub const INSTANCE_FLAG: &str = "instance";

/// Whether a command-line word is spelled as the instance flag, wherever it
/// stands: as a flag, as another flag's value or among the operands.
pub fn spells_instance_flag(word: &str) -> bool {
    word.strip_prefix("--")
        .or_else(|| word.strip_prefix('-'))
        .map(|w| w.split_once('=').map_or(w, |(name, _)| name))
        == Some(INSTANCE_FLAG)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_flag_spellings() {
        for w in ["--instance", "-instance", "--instance=second", "-instance="] {
            assert!(spells_instance_flag(w), "{w}");
        }
        for w in [
            "instance",
            "--instances",
            "--owner=--instance",
            "---instance",
            "--",
            "",
        ] {
            assert!(!spells_instance_flag(w), "{w}");
        }
    }
}
