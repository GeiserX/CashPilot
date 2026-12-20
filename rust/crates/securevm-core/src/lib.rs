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
pub use gojson::{GoTime, read_json, write_atomic, write_json};
pub use instance::{DEFAULT_ID, InstanceId, InstanceIdError, MAX_SLUG_LEN, valid_slug};
pub use run::{Exec, RunError, Runner, output};

/// Takes `--instance <id>` (or `--instance=<id>`) out of a role's args. No
/// flag is the default instance, so Go's command lines parse unchanged.
pub fn parse_instance_flag(args: &[String]) -> Result<(InstanceId, Vec<String>), String> {
    let mut rest = Vec::with_capacity(args.len());
    let mut id = InstanceId::DEFAULT;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        // Go's flag package stops at `--`: it and all after it are left.
        if a == "--" {
            rest.extend_from_slice(&args[i..]);
            break;
        }
        let value = if let Some(v) = a
            .strip_prefix("--instance=")
            .or_else(|| a.strip_prefix("-instance="))
        {
            Some(v.to_owned())
        } else if a == "--instance" || a == "-instance" {
            i += 1;
            Some(
                args.get(i)
                    .cloned()
                    .ok_or_else(|| "flag needs an argument: -instance".to_owned())?,
            )
        } else {
            None
        };
        match value {
            Some(v) => id = InstanceId::parse(&v).map_err(|e| e.to_string())?,
            None => rest.push(a.clone()),
        }
        i += 1;
    }
    Ok((id, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_flag_is_stripped_and_defaults() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (id, rest) = parse_instance_flag(&a(&["--owner", "u"])).unwrap();
        assert!(id.is_default());
        assert_eq!(rest, a(&["--owner", "u"]));
        let (id, rest) =
            parse_instance_flag(&a(&["--instance", "second", "--owner", "u"])).unwrap();
        assert_eq!(id.as_str(), "second");
        assert_eq!(rest, a(&["--owner", "u"]));
        let (id, _) = parse_instance_flag(&a(&["--instance=default"])).unwrap();
        assert!(id.is_default());
        assert!(parse_instance_flag(&a(&["--instance"])).is_err());
        assert!(parse_instance_flag(&a(&["--instance", "Bad"])).is_err());
        let (id, rest) =
            parse_instance_flag(&a(&["--owner", "u", "--", "--instance", "second"])).unwrap();
        assert!(id.is_default());
        assert_eq!(rest, a(&["--owner", "u", "--", "--instance", "second"]));
    }
}
