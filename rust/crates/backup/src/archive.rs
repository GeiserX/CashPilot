//! Split a decrypted `.cpbackup` payload into one tar per backed-up mount, rename
//! archives for helper-container writes, and verify read-back manifests.
//!
//! Shared by both `cashpilot-worker` and `cashpilot-desktop-backup`.
//!
//! The payload is Docker's archive of each critical mount, laid end to end. Entries
//! are regrouped by their first path component and rebuilt from a short list of
//! fields: name, type, permission bits, owner ids, modification time, size and link
//! target. Nothing else from the input reaches the output.
//!
//! The reader here is a small ustar/PAX/GNU reader written for this one job, so every
//! refusal rule sees exactly what Go's `archive/tar` and Python's `tarfile` hand to
//! member validation.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

/// The most state an export reads (Go `MaxStateBytes`, 256 MiB).
pub const MAX_STATE_BYTES: i64 = 256 << 20;
/// The most file data a restore unpacks (Go `MaxArchiveBytes`).
pub const MAX_ARCHIVE_BYTES: i64 = MAX_STATE_BYTES;
/// The most entries a restore accepts (Go `MaxArchiveEntries`).
pub const MAX_ARCHIVE_ENTRIES: usize = 20_000;
/// The folder's own entry in a [`tree_manifest`].
pub const ROOT: &str = ".";
/// How far from 1970 a modification time may be (Go `maxModTime`).
const MAX_MOD_TIME: i64 = 10_000_000_000;

/// The only PAX records a restore accepts (Go `paxFields`).
const PAX_FIELDS: &[&str] = &[
    "path",
    "linkpath",
    "size",
    "uid",
    "gid",
    "uname",
    "gname",
    "mtime",
    "atime",
    "ctime",
    "hdrcharset",
];

const TYPE_REG: u8 = b'0';
const TYPE_REG_A: u8 = 0;
const TYPE_LINK: u8 = b'1';
const TYPE_SYMLINK: u8 = b'2';
const TYPE_DIR: u8 = b'5';
const TYPE_CONT: u8 = b'7';
const TYPE_XHEADER: u8 = b'x';
const TYPE_XGLOBAL: u8 = b'g';
const TYPE_GNU_SPARSE: u8 = b'S';
const TYPE_GNU_LONGNAME: u8 = b'L';
const TYPE_GNU_LONGLINK: u8 = b'K';

/// Every error from [`split_archives`] is `backup: <reason>`, as Go's `fail` wraps `ErrBackup`.
fn fail(msg: impl AsRef<str>) -> String {
    format!("backup: {}", msg.as_ref())
}

/// One tar entry as the reader reports it after PAX and GNU records are applied.
#[derive(Debug, Clone, Default)]
pub struct Header {
    pub name: String,
    pub linkname: String,
    pub typeflag: u8,
    pub mode: i64,
    pub uid: i64,
    pub gid: i64,
    pub size: i64,
    /// Seconds since 1970, truncated.
    pub mtime: i64,
    pub pax: BTreeMap<String, String>,
}

/// One entry of a split archive, as [`read_entries`] returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: char,
    pub mode: i64,
    pub uid: i64,
    pub gid: i64,
    pub mtime: i64,
    pub linkname: String,
    pub data: Vec<u8>,
}

/// One path's verified attributes in a [`tree_manifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    pub kind: String,
    pub mode: u32,
    pub uid: i64,
    pub gid: i64,
    pub content: String,
}

fn is_zero_block(b: &[u8]) -> bool {
    b.iter().all(|&c| c == 0)
}

fn cstr(field: &[u8]) -> Result<String, String> {
    let end = field.iter().position(|&c| c == 0).unwrap_or(field.len());
    String::from_utf8(field[..end].to_vec()).map_err(|_| "invalid UTF-8 field".to_owned())
}

/// A numeric header field: octal text, or GNU base-256 when the top bit is set.
fn parse_numeric(field: &[u8]) -> Result<i64, String> {
    if let Some(&first) = field.first()
        && first & 0x80 != 0
    {
        let negative = first & 0x40 != 0;
        let mut v: i128 = 0;
        for (i, &b) in field.iter().enumerate() {
            let mut b = b;
            if i == 0 {
                b &= 0x7f;
            }
            if negative {
                b ^= 0xff;
                if i == 0 {
                    b &= 0x7f;
                }
            }
            v = (v << 8) | i128::from(b);
            if v > i128::from(i64::MAX) {
                return Err("integer overflow".to_owned());
            }
        }
        let v = v as i64;
        return Ok(if negative { -v - 1 } else { v });
    }
    let text = cstr(field)?;
    let text = text.trim_matches(|c| c == ' ' || c == '\0');
    if text.is_empty() {
        return Ok(0);
    }
    i64::from_str_radix(text, 8).map_err(|_| "invalid octal field".to_owned())
}

