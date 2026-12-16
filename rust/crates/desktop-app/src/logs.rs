//! D15: Desktop logs folder (`<appDir>/logs`) and bounded two-generation log rotation.
//!
//! Matches Go `app.go:2827` (`filepath.Join(appDir, "logs")`) and
//! `internal/runtime/native.go:1334-1397` (`rotatingLogWriter`, 1 MiB cap): appends
//! to `<path>` with 0600 permissions, rotates `<path>` -> `<path>.1` once a write
//! would exceed `cap`, and bounds total disk usage to ~`2 * cap`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Default per-generation log cap (1 MiB, matching Go `nativeLogCap`).
pub const DEFAULT_LOG_CAP_BYTES: u64 = 1024 * 1024;
/// Subdirectory under `<appDir>` that holds Desktop and helper logs.
pub const LOGS_SUBDIR: &str = "logs";

/// Return `<appDir>/logs`.
pub fn logs_dir(app_dir: &Path) -> PathBuf {
    app_dir.join(LOGS_SUBDIR)
}

/// Ensure `<appDir>/logs` exists with private permissions (0700 on Unix).
pub fn ensure_logs_dir(app_dir: &Path) -> io::Result<PathBuf> {
    let dir = logs_dir(app_dir);
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    Ok(dir)
}

struct WriterInner {
    file: Option<File>,
    size: u64,
    closed: bool,
}

/// Thread-safe bounded two-generation rotating log writer (`<path>` and `<path>.1`).
pub struct RotatingLogWriter {
    path: PathBuf,
    cap: u64,
    inner: Mutex<WriterInner>,
}

impl RotatingLogWriter {
    pub fn new(path: impl Into<PathBuf>, cap: u64) -> Self {
        Self {
            path: path.into(),
            cap,
            inner: Mutex::new(WriterInner {
                file: None,
                size: 0,
                closed: false,
            }),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn rotated_path(&self) -> PathBuf {
        rotated_path(&self.path)
    }

    /// Append one log line (adding a trailing newline if absent) and flush.
    pub fn log_line(&self, line: &str) {
        // One write per line, so the rotation check sees the whole record and a line
        // never splits across the two generations.
        let mut record = String::with_capacity(line.len() + 1);
        record.push_str(line);
        if !line.ends_with('\n') {
            record.push('\n');
        }
        let mut w = self;
        let _ = w.write_all(record.as_bytes());
        let _ = w.flush();
    }

    pub fn close(&self) -> io::Result<()> {
        let mut st = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("rotating log writer mutex poisoned"))?;
        st.closed = true;
        if let Some(mut f) = st.file.take() {
            f.flush()?;
        }
        Ok(())
    }

    fn open_append(path: &Path) -> io::Result<(File, u64)> {
        if let Some(parent) = path.parent() {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(parent)?;
        }
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let f = opts.open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
        Ok((f, size))
    }

    fn open_trunc(path: &Path) -> io::Result<File> {
        let mut opts = OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let f = opts.open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        Ok(f)
    }
}

impl Write for RotatingLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self).flush()
    }
}

impl Write for &RotatingLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut st = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("rotating log writer mutex poisoned"))?;
        if st.closed {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "rotating log writer is closed",
            ));
        }
        if st.file.is_none() {
            let (f, size) = RotatingLogWriter::open_append(&self.path)?;
            st.file = Some(f);
            st.size = size;
        }
        if self.cap > 0 && st.size.saturating_add(buf.len() as u64) > self.cap {
            if let Some(mut old) = st.file.take() {
                let _ = old.flush();
            }
            let backup = rotated_path(&self.path);
            // A failed rename must not reach `open_trunc`, which would erase the live
            // log. The next write reopens the live log in append mode and retries.
            match fs::rename(&self.path, &backup) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
            let fresh = RotatingLogWriter::open_trunc(&self.path)?;
            st.file = Some(fresh);
            st.size = 0;
        }
        let f = st.file.as_mut().expect("log file opened");
        // The whole record lands in the generation the cap check chose.
        f.write_all(buf)?;
        st.size = st.size.saturating_add(buf.len() as u64);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut st = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("rotating log writer mutex poisoned"))?;
        if let Some(ref mut f) = st.file {
            f.flush()?;
        }
        Ok(())
    }
}

pub fn rotated_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".1");
    PathBuf::from(os)
}

/// Read the last `lines` lines across `<path>.1` and `<path>`, reading at most
/// `max_bytes` from each file tail.
pub fn read_log_tail(path: &Path, lines: usize, max_bytes: u64) -> io::Result<String> {
    let mut combined = String::new();
    let backup = rotated_path(path);
    if backup.is_file() {
        combined.push_str(&read_tail_bytes(&backup, max_bytes)?);
    }
    if path.is_file() {
        combined.push_str(&read_tail_bytes(path, max_bytes)?);
    }
    if lines == 0 {
        return Ok(combined);
    }
    let all: Vec<&str> = combined.lines().collect();
    if all.len() <= lines {
        Ok(all.join("\n"))
    } else {
        Ok(all[all.len() - lines..].join("\n"))
    }
}

fn read_tail_bytes(path: &Path, max_bytes: u64) -> io::Result<String> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    if max_bytes > 0 && len > max_bytes {
        f.seek(SeekFrom::Start(len - max_bytes))?;
    }
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}
