//! Repository maintenance commands. This binary never ships in a product image.
mod actions;
mod issuer;

use anyhow::{Result, bail};
use std::process::ExitCode;

#[derive(Debug)]
struct Usage(String);

impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Usage {}

fn usage<T>(message: impl Into<String>) -> Result<T> {
    bail!(Usage(message.into()))
}

fn option<'a>(args: &mut Vec<&'a str>, name: &str) -> Result<Option<&'a str>> {
    let mut value = None;
    while let Some(i) = args
        .iter()
        .position(|s| *s == name || s.split_once('=').is_some_and(|(n, _)| n == name))
    {
        let arg = args.remove(i);
        value = Some(if let Some((_, v)) = arg.split_once('=') {
            v
        } else if args.get(i).is_none_or(|v| v.starts_with("--")) {
            return usage(format!("{name} needs a value"));
        } else {
            args.remove(i)
        });
    }
    Ok(value)
}

fn run(args: &[&str]) -> Result<()> {
    match args {
        ["check-action-pins", args @ ..] => actions::run(args),
        ["issue-supporter-key", args @ ..] => issuer::run(args),
        _ => usage("usage: cashpilot-tools-release <check-action-pins|issue-supporter-key> [args]"),
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match run(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if !e.to_string().is_empty() {
                eprintln!("{e:#}");
            }
            if e.is::<Usage>() {
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}
