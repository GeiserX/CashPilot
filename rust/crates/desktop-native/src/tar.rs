//! The small part of Go `archive/tar` the Docker archive endpoints and the native
//! runtime need: a writer laid out field for field as Go's `tar.Writer` writes a USTAR
//! header, or a PAX one when a name or a number does not fit USTAR; a reader that walks
//! an archive held in memory; and a streaming reader (Go `tar.Reader` over an
//! `io.Reader`) that holds one header block at a time.
//! PAX `path`, `uid`, `gid` and `size` records and GNU long names describe the entry
//! after them, as Go folds them.

use std::io::{self, Read};

/// Go `tar.TypeReg`, `tar.TypeDir`.
pub const TYPE_REG: u8 = b'0';
pub const TYPE_DIR: u8 = b'5';
const BLOCK: usize = 512;
const NAME_SIZE: usize = 100;
const PREFIX_SIZE: usize = 155;
/// Go `maxSpecialFileSize`: a PAX or GNU long-name record larger than this is refused.
const MAX_SPECIAL: u64 = 1 << 20;
const ERR_HEADER: &str = "archive/tar: invalid tar header";
const ERR_FIELD_TOO_LONG: &str = "archive/tar: header field too long";
const ERR_UNEXPECTED_EOF: &str = "unexpected EOF";

/// One entry read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub typeflag: u8,
    pub mode: u32,
    pub uid: i64,
    pub gid: i64,
    pub size: u64,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct Writer {
    buf: Vec<u8>,
}

/// Go `fitsInOctal`: `value` fits a field of `width` bytes, its NUL included.
fn fits_octal(width: usize, value: u64) -> bool {
    value < 1 << ((width - 1) * 3)
}

/// Go `formatOctal`: zero-padded octal in width-1 digits, then NUL. A value that does
/// not fit is written as zero: its PAX record holds it.
fn octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let value = if fits_octal(field.len(), value) {
        value
    } else {
        0
    };
    field[..width].copy_from_slice(format!("{value:0width$o}").as_bytes());
    field[width] = 0;
}

/// Go `splitUSTARPath` (writer.go): an ASCII path too long for the name field, as its
/// USTAR prefix and name, when a slash falls where both fit.
fn split_ustar(name: &str) -> Option<(&str, &str)> {
    let mut len = name.len();
    if len <= NAME_SIZE || !is_ascii(name) {
        return None;
    }
    if len > PREFIX_SIZE + 1 {
        len = PREFIX_SIZE + 1;
    } else if name.ends_with('/') {
        len -= 1;
    }
    let i = name[..len].rfind('/')?;
    let (prefix, rest) = (&name[..i], &name[i + 1..]);
    (i > 0 && !rest.is_empty() && rest.len() <= NAME_SIZE).then_some((prefix, rest))
}

/// Go `isASCII`: a NUL is not.
fn is_ascii(s: &str) -> bool {
    s.bytes().all(|b| b != 0 && b.is_ascii())
}

/// Go `toASCII`: the bytes a USTAR field may hold.
fn to_ascii(s: &str) -> Vec<u8> {
    s.bytes().filter(|b| *b != 0 && b.is_ascii()).collect()
}

