use std::{env, process::ExitCode};

use cashpilot_contracts::{VersionComparison, compare_versions, desktop_version};

const USAGE: &str = "Usage: cashpilot-compat skew <reference> <reported>
       cashpilot-compat desktop-version <build-tag>";

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [command, reference, reported] if command == "skew" => {
            match compare_versions(Some(reference), Some(reported)) {
                VersionComparison::SameSeries => println!("same-series"),
                VersionComparison::Unknown => println!("unknown"),
                VersionComparison::Skewed => {
                    println!("skewed");
                    return ExitCode::FAILURE;
                }
            }
        }
        [command, tag] if command == "desktop-version" => println!("{}", desktop_version(tag)),
        [flag] if flag == "--help" || flag == "-h" => println!("{USAGE}"),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
