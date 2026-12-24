//! A reader for the tar archives Docker's archive API returns, with the parts of Python's
//! `tarfile` the 3.x worker relies on: ustar and GNU headers, PAX extended headers (`x`, and
//! `g` reported per archive), GNU long names (`L`, `K`), base-256 numbers, the `AREGTYPE`
//! folder rule and `ignore_zeros`.

use std::collections::BTreeMap;

const BLOCK: usize = 512;

/// PAX records, a GNU long name and a GNU long link waiting for the member they describe.
type Pending = (BTreeMap<String, String>, Option<String>, Option<String>);

/// What kind of entry a member is (`tarfile.TarInfo.type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Hardlink,
    Symlink,
    Dir,
    Sparse,
    Other,
}

/// One member, with the fields `tarfile` gives it.
#[derive(Debug, Clone)]
pub struct Member {
    pub name: String,
    pub linkname: String,
    pub kind: Kind,
    pub size: u64,
    pub mode: u32,
    pub uid: i64,
    pub gid: i64,
    pub mtime: f64,
    /// The member's own PAX records (`TarInfo.pax_headers`).
    pub pax: BTreeMap<String, String>,
    /// True when a global PAX header (`g`) came before this member (`TarFile.pax_headers`).
    pub after_global: bool,
    offset: usize,
}

impl Member {
    pub fn is_file(&self) -> bool {
        self.kind == Kind::File
    }
}

/// An archive `tarfile` refuses to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TarError(pub String);

/// The members of `archive` in order. `ignore_zeros` keeps reading past zero and unreadable
/// blocks, as `tarfile.open(..., ignore_zeros=True)` does.
pub fn members(archive: &[u8], ignore_zeros: bool) -> Result<Vec<Member>, TarError> {
    let mut out = Vec::new();
    each_member(
        archive,
        ignore_zeros,
        |member| {
            out.push(member);
            Ok(())
        },
        |err| err,
    )?;
    Ok(out)
}

/// Stream each member of `archive` as its header is parsed, so callers can enforce
/// size or safety caps before the end of the archive is reached.
pub fn each_member<E>(
    archive: &[u8],
    ignore_zeros: bool,
    mut on_member: impl FnMut(Member) -> Result<(), E>,
    on_tar_err: impl FnOnce(TarError) -> E,
) -> Result<(), E> {
    let mut offset = 0usize;
    let mut global = false;
    let mut pending: Option<Pending> = None;
    loop {
        let Some(block) = archive.get(offset..offset + BLOCK) else {
            if offset == 0 && archive.is_empty() {
                return Err(on_tar_err(TarError("empty file".into())));
            }
            if offset < archive.len() && offset == 0 {
                return Err(on_tar_err(TarError("truncated header".into())));
            }
            if pending.is_some() {
                return Err(on_tar_err(TarError("unexpected end of data".into())));
            }
            // `TarFile.next`: the last member's padded data must end inside the archive.
            if offset > archive.len() {
                return Err(on_tar_err(TarError("unexpected end of data".into())));
            }
            break;
        };
        if block.iter().all(|b| *b == 0) {
            if ignore_zeros {
                offset += BLOCK;
                continue;
            }
            if offset == 0 {
                return Err(on_tar_err(TarError("empty file".into())));
            }
            break;
        }
        let header = match parse_header(block) {
            Ok(h) => h,
            Err(why) => {
                if pending.is_some() {
                    return Err(on_tar_err(TarError(why)));
                }
                if ignore_zeros {
                    offset += BLOCK;
                    continue;
                }
                if offset == 0 {
                    return Err(on_tar_err(TarError(why)));
                }
                break;
            }
        };
        let data_start = offset + BLOCK;
        let padded = header.size.div_ceil(BLOCK as u64) as usize * BLOCK;
        let data_end = data_start.saturating_add(header.size as usize);
        match header.typeflag {
            b'x' | b'g' | b'L' | b'K' => {
                let data = match archive.get(data_start..data_end) {
                    Some(d) => d,
                    None => return Err(on_tar_err(TarError("unexpected end of data".into()))),
                };
                let (pax, long_name, long_link) =
                    pending.get_or_insert_with(|| (BTreeMap::new(), None, None));
                match header.typeflag {
                    b'x' => match parse_pax(data) {
                        Ok(p) => pax.extend(p),
                        Err(e) => return Err(on_tar_err(e)),
                    },
                    b'g' => {
                        if let Err(e) = parse_pax(data) {
                            return Err(on_tar_err(e));
                        }
                        global = true;
                    }
                    b'L' => *long_name = Some(nul_terminated(data)),
                    _ => *long_link = Some(nul_terminated(data)),
                }
                if header.typeflag == b'g' && pax.is_empty() && long_name.is_none() {
                    pending = None;
                }
                offset = data_start + padded;
                continue;
            }
            _ => {}
        }
        let (pax, long_name, long_link) = pending.take().unwrap_or_default();
        let mut member = header.into_member(data_start);
        if let Some(name) = long_name {
            member.name = name;
        }
        if let Some(link) = long_link {
            member.linkname = link;
        }
        if let Err(e) = apply_pax(&mut member, &pax) {
            return Err(on_tar_err(e));
        }
        member.pax = pax;
        if member.kind == Kind::Dir {
            let trimmed = member.name.trim_end_matches('/');
            if !trimmed.is_empty() {
                member.name = trimmed.to_owned();
            }
        }
        member.after_global = global;
        let body = if matches!(member.kind, Kind::File | Kind::Sparse | Kind::Other) {
            member.size as usize
        } else {
            0
        };
        let body_padded = body.div_ceil(BLOCK) * BLOCK;
        member.offset = data_start;
        on_member(member)?;
        offset = data_start.saturating_add(body_padded);
    }
    Ok(())
}

