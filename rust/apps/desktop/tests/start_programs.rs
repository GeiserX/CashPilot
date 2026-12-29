//! An app for users has both start programs in it (`CASHPILOT_START_PROGRAMS`, read by the
//! build script of `cashpilot-desktop-runtime`). A build without that folder has none.
#![cfg(feature = "gui")]

use std::path::PathBuf;

#[test]
fn the_app_holds_the_start_programs_that_its_build_was_given() {
    let Some(folder) = std::env::var_os("CASHPILOT_START_PROGRAMS").map(PathBuf::from) else {
        // A debug build (dev and tests) may go without the start programs. A release build is one
        // that ships, so it must carry both: an app that offers logins as a file
        // (CASHPILOT_EARNER_SECRETS=file) with no program to apply them would fail the user at
        // deploy. Without this the test would pass vacuously on a release build that forgot them.
        assert!(
            cfg!(debug_assertions),
            "a release build must carry the start programs: set CASHPILOT_START_PROGRAMS"
        );
        println!("a debug build without the start programs");
        return;
    };
    let app = std::fs::read(env!("CARGO_BIN_EXE_cashpilot-desktop")).unwrap();
    let holds = |program: &[u8]| app.windows(program.len()).any(|part| part == program);
    for name in ["cashpilot-env-linux-amd64", "cashpilot-env-linux-arm64"] {
        let mut program = std::fs::read(folder.join(name)).unwrap();
        assert!(holds(&program), "{name} is not in the app");
        let middle = program.len() / 2;
        program[middle] ^= 1;
        assert!(!holds(&program), "the search finds anything");
    }
}
