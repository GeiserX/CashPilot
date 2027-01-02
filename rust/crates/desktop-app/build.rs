mod message_bundle;

use std::{env, fs, path::PathBuf};

fn main() {
    let app = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=message_bundle.rs");
    for folder in message_bundle::INPUTS {
        println!("cargo:rerun-if-changed={folder}");
    }
    let bytes = message_bundle::generate(&app).unwrap_or_else(|error| panic!("{error}"));
    fs::write(out.join("desktop_messages.json"), bytes).expect("write Desktop translations");
}
