//! Reads one value out of a LevelDB database that is held in memory.
//!
//! It follows the manifest to the files that count, and takes the newest entry of a key from
//! them. Every length is checked against the bytes that are there before it is used, so a
//! made-up file cannot make the worker reserve memory or stop.
//!
//! The formats: <https://github.com/google/leveldb/blob/main/doc/table_format.md> and
//! `log_format.md` beside it.

use std::collections::BTreeSet;

const LOG_BLOCK: usize = 32 * 1024;
const FOOTER: usize = 48;
const MAGIC: u64 = 0xdb47_7524_8b80_fb57;
/// Chrome writes blocks of 4 KB. One big value can make a block bigger.
const MAX_BLOCK: usize = 8 << 20;

/// `None`: the database cannot be read. `Some(None)`: `key` is not in it.
pub fn newest(files: &[(&str, &[u8])], key: &[u8]) -> Option<Option<Vec<u8>>> {
    let file = |name: &str| {
        files
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, data)| *data)
    };
    let current = std::str::from_utf8(file("CURRENT")?).ok()?;
    let live = Live::read(file(current.strip_suffix('\n')?)?)?;

    let mut best = Best {
        key,
        sequence: 0,
        value: None,
    };
    for number in &live.tables {
        // Chrome was compacting while the files were copied, when one is missing.
        let table =
            file(&format!("{number:06}.ldb")).or_else(|| file(&format!("{number:06}.sst")))?;
        read_table(table, &mut best)?;
    }
    for (name, data) in files {
        let number = name
            .strip_suffix(".log")
            .and_then(|number| number.parse::<u64>().ok());
        if number.is_some_and(|number| number >= live.log || number == live.previous_log) {
            for batch in log_records(data) {
                read_batch(&batch, &mut best)?;
            }
        }
    }
    Some(best.value)
}

/// The newest entry of the key so far.
struct Best<'a> {
    key: &'a [u8],
    sequence: u64,
    value: Option<Vec<u8>>,
}

impl Best<'_> {
    /// A `value` of `None` is a deletion.
    fn offer(&mut self, key: &[u8], sequence: u64, value: Option<&[u8]>) {
        if sequence >= self.sequence && key == self.key {
            self.sequence = sequence;
            self.value = value.map(<[u8]>::to_vec);
        }
    }
}

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(taken)
    }

    fn varint(&mut self) -> Option<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.take(1)?[0];
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn length(&mut self) -> Option<usize> {
        self.varint()?.try_into().ok()
    }

    fn string(&mut self) -> Option<&'a [u8]> {
        let n = self.length()?;
        self.take(n)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
}

/// The files that make up the database now.
#[derive(Default)]
struct Live {
    tables: BTreeSet<u64>,
    log: u64,
    previous_log: u64,
}

impl Live {
    fn read(manifest: &[u8]) -> Option<Self> {
        let mut live = Self::default();
        let edits = log_records(manifest);
        if edits.is_empty() {
            return None;
        }
        for edit in &edits {
            let mut edit = Bytes(edit);
            while !edit.0.is_empty() {
                match edit.varint()? {
                    1 => _ = edit.string()?,
                    2 => live.log = edit.varint()?,
                    3 | 4 => _ = edit.varint()?,
                    5 => {
                        edit.varint()?;
                        edit.string()?;
                    }
                    6 => {
                        edit.varint()?;
                        live.tables.remove(&edit.varint()?);
                    }
                    7 => {
                        edit.varint()?;
                        live.tables.insert(edit.varint()?);
                        edit.varint()?;
                        edit.string()?;
                        edit.string()?;
                    }
                    9 => live.previous_log = edit.varint()?,
                    _ => return None,
                }
            }
        }
        Some(live)
    }
}

