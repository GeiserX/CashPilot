//! The files the Go roles write, byte for byte: `json.MarshalIndent(v, "",
//! "  ")` plus a newline, Go's HTML-safe string escapes, RFC 3339 times with
//! Go's trimmed nanoseconds and zero time, and the atomic write of
//! `internal/macvm/status.go:126-172`.

use crate::ctx::WallTime;
use chrono::{DateTime, Timelike};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

/// Go's zero `time.Time` as JSON.
pub const GO_ZERO_TIME: &str = "0001-01-01T00:00:00Z";

/// Go's `time.Time` in JSON: `None` is the zero time.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GoTime(pub Option<WallTime>);

impl GoTime {
    pub const ZERO: GoTime = GoTime(None);

    pub fn at(t: WallTime) -> Self {
        Self(Some(t))
    }

    pub fn is_zero(&self) -> bool {
        self.0.is_none()
    }

    /// Go's RFC 3339 with nanoseconds, trailing zeros trimmed, `Z` for UTC.
    pub fn format(&self) -> String {
        match self.0 {
            None => GO_ZERO_TIME.to_owned(),
            Some(t) => format_rfc3339_nano(&t),
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        if s == GO_ZERO_TIME {
            return Ok(Self::ZERO);
        }
        DateTime::parse_from_rfc3339(s)
            .map(|t| Self(Some(t)))
            .map_err(|e| format!("parsing time {s:?}: {e}"))
    }
}

/// Go's `time.RFC3339Nano` layout.
pub fn format_rfc3339_nano(t: &WallTime) -> String {
    let mut s = t.format("%Y-%m-%dT%H:%M:%S").to_string();
    let ns = t.nanosecond() % 1_000_000_000;
    if ns != 0 {
        let frac = format!("{ns:09}");
        s.push('.');
        s.push_str(frac.trim_end_matches('0'));
    }
    let off = t.offset().local_minus_utc();
    if off == 0 {
        s.push('Z');
    } else {
        let sign = if off < 0 { '-' } else { '+' };
        let a = off.abs();
        s.push_str(&format!("{sign}{:02}:{:02}", a / 3600, (a % 3600) / 60));
    }
    s
}

impl Serialize for GoTime {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.format())
    }
}

impl<'de> Deserialize<'de> for GoTime {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        GoTime::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// Go's `json.Marshal` escapes `<`, `>`, `&`, U+2028 and U+2029 in strings.
/// None of them can appear in JSON outside a string, so a plain replace over
/// serde's output gives Go's bytes.
pub fn go_escape(json: String) -> String {
    if !json.contains(['<', '>', '&', '\u{2028}', '\u{2029}']) {
        return json;
    }
    let mut out = String::with_capacity(json.len() + 16);
    for c in json.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

/// Go's `json.Marshal(v)`.
pub fn marshal<T: Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string(v)
        .map(go_escape)
        .map_err(|e| e.to_string())
}

/// Go's `json.MarshalIndent(v, "", "  ")`.
pub fn marshal_indent<T: Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string_pretty(v)
        .map(go_escape)
        .map_err(|e| e.to_string())
}

/// The text of an `io::Error` as Go prints the same `syscall.Errno`.
pub fn go_io_text(e: &io::Error) -> String {
    use io::ErrorKind::*;
    match e.kind() {
        NotFound => "no such file or directory".into(),
        PermissionDenied => "permission denied".into(),
        AlreadyExists => "file exists".into(),
        NotADirectory => "not a directory".into(),
        IsADirectory => "is a directory".into(),
        DirectoryNotEmpty => "directory not empty".into(),
        _ => {
            let s = e.to_string();
            match s.find(" (os error") {
                Some(i) => {
                    let mut t = s[..i].to_owned();
                    if let Some(f) = t.get_mut(0..1) {
                        f.make_ascii_lowercase();
                    }
                    t
                }
                None => s,
            }
        }
    }
}

/// Go's `*fs.PathError` text: `<op> <path>: <errno text>`.
pub fn path_err(op: &str, path: &Path, e: &io::Error) -> String {
    format!("{op} {}: {}", path.display(), go_io_text(e))
}

