#![cfg_attr(all(windows, feature = "gui"), windows_subsystem = "windows")]

#[cfg(feature = "gui")]
mod accounts;
mod cli;
#[cfg(feature = "gui")]
mod dashboard;
#[cfg(feature = "gui")]
mod gui;
#[cfg(any(feature = "gui", test))]
mod tray;

use std::process::ExitCode;

fn main() -> ExitCode {
    // The helper and uninstaller also start this executable. Dispatch before
    // touching the webview, the tray or the instance lock.
    let launch = match cli::route(std::env::args_os().skip(1)) {
        Ok(launch) => launch,
        Err(mode) => {
            eprintln!("CashPilotClub Desktop: --{mode} is unsupported in this build");
            return ExitCode::from(2);
        }
    };

    #[cfg(feature = "gui")]
    match gui::run(launch) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("CashPilotClub Desktop could not start the local window");
            ExitCode::FAILURE
        }
    }

    #[cfg(not(feature = "gui"))]
    {
        let _ = launch;
        eprintln!("CashPilotClub Desktop requires the gui feature and the built web client");
        ExitCode::FAILURE
    }
}