fn parse_pax(body: &[u8]) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    let mut rest = body;
    while !rest.is_empty() {
        let sp = rest
            .iter()
            .position(|&c| c == b' ')
            .ok_or("invalid PAX record")?;
        let len: usize = std::str::from_utf8(&rest[..sp])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or("invalid PAX record")?;
        if len <= sp + 1 || len > rest.len() || rest[len - 1] != b'\n' {
            return Err("invalid PAX record".to_owned());
        }
        let rec = &rest[sp + 1..len - 1];
        let eq = rec
            .iter()
            .position(|&c| c == b'=')
            .ok_or("invalid PAX record")?;
        let key = String::from_utf8(rec[..eq].to_vec())
            .map_err(|_| "invalid UTF-8 PAX record".to_owned())?;
        let value = String::from_utf8(rec[eq + 1..].to_vec())
            .map_err(|_| "invalid UTF-8 PAX record".to_owned())?;
        out.insert(key, value);
        rest = &rest[len..];
    }
    Ok(out)
}

fn pax_seconds(value: &str) -> Result<i64, String> {
    let whole = value.split('.').next().unwrap_or("");
    whole
        .parse::<i64>()
        .map_err(|_| "invalid PAX time".to_owned())
}

/// Read every entry of one or more tar archives laid end to end, skipping the zero
/// blocks between them (Go `eachMember`). `body` is the entry's stored data.
fn each_member(
    payload: &[u8],
    mut f: impl FnMut(&Header, &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let damaged = |why: &str| fail(format!("the backup's archive is damaged: {why}"));
    let mut off = 0usize;
    loop {
        while payload.len() - off >= 512 && is_zero_block(&payload[off..off + 512]) {
            off += 512;
        }
        if payload.len() - off < 512 {
            return if off == payload.len() {
                Ok(())
            } else {
                Err(damaged("unexpected EOF"))
            };
        }
        let mut seen = false;
        let mut pax: BTreeMap<String, String> = BTreeMap::new();
        let mut long_name: Option<String> = None;
        let mut long_link: Option<String> = None;
        let mut pending_extension = false;
        loop {
            if payload.len() - off < 512 {
                if seen && off == payload.len() {
                    if pending_extension {
                        return Err(damaged("extension header has no following entry"));
                    }
                    break;
                }
                return Err(damaged("unexpected EOF"));
            }
            let block = &payload[off..off + 512];
            if is_zero_block(block) {
                if pending_extension {
                    return Err(damaged("extension header has no following entry"));
                }
                break;
            }
            let stored = parse_numeric(&block[148..156]).map_err(|e| damaged(&e))?;
            let mut unsigned: i64 = 0;
            let mut signed: i64 = 0;
            for (i, &b) in block.iter().enumerate() {
                let b = if (148..156).contains(&i) { b' ' } else { b };
                unsigned += i64::from(b);
                signed += i64::from(b as i8);
            }
            if stored != unsigned && stored != signed {
                return Err(damaged("invalid tar header"));
            }
            let typeflag = block[156];
            let mut size = parse_numeric(&block[124..136]).map_err(|e| damaged(&e))?;
            // The PAX records before this entry apply to it, its size included.
            let local = if matches!(
                typeflag,
                TYPE_XHEADER | TYPE_XGLOBAL | TYPE_GNU_LONGNAME | TYPE_GNU_LONGLINK
            ) {
                BTreeMap::new()
            } else {
                std::mem::take(&mut pax)
            };
            if let Some(v) = local.get("size") {
                size = v.parse().map_err(|_| damaged("invalid PAX size"))?;
            }
            if size < 0 {
                return Err(damaged("invalid tar header"));
            }
            // Directories, symlinks and hard links carry no data blocks in tar (matching
            // Python's tarfile and worker/src/tar.rs).
            let body_size = if matches!(typeflag, TYPE_DIR | TYPE_SYMLINK | TYPE_LINK) {
                0
            } else {
                size
            };
            let data_start = off + 512;
            // Go's reader hands over the header before it reads the data, so the size
            // cap fires on a declared size even when no data follows.
            let data_end = usize::try_from(body_size)
                .ok()
                .and_then(|n| data_start.checked_add(n))
                .filter(|&e| e <= payload.len());
            let complete = data_end.is_some();
            let data = &payload[data_start..data_end.unwrap_or(payload.len())];
            off = data_end
                .map_or(payload.len(), |_| {
                    data_start + data.len().div_ceil(512) * 512
                })
                .min(payload.len());
            if !complete
                && matches!(
                    typeflag,
                    TYPE_XHEADER | TYPE_XGLOBAL | TYPE_GNU_LONGNAME | TYPE_GNU_LONGLINK
                )
            {
                return Err(damaged("unexpected EOF"));
            }
            match typeflag {
                TYPE_XHEADER => {
                    pending_extension = true;
                    pax.extend(parse_pax(data).map_err(|e| damaged(&e))?);
                    continue;
                }
                TYPE_GNU_LONGNAME => {
                    pending_extension = true;
                    long_name = Some(cstr(data).map_err(|e| damaged(&e))?);
                    continue;
                }
                TYPE_GNU_LONGLINK => {
                    pending_extension = true;
                    long_link = Some(cstr(data).map_err(|e| damaged(&e))?);
                    continue;
                }
                _ => {}
            }
            let ustar = &block[257..263] == b"ustar\0";
            let mut name = cstr(&block[0..100]).map_err(|e| damaged(&e))?;
            if ustar {
                let prefix = cstr(&block[345..500]).map_err(|e| damaged(&e))?;
                if !prefix.is_empty() {
                    name = format!("{prefix}/{name}");
                }
            }
            let mut hdr = Header {
                name,
                linkname: cstr(&block[157..257]).map_err(|e| damaged(&e))?,
                typeflag,
                mode: parse_numeric(&block[100..108]).map_err(|e| damaged(&e))?,
                uid: parse_numeric(&block[108..116]).map_err(|e| damaged(&e))?,
                gid: parse_numeric(&block[116..124]).map_err(|e| damaged(&e))?,
                size: body_size,
                mtime: parse_numeric(&block[136..148]).map_err(|e| damaged(&e))?,
                pax: BTreeMap::new(),
            };
            if typeflag == TYPE_XGLOBAL {
                hdr.pax = parse_pax(data).map_err(|e| damaged(&e))?;
            } else {
                if let Some(n) = long_name.take() {
                    hdr.name = n;
                }
                if let Some(l) = long_link.take() {
                    hdr.linkname = l;
                }
                for (k, v) in &local {
                    match k.as_str() {
                        "path" => hdr.name = v.clone(),
                        "linkpath" => hdr.linkname = v.clone(),
                        "uid" => hdr.uid = v.parse().map_err(|_| damaged("invalid PAX uid"))?,
                        "gid" => hdr.gid = v.parse().map_err(|_| damaged("invalid PAX gid"))?,
                        "mtime" => hdr.mtime = pax_seconds(v).map_err(|e| damaged(&e))?,
                        _ => {}
                    }
                }
                hdr.pax = local;
            }
            pending_extension = false;
            // Go's archive/tar treats a legacy NUL type flag with a trailing slash
            // as a directory, preserving archives made by older tar writers.
            if hdr.typeflag == TYPE_REG_A && hdr.name.ends_with('/') {
                hdr.typeflag = TYPE_DIR;
            }
            seen = true;
            let body = if matches!(hdr.typeflag, TYPE_REG | TYPE_REG_A | TYPE_CONT) {
                data
            } else {
                &[][..]
            };
            f(&hdr, body)?;
            if !complete {
                return Err(damaged("unexpected EOF"));
            }
        }
        if !seen {
            return Err(fail("the backup's archive is damaged"));
        }
    }
}

fn clean_parts(name: &str) -> Vec<&str> {
    name.split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect()
}

fn below_top(name: &str) -> String {
    let parts = clean_parts(name);
    if parts.len() <= 1 {
        String::new()
    } else {
        parts[1..].join("/")
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Go `%q` of a string: double-quoted with Go's escapes.
pub fn go_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        out.push_str(&go_escape(c, '"'));
    }
    out.push('"');
    out
}

fn go_quote_rune(c: char) -> String {
    format!("'{}'", go_escape(c, '\''))
}

fn go_escape(c: char, quote: char) -> String {
    match c {
        '\x07' => "\\a".to_owned(),
        '\x08' => "\\b".to_owned(),
        '\x0c' => "\\f".to_owned(),
        '\n' => "\\n".to_owned(),
        '\r' => "\\r".to_owned(),
        '\t' => "\\t".to_owned(),
        '\x0b' => "\\v".to_owned(),
        '\\' => "\\\\".to_owned(),
        c if c == quote => format!("\\{c}"),
        c if (c as u32) < 0x20 || c as u32 == 0x7f => format!("\\x{:02x}", c as u32),
        c => c.to_string(),
    }
}

fn control_char(s: &str) -> Option<char> {
    s.chars().find(|&c| (c as u32) < 0x20 || c as u32 == 0x7f)
}

/// Which rule refuses an entry, or `None` (Go `unsafeMember`).
fn unsafe_member(
    hdr: &Header,
    name: &str,
    links: &BTreeSet<String>,
    files: &BTreeSet<String>,
    seen: &BTreeSet<String>,
) -> Option<String> {
    if hdr.typeflag == TYPE_XGLOBAL {
        return Some("the archive carries a PAX global header (refused: it would apply its records to every entry after it)".to_owned());
    }
    if let Some(c) = control_char(&format!("{name}{}", hdr.linkname)) {
        return Some(format!(
            "{} has the control character {} in its name or link target",
            go_quote(name),
            go_quote_rune(c)
        ));
    }
    if hdr.mtime >= MAX_MOD_TIME || hdr.mtime <= -MAX_MOD_TIME {
        return Some(format!(
            "{} has an invalid modification time",
            go_quote(name)
        ));
    }
    let mut sparse = hdr.typeflag == TYPE_GNU_SPARSE;
    let mut extra: Vec<&String> = Vec::new();
    for k in hdr.pax.keys() {
        if k.starts_with("GNU.sparse.") {
            sparse = true;
        }
        if !PAX_FIELDS.contains(&k.as_str()) {
            extra.push(k);
        }
    }
    if sparse {
        return Some(format!(
            "{} is a sparse file (refused: a few bytes in the file unpack to gigabytes)",
            go_quote(name)
        ));
    }
    if let Some(key) = extra.first() {
        let key: String = if key.len() > 80 {
            String::from_utf8_lossy(&key.as_bytes()[..80]).into_owned()
        } else {
            (*key).clone()
        };
        return Some(format!(
            "{} carries the extended record {} (refused: only names, sizes, owners, modes and times are restored, never extended attributes such as file capabilities)",
            go_quote(name),
            go_quote(&key)
        ));
    }
    if !matches!(
        hdr.typeflag,
        TYPE_REG | TYPE_REG_A | TYPE_CONT | TYPE_DIR | TYPE_SYMLINK | TYPE_LINK
    ) {
        return Some(format!(
            "{} is a device, pipe or other special entry, not a file, folder or link",
            go_quote(name)
        ));
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return Some(format!("{} is an absolute path", go_quote(name)));
    }
    let parts = clean_parts(name);
    if parts.is_empty() || parts.contains(&"..") {
        return Some(format!("{} leaves its folder", go_quote(name)));
    }
    for depth in 1..parts.len() {
        if links.contains(&parts[..depth].join("/")) {
            return Some(format!("{} is written through a link", go_quote(name)));
        }
    }
    if seen.contains(&parts.join("/")) {
        return Some(format!(
            "{} appears twice (each path may appear once)",
            go_quote(name)
        ));
    }
    if hdr.typeflag == TYPE_SYMLINK || hdr.typeflag == TYPE_LINK {
        let target = &hdr.linkname;
        if target.is_empty()
            || target.starts_with('/')
            || target.starts_with('\\')
            || target.split('/').any(|p| p == "..")
        {
            return Some(format!(
                "{} links to {}, outside its folder",
                go_quote(name),
                go_quote(target)
            ));
        }
        if hdr.typeflag == TYPE_LINK {
            let clean = clean_parts(target);
            if clean.is_empty() || !files.contains(&clean.join("/")) || clean[0] != parts[0] {
                return Some(format!(
                    "{} hard-links to {}, which is not a file earlier in the same folder",
                    go_quote(name),
                    go_quote(target)
                ));
            }
        }
    }
    None
}

/// Turn a decrypted payload into one tar per backed-up mount (Go `SplitArchives`).
/// Keys are the mounts' last path components; each value is a PAX-format tar.
pub fn split_archives(payload: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut groups: BTreeMap<String, Vec<(Entry, char)>> = BTreeMap::new();
    let mut links = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut count = 0usize;
    let mut total: i64 = 0;
    each_member(payload, |hdr, body| {
        count += 1;
        if count > MAX_ARCHIVE_ENTRIES {
            return Err(fail(format!(
                "the backup holds more than {MAX_ARCHIVE_ENTRIES} entries and was not restored (entry cap); that is a data folder, not an identity: back it up at the disk level"
            )));
        }
        let name = hdr.name.strip_prefix("./").unwrap_or(&hdr.name).to_owned();
        if let Some(why) = unsafe_member(hdr, &name, &links, &files, &seen) {
            return Err(fail(format!(
                "the backup holds an unsafe entry and was not restored: {why}"
            )));
        }
        let name = clean_parts(&name).join("/");
        seen.insert(name.clone());
        let mut entry = Entry {
            name: name.clone(),
            kind: '0',
            mode: hdr.mode & 0o777,
            uid: hdr.uid,
            gid: hdr.gid,
            mtime: hdr.mtime,
            linkname: String::new(),
            data: Vec::new(),
        };
        match hdr.typeflag {
            TYPE_REG | TYPE_REG_A | TYPE_CONT => {
                // Compared before the addition, so a huge declared size cannot wrap total.
                if hdr.size > MAX_ARCHIVE_BYTES - total {
                    return Err(fail(format!(
                        "the backup unpacks to more than {} MB and was not restored (size cap); no export is that large",
                        MAX_ARCHIVE_BYTES >> 20
                    )));
                }
                total += hdr.size;
                entry.data = body.to_vec();
                files.insert(name.clone());
            }
            TYPE_DIR => {
                entry.kind = '5';
                entry.name = format!("{name}/");
            }
            TYPE_SYMLINK => {
                entry.kind = '2';
                entry.linkname = hdr.linkname.clone();
                links.insert(name.clone());
            }
            TYPE_LINK => {
                entry.kind = '1';
                entry.linkname = clean_parts(&hdr.linkname).join("/");
                links.insert(name.clone());
            }
            _ => {}
        }
        let top = name.split('/').next().unwrap_or("").to_owned();
        let kind = entry.kind;
        groups.entry(top).or_default().push((entry, kind));
        Ok(())
    })?;
    let mut result = BTreeMap::new();
    for (top, entries) in groups {
        let mut buf = Vec::new();
        for (e, _) in &entries {
            write_entry(&mut buf, e);
        }
        buf.extend_from_slice(&[0u8; 1024]);
        result.insert(top, buf);
    }
    Ok(result)
}

/// Rename one archive from [`split_archives`] so every entry sits under `into`.
///
/// The root entry itself becomes `into/` (so Docker applies its owner and mode to the
/// mounted volume root); any non-directory entry at the root is skipped so it cannot
/// replace the mount point. Hard links are renamed the same way. Every entry is rebuilt
/// from scratch so PAX `path`/`linkpath` records reflect the renamed paths.
pub fn relative_archive(archive: &[u8], into: &str) -> Result<Vec<u8>, String> {
    let renamed = |path: &str| {
        let below = below_top(path);
        if below.is_empty() {
            into.to_owned()
        } else {
            format!("{into}/{below}")
        }
    };
    let mut out = Vec::new();
    each_member(archive, |hdr, body| {
        let below = below_top(&hdr.name);
        let is_dir = hdr.typeflag == TYPE_DIR;
        if below.is_empty() && !is_dir {
            return Ok(());
        }
        let kind = match hdr.typeflag {
            TYPE_REG_A | TYPE_CONT => '0',
            k => k as char,
        };
        let mut name = renamed(&hdr.name);
        if is_dir {
            name.push('/');
        }
        let linkname = if hdr.typeflag == TYPE_LINK {
            renamed(&hdr.linkname)
        } else {
            hdr.linkname.clone()
        };
        let entry = Entry {
            name,
            kind,
            mode: hdr.mode & 0o777,
            uid: hdr.uid,
            gid: hdr.gid,
            mtime: hdr.mtime,
            linkname,
            data: if matches!(hdr.typeflag, TYPE_REG | TYPE_REG_A | TYPE_CONT) {
                body.to_vec()
            } else {
                Vec::new()
            },
        };
        write_entry(&mut out, &entry);
        Ok(())
    })?;
    out.extend_from_slice(&[0u8; 1024]);
    Ok(out)
}

/// What a folder holds, as `path -> ManifestEntry`, from Docker's archive of it.
///
/// `path` is below the folder, and [`ROOT`] (`"."`) for the folder's own entry;
/// `content` is a file's SHA-256 hex digest or a link's target. Modification times are
/// not compared. Refuses more than `max_bytes` of file data.
pub fn tree_manifest(
    archive: &[u8],
    max_bytes: i64,
) -> Result<BTreeMap<String, ManifestEntry>, String> {
    let mut found = BTreeMap::new();
    let mut total: i64 = 0;
    each_member(archive, |hdr, body| {
        let below = below_top(&hdr.name);
        let path = if below.is_empty() {
            ROOT.to_owned()
        } else {
            below
        };
        let (kind, content) = match hdr.typeflag {
            TYPE_REG | TYPE_REG_A | TYPE_CONT => {
                if hdr.size > max_bytes - total {
                    return Err(
                        "The restored folder holds more than a backup can, so it was not compared."
                            .to_owned(),
                    );
                }
                total += hdr.size;
                ("file", sha256_hex(body))
            }
            TYPE_DIR => ("dir", String::new()),
            TYPE_SYMLINK => ("symlink", hdr.linkname.clone()),
            TYPE_LINK => ("hardlink", below_top(&hdr.linkname)),
            _ => ("other", String::new()),
        };
        found.insert(
            path,
            ManifestEntry {
                kind: kind.to_owned(),
                mode: (hdr.mode & 0o777) as u32,
                uid: hdr.uid,
                gid: hdr.gid,
                content,
            },
        );
        Ok(())
    })
    .map_err(|err| {
        if err.starts_with("The restored folder") {
            err
        } else {
            let reason = err
                .strip_prefix("backup: the backup's archive is damaged: ")
                .or_else(|| err.strip_prefix("backup: "))
                .unwrap_or(&err);
            format!("The restored folder could not be read back: {reason}")
        }
    })?;
    Ok(found)
}

/// How `found` differs from `expected`, one line per path; empty when identical.
///
/// An extra directory in `found` (copied from the image into a fresh volume) is ignored:
/// it is empty or its files are reported individually. Every file, link, owner, and mode
/// must match, including [`ROOT`] when the backup names it.
pub fn manifest_differences(
    expected: &BTreeMap<String, ManifestEntry>,
    found: &BTreeMap<String, ManifestEntry>,
) -> Vec<String> {
    let mut paths: BTreeSet<&str> = BTreeSet::new();
    for k in expected.keys() {
        paths.insert(k.as_str());
    }
    for k in found.keys() {
        paths.insert(k.as_str());
    }
    let mut lines = Vec::new();
    for path in paths {
        let want = expected.get(path);
        let got = found.get(path);
        if want == got {
            continue;
        }
        if want.is_none() && got.is_some_and(|g| g.kind == "dir") {
            continue;
        }
        let display = if path == ROOT {
            "the folder itself"
        } else {
            path
        };
        match (want, got) {
            (None, Some(_)) => lines.push(format!("{display}: not in the backup")),
            (Some(_), None) => lines.push(format!("{display}: missing")),
            (Some(w), Some(g)) if w.kind != g.kind => {
                lines.push(format!("{display}: a {}, not a {}", g.kind, w.kind));
            }
            (Some(w), Some(g)) if w.content != g.content => {
                lines.push(format!("{display}: different content"));
            }
            (Some(_), Some(_)) => {
                lines.push(format!("{display}: owner or permissions differ"));
            }
            (None, None) => {}
        }
    }
    lines
}

fn octal(field: &mut [u8], v: u64) {
    let width = field.len() - 1;
    let text = format!("{v:0width$o}");
    field[..width].copy_from_slice(&text.as_bytes()[text.len() - width..]);
    field[width] = 0;
}

fn fits_octal(v: i64, width: usize) -> bool {
    v >= 0 && (v as u64) < 8u64.pow(width as u32 - 1)
}

fn pax_record(key: &str, value: &str) -> String {
    let line = format!(" {key}={value}\n");
    let mut n = line.len() + line.len().to_string().len();
    n = line.len() + n.to_string().len();
    format!("{n}{line}")
}

/// The mode, owner ids and time a rebuilt header carries.
#[derive(Clone, Copy)]
struct Stamp {
    mode: i64,
    uid: i64,
    gid: i64,
    mtime: i64,
}

fn header_block(name: &str, link: &str, kind: u8, size: u64, stamp: &Stamp) -> [u8; 512] {
    let Stamp {
        mode,
        uid,
        gid,
        mtime,
    } = *stamp;
    let mut b = [0u8; 512];
    let n = truncate_utf8(name, 100).as_bytes();
    b[..n.len().min(100)].copy_from_slice(&n[..n.len().min(100)]);
    octal(&mut b[100..108], mode as u64);
    octal(
        &mut b[108..116],
        if fits_octal(uid, 8) { uid as u64 } else { 0 },
    );
    octal(
        &mut b[116..124],
        if fits_octal(gid, 8) { gid as u64 } else { 0 },
    );
    octal(&mut b[124..136], size);
    octal(
        &mut b[136..148],
        if fits_octal(mtime, 12) {
            mtime as u64
        } else {
            0
        },
    );
    b[156] = kind;
    let l = truncate_utf8(link, 100).as_bytes();
    b[157..157 + l.len().min(100)].copy_from_slice(&l[..l.len().min(100)]);
    b[257..263].copy_from_slice(b"ustar\0");
    b[263..265].copy_from_slice(b"00");
    octal(&mut b[329..337], 0);
    octal(&mut b[337..345], 0);
    b[148..156].copy_from_slice(b"        ");
    let sum: u32 = b.iter().map(|&c| u32::from(c)).sum();
    let text = format!("{sum:06o}\0 ");
    b[148..156].copy_from_slice(text.as_bytes());
    b
}

fn truncate_utf8(value: &str, max: usize) -> &str {
    let mut end = value.len().min(max);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn pad(buf: &mut Vec<u8>, n: usize) {
    buf.resize(buf.len() + (512 - n % 512) % 512, 0);
}

/// Write one rebuilt entry in PAX format: ustar fields, plus PAX records for what
/// does not fit them (a long name or link, a large owner id, a time before 1970).
fn write_entry(buf: &mut Vec<u8>, e: &Entry) {
    let mut records = String::new();
    if e.name.len() > 100 || !e.name.is_ascii() {
        records.push_str(&pax_record("path", &e.name));
    }
    if e.linkname.len() > 100 || !e.linkname.is_ascii() {
        records.push_str(&pax_record("linkpath", &e.linkname));
    }
    if !fits_octal(e.uid, 8) {
        records.push_str(&pax_record("uid", &e.uid.to_string()));
    }
    if !fits_octal(e.gid, 8) {
        records.push_str(&pax_record("gid", &e.gid.to_string()));
    }
    if !fits_octal(e.mtime, 12) {
        records.push_str(&pax_record("mtime", &e.mtime.to_string()));
    }
    if !records.is_empty() {
        let body = records.as_bytes();
        let short = format!(
            "PaxHeaders.0/{}",
            e.name.rsplit('/').find(|s| !s.is_empty()).unwrap_or("")
        );
        let short: String = short.chars().take(99).collect();
        let stamp = Stamp {
            mode: 0o644,
            uid: 0,
            gid: 0,
            mtime: 0,
        };
        buf.extend_from_slice(&header_block(
            &short,
            "",
            TYPE_XHEADER,
            body.len() as u64,
            &stamp,
        ));
        buf.extend_from_slice(body);
        pad(buf, body.len());
    }
    let size = e.data.len() as u64;
    let kind = e.kind as u8;
    let stamp = Stamp {
        mode: e.mode,
        uid: e.uid,
        gid: e.gid,
        mtime: e.mtime,
    };
    buf.extend_from_slice(&header_block(&e.name, &e.linkname, kind, size, &stamp));
    buf.extend_from_slice(&e.data);
    pad(buf, e.data.len());
}

/// Read back the entries of one archive [`split_archives`] wrote (or any tar this
/// reader accepts), in order. For tests and for `cpbackup` callers that list files.
pub fn read_entries(archive: &[u8]) -> Result<Vec<Entry>, String> {
    let mut out = Vec::new();
    each_member(archive, |hdr, body| {
        let kind = match hdr.typeflag {
            TYPE_REG_A => '0',
            k => k as char,
        };
        out.push(Entry {
            name: hdr.name.clone(),
            kind,
            mode: hdr.mode,
            uid: hdr.uid,
            gid: hdr.gid,
            mtime: hdr.mtime,
            linkname: hdr.linkname.clone(),
            data: body.to_vec(),
        });
        Ok(())
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{
        Entry, MAX_ARCHIVE_BYTES, ROOT, manifest_differences, pax_record, read_entries,
        relative_archive, split_archives, tree_manifest, write_entry,
    };

    fn tar_header(name: &[u8], typeflag: u8) -> Vec<u8> {
        let mut block = [0u8; 512];
        block[..name.len().min(100)].copy_from_slice(&name[..name.len().min(100)]);
        block[100..108].copy_from_slice(b"0000755\0");
        block[108..116].copy_from_slice(b"0000000\0");
        block[116..124].copy_from_slice(b"0000000\0");
        block[124..136].copy_from_slice(b"00000000000\0");
        block[136..148].copy_from_slice(b"00000000000\0");
        block[156] = typeflag;
        block[257..263].copy_from_slice(b"ustar\0");
        block[263..265].copy_from_slice(b"00");
        block[148..156].copy_from_slice(b"        ");
        let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
        block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        block.to_vec()
    }

    fn tar_header_with_size(name: &[u8], typeflag: u8, size: usize) -> Vec<u8> {
        let mut block = tar_header(name, typeflag);
        block[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
        block[148..156].copy_from_slice(b"        ");
        let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
        block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        block
    }

    fn make_archive(entries: &[Entry]) -> Vec<u8> {
        let mut buf = Vec::new();
        for e in entries {
            write_entry(&mut buf, e);
        }
        buf.extend_from_slice(&[0u8; 1024]);
        buf
    }

    #[test]
    fn rejects_partial_payload_and_truncated_following_header() {
        assert!(split_archives(&[1]).is_err());
        let mut payload = tar_header(b"node/", b'5');
        payload.push(1);
        assert!(split_archives(&payload).is_err());
    }

    #[test]
    fn rejects_non_utf8_tar_names_instead_of_replacing_bytes() {
        let mut payload = tar_header(b"node/\xff", b'0');
        payload.extend_from_slice(&[0u8; 1024]);
        let err = split_archives(&payload).unwrap_err();
        assert!(err.contains("invalid UTF-8"), "{err}");
    }

    #[test]
    fn treats_legacy_nul_directory_flag_as_a_directory() {
        let mut payload = tar_header(b"node/", 0);
        payload.extend_from_slice(&[0u8; 1024]);
        let archives = split_archives(&payload).unwrap();
        let entries = read_entries(&archives["node"]).unwrap();
        assert_eq!(entries[0].kind, '5');
        assert_eq!(entries[0].name, "node/");
    }

    /// A file capability would give a restored program rights that the backup never had.
    #[test]
    fn rejects_extended_attributes_and_keeps_plain_records() {
        for (key, refused) in [
            ("SCHILY.xattr.security.capability", true),
            ("SCHILY.xattr.user.x", true),
            ("SCHILY.acl.access", true),
            ("mtime", false),
        ] {
            let record = pax_record(key, "1");
            let mut payload = tar_header_with_size(b"PaxHeaders.0/run", b'x', record.len());
            payload.extend_from_slice(record.as_bytes());
            payload.resize(1024, 0);
            payload.extend_from_slice(&tar_header(b"node/run", b'0'));
            payload.extend_from_slice(&[0u8; 1024]);
            match split_archives(&payload) {
                Err(err) => assert!(refused && err.contains(key), "{key}: {err}"),
                Ok(_) => assert!(!refused, "{key} was accepted"),
            }
        }
    }

    #[test]
    fn rejects_orphaned_gnu_extension_record() {
        let mut payload = tar_header_with_size(b"long", b'L', 4);
        payload.extend_from_slice(b"name");
        payload.extend_from_slice(&[0u8; 508]);
        payload.extend_from_slice(&[0u8; 1024]);
        let err = split_archives(&payload).unwrap_err();
        assert!(
            err.contains("extension header has no following entry"),
            "{err}"
        );
    }

    #[test]
    fn generated_fallback_headers_keep_utf8_boundaries() {
        let entry = Entry {
            name: format!("node/{}é", "a".repeat(94)),
            kind: '0',
            mode: 0o644,
            uid: 0,
            gid: 0,
            mtime: 0,
            linkname: String::new(),
            data: Vec::new(),
        };
        let archive = make_archive(std::slice::from_ref(&entry));
        let entries = read_entries(&archive).unwrap();
        assert_eq!(entries[0].name, entry.name);
    }

    #[test]
    fn relative_archive_renames_entries_and_long_paths_and_skips_non_dir_root() {
        let long_key = format!(
            "mysterium-node/keystore/UTC--2026-04-14T10-22-01.123456789Z--{}",
            "a".repeat(60)
        );
        let non_ascii = "mysterium-node/café/wallet.json";
        let archive = make_archive(&[
            Entry {
                name: "mysterium-node/".into(),
                kind: '5',
                mode: 0o700,
                uid: 1000,
                gid: 1000,
                mtime: 100,
                linkname: String::new(),
                data: Vec::new(),
            },
            Entry {
                name: long_key.clone(),
                kind: '0',
                mode: 0o600,
                uid: 1000,
                gid: 1000,
                mtime: 100,
                linkname: String::new(),
                data: b"secret".to_vec(),
            },
            Entry {
                name: non_ascii.into(),
                kind: '0',
                mode: 0o640,
                uid: 1000,
                gid: 1000,
                mtime: 100,
                linkname: String::new(),
                data: b"{}".to_vec(),
            },
            Entry {
                name: "mysterium-node/link".into(),
                kind: '1',
                mode: 0o600,
                uid: 1000,
                gid: 1000,
                mtime: 100,
                linkname: non_ascii.into(),
                data: Vec::new(),
            },
        ]);
        let rel = relative_archive(&archive, "volume").unwrap();
        let entries = read_entries(&rel).unwrap();
        assert_eq!(entries[0].name, "volume/");
        assert_eq!(entries[0].mode, 0o700);
        assert_eq!(entries[0].uid, 1000);
        assert_eq!(
            entries[1].name,
            long_key.replacen("mysterium-node/", "volume/", 1)
        );
        assert_eq!(entries[2].name, "volume/café/wallet.json");
        assert_eq!(entries[3].linkname, "volume/café/wallet.json");

        // A non-directory root entry is dropped rather than written over the mount point.
        let bad_root = make_archive(&[Entry {
            name: "mysterium-node".into(),
            kind: '0',
            mode: 0o644,
            uid: 0,
            gid: 0,
            mtime: 0,
            linkname: String::new(),
            data: b"oops".to_vec(),
        }]);
        let rel_bad = relative_archive(&bad_root, "volume").unwrap();
        assert!(read_entries(&rel_bad).unwrap().is_empty());
    }

    #[test]
    fn tree_manifest_and_differences_cover_bytes_owner_mode_missing_extra_and_image_dirs() {
        let base = make_archive(&[
            Entry {
                name: "node/".into(),
                kind: '5',
                mode: 0o700,
                uid: 1000,
                gid: 1000,
                mtime: 10,
                linkname: String::new(),
                data: Vec::new(),
            },
            Entry {
                name: "node/key".into(),
                kind: '0',
                mode: 0o600,
                uid: 1000,
                gid: 1000,
                mtime: 10,
                linkname: String::new(),
                data: b"abc".to_vec(),
            },
        ]);
        let expected = tree_manifest(&base, MAX_ARCHIVE_BYTES).unwrap();
        assert!(expected.contains_key(ROOT));
        assert!(manifest_differences(&expected, &expected).is_empty());

        // Extra empty dir from the image is allowed.
        let mut with_dir = expected.clone();
        with_dir.insert(
            "cache".into(),
            super::ManifestEntry {
                kind: "dir".into(),
                mode: 0o755,
                uid: 0,
                gid: 0,
                content: String::new(),
            },
        );
        assert!(manifest_differences(&expected, &with_dir).is_empty());

        // Root owner/mode difference is reported as "the folder itself".
        let mut bad_root = expected.clone();
        bad_root.get_mut(ROOT).unwrap().mode = 0o755;
        assert_eq!(
            manifest_differences(&expected, &bad_root),
            vec!["the folder itself: owner or permissions differ"]
        );

        // Changed bytes, missing file, extra file.
        let mut bad_file = expected.clone();
        bad_file.get_mut("key").unwrap().content = "0000".into();
        bad_file.insert(
            "extra".into(),
            super::ManifestEntry {
                kind: "file".into(),
                mode: 0o644,
                uid: 0,
                gid: 0,
                content: "1111".into(),
            },
        );
        assert_eq!(
            manifest_differences(&expected, &bad_file),
            vec!["extra: not in the backup", "key: different content"]
        );
    }
}