/// A failure of [`read_json`], keeping whether the file was missing.
#[derive(Debug)]
pub struct ReadError {
    pub not_found: bool,
    pub message: String,
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Go's `ReadJSON`: a regular file of at most 1 MiB.
pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, ReadError> {
    let err = |not_found: bool, message: String| ReadError { not_found, message };
    let md = fs::symlink_metadata(path).map_err(|e| {
        err(
            e.kind() == io::ErrorKind::NotFound,
            path_err("lstat", path, &e),
        )
    })?;
    if !md.file_type().is_file() {
        return Err(err(
            false,
            format!("{} is not a regular file", path.display()),
        ));
    }
    let f = fs::File::open(path).map_err(|e| {
        err(
            e.kind() == io::ErrorKind::NotFound,
            path_err("open", path, &e),
        )
    })?;
    let mut b = Vec::new();
    f.take((1 << 20) + 1)
        .read_to_end(&mut b)
        .map_err(|e| err(false, path_err("read", path, &e)))?;
    if b.len() > 1 << 20 {
        return Err(err(false, format!("{} is over 1 MiB", path.display())));
    }
    serde_json::from_slice(&b).map_err(|e| err(false, e.to_string()))
}

/// Go's `WriteJSON`: indented JSON and a newline, written atomically.
pub fn write_json<T: Serialize>(path: &Path, v: &T, perm: u32) -> Result<(), String> {
    let mut s = marshal_indent(v)?;
    s.push('\n');
    write_atomic(path, s.as_bytes(), perm)
}

/// Go's `WriteAtomic`: a temporary file `.<name>.*` beside `path`, its mode,
/// a sync, a rename, then a sync of the folder (not on Windows).
pub fn write_atomic(path: &Path, b: &[u8], perm: u32) -> Result<(), String> {
    write_atomic_with(path, b, perm, |_| Ok(()))
}

/// [`write_atomic`] that lets `prepare` change the open temporary file, its
/// owner for one, before the rename publishes it. When `prepare` fails,
/// `path` stays as it was.
pub fn write_atomic_with(
    path: &Path,
    b: &[u8],
    perm: u32,
    prepare: impl FnOnce(&fs::File) -> io::Result<()>,
) -> Result<(), String> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{base}."))
        .rand_bytes(9)
        .tempfile_in(dir)
        .map_err(|e| path_err("open", &dir.join(format!(".{base}.*")), &e))?;
    tmp.write_all(b)
        .map_err(|e| path_err("write", tmp.path(), &e))?;
    set_mode(tmp.as_file(), perm).map_err(|e| path_err("chmod", tmp.path(), &e))?;
    prepare(tmp.as_file()).map_err(|e| path_err("prepare", tmp.path(), &e))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| path_err("sync", tmp.path(), &e))?;
    let tmp_path = tmp.path().to_path_buf();
    tmp.persist(path).map_err(|e| {
        format!(
            "rename {} {}: {}",
            tmp_path.display(),
            path.display(),
            go_io_text(&e.error)
        )
    })?;
    if cfg!(windows) {
        return Ok(());
    }
    let d = fs::File::open(dir).map_err(|e| path_err("open", dir, &e))?;
    d.sync_all().map_err(|e| path_err("sync", dir, &e))
}

#[cfg(unix)]
fn set_mode(f: &fs::File, perm: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    f.set_permissions(fs::Permissions::from_mode(perm))
}

#[cfg(not(unix))]
fn set_mode(_f: &fs::File, _perm: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize, Deserialize, Debug, PartialEq)]
    #[serde(rename_all = "camelCase")]
    struct V {
        at: GoTime,
        rules: String,
        changes: Option<Vec<String>>,
        blocked: Option<u64>,
    }

    #[test]
    fn json_matches_go_marshal_indent() {
        // Go: json.MarshalIndent(V{At: time.Date(2026,12,20,10,0,0,500000000,
        // time.FixedZone("", 3600)), Rules: "to <cp_deny> & more"}, "", "  ")
        let v = V {
            at: GoTime::parse("2026-12-20T10:00:00.5+01:00").unwrap(),
            rules: "to <cp_deny> & more".into(),
            changes: None,
            blocked: Some(7),
        };
        let s = marshal_indent(&v).unwrap();
        assert_eq!(
            s,
            "{\n  \"at\": \"2026-12-20T10:00:00.5+01:00\",\n  \"rules\": \"to \\u003ccp_deny\\u003e \\u0026 more\",\n  \"changes\": null,\n  \"blocked\": 7\n}"
        );
        let back: V = serde_json::from_str(&s).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn zero_time_is_go_zero() {
        assert_eq!(GoTime::ZERO.format(), "0001-01-01T00:00:00Z");
        assert!(GoTime::parse("0001-01-01T00:00:00Z").unwrap().is_zero());
        let utc = GoTime::parse("2026-01-02T03:04:05.123456789Z").unwrap();
        assert_eq!(utc.format(), "2026-01-02T03:04:05.123456789Z");
    }

    #[test]
    fn read_json_caps_and_refuses_non_files() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.json");
        let e = read_json::<V>(&p).unwrap_err();
        assert!(e.not_found);
        assert!(
            e.message.ends_with(": no such file or directory"),
            "{}",
            e.message
        );
        std::fs::write(&p, vec![b' '; (1 << 20) + 1]).unwrap();
        assert!(
            read_json::<V>(&p)
                .unwrap_err()
                .message
                .ends_with("is over 1 MiB")
        );
        let e = read_json::<V>(d.path()).unwrap_err();
        assert!(e.message.ends_with("is not a regular file"));
    }

    #[test]
    fn write_json_is_atomic_with_newline() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("status.json");
        write_json(&p, &serde_json::json!({"a": 1}), 0o644).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{\n  \"a\": 1\n}\n");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }
}