/// The data of a regular file member (`TarFile.extractfile(member).read()`).
pub fn data<'a>(archive: &'a [u8], member: &Member) -> Result<&'a [u8], TarError> {
    archive
        .get(member.offset..member.offset.saturating_add(member.size as usize))
        .ok_or_else(|| TarError("unexpected end of data".into()))
}

struct Header {
    name: String,
    linkname: String,
    typeflag: u8,
    size: u64,
    mode: u32,
    uid: i64,
    gid: i64,
    mtime: f64,
}

impl Header {
    fn into_member(self, offset: usize) -> Member {
        let kind = match self.typeflag {
            b'0' | b'7' => Kind::File,
            0 if self.name.ends_with('/') => Kind::Dir,
            0 => Kind::File,
            b'1' => Kind::Hardlink,
            b'2' => Kind::Symlink,
            b'5' => Kind::Dir,
            b'S' => Kind::Sparse,
            _ => Kind::Other,
        };
        Member {
            name: self.name,
            linkname: self.linkname,
            kind,
            size: self.size,
            mode: self.mode,
            uid: self.uid,
            gid: self.gid,
            mtime: self.mtime,
            pax: BTreeMap::new(),
            after_global: false,
            offset,
        }
    }
}

fn nul_terminated(raw: &[u8]) -> String {
    let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

fn number(field: &[u8]) -> Result<u64, String> {
    if field.first().is_some_and(|b| *b == 0x80 || *b == 0xff) {
        if field[0] == 0xff {
            return Err("invalid header".into());
        }
        let mut n: u64 = 0;
        for b in &field[1..] {
            n = n
                .checked_mul(256)
                .and_then(|n| n.checked_add(u64::from(*b)))
                .ok_or("invalid header")?;
        }
        return Ok(n);
    }
    let text = nul_terminated(field);
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| "invalid header".to_owned())
}

/// `tarfile.nti` for a field that may be negative: GNU base-256 with a leading `0xff` is a
/// two's-complement negative number (`mtime=-1` is twelve `0xff` bytes). Sizes stay unsigned.
fn signed_number(field: &[u8]) -> Result<i128, String> {
    if field.first() == Some(&0xff) {
        let mut n: i128 = 0;
        for b in &field[1..] {
            n = n * 256 + i128::from(*b);
        }
        return Ok(n - 256i128.pow(field.len() as u32 - 1));
    }
    number(field).map(i128::from)
}

fn parse_header(block: &[u8]) -> Result<Header, String> {
    let stored = number(&block[148..156]).map_err(|_| "invalid header".to_owned())?;
    let unsigned: u64 = block
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                32
            } else {
                u64::from(*b)
            }
        })
        .sum();
    let signed: i64 = block
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                32
            } else {
                i64::from(*b as i8)
            }
        })
        .sum();
    if stored != unsigned && i64::try_from(stored).ok() != Some(signed) {
        return Err("bad checksum".into());
    }
    let typeflag = block[156];
    let mut name = nul_terminated(&block[0..100]);
    let magic = &block[257..265];
    if magic.starts_with(b"ustar\0") && !matches!(typeflag, b'L' | b'K' | b'S') {
        let prefix = nul_terminated(&block[345..500]);
        if !prefix.is_empty() {
            name = format!("{prefix}/{name}");
        }
    }
    Ok(Header {
        name,
        linkname: nul_terminated(&block[157..257]),
        typeflag,
        size: number(&block[124..136])?,
        mode: number(&block[100..108])? as u32,
        uid: i64::try_from(signed_number(&block[108..116])?)
            .map_err(|_| "invalid header".to_owned())?,
        gid: i64::try_from(signed_number(&block[116..124])?)
            .map_err(|_| "invalid header".to_owned())?,
        mtime: signed_number(&block[136..148])? as f64,
    })
}

