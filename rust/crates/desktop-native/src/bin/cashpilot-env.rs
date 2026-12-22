//! `cashpilot-env`: starts an earner whose credentials Docker never records
//! (Go `cmd/cashpilot-env`). Built for linux/amd64 and linux/arm64 and copied into
//! the earner's container at /run/cashpilot-secret/cashpilot-env.
#![forbid(unsafe_code)]

fn main() {
    let code = cashpilot_desktop_native::cashpilot_env::main_with(std::env::args_os().collect());
    std::process::exit(code);
}
