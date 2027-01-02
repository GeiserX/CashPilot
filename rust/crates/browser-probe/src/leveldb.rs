//! Reads one value out of a LevelDB database that is held in memory.
//!
//! It follows the manifest to the files that count, and takes the newest entry of a key from
//! them. Every length is checked against the bytes that are there before it is used, and all
//! files together have one budget, so a made-up file cannot keep the worker busy or take its
//! memory. A checksum that is wrong, or anything else that does not add up, gives no answer:
//! what is left of a damaged database can be from before a sign-out.
//!
//! The formats: <https://github.com/google/leveldb/blob/main/doc/table_format.md> and
//! `log_format.md` beside it.

use std::collections::{BTreeMap, BTreeSet, HashMap};

const LOG_BLOCK: usize = 32 * 1024;
const FOOTER: usize = 48;
const MAGIC: u64 = 0xdb47_7524_8b80_fb57;
/// Chrome writes blocks of 4 KB. One big value can make a block bigger.
const MAX_BLOCK: usize = 8 << 20;
/// What one probe may unpack or copy, over all files. Chrome gives an extension 10 MB.
const MAX_UNPACKED: usize = 32 << 20;
/// Each block ends with its type and its checksum.
const TRAILER: usize = 5;

/// `None`: the database cannot be read. `Some(None)`: `key` is not in it.
pub fn newest(files: &[(&str, &[u8])], key: &[u8]) -> Option<Option<Vec<u8>>> {
    let mut by_name = HashMap::new();
    for (name, data) in files {
        if by_name.insert(*name, *data).is_some() {
            return None;
        }
    }
    let mut budget = Budget(MAX_UNPACKED);
    let current = std::str::from_utf8(by_name.get("CURRENT")?).ok()?;
    let manifest = by_name.get(current.strip_suffix('\n')?)?;
    let live = Live::read(manifest, &mut budget)?;

    let mut best = Best {
        key,
        sequence: 0,
        value: None,
    };
    for number in &live.tables {
        // Chrome was compacting while the files were copied, when one is missing.
        let table = by_name
            .get(format!("{number:06}.ldb").as_str())
            .or_else(|| by_name.get(format!("{number:06}.sst").as_str()))?;
        read_table(table, &mut best, &mut budget)?;
    }

    let mut logs = BTreeMap::new();
    for (name, data) in files {
        let number = name
            .strip_suffix(".log")
            .and_then(|number| number.parse::<u64>().ok());
        if let Some(number) = number
            && (number >= live.log || (live.previous_log != 0 && number == live.previous_log))
            && logs.insert(number, *data).is_some()
        {
            return None;
        }
    }
    // The manifest names this one, or none yet in a new database. Without it the newest writes
    // are missing.
    if !logs.contains_key(&live.log) && (live.log != 0 || logs.is_empty()) {
        return None;
    }
    let newest = logs.keys().next_back().copied();
    for (number, data) in logs {
        let log = Log::read(data, &mut budget)?;
        // Chrome writes to the newest one only.
        if !log.complete && Some(number) != newest {
            return None;
        }
        for batch in &log.records {
            read_batch(batch, &mut best)?;
        }
    }
    Some(best.value)
}

struct Budget(usize);

impl Budget {
    fn take(&mut self, bytes: usize) -> Option<()> {
        self.0 = self.0.checked_sub(bytes)?;
        Some(())
    }
}

/// LevelDB turns and shifts its CRC32C, because it also stores data that holds such sums.
fn checksum_fits(parts: [&[u8]; 2], stored: &[u8]) -> bool {
    let crc = crc32c::crc32c_append(crc32c::crc32c(parts[0]), parts[1]);
    let masked = crc.rotate_right(15).wrapping_add(0xa282_ead8);
    stored == masked.to_le_bytes()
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
    /// Zero when there is none.
    previous_log: u64,
}

