//! The test hooks can make any private write fail. No release build may contain them.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let hooks = std::env::var_os("CARGO_FEATURE_FAULT_INJECTION").is_some();
    if hooks && std::env::var("PROFILE").as_deref() == Ok("release") {
        eprintln!("the feature `fault-injection` is for tests and cannot be in a release build");
        std::process::exit(1);
    }
}
