//! The part of Go `archive/zip` the native runtime reads: the central directory, the
//! entry mode Go's `FileHeader.Mode` answers, and stored or deflated bodies checked
//! against their CRC-32. Error texts are Go's.

use std::io::Read;

const ERR_FORMAT: &str = "zip: not a valid zip file";
const ERR_ALGORITHM: &str = "zip: unsupported compression algorithm";
const ERR_CHECKSUM: &str = "zip: checksum error";
const ERR_UNEXPECTED_EOF: &str = "unexpected EOF";

/// Go `fs.ModeDir`-style flags as this port needs them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub name: String,
    pub method: u16,
    pub crc32: u32,
    pub compressed: u64,
    pub uncompressed: u64,
    /// Where the local header is in the data, any bytes before the archive included.
    pub header_offset: u64,
    /// Permission bits (Go `Mode().Perm()`).
    pub mode: u32,
    pub is_dir: bool,
    pub is_symlink: bool,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

fn u64_at(b: &[u8], i: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[i..i + 8]);
    u64::from_le_bytes(a)
}

/// Whether `len` bytes at `at` are inside `b`.
fn holds(b: &[u8], at: usize, len: usize) -> bool {
    at.checked_add(len).is_some_and(|end| end <= b.len())
}

/// Go `FileHeader.Mode` (archive/zip/struct.go): Unix and macOS creators carry Unix
/// mode bits; FAT and NTFS creators carry MS-DOS attributes; a trailing slash is a dir.
fn mode_of(creator: u16, external: u32, name: &str) -> (u32, bool, bool) {
    let (mut perm, mut dir, mut link) = (0u32, false, false);
    match creator >> 8 {
        3 | 19 => {
            let m = external >> 16;
            perm = m & 0o777;
            match m & 0xF000 {
                0x4000 => dir = true,
                0xA000 => link = true,
                _ => {}
            }
        }
        0 | 11 | 14 => {
            if external & 0x10 != 0 {
                dir = true;
                perm = 0o777;
            } else {
                perm = 0o666;
            }
            if external & 0x01 != 0 {
                perm &= !0o222;
            }
        }
        _ => {}
    }
    if name.ends_with('/') {
        dir = true;
    }
    (perm, dir, link)
}

/// Go `readDirectoryHeader` (reader.go:357-389): the record at `p`, its offset as
/// stored, and where the next one starts. The fixed part, its signature, then the
/// name, extra and comment are each read in full.
fn directory_header(data: &[u8], p: usize) -> Result<(File, usize), &'static str> {
    match data.len() - p {
        0 => return Err("EOF"),
        n if n < 46 => return Err(ERR_UNEXPECTED_EOF),
        _ => {}
    }
    if u32_at(data, p) != 0x0201_4b50 {
        return Err(ERR_FORMAT);
    }
    let creator = u16_at(data, p + 4);
    let method = u16_at(data, p + 10);
    let crc32 = u32_at(data, p + 16);
    let mut compressed = u64::from(u32_at(data, p + 20));
    let mut uncompressed = u64::from(u32_at(data, p + 24));
    let (nl, el, cl) = (
        usize::from(u16_at(data, p + 28)),
        usize::from(u16_at(data, p + 30)),
        usize::from(u16_at(data, p + 32)),
    );
    let external = u32_at(data, p + 38);
    let mut header_offset = u64::from(u32_at(data, p + 42));
    let rec_end = p + 46 + nl + el + cl;
    if rec_end > data.len() {
        if p + 46 == data.len() {
            return Err("EOF");
        }
        return Err(ERR_UNEXPECTED_EOF);
    }
    let name = String::from_utf8_lossy(&data[p + 46..p + 46 + nl]).into_owned();
    // Zip64 extra field: the sizes and offset that overflowed 32 bits, in order.
    let mut extra = &data[p + 46 + nl..p + 46 + nl + el];
    while extra.len() >= 4 {
        let (tag, len) = (u16_at(extra, 0), usize::from(u16_at(extra, 2)));
        if 4 + len > extra.len() {
            break;
        }
        if tag == 0x0001 {
            let mut f = &extra[4..4 + len];
            for v in [&mut uncompressed, &mut compressed, &mut header_offset] {
                if *v == 0xFFFF_FFFF && f.len() >= 8 {
                    *v = u64_at(f, 0);
                    f = &f[8..];
                }
            }
        }
        extra = &extra[4 + len..];
    }
    // The marker for "in the zip64 field" with no such field (reader.go:522-524).
    if compressed == 0xFFFF_FFFF || header_offset == 0xFFFF_FFFF {
        return Err(ERR_FORMAT);
    }
    let (mode, is_dir, is_symlink) = mode_of(creator, external, &name);
    let file = File {
        name,
        method,
        crc32,
        compressed,
        uncompressed,
        header_offset,
        mode,
        is_dir,
        is_symlink,
    };
    Ok((file, rec_end))
}