fn parse_pax(data: &[u8]) -> Result<BTreeMap<String, String>, TarError> {
    let mut out = BTreeMap::new();
    let mut pos = 0;
    while pos < data.len() && data[pos] != 0 {
        let space = data[pos..]
            .iter()
            .position(|b| *b == b' ')
            .ok_or_else(|| TarError("invalid header".into()))?;
        let length: usize = std::str::from_utf8(&data[pos..pos + space])
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|n| *n > space + 1)
            .ok_or_else(|| TarError("invalid header".into()))?;
        let record = data
            .get(pos + space + 1..pos + length)
            .ok_or_else(|| TarError("invalid header".into()))?;
        let record = record.strip_suffix(b"\n").unwrap_or(record);
        let eq = record
            .iter()
            .position(|b| *b == b'=')
            .ok_or_else(|| TarError("invalid header".into()))?;
        out.insert(
            String::from_utf8_lossy(&record[..eq]).into_owned(),
            String::from_utf8_lossy(&record[eq + 1..]).into_owned(),
        );
        pos += length;
    }
    Ok(out)
}

fn apply_pax(member: &mut Member, pax: &BTreeMap<String, String>) -> Result<(), TarError> {
    let invalid = || TarError("invalid header".into());
    for (key, value) in pax {
        match key.as_str() {
            "path" => member.name = value.clone(),
            "linkpath" => member.linkname = value.clone(),
            "size" => member.size = value.parse().map_err(|_| invalid())?,
            "uid" => member.uid = value.parse().map_err(|_| invalid())?,
            "gid" => member.gid = value.parse().map_err(|_| invalid())?,
            "mtime" => member.mtime = value.parse().map_err(|_| invalid())?,
            _ => {}
        }
    }
    if pax.keys().any(|k| k.starts_with("GNU.sparse.")) {
        member.kind = Kind::Sparse;
    }
    Ok(())
}

/// One regular file entry to pack into a ustar archive for Docker `put_archive`.
pub struct FileEntry<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
    pub mode: u32,
    pub uid: u64,
    pub gid: u64,
    pub mtime: u64,
}

const MAX_OCTAL_7: u64 = 0o7_777_777;
const MAX_OCTAL_11: u64 = 0o77_777_777_777;

fn push_pax_record(buf: &mut Vec<u8>, key: &str, value: &str) {
    let tail_len = 1 + key.len() + 1 + value.len() + 1;
    let mut total = tail_len + 1;
    while total.to_string().len() + tail_len != total {
        total = total.to_string().len() + tail_len;
    }
    buf.extend_from_slice(format!("{total} {key}={value}\n").as_bytes());
}

fn write_octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let text = format!("{value:0width$o}");
    let bytes = text.as_bytes();
    debug_assert!(bytes.len() <= width);
    field[..width].copy_from_slice(bytes);
    field[width] = 0;
}

fn write_base256(field: &mut [u8], value: u64) {
    field.fill(0);
    field[0] = 0x80;
    let be = value.to_be_bytes();
    let dest_len = field.len() - 1;
    if dest_len >= be.len() {
        let start = field.len() - be.len();
        field[start..].copy_from_slice(&be);
    } else {
        let src_start = be.len() - dest_len;
        field[1..].copy_from_slice(&be[src_start..]);
    }
}

fn build_pax_records(uid: u64, gid: u64, size: u64, mtime: u64) -> Vec<u8> {
    let mut pax = Vec::new();
    if uid > MAX_OCTAL_7 {
        push_pax_record(&mut pax, "uid", &uid.to_string());
    }
    if gid > MAX_OCTAL_7 {
        push_pax_record(&mut pax, "gid", &gid.to_string());
    }
    if size > MAX_OCTAL_11 {
        push_pax_record(&mut pax, "size", &size.to_string());
    }
    if mtime > MAX_OCTAL_11 {
        push_pax_record(&mut pax, "mtime", &mtime.to_string());
    }
    pax
}

fn finish_ustar_header(block: &mut [u8; BLOCK]) {
    block[148..156].copy_from_slice(b"        ");
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    let sum: u32 = block.iter().map(|b| u32::from(*b)).sum();
    let text = format!("{sum:06o}\0 ");
    block[148..156].copy_from_slice(text.as_bytes());
}

