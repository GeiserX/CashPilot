mod guides;
mod intake;
mod ratings;
mod readme;
mod referral;
use anyhow::{Context, Result, bail, ensure};
use cashpilot_catalog::Catalog;
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

const RUN: &str = "cargo run --manifest-path rust/Cargo.toml -p cashpilot-tools-catalog --";
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn present(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.),
    }
}
fn read(path: impl AsRef<Path>) -> Result<String> {
    let p = path.as_ref();
    fs::read_to_string(p)
        .map(|s| s.replace("\r\n", "\n"))
        .with_context(|| p.display().to_string())
}
fn flag(args: &mut Vec<String>, name: &str) -> bool {
    if let Some(i) = args.iter().position(|a| a == name) {
        args.remove(i);
        true
    } else {
        false
    }
}
fn option(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    if let Some(i) = args.iter().position(|a| a == name) {
        args.remove(i);
        ensure!(
            i < args.len() && !args[i].starts_with("--"),
            "{name} needs a value"
        );
        return Ok(Some(args.remove(i)));
    }
    if let Some(i) = args.iter().position(|a| a.starts_with(&format!("{name}="))) {
        return Ok(Some(args.remove(i)[name.len() + 1..].into()));
    }
    Ok(None)
}
fn done(args: &[String]) -> Result<()> {
    ensure!(args.is_empty(), "unexpected arguments: {}", args.join(" "));
    Ok(())
}
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}
const COMMANDS: &[(&str, &str)] = &[
    (
        "check-catalog-intake",
        "[--services DIR] [--guides DIR] [--baseline FILE] [--base REF]",
    ),
    ("validate-catalog", ""),
    ("check-guides", ""),
    ("referral-check", "[--strict] [--services-dir DIR]"),
    ("generate-readme-tables", "[--check]"),
    ("generate-ratings-page", "[--check]"),
    ("sync-docs-nav", "[--check]"),
    ("new-service", "CATEGORY SLUG --name NAME [--image IMAGE]"),
    ("new-service-stub", "SLUG [--force]"),
];

fn run(args: Vec<String>, code: &mut u8) -> Result<bool> {
    let Some((cmd, rest)) = args.split_first() else {
        bail!("Usage: {RUN} COMMAND [OPTIONS]")
    };
    let help = |arg: &String| matches!(arg.as_str(), "-h" | "--help");
    if help(cmd) {
        println!("Usage: {RUN} COMMAND [OPTIONS]");
        for (name, options) in COMMANDS {
            println!("  {name} {options}");
        }
        return Ok(true);
    }
    if rest.iter().any(help) {
        let (_, options) = COMMANDS
            .iter()
            .find(|(name, _)| *name == cmd.as_str())
            .with_context(|| format!("unknown command {cmd}"))?;
        println!("Usage: {RUN} {cmd} {options}");
        return Ok(true);
    }
    let mut args = rest.to_vec();
    let root = root();
    match cmd.as_str() {
        "check-catalog-intake" => return intake::run(&root, args, code),
        "referral-check" => return referral::run(&root, args, code),
        "new-service" => return guides::new_service(&root, args, code),
        "new-service-stub" => return guides::stub(&root, args, code),
        _ => (),
    }
    let check = flag(&mut args, "--check");
    done(&args)?;
    *code = 1;
    let dir = root.join("services");
    let catalog = Catalog::load(&dir)?;
    match cmd.as_str() {
        "validate-catalog" => {
            let missing: Vec<_> = intake::files(&dir)?
                .into_iter()
                .filter(|p| {
                    catalog
                        .get(&p.file_stem().unwrap().to_string_lossy())
                        .is_none()
                })
                .collect();
            ensure!(
                missing.is_empty(),
                "Rejected by the catalog validator: {missing:?}"
            );
            println!("{} service(s) loaded and valid.", catalog.services().len());
            Ok(true)
        }
        "check-guides" => {
            let missing: Vec<_> = catalog
                .services()
                .iter()
                .map(|s| s.slug())
                .filter(|slug| !root.join(format!("docs/guides/{slug}.md")).is_file())
                .collect();
            ensure!(
                missing.is_empty(),
                "No guide for: {missing:?}\nGenerate a stub with: {RUN} new-service-stub <slug>"
            );
            println!("Every catalogued service has a guide.");
            Ok(true)
        }
        "generate-readme-tables" => readme::run(&root, &catalog, check),
        "generate-ratings-page" => ratings::run(&root, &catalog, check),
        "sync-docs-nav" => guides::nav(&root, &catalog, check),
        _ => {
            *code = 2;
            bail!("unknown command {cmd}")
        }
    }
}
fn main() -> ExitCode {
    let mut code = 2;
    match run(env::args().skip(1).collect(), &mut code) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{e:#}");
            ExitCode::from(code)
        }
    }
}
#[cfg(test)]
mod tests;