/// Go `formatPAXRecord`: "<length> key=value\n", the length counting itself.
fn pax_record(key: &str, value: &str) -> String {
    let rest = key.len() + value.len() + 3;
    let mut size = rest + rest.to_string().len();
    if size.to_string().len() + rest != size {
        size = rest + size.to_string().len();
    }
    format!("{size} {key}={value}\n")
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Go `WriteHeader` (writer.go): USTAR when every field fits, else the PAX
    /// records of what does not and a header that carries the rest. `mode` is
    /// permission bits, which always fit.
    fn header(&mut self, name: &str, typeflag: u8, size: u64, mode: u32, uid: u32, mtime: u64) {
        let uid = u64::from(uid);
        let numbers = [u64::from(mode), uid, uid, size, mtime];
        let long = name.len() > NAME_SIZE || !is_ascii(name);
        let split = split_ustar(name);
        let (id_fits, size_fits, mtime_fits) = (
            fits_octal(8, uid),
            fits_octal(12, size),
            fits_octal(12, mtime),
        );
        if (!long || split.is_some()) && id_fits && size_fits && mtime_fits {
            let (prefix, name) = split.unwrap_or(("", name));
            self.block(name.as_bytes(), prefix.as_bytes(), typeflag, numbers, true);
            return;
        }
        // Go sorts the records by key.
        let records: String = [
            (!id_fits).then(|| pax_record("gid", &uid.to_string())),
            (!mtime_fits).then(|| pax_record("mtime", &mtime.to_string())),
            long.then(|| pax_record("path", name)),
            (!size_fits).then(|| pax_record("size", &size.to_string())),
            (!id_fits).then(|| pax_record("uid", &uid.to_string())),
        ]
        .into_iter()
        .flatten()
        .collect();
        // Go writePAXHeader and writeRawFile: the records are a file of type 'x'.
        let (dir, file) = name.split_at(name.rfind('/').map_or(0, |i| i + 1));
        let mut pax = to_ascii(&crate::seedfile::path_clean(&format!(
            "{dir}PaxHeaders.0/{file}"
        )));
        pax.truncate(NAME_SIZE);
        while pax.last() == Some(&b'/') {
            pax.pop();
        }
        self.block(&pax, b"", b'x', [0, 0, 0, records.len() as u64, 0], false);
        self.body(records.as_bytes());
        let mut short = to_ascii(name);
        if short.len() > NAME_SIZE {
            // Go formatString: a cut name must not end in a slash and read as a folder.
            short.truncate(NAME_SIZE);
            while short.last() == Some(&b'/') {
                short.pop();
            }
        }
        self.block(&short, b"", typeflag, numbers, true);
    }

    /// One header block; `numbers` are the mode, uid, gid, size and mtime.
    fn block(&mut self, name: &[u8], prefix: &[u8], typeflag: u8, numbers: [u64; 5], dev: bool) {
        let mut h = [0u8; BLOCK];
        h[..name.len()].copy_from_slice(name);
        for (field, n) in [100..108, 108..116, 116..124, 124..136, 136..148]
            .into_iter()
            .zip(numbers)
        {
            octal(&mut h[field], n);
        }
        h[156] = typeflag;
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        if dev {
            octal(&mut h[329..337], 0);
            octal(&mut h[337..345], 0);
        }
        h[345..345 + prefix.len()].copy_from_slice(prefix);
        seal(&mut h);
        self.buf.extend_from_slice(&h);
    }

    /// An entry's bytes, padded to a whole block.
    fn body(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
        let pad = (BLOCK - data.len() % BLOCK) % BLOCK;
        self.buf.extend(std::iter::repeat_n(0u8, pad));
    }

    /// A directory entry (Go `tar.TypeDir`).
    pub fn dir(&mut self, name: &str, mode: u32, mtime: u64) {
        self.header(name, TYPE_DIR, 0, mode, 0, mtime);
    }

    /// A regular file owned by uid:uid.
    pub fn file(&mut self, name: &str, data: &[u8], mode: u32, uid: u32, mtime: u64) {
        self.header(name, TYPE_REG, data.len() as u64, mode, uid, mtime);
        self.body(data);
    }

    /// Go `tw.Close`: two zero blocks.
    pub fn finish(mut self) -> Vec<u8> {
        self.buf.extend(std::iter::repeat_n(0u8, BLOCK * 2));
        self.buf
    }
}

/// Go `block.computeChecksum` (format.go:237-246): the unsigned and the signed sum of
/// the header, the checksum field counted as eight spaces.
fn checksums(h: &[u8]) -> (i64, i64) {
    let (mut unsigned, mut signed) = (0i64, 0i64);
    for (i, b) in h[..BLOCK].iter().enumerate() {
        let b = if (148..156).contains(&i) { b' ' } else { *b };
        unsigned += i64::from(b);
        signed += i64::from(b as i8);
    }
    (unsigned, signed)
}

/// Go `tar.Writer` writes the checksum as "%06o\x00 " over the sum taken with the
/// field as spaces (format.go:226-230, `block.setFormat`).
pub(crate) fn seal(h: &mut [u8]) {
    let (sum, _) = checksums(h);
    let cs = format!("{sum:06o}");
    h[148..154].copy_from_slice(&cs.as_bytes()[cs.len() - 6..]);
    h[154] = 0;
    h[155] = b' ';
}

/// Go `block.getFormat` (format.go:178-185): the stored checksum must be the unsigned
/// or the signed sum; a field Go's `parseOctal` cannot read fails it too.
fn checksum_ok(h: &[u8]) -> bool {
    // Go `parser.parseOctal`: trim spaces and NULs at both ends, cut at a NUL, base 8.
    let f = &h[148..156];
    let kept = |b: &u8| *b != b' ' && *b != 0;
    let f = match (f.iter().position(kept), f.iter().rposition(kept)) {
        (Some(a), Some(z)) => &f[a..=z],
        _ => &f[..0],
    };
    let f = &f[..f.iter().position(|b| *b == 0).unwrap_or(f.len())];
    if !f.iter().all(|b| (b'0'..=b'7').contains(b)) {
        return false;
    }
    // Eight octal digits at most, so this never overflows.
    let value = f.iter().fold(0i64, |v, b| v * 8 + i64::from(b - b'0'));
    let (unsigned, signed) = checksums(h);
    value == unsigned || value == signed
}

fn parse_octal(field: &[u8]) -> Result<u64, String> {
    let s: String = field
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| *b as char)
        .collect::<String>();
    let s = s.trim();
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| ERR_HEADER.to_owned())
}

