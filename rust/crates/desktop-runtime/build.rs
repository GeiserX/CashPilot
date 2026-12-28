//! The test hooks can make any private write fail. No release build may contain them.
//!
//! With `CASHPILOT_START_PROGRAMS` set, the app gets the start programs of that folder
//! (src/start_program.rs), and the build stops when one of them cannot be used.

#[path = "src/start_program_check.rs"]
mod check;

use std::path::Path;

const FOLDER: &str = "CASHPILOT_START_PROGRAMS";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/start_program_check.rs");
    println!("cargo:rerun-if-env-changed={FOLDER}");
    let hooks = std::env::var_os("CARGO_FEATURE_FAULT_INJECTION").is_some();
    if hooks && std::env::var("PROFILE").as_deref() == Ok("release") {
        eprintln!("the feature `fault-injection` is for tests and cannot be in a release build");
        std::process::exit(1);
    }
    if let Err(why) = start_programs() {
        eprintln!("error: {FOLDER}: {why}");
        std::process::exit(1);
    }
}

fn start_programs() -> Result<(), String> {
    let out = std::env::var_os("OUT_DIR").ok_or("cargo names no OUT_DIR")?;
    let out = Path::new(&out);
    let folder = std::env::var_os(FOLDER);
    let mut fields = String::new();
    for (family, name, machine) in check::PROGRAMS {
        let Some(folder) = &folder else {
            fields.push_str(&format!("{family}: None, "));
            continue;
        };
        let file = Path::new(folder).join(name);
        let shown = file.display();
        // A relative folder would be looked up in this crate, not where the build was started.
        if !file.is_absolute() {
            return Err(format!("{shown} is not an absolute path"));
        }
        println!("cargo:rerun-if-changed={shown}");
        let program = std::fs::read(&file).map_err(|e| format!("{shown}: {e}"))?;
        check::is_static_program(&program, machine).map_err(|why| format!("{shown} {why}"))?;
        std::fs::write(out.join(name), program).map_err(|e| format!("{name}: {e}"))?;
        fields.push_str(&format!(
            "{family}: Some(include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{name}\"))), "
        ));
    }
    let code = format!("const BUILT: StartPrograms = StartPrograms {{ {fields}}};\n");
    std::fs::write(out.join("start_programs.rs"), code).map_err(|e| e.to_string())
}
