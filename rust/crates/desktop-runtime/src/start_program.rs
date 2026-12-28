//! `cashpilot-env` for the machine types that Docker can have. The app copies it into the
//! container of a service whose logins Docker does not get to see (`CASHPILOT_EARNER_SECRETS=file`).
//!
//! A release build has both: build.rs takes them from the folder `CASHPILOT_START_PROGRAMS`. A
//! build without that folder has none, and then secrets as a file are not available.

#[cfg(test)]
#[path = "start_program_check.rs"]
mod check;

/// The start programs that a build has.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct StartPrograms {
    pub amd64: Option<&'static [u8]>,
    pub arm64: Option<&'static [u8]>,
}

include!(concat!(env!("OUT_DIR"), "/start_programs.rs"));

impl StartPrograms {
    /// Those of this build.
    pub fn built() -> Self {
        BUILT
    }

    /// The one for a Docker of this architecture family.
    pub fn of(self, family: &str) -> Option<&'static [u8]> {
        match family {
            "amd64" => self.amd64,
            "arm64" => self.arm64,
            _ => None,
        }
    }

    pub fn any(self) -> bool {
        self.amd64.is_some() || self.arm64.is_some()
    }
}

impl std::fmt::Debug for StartPrograms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartPrograms")
            .field("amd64", &self.amd64.is_some())
            .field("arm64", &self.arm64.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use check::{PROGRAMS, is_static_program};

    /// A small program with the given entries `(kind, content)` in its program table.
    fn program(machine: u16, parts: &[(u32, &[u8])]) -> Vec<u8> {
        let mut out = b"\x7fELF\x02\x01\x01".to_vec();
        out.resize(64, 0);
        out[16] = 2;
        out[18..20].copy_from_slice(&machine.to_le_bytes());
        out[24] = 1;
        out[32] = 64;
        out[54] = 56;
        out[56] = parts.len() as u8;
        let mut from = 64 + 56 * parts.len();
        for (kind, content) in parts {
            let mut entry = [0u8; 56];
            entry[..4].copy_from_slice(&kind.to_le_bytes());
            entry[8..16].copy_from_slice(&(from as u64).to_le_bytes());
            entry[32..40].copy_from_slice(&(content.len() as u64).to_le_bytes());
            out.extend(entry);
            from += content.len();
        }
        for (_, content) in parts {
            out.extend(*content);
        }
        out
    }

    #[test]
    fn only_a_static_program_for_that_machine_passes() {
        let (code, needs) = ([1u8; 8], [[1u8, 0, 0, 0, 0, 0, 0, 0], [0; 8]].concat());
        let quiet = [[5u8, 0, 0, 0, 0, 0, 0, 0], [9; 8], [0; 8], [0; 8]].concat();
        let good = program(62, &[(1, &code), (2, &quiet)]);
        assert_eq!(is_static_program(&good, 62), Ok(()));
        let wrong = |data: &[u8], machine| is_static_program(data, machine).unwrap_err();
        assert!(wrong(&good, 183).contains("another machine"));
        assert!(wrong(&good[..good.len() - 1], 62).contains("cut off"));
        assert!(wrong(&good[..40], 62).contains("cut off"));
        assert!(wrong(b"", 62).contains("not a 64-bit"));
        assert!(wrong(b"#!/bin/sh\n", 62).contains("not a 64-bit"));
        let loader = program(62, &[(1, &code), (3, b"/lib/ld.so\0")]);
        assert!(wrong(&loader, 62).contains("loader"));
        let library = program(62, &[(1, &code), (2, &needs)]);
        assert!(wrong(&library, 62).contains("shared library"));
        assert!(wrong(&program(62, &[(4, &code)]), 62).contains("nothing to run"));
        for size in [0, 55, 57] {
            let mut data = good.clone();
            data[54] = size;
            assert!(wrong(&data, 62).contains("program table"), "{size}");
        }
        // The last entry ends 8 bytes after the file does.
        let mut data = program(62, &[(1, b"")]);
        data[72] = 64;
        assert_eq!(is_static_program(&data, 62), Ok(()));
        data.truncate(112);
        assert!(wrong(&data, 62).contains("cut off"));
    }

    /// A build has both or none, and those that it has can be started.
    #[test]
    fn this_build_has_both_or_none() {
        let built = StartPrograms::built();
        assert_eq!(built.amd64.is_some(), built.arm64.is_some());
        assert_eq!(
            built.any(),
            option_env!("CASHPILOT_START_PROGRAMS").is_some()
        );
        for (family, _, machine) in PROGRAMS {
            if let Some(program) = built.of(family) {
                assert_eq!(is_static_program(program, machine), Ok(()), "{family}");
            }
        }
        assert_eq!(built.of("arm"), None);
        assert_eq!(built.of(""), None);
    }
}
