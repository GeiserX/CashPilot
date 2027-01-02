//! Issue CPC1 keys. Keep the compact UTF-8 JSON field order stable for signatures.
use crate::{option, usage};
use anyhow::{Context, Result, ensure};
use chrono::{NaiveDate, Utc};
use data_encoding::BASE32_NOPAD;
use regex::Regex;
use ring::signature::Ed25519KeyPair;
use serde_json::json;
use std::{env, fs};

const ENV: &str = "CPC_SUPPORTER_SIGNING_KEY";

pub fn run(args: &[&str]) -> Result<()> {
    let mut args = args.to_vec();
    let file = option(&mut args, "--key-file")?;
    let kid = option(&mut args, "--kid")?.unwrap_or("k1");
    let name = option(&mut args, "--name")?.unwrap_or_default();
    let issued = match option(&mut args, "--date")? {
        None => Utc::now().date_naive(),
        Some(s) => match s
            .parse::<NaiveDate>()
            .or_else(|_| NaiveDate::parse_from_str(s, "%Y%m%d"))
            .or_else(|_| NaiveDate::parse_from_str(s, "%G-W%V-%u"))
        {
            Ok(d) if d.to_string().len() == 10 && !d.to_string().starts_with("0000") => d,
            _ => return usage("invalid --date, expected YYYY-MM-DD"),
        },
    };
    if !args.is_empty() {
        return usage(
            "usage: issue-supporter-key [--key-file PATH] [--kid ID] [--name NAME] [--date YYYY-MM-DD]",
        );
    }
    let bytes = if let Some(path) = file {
        fs::read(path).context("cannot read signing key file")?
    } else if let Ok(text) = env::var(ENV)
        && !text.is_empty()
    {
        text.into_bytes()
    } else {
        return usage(format!("give --key-file or set {ENV}"));
    };
    let forbidden = Regex::new(r"[\p{Cc}\p{Cf}&&[^\s]]")?;
    if forbidden.is_match(name) {
        return usage("--name has control or formatting characters");
    }
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.chars().count() > 64 {
        return usage("--name is longer than 64 characters");
    }

    // Neither the input nor a parser diagnostic containing it belongs in stderr.
    let invalid = || anyhow::anyhow!("the signing key is not an Ed25519 private key");
    let pem = pem::parse(bytes).map_err(|_| invalid())?;
    ensure!(pem.tag() == "PRIVATE KEY", invalid());
    let key = Ed25519KeyPair::from_pkcs8_maybe_unchecked(pem.contents()).map_err(|_| invalid())?;
    let mut payload = json!({"v":1,"kid":kid,"iat":issued.to_string()});
    if !name.is_empty() {
        payload["name"] = json!(name)
    }
    let mut raw = serde_json::to_vec(&payload)?;
    let signature = key.sign(&raw);
    raw.extend_from_slice(signature.as_ref());
    let encoded = BASE32_NOPAD.encode(&raw);
    let mut output = String::from("CPC1");
    for group in encoded.as_bytes().chunks(8) {
        output.push('-');
        output.push_str(std::str::from_utf8(group)?);
    }
    println!("{output}");
    Ok(())
}
