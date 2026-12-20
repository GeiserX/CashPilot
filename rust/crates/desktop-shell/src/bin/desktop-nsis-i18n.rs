//! Write the Windows installer's `i18n.nsh` from the Desktop locale file (L27, Go
//! `cmd/i18nnsis`). From any folder:
//!
//! ```sh
//! cargo run -p cashpilot-desktop-shell --bin desktop-nsis-i18n            # rewrite it
//! cargo run -p cashpilot-desktop-shell --bin desktop-nsis-i18n -- -check  # exit 1 when stale
//! ```
//!
//! `-locales` and `-out` name other files, as Go's flags do.

use std::process::ExitCode;

use cashpilot_desktop_shell::nsis::{find_workspace, generate_from_json, parse_args};

fn main() -> ExitCode {
    // The defaults hang off the workspace found from here, from the repository root,
    // `rust/` or any folder below.
    let start = std::env::current_dir().unwrap_or_default();
    let workspace = find_workspace(&start).unwrap_or(start);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opts = match parse_args(&args, &workspace) {
        Ok(opts) => opts,
        Err(err) => {
            eprintln!("desktop-nsis-i18n: {err}");
            return ExitCode::from(2);
        }
    };
    let want = match std::fs::read_to_string(&opts.locales)
        .map_err(|e| format!("{}: {e}", opts.locales.display()))
        .and_then(|json| generate_from_json(&json))
    {
        Ok(text) => text,
        Err(err) => {
            eprintln!("desktop-nsis-i18n: {err}");
            return ExitCode::from(2);
        }
    };
    if opts.check {
        let have = std::fs::read(&opts.out).unwrap_or_default();
        if have != want.as_bytes() {
            eprintln!(
                "desktop-nsis-i18n: {} is out of date; run the command without -check",
                opts.out.display()
            );
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    if let Err(err) = std::fs::write(&opts.out, want) {
        eprintln!("desktop-nsis-i18n: {err}");
        return ExitCode::from(2);
    }
    ExitCode::SUCCESS
}
