//! Commands for this repository's scripts and workflows. No image contains this program.

mod old_compose;

use std::process::ExitCode;

const USAGE: &str = "\
usage: cashpilot-tools <command>

  old-compose <main-file> <copy>   write the copy of docker-compose.yml or
                                   docker-compose.worker.yml for Docker Compose
                                   2.20.1 to 2.23.3";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["old-compose", main, copy] => old_compose::write(main.as_ref(), copy.as_ref()),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("cashpilot-tools: {message}");
            ExitCode::FAILURE
        }
    }
}
