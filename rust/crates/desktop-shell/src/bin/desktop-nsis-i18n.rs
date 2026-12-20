//! Write the Windows installer's `i18n.nsh` from the Desktop locale file (L27, Go
//! `cmd/i18nnsis`). Run from the Rust workspace:
//!
//! ```sh
//! cargo run -p cashpilot-desktop-shell --bin desktop-nsis-i18n           # rewrite it
//! cargo run -p cashpilot-desktop-shell --bin desktop-nsis-i18n -- --check # exit 1 when stale
//! ```

use std::process::ExitCode;

use cashpilot_desktop_shell::nsis::{LOCALES_PATH, OUTPUT_PATH, generate_from_json};

fn main() -> ExitCode {
    let check = std::env::args()
        .skip(1)
        .any(|a| a == "--check" || a == "-check");
    let want = match std::fs::read_to_string(LOCALES_PATH)
        .map_err(|e| format!("{LOCALES_PATH}: {e}"))
        .and_then(|json| generate_from_json(&json))
    {
        Ok(text) => text,
        Err(err) => {
            eprintln!("desktop-nsis-i18n: {err}");
            return ExitCode::from(2);
        }
    };
    if check {
        let have = std::fs::read(OUTPUT_PATH).unwrap_or_default();
        if have != want.as_bytes() {
            eprintln!(
                "desktop-nsis-i18n: {OUTPUT_PATH} is out of date; run the command without --check"
            );
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    if let Err(err) = std::fs::write(OUTPUT_PATH, want) {
        eprintln!("desktop-nsis-i18n: {err}");
        return ExitCode::from(2);
    }
    ExitCode::SUCCESS
}