/// Every entry in the central directory (Go `zip.NewReader(...).File`).
pub fn entries(data: &[u8]) -> Result<Vec<File>, String> {
    if data.len() < 22 {
        return Err(ERR_FORMAT.into());
    }
    let lowest = data.len().saturating_sub(22 + 65_535);
    let eocd = (lowest..=data.len() - 22)
        .rev()
        .find(|&i| u32_at(data, i) == 0x0605_4b50)
        .ok_or(ERR_FORMAT)?;
    let mut count = u64::from(u16_at(data, eocd + 10));
    let mut size = u64::from(u32_at(data, eocd + 12));
    let mut offset = u64::from(u32_at(data, eocd + 16));
    let mut directory_end = eocd;
    // Zip64 end of central directory, through its locator just before the record.
    if eocd >= 20 && u32_at(data, eocd - 20) == 0x0706_4b50 {
        let at = usize::try_from(u64_at(data, eocd - 12)).map_err(|_| ERR_FORMAT)?;
        if !holds(data, at, 56) || u32_at(data, at) != 0x0606_4b50 {
            return Err(ERR_FORMAT.into());
        }
        count = u64_at(data, at + 32);
        size = u64_at(data, at + 40);
        offset = u64_at(data, at + 48);
        directory_end = at;
    }
    // Go `readDirectoryEnd` (reader.go:619-642): the directory ends where its end record
    // starts, so bytes before the archive (a self-extractor's program) move every stored
    // offset by the same base. A record at the stored offset itself means no base.
    let offset = usize::try_from(offset).map_err(|_| ERR_FORMAT)?;
    let mut start = usize::try_from(size)
        .ok()
        .and_then(|size| directory_end.checked_sub(size))
        .ok_or(ERR_FORMAT)?;
    if start > offset && directory_header(data, offset).is_ok() {
        start = offset;
    }
    // Go `Reader.init` (reader.go:139-161): directory records are read from the offset
    // until one does not parse, whatever the declared size, and then the declared
    // count, compared in 16 bits, must match what was read, or the last read's error
    // is the answer. A record past the real directory is refused this way.
    let mut out = Vec::new();
    let mut p = start;
    let err = loop {
        match directory_header(data, p) {
            Ok((mut file, next)) => {
                // Past either end of the data is no header at all, which `open` refuses.
                file.header_offset = if start >= offset {
                    file.header_offset.checked_add((start - offset) as u64)
                } else {
                    file.header_offset.checked_sub((offset - start) as u64)
                }
                .unwrap_or(u64::MAX);
                out.push(file);
                p = next;
            }
            Err(e @ (ERR_FORMAT | ERR_UNEXPECTED_EOF)) => break e,
            Err(e) => return Err(e.into()),
        }
    };
    if out.len() as u16 != count as u16 {
        return Err(err.into());
    }
    Ok(out)
}

