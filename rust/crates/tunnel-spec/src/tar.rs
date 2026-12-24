//! Minimal POSIX ustar tar writer for tunnel secret files (`proxy_tunnel._secret_tar`).
//!
//! Entries are owned by `0:0` with mode `0o400` because root inside the sidecar has no
//! `CAP_DAC_OVERRIDE` and requires uid 0 ownership to read mode-0400 files.

use std::collections::BTreeMap;

const BLOCK: usize = 512;

/// Build a tar archive of `files` with uid=0, gid=0, mode=0o400 and the given `mtime`.
pub fn secret_tar(files: &BTreeMap<String, String>, mtime: u64) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in files {
        let data = value.as_bytes();
        let mut header = [0u8; BLOCK];

        let name_bytes = name.as_bytes();
        let copy_len = name_bytes.len().min(100);
        header[..copy_len].copy_from_slice(&name_bytes[..copy_len]);

        write_octal(&mut header[100..108], 0o400);
        write_octal(&mut header[108..116], 0);
        write_octal(&mut header[116..124], 0);
        write_octal(&mut header[124..136], data.len() as u64);
        write_octal(&mut header[136..148], mtime);

        // Checksum field filled with spaces during computation.
        header[148..156].fill(b' ');
        header[156] = b'0'; // regular file
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");

        let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let chk = format!("{checksum:06o}\0 ");
        header[148..156].copy_from_slice(chk.as_bytes());

        out.extend_from_slice(&header);
        out.extend_from_slice(data);
        let rem = data.len() % BLOCK;
        if rem != 0 {
            out.resize(out.len() + (BLOCK - rem), 0);
        }
    }
    // Two 512-byte zero blocks terminate a POSIX tar archive.
    out.resize(out.len() + 2 * BLOCK, 0);
    out
}

fn write_octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let formatted = format!("{value:0width$o}");
    let bytes = formatted.as_bytes();
    let start = bytes.len().saturating_sub(width);
    field[..width].copy_from_slice(&bytes[start..]);
    field[width] = 0;
}
