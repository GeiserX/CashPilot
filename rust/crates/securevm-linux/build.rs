//! Notes the commit that this program is built from. The install of the Linux Secure VM downloads
//! the worker's compose file at that commit, and compares it with the hash in `cashpilot-vm`.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    out.status.success().then(|| text.trim().to_owned())
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../../scripts/cashpilot-vm");
    // A commit or a checkout writes the first; the second says which file HEAD is here.
    for file in ["logs/HEAD", "HEAD"] {
        if let Some(path) = git(&["rev-parse", "--path-format=absolute", "--git-path", file])
            && std::path::Path::new(&path).exists()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    // Without git the app says that this build cannot install the VM.
    let commit = git(&["rev-parse", "HEAD"]).unwrap_or_default();
    println!("cargo:rustc-env=CASHPILOT_BUILD_COMMIT={commit}");
}