/// Go `File.Open`: the body of `f` as a reader, decompressed as it is read. At its
/// end the size and the CRC-32 are checked, as Go's `checksumReader` checks them at
/// EOF; a read cut short by a limit checks nothing.
pub fn open<'a>(data: &'a [u8], f: &File) -> Result<Box<dyn Read + 'a>, String> {
    let at = usize::try_from(f.header_offset).map_err(|_| ERR_FORMAT)?;
    if !holds(data, at, 30) || u32_at(data, at) != 0x0403_4b50 {
        return Err(ERR_FORMAT.into());
    }
    let body = at + 30 + usize::from(u16_at(data, at + 26)) + usize::from(u16_at(data, at + 28));
    let end = body
        .checked_add(usize::try_from(f.compressed).map_err(|_| ERR_FORMAT)?)
        .ok_or(ERR_FORMAT)?;
    if end > data.len() {
        return Err("unexpected EOF".into());
    }
    let raw = &data[body..end];
    let inner: Box<dyn Read + 'a> = match f.method {
        0 => Box::new(raw),
        8 => Box::new(flate2::read::DeflateDecoder::new(raw)),
        _ => return Err(ERR_ALGORITHM.into()),
    };
    Ok(Box::new(Checked {
        inner,
        crc: flate2::Crc::new(),
        read: 0,
        size: f.uncompressed,
        want: f.crc32,
    }))
}

/// Go `checksumReader` (archive/zip/reader.go).
struct Checked<'a> {
    inner: Box<dyn Read + 'a>,
    crc: flate2::Crc,
    read: u64,
    size: u64,
    want: u32,
}

impl Read for Checked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.crc.update(&buf[..n]);
        self.read += n as u64;
        if self.read > self.size {
            return Err(std::io::Error::other(ERR_FORMAT));
        }
        if n == 0 && !buf.is_empty() {
            if self.read != self.size {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "unexpected EOF",
                ));
            }
            if self.crc.sum() != self.want {
                return Err(std::io::Error::other(ERR_CHECKSUM));
            }
        }
        Ok(n)
    }
}

