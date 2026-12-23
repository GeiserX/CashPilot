//! `cashpilot-env`, the start program of an earner whose credentials Docker never
//! records, and the env file format it reads.
//!
//! The program is copied into containers, so it is built static for linux/amd64 and
//! linux/arm64. The crate has no dependencies on purpose: whoever writes the env file
//! can use the format without pulling in a database or an app.
#![forbid(unsafe_code)]

pub mod cashpilot_env;
pub mod secretshim;