/// Go `parseNumeric` (strconv.go): octal, or base-256 when the first bit is set (big
/// endian two's complement, the second bit its sign).
fn parse_numeric(field: &[u8]) -> Result<i64, String> {
    if field[0] & 0x80 == 0 {
        return Ok(parse_octal(field)? as i64);
    }
    let inv = if field[0] & 0x40 != 0 { 0xff } else { 0 };
    let mut x = 0u64;
    for (i, b) in field.iter().enumerate() {
        let b = (b ^ inv) & if i == 0 { 0x7f } else { 0xff };
        if x >> 56 != 0 {
            return Err(ERR_HEADER.to_owned());
        }
        x = x << 8 | u64::from(b);
    }
    let x = i64::try_from(x).map_err(|_| ERR_HEADER)?;
    Ok(if inv == 0 { x } else { !x })
}

/// Go `handleRegularFile`: a negative size is `ErrHeader`.
fn size_of(n: i64) -> Result<u64, String> {
    u64::try_from(n).map_err(|_| ERR_HEADER.to_owned())
}

/// Go `isHeaderOnlyType`: links, devices, folders and pipes have no bytes after their
/// header, whatever size they state.
fn body_size(e: &Entry) -> u64 {
    if matches!(e.typeflag, b'1'..=b'6') {
        0
    } else {
        e.size
    }
}

/// One header block as Go's reader reads it: the USTAR prefix joined to the name,
/// and the old regular type turned into a dir or a file (Go reader.go:145-151). A
/// header whose checksum does not add up is Go's `ErrHeader` (reader.go:370-374).
fn parse_header(h: &[u8]) -> Result<Entry, String> {
    if !checksum_ok(h) {
        return Err(ERR_HEADER.to_owned());
    }
    let size = size_of(parse_numeric(&h[124..136])?)?;
    let mut typeflag = h[156];
    let mut name = cstr(&h[..100]);
    let prefix = prefix_of(h);
    if !prefix.is_empty() {
        name = format!("{prefix}/{name}");
    }
    if typeflag == 0 {
        typeflag = if name.ends_with('/') {
            TYPE_DIR
        } else {
            TYPE_REG
        };
    }
    Ok(Entry {
        name,
        typeflag,
        mode: parse_numeric(&h[100..108])? as u32,
        uid: parse_numeric(&h[108..116])?,
        gid: parse_numeric(&h[116..124])?,
        size,
        data: Vec::new(),
    })
}

