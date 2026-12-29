//! Used by build.rs and by `start_program`: a program with the wrong machine type, or one that
//! needs a library of the image, would leave each earner that it starts down.

/// The file name of the start program and its ELF machine, by the architecture of Docker.
pub const PROGRAMS: [(&str, &str, u16); 2] = [
    ("amd64", "cashpilot-env-linux-amd64", 62),
    ("arm64", "cashpilot-env-linux-arm64", 183),
];

const LOAD: u32 = 1;
const DYNAMIC: u32 = 2;
const INTERP: u32 = 3;
/// The size of an entry in the program table. Linux starts no program with another one.
const ENTRY: u64 = 56;

fn number(data: &[u8], at: u64, len: usize) -> Option<u64> {
    let at = usize::try_from(at).ok()?;
    let bytes = data.get(at..at.checked_add(len)?)?;
    Some(bytes.iter().rev().fold(0, |n, b| n << 8 | u64::from(*b)))
}

/// An error unless `data` is a whole, static 64-bit Linux program for `machine`.
pub fn is_static_program(data: &[u8], machine: u16) -> Result<(), &'static str> {
    if !data.starts_with(b"\x7fELF\x02\x01") {
        return Err("is not a 64-bit Linux program");
    }
    let cut = "is cut off";
    let half = |at| number(data, at, 2).ok_or(cut);
    let long = |at| number(data, at, 8).ok_or(cut);
    if !matches!(half(16)?, 2 | 3) || long(24)? == 0 {
        return Err("is not a program that can be started");
    }
    if half(18)? != u64::from(machine) {
        return Err("is built for another machine type");
    }
    let (table, size, count) = (long(32)?, half(54)?, half(56)?);
    if size != ENTRY {
        return Err("has a program table that Linux does not read");
    }
    let mut loads = false;
    for i in 0..count {
        let at = table.checked_add(i * size).ok_or(cut)?;
        number(data, at, ENTRY as usize).ok_or(cut)?;
        let kind = number(data, at, 4).ok_or(cut)? as u32;
        let (from, len) = (long(at + 8)?, long(at + 32)?);
        let end = from
            .checked_add(len)
            .filter(|end| *end <= data.len() as u64);
        let end = end.ok_or(cut)?;
        match kind {
            LOAD => loads = true,
            INTERP => return Err("needs a loader, so it is not static"),
            DYNAMIC => {
                for entry in (from..end).step_by(16) {
                    match long(entry)? {
                        0 => break,
                        1 => return Err("needs a shared library, so it is not static"),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if loads {
        Ok(())
    } else {
        Err("has nothing to run")
    }
}