/// The body of `f`, at most `limit` bytes of it (Go `File.Open` read through a
/// `LimitReader`).
pub fn read(data: &[u8], f: &File, limit: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    open(data, f)?
        .take(limit)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
pub mod build {
    //! A zip writer for tests, laid out as Go's `zip.Writer` lays out a Unix entry.

    pub struct Entry<'a> {
        pub name: &'a str,
        pub data: &'a [u8],
        pub unix_mode: u32,
        pub deflate: bool,
    }

    pub fn zip(entries: &[Entry<'_>]) -> Vec<u8> {
        use std::io::Write;
        let mut out = Vec::new();
        let mut central = Vec::new();
        for e in entries {
            let mut crc = flate2::Crc::new();
            crc.update(e.data);
            let body = if e.deflate {
                let mut enc =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(e.data).unwrap();
                enc.finish().unwrap()
            } else {
                e.data.to_vec()
            };
            let method: u16 = if e.deflate { 8 } else { 0 };
            let offset = out.len() as u32;
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend(20u16.to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(method.to_le_bytes());
            out.extend([0u8; 4]);
            out.extend(crc.sum().to_le_bytes());
            out.extend((body.len() as u32).to_le_bytes());
            out.extend((e.data.len() as u32).to_le_bytes());
            out.extend((e.name.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(e.name.as_bytes());
            out.extend(&body);
            central.extend(0x0201_4b50u32.to_le_bytes());
            central.extend(((3u16 << 8) | 20).to_le_bytes());
            central.extend(20u16.to_le_bytes());
            central.extend(0u16.to_le_bytes());
            central.extend(method.to_le_bytes());
            central.extend([0u8; 4]);
            central.extend(crc.sum().to_le_bytes());
            central.extend((body.len() as u32).to_le_bytes());
            central.extend((e.data.len() as u32).to_le_bytes());
            central.extend((e.name.len() as u16).to_le_bytes());
            central.extend([0u8; 8]);
            central.extend((e.unix_mode << 16).to_le_bytes());
            central.extend(offset.to_le_bytes());
            central.extend(e.name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        out.extend(&central);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(cd_offset.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::build::{Entry, zip};
    use super::*;

    #[test]
    fn reads_go_shaped_entries() {
        let data = zip(&[
            Entry {
                name: "bin/",
                data: b"",
                unix_mode: 0o040_755,
                deflate: false,
            },
            Entry {
                name: "bin/earner",
                data: b"#!/bin/sh\necho hi\n",
                unix_mode: 0o100_755,
                deflate: true,
            },
            Entry {
                name: "README",
                data: b"plain",
                unix_mode: 0o100_644,
                deflate: false,
            },
            Entry {
                name: "link",
                data: b"/etc/passwd",
                unix_mode: 0o120_777,
                deflate: false,
            },
        ]);
        let files = entries(&data).unwrap();
        assert_eq!(
            files
                .iter()
                .map(|f| (f.name.as_str(), f.mode, f.is_dir, f.is_symlink))
                .collect::<Vec<_>>(),
            [
                ("bin/", 0o755, true, false),
                ("bin/earner", 0o755, false, false),
                ("README", 0o644, false, false),
                ("link", 0o777, false, true),
            ]
        );
        assert_eq!(
            read(&data, &files[1], 1 << 20).unwrap(),
            b"#!/bin/sh\necho hi\n"
        );
        assert_eq!(
            read(&data, &files[2], 3).unwrap(),
            b"pla",
            "the limit cuts the read short"
        );
        let mut bad = data.clone();
        let at = files[2].header_offset as usize + 30 + "README".len();
        bad[at] ^= 0xff;
        assert_eq!(read(&bad, &files[2], 1 << 20).unwrap_err(), ERR_CHECKSUM);
        assert_eq!(
            entries(b"not a zip at all, clearly").unwrap_err(),
            ERR_FORMAT
        );
        assert_eq!(mode_of(0, 0x01, "A.EXE"), (0o444, false, false));
    }

    // An offset near the top of the address space is a broken archive, not a panic.
    #[test]
    fn an_offset_that_overflows_is_a_format_error() {
        let good = zip(&[Entry {
            name: "earner",
            data: b"bin",
            unix_mode: 0o100_755,
            deflate: false,
        }]);
        let eocd = good.len() - 22;
        for offset in [u64::MAX, u64::MAX - 55, good.len() as u64] {
            let mut bad = good[..eocd].to_vec();
            bad.extend(0x0706_4b50u32.to_le_bytes());
            bad.extend([0; 4]);
            bad.extend(offset.to_le_bytes());
            bad.extend([0; 4]);
            bad.extend(&good[eocd..]);
            assert_eq!(entries(&bad).unwrap_err(), ERR_FORMAT, "{offset}");
        }
        let file = &entries(&good).unwrap()[0];
        for header_offset in [u64::MAX, u64::MAX - 29, good.len() as u64] {
            let f = File {
                header_offset,
                ..file.clone()
            };
            assert_eq!(read(&good, &f, 10).unwrap_err(), ERR_FORMAT);
        }
    }

    fn one_file(name: &str, data: &[u8]) -> Vec<u8> {
        zip(&[Entry {
            name,
            data,
            unix_mode: 0o100_755,
            deflate: true,
        }])
    }

    // Go 1.26.4 `zip.NewReader` reads each of these archives the same way.
    #[test]
    fn bytes_before_the_archive_move_every_offset() {
        let good = zip(&[
            Entry {
                name: "bin/earner",
                data: b"first body",
                unix_mode: 0o100_755,
                deflate: true,
            },
            Entry {
                name: "README",
                data: b"second body",
                unix_mode: 0o100_644,
                deflate: false,
            },
        ]);
        let bodies = |data: &[u8]| -> Vec<Vec<u8>> {
            let files = entries(data).unwrap();
            files.iter().map(|f| read(data, f, 99).unwrap()).collect()
        };
        let want = [b"first body".to_vec(), b"second body".to_vec()];
        assert_eq!(bodies(&good), want);
        // A prefix that is an archive of its own must not lend its entries.
        let other = one_file("other", b"not this one");
        for prefix in [&b"s"[..], b"stub", &[0u8; 5000], &other] {
            let data = [prefix, &good].concat();
            assert_eq!(bodies(&data), want, "{} bytes", prefix.len());
            assert_eq!(
                entries(&data).unwrap()[0].header_offset,
                prefix.len() as u64
            );
        }
        // Bytes before the archive, and offsets that already count them.
        let mut data = [&b"stub"[..], &good].concat();
        let eocd = data.len() - 22;
        let first = u32_at(&data, eocd + 16) as usize + 4;
        let second = first + 46 + "bin/earner".len();
        for at in [first + 42, second + 42, eocd + 16] {
            let moved = u32_at(&data, at) + 4;
            data[at..at + 4].copy_from_slice(&moved.to_le_bytes());
        }
        assert_eq!(bodies(&data), want);
    }

    // A size or an offset that does not fit the data is an error, never a panic.
    #[test]
    fn a_directory_outside_the_data_is_refused() {
        let good = one_file("earner", b"bin");
        let eocd = good.len() - 22;
        let with = |size: u32, offset: u32| {
            let mut data = good.clone();
            data[eocd + 12..eocd + 16].copy_from_slice(&size.to_le_bytes());
            data[eocd + 16..eocd + 20].copy_from_slice(&offset.to_le_bytes());
            data
        };
        let (size, offset) = (u32_at(&good, eocd + 12), u32_at(&good, eocd + 16));
        for bad in [
            with(eocd as u32 + 1, offset),
            with(u32::MAX, offset),
            with(u32::MAX, u32::MAX),
        ] {
            assert_eq!(entries(&bad).unwrap_err(), ERR_FORMAT);
        }
        let mut bad = good.clone();
        bad[offset as usize + 42..offset as usize + 46].fill(0xFF);
        assert_eq!(entries(&bad).unwrap_err(), ERR_FORMAT);
        // The size still finds the directory, but each body is before the data's start.
        let bad = with(size, offset + 1);
        let files = entries(&bad).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(read(&bad, &files[0], 10).unwrap_err(), ERR_FORMAT);
    }

    // Go 1.26.4 `zip.NewReader` on these bytes, run once to pin the answers: a forged
    // record after the directory, the count left at one, is "unexpected EOF" (the
    // read after it runs into the 22-byte end record); so is a count of two over one
    // record. The size field bounds nothing: two records counted as two are read
    // although the size covers one.
    #[test]
    fn a_record_past_the_directory_is_refused_as_go_refuses_it() {
        let good = zip(&[Entry {
            name: "earner",
            data: b"bin",
            unix_mode: 0o100_755,
            deflate: false,
        }]);
        let eocd = good.len() - 22;
        let off = u32_at(&good, eocd + 16) as usize;
        let size = u32_at(&good, eocd + 12) as usize;
        let mut forged = good[..eocd].to_vec();
        forged.extend_from_slice(&good[off..off + size]);
        forged.extend_from_slice(&good[eocd..]);
        assert_eq!(entries(&forged).unwrap_err(), "unexpected EOF");

        let mut two = good.clone();
        two[eocd + 8..eocd + 12].copy_from_slice(&[2, 0, 2, 0]);
        assert_eq!(entries(&two).unwrap_err(), "unexpected EOF");

        let at = forged.len() - 22;
        forged[at + 8..at + 12].copy_from_slice(&[2, 0, 2, 0]);
        assert_eq!(entries(&forged).unwrap().len(), 2);
        assert_eq!(entries(&good).unwrap().len(), 1);
    }
}