/// The whole records of a log. Chrome may be writing the last one, so the reading stops at the
/// first record that is not complete.
fn log_records(log: &[u8]) -> Vec<Vec<u8>> {
    let mut records = Vec::new();
    let mut open: Option<Vec<u8>> = None;
    for block in log.chunks(LOG_BLOCK) {
        let mut block = Bytes(block);
        // Fewer than seven bytes at the end of a block are padding.
        while block.0.len() >= 7 {
            let header = &block.0[..7];
            let n = usize::from(u16::from_le_bytes([header[4], header[5]]));
            let kind = header[6];
            let Some(part) = block.0.get(7..7 + n) else {
                return records;
            };
            block.0 = &block.0[7 + n..];
            match (kind, open.take()) {
                (1, None) => records.push(part.to_vec()),
                (2, None) => open = Some(part.to_vec()),
                (3, Some(mut record)) => {
                    record.extend_from_slice(part);
                    open = Some(record);
                }
                (4, Some(mut record)) => {
                    record.extend_from_slice(part);
                    records.push(record);
                }
                _ => return records,
            }
        }
    }
    records
}

fn read_batch(batch: &[u8], best: &mut Best<'_>) -> Option<()> {
    let mut batch = Bytes(batch);
    let first = batch.u64()?;
    for n in 0..batch.u32()? {
        let sequence = first.checked_add(u64::from(n))?;
        let kind = batch.take(1)?[0];
        let key = batch.string()?;
        let value = match kind {
            0 => None,
            1 => Some(batch.string()?),
            _ => return None,
        };
        best.offer(key, sequence, value);
    }
    Some(())
}

fn read_table(table: &[u8], best: &mut Best<'_>) -> Option<()> {
    let footer = &table[table.len().checked_sub(FOOTER)?..];
    if u64::from_le_bytes(footer[40..].try_into().ok()?) != MAGIC {
        return None;
    }
    let mut footer = Bytes(footer);
    // The index of the filters, which are not needed.
    footer.varint()?;
    footer.varint()?;
    let index = block(table, &mut footer)?;
    entries(&index, |_, handle| {
        let data = block(table, &mut Bytes(handle))?;
        entries(&data, |key, value| {
            let (key, trailer) = key.split_at_checked(key.len().checked_sub(8)?)?;
            let trailer = u64::from_le_bytes(trailer.try_into().ok()?);
            let value = match trailer & 0xff {
                0 => None,
                1 => Some(value),
                _ => return None,
            };
            best.offer(key, trailer >> 8, value);
            Some(())
        })
    })
}

/// The block that `handle` points at, unpacked.
fn block(table: &[u8], handle: &mut Bytes<'_>) -> Option<Vec<u8>> {
    let (offset, size) = (handle.length()?, handle.length()?);
    let end = offset.checked_add(size)?;
    let data = table.get(offset..end)?;
    match table.get(end)? {
        0 => Some(data.to_vec()),
        1 => {
            // The size it claims is checked before the memory is taken.
            if snap::raw::decompress_len(data).ok()? > MAX_BLOCK {
                return None;
            }
            snap::raw::Decoder::new().decompress_vec(data).ok()
        }
        _ => None,
    }
}

/// Calls `each` with every key and value of a block. Each key holds only what differs from the
/// one before it.
fn entries(block: &[u8], mut each: impl FnMut(&[u8], &[u8]) -> Option<()>) -> Option<()> {
    let (body, count) = block.split_at_checked(block.len().checked_sub(4)?)?;
    let restarts = usize::try_from(u32::from_le_bytes(count.try_into().ok()?)).ok()?;
    let end = body.len().checked_sub(restarts.checked_mul(4)?)?;
    let mut body = Bytes(&body[..end]);
    let mut key = Vec::new();
    while !body.0.is_empty() {
        let (shared, added, value) = (body.length()?, body.length()?, body.length()?);
        if shared > key.len() {
            return None;
        }
        key.truncate(shared);
        key.extend_from_slice(body.take(added)?);
        each(&key, body.take(value)?)?;
    }
    Some(())
}
