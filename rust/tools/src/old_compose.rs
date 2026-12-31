//! The install files for Docker Compose 2.20.1 to 2.23.3.
//!
//! The main files read `.env` with `required: false`, which needs Compose 2.24.0. Older
//! versions know only `env_file: .env`, and that form needs the file to exist. Nothing else
//! differs, so a release makes the copies from the main files and nobody keeps them by hand.

use std::fs;
use std::path::Path;

/// The only shape of `env_file` that the copy can replace.
const LONG_FORM: &str = "
    env_file:
      - path: .env
        required: false
";
const SHORT_FORM: &str = "
    env_file: .env
";

/// What changes in the header comment of docker-compose.yml.
const SERVER_HEADER: [(&str, &str); 2] = [
    (
        "
#   Start / update:  docker compose pull && docker compose up -d
",
        "
# This is docker-compose.old-compose.yml: docker-compose.yml for Docker Compose
# 2.20.1 to 2.23.3. It needs a file named .env next to it, which can be empty.
# From Compose 2.24.0 on, use docker-compose.yml.
# Guide: https://geiserx.github.io/CashPilot/older-docker-compose/
#
#   Start / update:  docker compose -f docker-compose.old-compose.yml pull && docker compose -f docker-compose.old-compose.yml up -d
#
# If you saved it as docker-compose.yml, leave out `-f docker-compose.old-compose.yml`.
",
    ),
    // The build file needs Compose 2.24.0 too, so its command has no place in the copy.
    (
        "
# Needs Docker Compose 2.24.0 or newer for `env_file` with `required: false`.
# Building from source? Use: docker compose -f docker-compose.build.yml up -d
",
        "
",
    ),
];

/// What changes in the header comment of docker-compose.worker.yml.
const WORKER_HEADER: [(&str, &str); 2] = [
    (
        "
#   Start / update:  docker compose -f docker-compose.worker.yml pull && docker compose -f docker-compose.worker.yml up -d
",
        "
# This is docker-compose.worker.old-compose.yml: docker-compose.worker.yml for
# Docker Compose 2.20.1 to 2.23.3. It needs the .env file described below.
# From Compose 2.24.0 on, use docker-compose.worker.yml.
# Guide: https://geiserx.github.io/CashPilot/older-docker-compose/
#
#   Start / update:  docker compose -f docker-compose.worker.old-compose.yml pull && docker compose -f docker-compose.worker.old-compose.yml up -d
#
# If you saved it under another name, use that name in these commands.
",
    ),
    (
        "
# file next to this one. Needs Docker Compose 2.24.0 or newer.
",
        "
# file next to this one.
",
    ),
];

pub fn write(main: &Path, copy: &Path) -> Result<(), String> {
    let name = main.file_name().and_then(|name| name.to_str());
    let header = match name {
        Some("docker-compose.yml") => &SERVER_HEADER,
        Some("docker-compose.worker.yml") => &WORKER_HEADER,
        _ => return Err(format!("{} is not a main install file", main.display())),
    };
    let text = fs::read_to_string(main).map_err(|e| format!("{}: {e}", main.display()))?;
    let made = convert(&text, header).map_err(|e| format!("{}: {e}", main.display()))?;
    fs::write(copy, made).map_err(|e| format!("{}: {e}", copy.display()))
}

fn convert(main: &str, header: &[(&str, &str)]) -> Result<String, String> {
    // Every env_file key counts, also one in a shape that the replacement would not see.
    let keys = main
        .lines()
        .filter(|line| !line.trim_start().starts_with('#') && line.contains("env_file"))
        .count();
    if keys != 1 {
        return Err(format!("expected one env_file block, found {keys}"));
    }
    let mut text = replace_once(main, LONG_FORM, SHORT_FORM)?;
    // A deeper line after the block belongs to it, for example a second file in the list.
    if text
        .split_once(SHORT_FORM)
        .is_some_and(|(_, rest)| rest.starts_with("     "))
    {
        return Err("the env_file block has more lines than expected".into());
    }
    for (from, to) in header {
        text = replace_once(&text, from, to)?;
    }
    Ok(text)
}

fn replace_once(text: &str, from: &str, to: &str) -> Result<String, String> {
    match text.matches(from).count() {
        1 => Ok(text.replacen(from, to, 1)),
        found => Err(format!(
            "expected these lines once, found them {found} times. If the file changed on \
             purpose, change rust/tools/src/old_compose.rs with it:{from}"
        )),
    }
}
