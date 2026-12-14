//! Offline adapter for compat/fleet. Read one JSON object and write one observation.
#![forbid(unsafe_code)]

use std::io::{self, Write};

mod replay;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = serde_json::from_reader(io::stdin().lock())?;
    let result = replay::replay(input)?;
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &result)?;
    writeln!(output)?;
    Ok(())
}
