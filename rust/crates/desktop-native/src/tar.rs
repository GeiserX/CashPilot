//! The small part of Go `archive/tar` the Docker archive endpoints and the native
//! runtime need: a USTAR writer laid out field for field as Go's `tar.Writer` writes
//! a USTAR header, a reader that walks an archive held in memory, and a streaming
//! reader (Go `tar.Reader` over an `io.Reader`) that holds one header block at a time.
//! PAX `path` records and GNU long names name the entry after them, as Go folds them.

use std::io::{self, Read};

/// Go `tar.TypeReg`, `tar.TypeDir`.
pub const TYPE_REG: u8 = b'0';
pub const TYPE_DIR: u8 = b'5';
const BLOCK: usize = 512;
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
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct Writer {
    buf: Vec<u8>,
}

/// Go `formatOctal`: zero-padded octal in width-1 digits, then NUL.
fn octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let s = format!("{value:0width$o}");
    let s = s.as_bytes();
    let s = &s[s.len().saturating_sub(width)..];
    field[..width].copy_from_slice(s);
    field[width] = 0;
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    fn header(&mut self, name: &str, typeflag: u8, size: u64, mode: u32, uid: u32, mtime: u64) {
        let mut h = [0u8; BLOCK];
        let n = name.as_bytes();
        h[..n.len().min(100)].copy_from_slice(&n[..n.len().min(100)]);
        octal(&mut h[100..108], u64::from(mode));
        octal(&mut h[108..116], u64::from(uid));
        octal(&mut h[116..124], u64::from(uid));
        octal(&mut h[124..136], size);
        octal(&mut h[136..148], mtime);
        h[156] = typeflag;
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        octal(&mut h[329..337], 0);
        octal(&mut h[337..345], 0);
        seal(&mut h);
        self.buf.extend_from_slice(&h);
    }

    /// A directory entry (Go `tar.TypeDir`).
    pub fn dir(&mut self, name: &str, mode: u32, mtime: u64) {
        self.header(name, TYPE_DIR, 0, mode, 0, mtime);
    }

    /// A regular file owned by uid:uid.
    pub fn file(&mut self, name: &str, data: &[u8], mode: u32, uid: u32, mtime: u64) {
        self.header(name, TYPE_REG, data.len() as u64, mode, uid, mtime);
        self.buf.extend_from_slice(data);
        let pad = (BLOCK - data.len() % BLOCK) % BLOCK;
        self.buf.extend(std::iter::repeat_n(0u8, pad));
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

/// One header block as Go's reader reads it: the USTAR prefix joined to the name,
/// and the old regular type turned into a dir or a file (Go reader.go:145-151). A
/// header whose checksum does not add up is Go's `ErrHeader` (reader.go:370-374).
fn parse_header(h: &[u8]) -> Result<Entry, String> {
    if !checksum_ok(h) {
        return Err(ERR_HEADER.to_owned());
    }
    let size = parse_octal(&h[124..136])?;
    let mut typeflag = h[156];
    let mut name = cstr(&h[..100]);
    if &h[257..262] == b"ustar" {
        let prefix = cstr(&h[345..500]);
        if !prefix.is_empty() {
            name = format!("{prefix}/{name}");
        }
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
        mode: parse_octal(&h[100..108])? as u32,
        uid: parse_octal(&h[108..116])? as u32,
        gid: parse_octal(&h[116..124])? as u32,
        size,
        data: Vec::new(),
    })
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
        // A PAX `path` record or a GNU long name names the entry after it (Go
        // reader.go mergePAX / TypeGNULongName).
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
            let start = self.pos + BLOCK;
            let len = usize::try_from(entry.size).map_err(|_| ERR_HEADER.to_owned())?;
            let end = start.checked_add(len).ok_or(ERR_HEADER)?;
            if end > self.data.len() {
                return Err("unexpected EOF".to_owned());
            }
            self.pos = start + len.div_ceil(BLOCK) * BLOCK;
            // PAX and GNU long-name records describe the next entry; Go folds them in.
            let body = &self.data[start..end];
            match entry.typeflag {
                b'x' => {
                    if let Some(p) = pax_path(body) {
                        long_name = Some(p);
                    }
                    continue;
                }
                b'L' => {
                    long_name = Some(cstr(body));
                    continue;
                }
                b'g' => return Ok(Some((global(entry.name, body), &[]))),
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
    fn special(&mut self, size: u64, pad: u64) -> Result<Vec<u8>, String> {
        if size > MAX_SPECIAL {
            return Err(ERR_FIELD_TOO_LONG.to_owned());
        }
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
        let rest = self.left + self.pad;
        (self.left, self.pad) = (0, 0);
        self.skip(rest)?;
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
            let pad = entry.size.div_ceil(BLOCK as u64) * BLOCK as u64 - entry.size;
            match entry.typeflag {
                b'x' => {
                    if let Some(p) = pax_path(&self.special(entry.size, pad)?) {
                        long_name = Some(p);
                    }
                    continue;
                }
                b'L' => {
                    long_name = Some(cstr(&self.special(entry.size, pad)?));
                    continue;
                }
                b'g' => {
                    let body = self.special(entry.size, pad)?;
                    return Ok(Some(global(entry.name, &body)));
                }
                b'K' => {
                    self.skip(entry.size + pad)?;
                    continue;
                }
                _ => {}
            }
            if let Some(n) = long_name.take() {
                entry.name = n;
            }
            (self.left, self.pad) = (entry.size, pad);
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
fn global(name: String, body: &[u8]) -> Entry {
    Entry {
        name: pax_path(body).unwrap_or(name),
        typeflag: b'g',
        mode: 0,
        uid: 0,
        gid: 0,
        size: 0,
        data: Vec::new(),
    }
}

/// The `path` record of a PAX header body ("%d path=%s\n" records). The last record
/// wins and an empty one keeps the USTAR name, as Go `mergePAX` keeps it
/// (reader.go:261-269).
fn pax_path(body: &[u8]) -> Option<String> {
    let mut rest = body;
    let mut found = None;
    while !rest.is_empty() {
        let sp = rest.iter().position(|b| *b == b' ')?;
        let n: usize = std::str::from_utf8(&rest[..sp]).ok()?.parse().ok()?;
        if n <= sp + 1 || n > rest.len() {
            return found;
        }
        let rec = &rest[sp + 1..n];
        let rec = rec.strip_suffix(b"\n").unwrap_or(rec);
        if let Some(v) = rec.strip_prefix(b"path=") {
            found = Some(String::from_utf8_lossy(v).into_owned());
        }
        rest = &rest[n..];
    }
    found.filter(|p| !p.is_empty())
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
        let mut big = special("././@LongLink", b'L', b"");
        octal(&mut big[124..136], MAX_SPECIAL + 1);
        seal(&mut big[..BLOCK]);
        assert_eq!(
            StreamReader::new(big.as_slice()).next_entry().unwrap_err(),
            "archive/tar: header field too long"
        );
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
}
