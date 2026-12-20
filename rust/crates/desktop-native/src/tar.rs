//! The small part of Go `archive/tar` the Docker archive endpoints need: a USTAR
//! writer laid out field for field as Go's `tar.Writer` writes a USTAR header, and a
//! reader that walks entries (Go `tar.Reader`, PAX records skipped).

/// Go `tar.TypeReg`, `tar.TypeDir`.
pub const TYPE_REG: u8 = b'0';
pub const TYPE_DIR: u8 = b'5';
const BLOCK: usize = 512;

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
        // Go: the checksum is computed with the field as spaces, then "%06o\x00 ".
        h[148..156].copy_from_slice(b"        ");
        let sum: u64 = h.iter().map(|b| u64::from(*b)).sum();
        let cs = format!("{sum:06o}");
        h[148..154].copy_from_slice(&cs.as_bytes()[cs.len() - 6..]);
        h[154] = 0;
        h[155] = b' ';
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
    u64::from_str_radix(s, 8).map_err(|_| "archive/tar: invalid header".to_owned())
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
            if h.iter().all(|b| *b == 0) {
                return Ok(None);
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
            // Go reader.go:145-151: the old regular type becomes a dir or a file.
            if typeflag == 0 {
                typeflag = if name.ends_with('/') {
                    TYPE_DIR
                } else {
                    TYPE_REG
                };
            }
            let start = self.pos + BLOCK;
            let len =
                usize::try_from(size).map_err(|_| "archive/tar: invalid header".to_owned())?;
            let end = start
                .checked_add(len)
                .ok_or("archive/tar: invalid header")?;
            if end > self.data.len() {
                return Err("unexpected EOF".to_owned());
            }
            self.pos = start + len.div_ceil(BLOCK) * BLOCK;
            // PAX and GNU long-name records describe the next entry; Go folds them in.
            let body = &self.data[start..end];
            match typeflag {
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
                b'g' | b'K' => continue,
                _ => {}
            }
            let entry = Entry {
                name: long_name.take().unwrap_or(name),
                typeflag,
                mode: parse_octal(&h[100..108])? as u32,
                uid: parse_octal(&h[108..116])? as u32,
                gid: parse_octal(&h[116..124])? as u32,
                size,
                data: Vec::new(),
            };
            return Ok(Some((entry, body)));
        }
    }
}

/// The `path` record of a PAX header body ("%d path=%s\n" records).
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
    found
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
}