/// The path prefix in Go's `readHeader`, by the format Go's `getFormat` finds. A GNU
/// header has its access and change times there instead; Go before 1.8 wrote a prefix
/// into such headers, so one whose times do not parse is read as that, if ASCII.
fn prefix_of(h: &[u8]) -> String {
    match &h[257..265] {
        [b'u', b's', b't', b'a', b'r', 0, ..] if &h[508..512] == b"tar\0" => cstr(&h[345..476]),
        [b'u', b's', b't', b'a', b'r', 0, ..] => cstr(&h[345..500]),
        b"ustar  \0" => {
            let time = |f: &[u8]| f[0] == 0 || parse_numeric(f).is_ok();
            if time(&h[345..357]) && time(&h[357..369]) {
                return String::new();
            }
            let prefix = cstr(&h[345..500]);
            if is_ascii(&prefix) {
                prefix
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

/// Walks a tar stream; `next` answers `Ok(None)` at the end (Go `io.EOF`). Each data
/// read is bounded by `max_entry`: a larger regular file is an error before its bytes
/// are copied.
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// The next header and the slice of its data.
    pub fn next_entry(&mut self) -> Result<Option<(Entry, &'a [u8])>, String> {
        // PAX records or a GNU long name describe the entry after them (Go
        // reader.go mergePAX / TypeGNULongName).
        let mut pax = Pax::default();
        let mut long_name: Option<String> = None;
        loop {
            if self.pos + BLOCK > self.data.len() {
                // A stream that ends without its zero blocks ends here, as Go reads EOF.
                return if self.pos >= self.data.len() {
                    Ok(None)
                } else {
                    Err("unexpected EOF".to_owned())
                };
            }
            let h = &self.data[self.pos..self.pos + BLOCK];
            if is_zero(h) {
                // Go readHeader (reader.go:356-368): the block after a zero block is
                // the end, another zero block, or a header out of place.
                let next = &self.data[self.pos + BLOCK..];
                return match next.get(..BLOCK) {
                    _ if next.is_empty() => Ok(None),
                    None => Err(eof()),
                    Some(b) if is_zero(b) => Ok(None),
                    Some(_) => Err(ERR_HEADER.to_owned()),
                };
            }
            let mut entry = parse_header(h)?;
            if !matches!(entry.typeflag, b'x' | b'g' | b'L' | b'K') {
                std::mem::take(&mut pax).merge(&mut entry)?;
            }
            let start = self.pos + BLOCK;
            let len = usize::try_from(body_size(&entry)).map_err(|_| ERR_HEADER.to_owned())?;
            let end = start.checked_add(len).ok_or(ERR_HEADER)?;
            if end > self.data.len() {
                return Err("unexpected EOF".to_owned());
            }
            self.pos = start + len.div_ceil(BLOCK) * BLOCK;
            // PAX and GNU long-name records describe the next entry; Go folds them in.
            let body = &self.data[start..end];
            match entry.typeflag {
                b'x' => {
                    pax = Pax::parse(body)?;
                    continue;
                }
                b'L' => {
                    long_name = Some(cstr(body));
                    continue;
                }
                b'g' => return Ok(Some((global(entry.name, body)?, &[]))),
                b'K' => continue,
                _ => {}
            }
            if let Some(n) = long_name.take() {
                entry.name = n;
            }
            return Ok(Some((entry, body)));
        }
    }
}

/// Go `tar.NewReader(r)`: walks a tar stream one header at a time. The entry's bytes
/// are read through `Read` on this reader and are never held whole; the next
/// `next_entry` skips what was not read. Errors are Go's texts.
pub struct StreamReader<R: Read> {
    r: R,
    /// Bytes of the current entry not read yet.
    left: u64,
    /// The padding after the current entry, to its block boundary.
    pad: u64,
}

/// Takes `n` bytes from the budget before they are read.
fn charge(budget: &mut i64, n: u64) -> Result<(), String> {
    *budget = budget.saturating_sub(i64::try_from(n).unwrap_or(i64::MAX));
    if *budget < 0 {
        return Err("the archive is larger than its reader allows".to_owned());
    }
    Ok(())
}

fn eof() -> String {
    ERR_UNEXPECTED_EOF.to_owned()
}

impl<R: Read> StreamReader<R> {
    pub fn new(r: R) -> Self {
        Self { r, left: 0, pad: 0 }
    }

    fn skip(&mut self, n: u64) -> Result<(), String> {
        let got =
            io::copy(&mut (&mut self.r).take(n), &mut io::sink()).map_err(|e| e.to_string())?;
        if got < n { Err(eof()) } else { Ok(()) }
    }

    /// One whole block, or `false` at a clean end of the stream.
    fn read_block(&mut self, b: &mut [u8; BLOCK]) -> Result<bool, String> {
        let mut n = 0;
        while n < BLOCK {
            match self.r.read(&mut b[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        match n {
            0 => Ok(false),
            BLOCK => Ok(true),
            _ => Err(eof()),
        }
    }

    /// A PAX or GNU long-name record's body, bounded as Go bounds it.
    fn special(&mut self, size: u64, pad: u64, budget: &mut i64) -> Result<Vec<u8>, String> {
        if size > MAX_SPECIAL {
            return Err(ERR_FIELD_TOO_LONG.to_owned());
        }
        charge(budget, size)?;
        let mut body = Vec::with_capacity(size as usize);
        (&mut self.r)
            .take(size)
            .read_to_end(&mut body)
            .map_err(|e| e.to_string())?;
        if (body.len() as u64) < size {
            return Err(eof());
        }
        self.skip(pad)?;
        Ok(body)
    }

    /// The next header (Go `Next`); `Ok(None)` at the end (Go `io.EOF`).
    pub fn next_entry(&mut self) -> Result<Option<Entry>, String> {
        let mut unlimited = i64::MAX;
        self.next_within(&mut unlimited)
    }

    /// [`next_entry`](Self::next_entry), taking from `budget` the entry bytes left
    /// unread and the records read on the way. It stops before it reads past the budget,
    /// which is then negative.
    pub fn next_within(&mut self, budget: &mut i64) -> Result<Option<Entry>, String> {
        charge(budget, self.left)?;
        let rest = self.left + self.pad;
        (self.left, self.pad) = (0, 0);
        self.skip(rest)?;
        let mut pax = Pax::default();
        let mut long_name: Option<String> = None;
        loop {
            let mut h = [0u8; BLOCK];
            if !self.read_block(&mut h)? {
                return Ok(None);
            }
            if is_zero(&h) {
                // Go readHeader (reader.go:356-368), as in `Reader::next_entry`.
                return match self.read_block(&mut h)? {
                    false => Ok(None),
                    true if is_zero(&h) => Ok(None),
                    true => Err(ERR_HEADER.to_owned()),
                };
            }
            let mut entry = parse_header(&h)?;
            if !matches!(entry.typeflag, b'x' | b'g' | b'L' | b'K') {
                std::mem::take(&mut pax).merge(&mut entry)?;
            }
            let size = body_size(&entry);
            let pad = size.div_ceil(BLOCK as u64) * BLOCK as u64 - size;
            match entry.typeflag {
                b'x' => {
                    pax = Pax::parse(&self.special(entry.size, pad, budget)?)?;
                    continue;
                }
                b'L' => {
                    long_name = Some(cstr(&self.special(entry.size, pad, budget)?));
                    continue;
                }
                b'g' => {
                    let body = self.special(entry.size, pad, budget)?;
                    return Ok(Some(global(entry.name, &body)?));
                }
                b'K' => {
                    // Go reads it as it reads a long name, within the same bound.
                    self.special(entry.size, pad, budget)?;
                    continue;
                }
                _ => {}
            }
            if let Some(n) = long_name.take() {
                entry.name = n;
            }
            (self.left, self.pad) = (size, pad);
            return Ok(Some(entry));
        }
    }
}

/// The current entry's bytes; a stream that ends inside them is Go's
/// `io.ErrUnexpectedEOF`.
impl<R: Read> Read for StreamReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 || buf.is_empty() {
            return Ok(0);
        }
        let max = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.r.read(&mut buf[..max])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                ERR_UNEXPECTED_EOF,
            ));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

fn is_zero(b: &[u8]) -> bool {
    b.iter().all(|b| *b == 0)
}

/// Go reader.go:98-114: a global PAX header is its own entry, of type 'g', named by its
/// own `path` record, and it changes nothing about the entries after it. Go's header
/// carries no size or mode, and its body was read as the records.
fn global(name: String, body: &[u8]) -> Result<Entry, String> {
    Ok(Entry {
        name: Pax::parse(body)?.path.unwrap_or(name),
        typeflag: b'g',
        mode: 0,
        uid: 0,
        gid: 0,
        size: 0,
        data: Vec::new(),
    })
}

/// The records of a PAX header body this port reads. The last of a key wins, and an
/// empty value keeps the header's own, as Go `mergePAX` keeps it.
#[derive(Default)]
struct Pax {
    path: Option<String>,
    uid: Option<String>,
    gid: Option<String>,
    size: Option<String>,
}

impl Pax {
    /// Go `parsePAX` and `parsePAXRecord`: "<length> key=value\n" records; one that is
    /// not is `ErrHeader`.
    fn parse(body: &[u8]) -> Result<Self, String> {
        let mut out = Self::default();
        let mut rest = body;
        while !rest.is_empty() {
            let (key, value, next) = Self::record(rest).ok_or(ERR_HEADER)?;
            let slot = match key {
                b"path" => &mut out.path,
                b"uid" => &mut out.uid,
                b"gid" => &mut out.gid,
                b"size" => &mut out.size,
                _ => {
                    rest = next;
                    continue;
                }
            };
            *slot = Some(String::from_utf8_lossy(value).into_owned()).filter(|v| !v.is_empty());
            rest = next;
        }
        Ok(out)
    }

    /// The first record's key and value, and what follows it.
    fn record(s: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
        let sp = s.iter().position(|b| *b == b' ')?;
        let n: usize = std::str::from_utf8(&s[..sp]).ok()?.parse().ok()?;
        if n < 5 || n <= sp + 1 || n > s.len() {
            return None;
        }
        let rec = s[sp + 1..n].strip_suffix(b"\n")?;
        let eq = rec.iter().position(|b| *b == b'=')?;
        let (key, value) = (&rec[..eq], &rec[eq + 1..]);
        // Go validPAXRecord: a NUL is refused in a name's value, and in any other key.
        let checked = match key {
            b"path" | b"linkpath" | b"uname" | b"gname" => value,
            _ => key,
        };
        (!key.is_empty() && !checked.contains(&0)).then_some((key, value, &s[n..]))
    }

    /// Go `mergePAX`: a number that does not parse is `ErrHeader`.
    fn merge(self, entry: &mut Entry) -> Result<(), String> {
        let number = |v: String| v.parse::<i64>().map_err(|_| ERR_HEADER.to_owned());
        if let Some(v) = self.path {
            entry.name = v;
        }
        if let Some(v) = self.uid {
            entry.uid = number(v)?;
        }
        if let Some(v) = self.gid {
            entry.gid = number(v)?;
        }
        if let Some(v) = self.size {
            entry.size = size_of(number(v)?)?;
        }
        Ok(())
    }
}

/// Every entry of `data` with its bytes.
pub fn read_all(data: &[u8]) -> Result<Vec<Entry>, String> {
    let mut r = Reader::new(data);
    let mut out = Vec::new();
    while let Some((mut e, bytes)) = r.next_entry()? {
        e.data = bytes.to_vec();
        out.push(e);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The header Go's tar.Writer writes for this file (USTAR, empty uname/gname).
    #[test]
    fn header_fields_are_gos() {
        let mut w = Writer::new();
        w.file("hostd.yml", b"a: b\n", 0o600, 0, 0o14_000_000_000);
        let out = w.finish();
        assert_eq!(out.len(), 512 * 4);
        assert_eq!(&out[0..9], b"hostd.yml");
        assert_eq!(&out[100..108], b"0000600\0");
        assert_eq!(&out[108..116], b"0000000\0");
        assert_eq!(&out[124..136], b"00000000005\0");
        assert_eq!(&out[136..148], b"14000000000\0");
        assert_eq!(out[156], b'0');
        assert_eq!(&out[257..265], b"ustar\x0000");
        assert_eq!(&out[329..345], b"0000000\x000000000\x00");
        let sum: u64 = out[..512]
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
        assert_eq!(&out[148..156], format!("{sum:06o}\0 ").as_bytes());
        assert_eq!(&out[512..517], b"a: b\n");
        let back = read_all(&out).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].data, b"a: b\n");
        assert_eq!(back[0].mode, 0o600);
    }

    fn special(name: &str, typeflag: u8, body: &[u8]) -> Vec<u8> {
        let mut w = Writer::new();
        w.header(name, typeflag, body.len() as u64, 0o644, 0, 0);
        w.buf.extend_from_slice(body);
        w.buf.extend(std::iter::repeat_n(
            0u8,
            (BLOCK - body.len() % BLOCK) % BLOCK,
        ));
        w.buf
    }

    // The streaming reader reads what the in-memory one reads: names folded from PAX
    // and GNU records, the bytes of each entry, and an entry left unread is skipped.
    #[test]
    fn the_stream_reader_matches_the_slice_reader() {
        let long = format!("{}/earner", "d".repeat(120));
        // A PAX record is "<length> path=<name>\n", the length counting itself.
        let rec = format!(" path={long}\n");
        let mut archive = special(
            "././@PaxHeader",
            b'x',
            format!("{}{rec}", rec.len() + 3).as_bytes(),
        );
        let mut w = Writer::new();
        w.file("short", b"skipped", 0o600, 0, 0);
        w.file("gnu-target", b"second", 0o755, 0, 0);
        w.dir("bin/", 0o755, 0);
        let rest = w.finish();
        // The PAX record names "short"; the GNU record names "gnu-target".
        archive.extend_from_slice(&rest[..1024]);
        archive.extend(special("././@LongLink", b'L', b"gnu/long-name\0"));
        archive.extend_from_slice(&rest[1024..]);
        let want = read_all(&archive).unwrap();
        assert_eq!(
            want.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            [long.as_str(), "gnu/long-name", "bin/"]
        );
        let mut r = StreamReader::new(archive.as_slice());
        let mut got = Vec::new();
        while let Some(mut e) = r.next_entry().unwrap() {
            if e.name != long {
                r.read_to_end(&mut e.data).unwrap();
            }
            got.push(e);
        }
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].name, long);
        assert!(got[0].data.is_empty(), "an entry left unread is skipped");
        assert_eq!(got[1..], want[1..]);
        // A stream cut inside an entry, or inside a header, is Go's unexpected EOF.
        let mut r = StreamReader::new(&rest[..515]);
        r.next_entry().unwrap().unwrap();
        assert_eq!(
            r.read_to_end(&mut Vec::new()).unwrap_err().to_string(),
            "unexpected EOF"
        );
        assert_eq!(
            StreamReader::new(&rest[..100]).next_entry().unwrap_err(),
            "unexpected EOF"
        );
        // An oversized special record is refused before it is read.
        for typeflag in *b"LKxg" {
            let mut big = special("././@LongLink", typeflag, b"");
            octal(&mut big[124..136], MAX_SPECIAL + 1);
            seal(&mut big[..BLOCK]);
            assert_eq!(
                StreamReader::new(big.as_slice()).next_entry().unwrap_err(),
                "archive/tar: header field too long"
            );
        }
    }

    /// Both readers over `data`: each entry as (name, typeflag, size, mode, bytes), or
    /// the error that stopped the walk.
    type Row = (String, u8, u64, u32, Vec<u8>);

    fn walk(data: &[u8]) -> [Result<Vec<Row>, String>; 2] {
        let row = |e: Entry, d: Vec<u8>| (e.name, e.typeflag, e.size, e.mode, d);
        let mut r = Reader::new(data);
        let mut slice = Vec::new();
        let slice = loop {
            match r.next_entry() {
                Ok(Some((e, d))) => slice.push(row(e, d.to_vec())),
                Ok(None) => break Ok(slice),
                Err(e) => break Err(e),
            }
        };
        let mut r = StreamReader::new(data);
        let mut stream = Vec::new();
        let stream = loop {
            match r.next_entry() {
                Ok(Some(e)) => {
                    let mut d = Vec::new();
                    r.read_to_end(&mut d).unwrap();
                    stream.push(row(e, d));
                }
                Ok(None) => break Ok(stream),
                Err(e) => break Err(e),
            }
        };
        [slice, stream]
    }

    fn one_file() -> Vec<u8> {
        let mut w = Writer::new();
        w.file("short", b"data", 0o600, 0, 0);
        w.finish()
    }

    // Go 1.26.4 `tar.Reader` on these bytes, run once to pin the answers: a header
    // whose checksum does not add up is ErrHeader, and so is a header after a single
    // zero block; one zero block and then the end of the stream is a clean end.
    #[test]
    fn a_corrupt_header_is_gos_invalid_tar_header() {
        let short = ("short".to_owned(), TYPE_REG, 4, 0o600, b"data".to_vec());
        let mut bad = one_file();
        bad[0] ^= 1;
        for got in walk(&bad) {
            assert_eq!(got.unwrap_err(), "archive/tar: invalid tar header");
        }
        let good = one_file();
        let mut stray = good[..1024].to_vec();
        stray.extend_from_slice(&[0; BLOCK]);
        stray.extend_from_slice(&good[..BLOCK]);
        for got in walk(&stray) {
            assert_eq!(got.unwrap_err(), "archive/tar: invalid tar header");
        }
        let mut one_zero = good[..1024].to_vec();
        one_zero.extend_from_slice(&[0; BLOCK]);
        for got in walk(&one_zero) {
            assert_eq!(got.unwrap(), std::slice::from_ref(&short));
        }
        // Go accepts the signed sum too (format.go:183), as old writers stored it.
        let mut high = one_file();
        high[0] = 0xe9;
        let (_, signed) = checksums(&high);
        high[148..156].copy_from_slice(format!("{signed:06o}\0 ").as_bytes());
        for got in walk(&high) {
            assert_eq!(got.unwrap()[0].4, b"data");
        }
    }

    // Go 1.26.4 on a 'g' record whose body is "20 path=global/name\n" and then the
    // file "short": the record comes back as its own entry, named by its path, of
    // type 'g' with no size, mode or bytes, and the file keeps its own name.
    #[test]
    fn a_global_pax_header_is_its_own_entry() {
        let rec = " path=global/name\n";
        let body = format!("{}{rec}", rec.len() + 2);
        assert_eq!(body, "20 path=global/name\n");
        let mut archive = special("pax_global_header", b'g', body.as_bytes());
        archive.extend(one_file());
        for got in walk(&archive) {
            assert_eq!(
                got.unwrap(),
                [
                    ("global/name".to_owned(), b'g', 0, 0, Vec::new()),
                    ("short".to_owned(), TYPE_REG, 4, 0o600, b"data".to_vec()),
                ]
            );
        }
        // An empty path keeps the header's own name (Go mergePAX).
        let mut empty = special("pax_global_header", b'g', b"8 path=\n");
        empty.extend(one_file());
        for got in walk(&empty) {
            assert_eq!(got.unwrap()[0].0, "pax_global_header");
        }
    }

    /// Go 1.26 `tar.Writer` for these headers (body "data", mode 0400, gid = uid), run
    /// once to pin its bytes: the archive's length and SHA-256.
    #[test]
    fn what_ustar_cannot_hold_is_written_as_go_writes_it() {
        use sha2::{Digest, Sha256};
        let env = "run/cashpilot-secret/env".to_owned();
        let slashed = |a: usize, b: usize| format!("{}/{}", "d".repeat(a), "f".repeat(b));
        for (name, uid, mtime, len, want) in [
            (
                "hostd.yml".to_owned(),
                0,
                1_700_000_000,
                2048,
                "e406694e7dbcad7e7830f18aec601f39be798c2c65c0295096f4be5ddbbe6447",
            ),
            (
                "a".repeat(100),
                0,
                1_700_000_000,
                2048,
                "1d9eedccd56ed8824a4944cc980513b389a02217988f02b7c50e9d2ab25d207b",
            ),
            (
                "a".repeat(101),
                0,
                1_700_000_000,
                3072,
                "8f2018fcb2c82fb1b67c9a0ad2c7d41b18b8c1133ee4feb29d990cdeaa39ec9a",
            ),
            (
                slashed(60, 60),
                0,
                1_700_000_000,
                2048,
                "bbb420debd7f5d0b348d238e3d2de373d2c90642b1e5dc5af27e2ede8dc8f304",
            ),
            (
                "cl\u{e9}.yml".to_owned(),
                0,
                1_700_000_000,
                3072,
                "3180eeae7da163f0afd9af558eb51b1b43d0cda78636ce2991de0c4fa16b119d",
            ),
            (
                env.clone(),
                2_097_151,
                1_700_000_000,
                2048,
                "0ac90c83bcdc85ca99042ffb13aa8e41ffdfae90c1f956280a6941915bbeac6a",
            ),
            (
                env.clone(),
                2_097_152,
                1_700_000_000,
                3072,
                "a2f288e440392d3eca4f03b2d02ccc0ca7d82b9e2944f0f366d67db200d252c6",
            ),
            (
                env,
                1_000_000_000,
                1_700_000_000,
                3072,
                "2098b3ac5742ae1b78a2f4de163825e326e14fc9fc2a8f4e46c80602d8505bad",
            ),
            (
                "x".to_owned(),
                0,
                1 << 33,
                3072,
                "8cf4d91dcbbe76c0e0b06ab2772a870417bc86c7d9901d85ef3579f7cf2b213b",
            ),
            (
                slashed(50, 110),
                u32::MAX,
                1 << 33,
                3072,
                "4cd02578e80502c77315be441aaecac725994536fbfe2297e97312a5ae08cbcd",
            ),
        ] {
            let mut w = Writer::new();
            w.file(&name, b"data", 0o400, uid, mtime);
            let got = w.finish();
            // Both readers give the same name and numbers back.
            let mut r = StreamReader::new(got.as_slice());
            let e = r.next_entry().unwrap().unwrap();
            let all = read_all(&got).unwrap();
            assert_eq!(all.len(), 1, "{name}");
            for e in [&e, &all[0]] {
                assert_eq!(
                    (e.name.as_str(), e.uid, e.gid, e.size, e.mode),
                    (name.as_str(), i64::from(uid), i64::from(uid), 4, 0o400)
                );
            }
            assert_eq!(all[0].data, b"data");
            assert_eq!(got.len(), len, "{name}");
            let sum: String = Sha256::digest(&got)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(sum, want, "{name} {uid} {mtime}");
        }
    }

    /// One file "short" whose header block `change` edits, after the PAX `records`.
    fn edited(records: &str, change: impl FnOnce(&mut [u8])) -> Vec<u8> {
        let mut file = one_file();
        change(&mut file[..BLOCK]);
        seal(&mut file[..BLOCK]);
        let mut out = Vec::new();
        if !records.is_empty() {
            out = special("PaxHeaders.0/short", b'x', records.as_bytes());
        }
        out.extend(file);
        out
    }

    // Go reads a number as base-256 when its first bit is set (parseNumeric), and a
    // PAX record in its place (mergePAX), the size of the bytes that follow included.
    #[test]
    fn large_numbers_are_read_in_both_forms() {
        let both = |data: &[u8]| {
            let slice = Reader::new(data).next_entry().map(|e| e.unwrap().0);
            let stream = StreamReader::new(data).next_entry().map(Option::unwrap);
            assert_eq!(slice, stream);
            slice
        };
        let got = both(&edited("", |h| {
            h[108..116].copy_from_slice(&[0x80, 0, 0, 0, 0x3b, 0x9a, 0xca, 0]);
            h[116..124].copy_from_slice(&[0xff; 8]);
            h[124..136].copy_from_slice(&[0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4]);
        }))
        .unwrap();
        assert_eq!((got.uid, got.gid, got.size), (1_000_000_000, -1, 4));
        let sized = edited("10 size=4\n18 uid=1000000000\n7 gid=\n", |h| {
            octal(&mut h[124..136], 0)
        });
        let got = both(&sized).unwrap();
        assert_eq!((got.uid, got.gid, got.size), (1_000_000_000, 0, 4));
        for got in walk(&sized) {
            assert_eq!(got.unwrap()[0].4, b"data", "the record sizes the bytes");
        }
        // A folder or a link that states a size still has no bytes after it.
        let linked = edited("10 size=4\n", |h| h[156] = b'1');
        let linked = [&linked[..3 * BLOCK], &one_file()].concat();
        for got in walk(&linked) {
            let got = got.unwrap();
            assert_eq!((got.len(), got[0].1), (2, b'1'));
            assert_eq!(
                (got[1].0.as_str(), got[1].4.as_slice()),
                ("short", &b"data"[..])
            );
        }
        let negative: fn(&mut [u8]) = |h| h[124..136].copy_from_slice(&[0xff; 12]);
        let overflow: fn(&mut [u8]) = |h| {
            h[124] = 0x80;
            h[125..136].copy_from_slice(&[0x7f; 11]);
        };
        let none: fn(&mut [u8]) = |_| {};
        for (records, change) in [
            ("", negative),
            ("", overflow),
            ("11 size=-1\n", none),
            ("9 uid=x1\n", none),
            ("99 uid=1\n", none),
            ("8 uid=12", none),
            ("not a record", none),
        ] {
            assert_eq!(
                both(&edited(records, change)).unwrap_err(),
                ERR_HEADER,
                "{records:?}"
            );
        }
    }

    // Go 1.26.12 `tar.Reader` on these headers, run once to pin the names. Only a USTAR
    // header has a prefix at 345, and a STAR one a shorter one; a GNU header has times.
    #[test]
    fn only_the_right_format_has_a_prefix() {
        let gnu: &[u8] = b"ustar  \0";
        let ustar: &[u8] = b"ustar\x0000";
        let time: &[u8] = b"14524770400\0";
        let times = [time, time].concat();
        let long = "p".repeat(155);
        let star = [&[b'p'; 131][..], &times].concat();
        for (what, magic, at345, trailer, want) in [
            ("GNU", gnu, &b""[..], &b""[..], "short".to_owned()),
            ("GNU access time", gnu, time, b"", "short".into()),
            ("GNU both times", gnu, &times, b"", "short".into()),
            (
                "GNU binary time",
                gnu,
                &[0x80, 0, 0, 0, 0, 0, 0, 0, 9, 9, 9, 9],
                b"",
                "short".into(),
            ),
            (
                "GNU before Go 1.8",
                gnu,
                b"dir/sub",
                b"",
                "dir/sub/short".into(),
            ),
            ("GNU, no text", gnu, b"d\xc3\xa9", b"", "short".into()),
            ("USTAR", ustar, b"dir", b"", "dir/short".into()),
            (
                "USTAR, digits",
                ustar,
                time,
                b"",
                "14524770400/short".into(),
            ),
            (
                "USTAR, full",
                ustar,
                long.as_bytes(),
                b"",
                format!("{long}/short"),
            ),
            (
                "STAR",
                ustar,
                &star,
                b"tar\0",
                format!("{}/short", "p".repeat(131)),
            ),
            ("GNU, no version", b"ustar 00", b"dir", b"", "short".into()),
            ("V7", b"\0\0\0\0\0\0\0\0", b"dir", b"", "short".into()),
        ] {
            let data = edited("", |h| {
                h[257..265].copy_from_slice(magic);
                h[345..345 + at345.len()].copy_from_slice(at345);
                h[508..508 + trailer.len()].copy_from_slice(trailer);
            });
            for got in walk(&data) {
                assert_eq!(got.unwrap()[0].0, want, "{what}");
            }
        }
    }
}