/// Build a POSIX ustar archive (with PAX extended headers when numeric fields exceed
/// ustar octal limits), matching Python's `tarfile.open(..., "w")`.
pub fn write_files(entries: &[FileEntry<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in entries {
        let size = entry.data.len() as u64;
        let pax_data = build_pax_records(entry.uid, entry.gid, size, entry.mtime);
        if !pax_data.is_empty() {
            let mut pax_block = [0u8; BLOCK];
            let pax_name = format!("PaxHeader/{}", entry.name);
            let pax_name_bytes = pax_name.as_bytes();
            let pax_copy = pax_name_bytes.len().min(100);
            pax_block[..pax_copy].copy_from_slice(&pax_name_bytes[..pax_copy]);
            write_octal(&mut pax_block[100..108], 0o644);
            write_octal(&mut pax_block[108..116], 0);
            write_octal(&mut pax_block[116..124], 0);
            write_octal(&mut pax_block[124..136], pax_data.len() as u64);
            write_octal(&mut pax_block[136..148], 0);
            pax_block[156] = b'x';
            finish_ustar_header(&mut pax_block);
            out.extend_from_slice(&pax_block);
            out.extend_from_slice(&pax_data);
            out.resize(out.len().div_ceil(BLOCK) * BLOCK, 0);
        }

        let mut block = [0u8; BLOCK];
        let name_bytes = entry.name.as_bytes();
        let copy_len = name_bytes.len().min(100);
        block[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
        let mode_u64 = u64::from(entry.mode);
        if mode_u64 <= MAX_OCTAL_7 {
            write_octal(&mut block[100..108], mode_u64);
        } else {
            // PAX has no standard mode keyword; GNU base-256 preserves full u32 modes.
            write_base256(&mut block[100..108], mode_u64);
        }
        write_octal(
            &mut block[108..116],
            if entry.uid <= MAX_OCTAL_7 {
                entry.uid
            } else {
                0
            },
        );
        write_octal(
            &mut block[116..124],
            if entry.gid <= MAX_OCTAL_7 {
                entry.gid
            } else {
                0
            },
        );
        write_octal(
            &mut block[124..136],
            if size <= MAX_OCTAL_11 { size } else { 0 },
        );
        write_octal(
            &mut block[136..148],
            if entry.mtime <= MAX_OCTAL_11 {
                entry.mtime
            } else {
                0
            },
        );
        block[156] = b'0';
        finish_ustar_header(&mut block);
        out.extend_from_slice(&block);
        if !entry.data.is_empty() {
            out.extend_from_slice(entry.data);
            out.resize(out.len().div_ceil(BLOCK) * BLOCK, 0);
        }
    }
    out.extend_from_slice(&[0u8; BLOCK * 2]);
    out
}

/// A plain ustar archive for tests.
#[cfg(test)]
pub fn write_ustar(entries: &[(&str, Kind, &[u8], &str, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, kind, data, link, mode) in entries {
        let mut block = [0u8; BLOCK];
        block[..name.len()].copy_from_slice(name.as_bytes());
        let octal = |field: &mut [u8], value: u64| {
            let text = format!("{value:0width$o}\0", width = field.len() - 1);
            field.copy_from_slice(text.as_bytes());
        };
        octal(&mut block[100..108], u64::from(*mode));
        octal(&mut block[108..116], 0);
        octal(&mut block[116..124], 0);
        let size = if *kind == Kind::File { data.len() } else { 0 };
        octal(&mut block[124..136], size as u64);
        octal(&mut block[136..148], 1_700_000_000);
        block[148..156].copy_from_slice(b"        ");
        block[156] = match kind {
            Kind::File => b'0',
            Kind::Hardlink => b'1',
            Kind::Symlink => b'2',
            Kind::Dir => b'5',
            Kind::Sparse => b'S',
            Kind::Other => b'6',
        };
        block[157..157 + link.len()].copy_from_slice(link.as_bytes());
        block[257..263].copy_from_slice(b"ustar\0");
        block[263..265].copy_from_slice(b"00");
        let sum: u32 = block.iter().map(|b| u32::from(*b)).sum();
        let text = format!("{sum:06o}\0 ");
        block[148..156].copy_from_slice(text.as_bytes());
        out.extend_from_slice(&block);
        if size > 0 {
            out.extend_from_slice(data);
            out.resize(out.len().div_ceil(BLOCK) * BLOCK, 0);
        }
    }
    out.extend_from_slice(&[0u8; BLOCK * 2]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_files_folders_and_links() {
        let archive = write_ustar(&[
            ("data/", Kind::Dir, b"", "", 0o755),
            ("data/key", Kind::File, b"secret-bytes", "", 0o600),
            ("data/alias", Kind::Symlink, b"", "key", 0o777),
        ]);
        let found = members(&archive, true).unwrap();
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].name, "data");
        assert_eq!(found[0].kind, Kind::Dir);
        assert_eq!(data(&archive, &found[1]).unwrap(), b"secret-bytes");
        assert_eq!(found[2].linkname, "key");
    }

    /// Overwrite one numeric field of the first header and fix its checksum.
    fn with_field(mut archive: Vec<u8>, range: std::ops::Range<usize>, value: &[u8]) -> Vec<u8> {
        archive[range].copy_from_slice(value);
        archive[148..156].copy_from_slice(b"        ");
        let sum: u32 = archive[..BLOCK].iter().map(|b| u32::from(*b)).sum();
        archive[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        archive
    }

    /// `tarfile` on the same bytes: a member whose padded data runs past the end is "unexpected
    /// end of data", zeros ignored or not; one whose padding is all there reads.
    #[test]
    fn a_member_whose_padding_is_cut_off_is_refused() {
        let archive = write_ustar(&[("f", Kind::File, b"x", "", 0o644)]);
        for ignore_zeros in [false, true] {
            assert_eq!(
                members(&archive[..513], ignore_zeros).unwrap_err(),
                TarError("unexpected end of data".into())
            );
        }
        assert_eq!(members(&archive[..1024], false).unwrap().len(), 1);
    }

    /// `tarfile` reads a GNU base-256 `mtime` of twelve `0xff` bytes as -1, and refuses the same
    /// bytes as a size.
    #[test]
    fn a_negative_base_256_mtime_reads_and_a_negative_size_does_not() {
        let archive = write_ustar(&[("f", Kind::File, b"x", "", 0o644)]);
        let negative = with_field(archive.clone(), 136..148, &[0xff; 12]);
        let found = members(&negative, false).unwrap();
        assert_eq!(found[0].mtime, -1.0);
        assert_eq!(data(&negative, &found[0]).unwrap(), b"x");
        assert!(members(&with_field(archive, 124..136, &[0xff; 12]), false).is_err());
    }

    #[test]
    fn a_bad_checksum_at_the_start_is_refused_unless_zeros_are_ignored() {
        let mut archive = write_ustar(&[("f", Kind::File, b"x", "", 0o644)]);
        archive[0] = b'g';
        assert!(members(&archive, false).is_err());
        assert!(members(&archive, true).unwrap().is_empty());
    }

    #[test]
    fn write_files_preserves_large_uid_gid_mtime_and_mode() {
        let big_uid = 2_097_152u64; // 0o10000000: overflows 7 octal digits
        let big_gid = 4_294_967_294u64;
        let big_mtime = (1u64 << 33) + 42; // overflows 11 octal digits
        let big_mode = 0o10_000_600u32; // overflows 7 octal digits
        let archive = write_files(&[FileEntry {
            name: "creds",
            data: b"k=v\n",
            mode: big_mode,
            uid: big_uid,
            gid: big_gid,
            mtime: big_mtime,
        }]);
        let found = members(&archive, false).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "creds");
        assert_eq!(found[0].uid, i64::try_from(big_uid).unwrap());
        assert_eq!(found[0].gid, i64::try_from(big_gid).unwrap());
        assert_eq!(found[0].mode, big_mode);
        assert_eq!(found[0].mtime, big_mtime as f64);
        assert_eq!(data(&archive, &found[0]).unwrap(), b"k=v\n");

        // Normal values still emit plain ustar without PAX overhead (1 header + 1 data + 2 EOF blocks).
        let small = write_files(&[FileEntry {
            name: "ok",
            data: b"hi",
            mode: 0o400,
            uid: 1000,
            gid: 1000,
            mtime: 1_700_000_000,
        }]);
        assert_eq!(small.len(), BLOCK * 4);
        let small_found = members(&small, false).unwrap();
        assert_eq!(small_found.len(), 1);
        assert_eq!(small_found[0].uid, 1000);
        assert_eq!(small_found[0].gid, 1000);
        assert_eq!(small_found[0].mode, 0o400);

        // Oversized size (> 8 GiB, 11 octal digits) also emits a valid PAX size record.
        let big_size = MAX_OCTAL_11 + 1;
        let size_pax = parse_pax(&build_pax_records(0, 0, big_size, 0)).unwrap();
        assert_eq!(
            size_pax.get("size").map(String::as_str),
            Some(big_size.to_string().as_str())
        );
    }
}
