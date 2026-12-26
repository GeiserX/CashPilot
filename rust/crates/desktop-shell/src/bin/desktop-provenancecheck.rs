//! `desktop-provenancecheck -sums CashPilot-Desktop-SHA256SUMS <provenance>`: refuse a
//! release whose provenance file is missing, empty, unsigned or silent about one of
//! its downloads (L28, Go `cmd/provenancecheck`). Exit 0 on a pass, 1 otherwise.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cashpilot_desktop_shell::provenance::run(&args) {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("provenancecheck: {err}");
            ExitCode::FAILURE
        }
    }
}