impl Live {
    fn read(manifest: &[u8], budget: &mut Budget) -> Option<Self> {
        let mut live = Self::default();
        let mut log = None;
        let edits = Log::read(manifest, budget)?;
        if !edits.complete {
            return None;
        }
        for edit in &edits.records {
            let mut edit = Bytes(edit);
            while !edit.0.is_empty() {
                match edit.varint()? {
                    1 => _ = edit.string()?,
                    2 => log = Some(edit.varint()?),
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
        live.log = log?;
        Some(live)
    }
}

/// The records of a log or a manifest.
struct Log {
    records: Vec<Vec<u8>>,
    /// The file ends after a whole record. Chrome may be writing the last one, so LevelDB itself
    /// takes a log without this as well, and passes over what is there of that record.
    complete: bool,
}

impl Log {
    /// `None` for damage: a wrong checksum, an unknown kind, or a broken record with more
    /// behind it.
    fn read(log: &[u8], budget: &mut Budget) -> Option<Self> {
        let mut records = Vec::new();
        let mut open: Option<Vec<u8>> = None;
        for (n, block) in log.chunks(LOG_BLOCK).enumerate() {
            let in_last_block = block.len() < LOG_BLOCK;
            let mut rest = Bytes(block);
            while let Some((header, body)) = rest.0.split_at_checked(7) {
                if header == [0; 7] {
                    // Space that was reserved, or left by a power cut. Nothing may follow it.
                    let at = n * LOG_BLOCK + block.len() - rest.0.len();
                    return log[at..].iter().all(|&byte| byte == 0).then_some(Self {
                        records,
                        complete: false,
                    });
                }
                let size = usize::from(u16::from_le_bytes([header[4], header[5]]));
                let Some(part) = body.get(..size) else {
                    return in_last_block.then_some(Self {
                        records,
                        complete: false,
                    });
                };
                if !checksum_fits([&header[6..], part], &header[..4]) {
                    return None;
                }
                budget.take(part.len())?;
                rest.0 = &body[size..];
                match (header[6], open.take()) {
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
                    _ => return None,
                }
            }
            // Fewer than seven bytes at the end of a whole block are padding.
            if in_last_block && !rest.0.is_empty() {
                return Some(Self {
                    records,
                    complete: false,
                });
            }
        }
        Some(Self {
            records,
            complete: open.is_none(),
        })
    }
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
    batch.0.is_empty().then_some(())
}

fn read_table(table: &[u8], best: &mut Best<'_>, budget: &mut Budget) -> Option<()> {
    let footer = &table[table.len().checked_sub(FOOTER)?..];
    if u64::from_le_bytes(footer[40..].try_into().ok()?) != MAGIC {
        return None;
    }
    let mut footer = Bytes(footer);
    // The index of the filters, which are not needed.
    footer.varint()?;
    footer.varint()?;
    let (index, _) = block(table, &mut footer, budget)?;
    let mut read_to = 0;
    entries(&index, |_, handle| {
        let mut handle = Bytes(handle);
        // LevelDB writes the blocks one after the other. Going back would let a small index name
        // one block a million times.
        if Bytes(handle.0).length()? < read_to {
            return None;
        }
        let (data, end) = block(table, &mut handle, budget)?;
        read_to = end;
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

/// The block that `handle` points at, unpacked, and where the next one can start.
fn block(table: &[u8], handle: &mut Bytes<'_>, budget: &mut Budget) -> Option<(Vec<u8>, usize)> {
    let (offset, size) = (handle.length()?, handle.length()?);
    let end = offset.checked_add(size)?;
    let data = table.get(offset..end)?;
    let next = end.checked_add(TRAILER)?;
    let (kind, sum) = table.get(end..next)?.split_at(1);
    // The size it claims is checked before the memory is taken.
    let unpacked = match kind[0] {
        0 => size,
        1 => snap::raw::decompress_len(data).ok()?,
        _ => return None,
    };
    if unpacked > MAX_BLOCK {
        return None;
    }
    budget.take(unpacked)?;
    if !checksum_fits([data, kind], sum) {
        return None;
    }
    let data = match kind[0] {
        0 => data.to_vec(),
        _ => snap::raw::Decoder::new().decompress_vec(data).ok()?,
    };
    Some((data, next))
}

/// Calls `each` with every key and value of a block. Each key holds only what differs from the
/// one before it.
fn entries(block: &[u8], mut each: impl FnMut(&[u8], &[u8]) -> Option<()>) -> Option<()> {
    let (body, count) = block.split_at_checked(block.len().checked_sub(4)?)?;
    let restarts = usize::try_from(u32::from_le_bytes(count.try_into().ok()?)).ok()?;
    let end = body.len().checked_sub(restarts.checked_mul(4)?)?;
    // Every block has at least one.
    if restarts == 0 {
        return None;
    }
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
