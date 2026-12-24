//! D15: Desktop logs folder (`<appDir>/logs`) and bounded two-generation log rotation.
//!
//! Matches Go `app.go:2827` (`filepath.Join(appDir, "logs")`) and
//! `internal/runtime/native.go:1334-1397` (`rotatingLogWriter`, 1 MiB cap): appends
//! to `<path>` with 0600 permissions, rotates `<path>` -> `<path>.1` once a write
//! would exceed `cap`, and bounds total disk usage to ~`2 * cap`.

use cashpilot_desktop_runtime::handover::folder::{is_link, link_count_of};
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
    create_real_folder(&dir)?;
    Ok(dir)
}

/// Create the folder of the logs when it is missing. A link there is not followed.
fn create_real_folder(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    check_real_folder(dir)
}

fn check_real_folder(dir: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    if is_link(&meta) || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a real folder", dir.display()),
        ));
    }
    Ok(())
}

/// Open or create the log at `path`. A link there is not followed, and a file with a second
/// name is refused: what else it names is not ours to write to. Nothing is changed before the opened file is known to be a real one.
fn open_real_file(path: &Path, opts: &mut OpenOptions) -> io::Result<File> {
    opts.create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if is_link(&meta) || !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a real file", path.display()),
        ));
    }
    if link_count_of(&file)? > 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has a second name (a hard link)", path.display()),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    Ok(file)
}

struct WriterInner {
    file: Option<Box<dyn Write + Send>>,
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
            create_real_folder(parent)?;
        }
        let f = open_real_file(path, OpenOptions::new().append(true))?;
        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
        Ok((f, size))
    }

    fn open_trunc(path: &Path) -> io::Result<File> {
        let f = open_real_file(path, OpenOptions::new().write(true))?;
        f.set_len(0)?;
        Ok(f)
    }

    fn write_locked(&self, buf: &[u8]) -> io::Result<(usize, Option<io::Error>)> {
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
            st.file = Some(Box::new(f));
            st.size = size;
        }
        if self.cap > 0 && st.size.saturating_add(buf.len() as u64) > self.cap {
            if let Some(mut old) = st.file.take() {
                let _ = old.flush();
            }
            // The rename would move the log of another folder, too.
            if let Some(parent) = self.path.parent() {
                check_real_folder(parent)?;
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
            st.file = Some(Box::new(fresh));
            st.size = 0;
        }
        // The whole record lands in the generation the cap check chose. Every byte the
        // file accepted counts toward its size, even when a later write fails, so the
        // next cap check sees the real file length.
        let f = st.file.as_mut().expect("log file opened");
        let (written, failure) = write_counted(f.as_mut(), buf);
        st.size = st.size.saturating_add(written as u64);
        Ok((written, failure))
    }
}

impl Write for RotatingLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self).write(buf)
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        (&*self).write_all(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self).flush()
    }
}

impl Write for &RotatingLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (written, failure) = self.write_locked(buf)?;
        match failure {
            Some(err) if written == 0 => Err(err),
            _ => Ok(written),
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let (_written, failure) = self.write_locked(buf)?;
        match failure {
            Some(err) => Err(err),
            None => Ok(()),
        }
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

/// Write `buf` in full, returning how many bytes the writer accepted and the error
/// that stopped it early, if any.
fn write_counted<W: Write + ?Sized>(w: &mut W, buf: &[u8]) -> (usize, Option<io::Error>) {
    let mut written = 0;
    while written < buf.len() {
        match w.write(&buf[written..]) {
            Ok(0) => return (written, Some(io::Error::from(io::ErrorKind::WriteZero))),
            Ok(n) => written += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return (written, Some(err)),
        }
    }
    (written, None)
}

#[cfg(test)]
mod write_counted_tests {
    use super::*;

    /// A link that appears after the check of the folder. Neither the text nor the
    /// permissions of what it names change, also when the log starts anew.
    #[cfg(unix)]
    #[test]
    fn a_log_that_is_a_link_is_never_written_through() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("config.json");
        fs::write(&other, "{}").unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o640)).unwrap();
        let log = dir.path().join("desktop.log");
        symlink(&other, &log).unwrap();
        RotatingLogWriter::new(&log, 8).log_line("startup");
        assert!(RotatingLogWriter::open_trunc(&log).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), "{}");
        let mode = fs::metadata(&other).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
    }

    /// The log is a second name of the settings. Neither the text nor the permissions change,
    /// at the first line and when the log starts anew.
    #[test]
    fn a_log_with_a_second_name_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("config.json");
        fs::write(&other, "{}").unwrap();
        #[cfg(unix)]
        let mode = || {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(&other).unwrap().permissions().mode() & 0o777
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&other, fs::Permissions::from_mode(0o640)).unwrap();
        }
        let log = dir.path().join("logs").join("desktop.log");
        fs::create_dir(log.parent().unwrap()).unwrap();
        fs::hard_link(&other, &log).unwrap();
        let writer = RotatingLogWriter::new(&log, 8);
        assert!((&writer).write_all(b"startup").is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), "{}");
        assert!(RotatingLogWriter::open_trunc(&log).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), "{}");
        #[cfg(unix)]
        assert_eq!(mode(), 0o640);

        // It goes on once the log is a file of its own.
        fs::remove_file(&log).unwrap();
        (&writer).write_all(b"again\n").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "again\n");
        assert_eq!(fs::read_to_string(&other).unwrap(), "{}");
    }

    /// The folder of the logs is a link: what it leads to is neither written, nor renamed,
    /// nor emptied, at the first line and when the log starts anew.
    #[cfg(unix)]
    #[test]
    fn a_log_folder_that_is_a_link_is_never_written_through() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("elsewhere");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("desktop.log"), "theirs").unwrap();
        let untouched = || {
            let names: Vec<_> = fs::read_dir(&other)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(names, ["desktop.log"]);
            let text = fs::read_to_string(other.join("desktop.log")).unwrap();
            assert_eq!(text, "theirs");
        };
        let logs = logs_dir(dir.path());

        symlink(&other, &logs).unwrap();
        assert!(ensure_logs_dir(dir.path()).is_err());
        let writer = RotatingLogWriter::new(logs.join("desktop.log"), 64);
        assert!((&writer).write_all(b"startup\n").is_err());
        untouched();

        fs::remove_file(&logs).unwrap();
        (&writer).write_all(&[b'x'; 60]).unwrap();
        fs::rename(&logs, dir.path().join("moved")).unwrap();
        symlink(&other, &logs).unwrap();
        assert!((&writer).write_all(b"starts anew\n").is_err());
        untouched();

        // It goes on once the folder is a real one again.
        fs::remove_file(&logs).unwrap();
        (&writer).write_all(b"again\n").unwrap();
        let text = fs::read_to_string(logs.join("desktop.log")).unwrap();
        assert_eq!(text, "again\n");
    }

    #[test]
    fn a_file_in_place_of_the_log_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(logs_dir(dir.path()), "a file").unwrap();
        assert!(ensure_logs_dir(dir.path()).is_err());
        assert!(check_real_folder(&logs_dir(dir.path())).is_err());
    }

    /// Accepts `room` bytes, then fails.
    struct Short {
        room: usize,
    }

    impl Write for Short {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.room == 0 {
                return Err(io::Error::other("disk full"));
            }
            let n = buf.len().min(self.room);
            self.room -= n;
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A write that fails after a prefix landed still reports that prefix.
    #[test]
    fn r6_partial_write_keeps_its_progress() {
        let (n, err) = write_counted(&mut Short { room: 3 }, b"abcdef");
        assert_eq!(n, 3, "the accepted prefix was lost");
        assert!(err.is_some());
        let (n, err) = write_counted(&mut Short { room: 10 }, b"abcdef");
        assert_eq!((n, err.is_none()), (6, true));
    }

    /// `write_all` must hold the mutex through one rotation decision and fail on
    /// partial progress instead of looping back through `write` (which could rotate
    /// between prefix and suffix). `write` itself still reports the accepted prefix.
    #[test]
    fn r8_write_all_holds_single_rotation_decision_on_partial_write() {
        use std::sync::{Arc, Mutex as StdMutex};

        struct TransientShort {
            room: usize,
            failed_once: bool,
            calls: Arc<StdMutex<Vec<Vec<u8>>>>,
        }

        impl Write for TransientShort {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.room > 0 {
                    let n = buf.len().min(self.room);
                    self.room -= n;
                    self.calls.lock().unwrap().push(buf[..n].to_vec());
                    return Ok(n);
                }
                if !self.failed_once {
                    self.failed_once = true;
                    return Err(io::Error::other("transient write failure"));
                }
                self.calls.lock().unwrap().push(buf.to_vec());
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.log");
        let writer = RotatingLogWriter::new(&path, 8);
        let calls = Arc::new(StdMutex::new(Vec::new()));
        {
            let mut st = writer.inner.lock().unwrap();
            st.file = Some(Box::new(TransientShort {
                room: 3,
                failed_once: false,
                calls: Arc::clone(&calls),
            }));
            st.size = 0;
        }

        let mut w = &writer;
        let err = w.write_all(b"abcdef\n").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        // Only the 3-byte prefix landed; `write_all` did NOT re-enter `write` with the suffix.
        assert_eq!(*calls.lock().unwrap(), vec![b"abc".to_vec()]);
        assert_eq!(writer.inner.lock().unwrap().size, 3);
        assert!(
            !writer.rotated_path().exists(),
            "partial write_all must not rotate between prefix and suffix"
        );

        // Callers of `Write::write` still get the short-write byte count.
        let calls2 = Arc::new(StdMutex::new(Vec::new()));
        {
            let mut st = writer.inner.lock().unwrap();
            st.file = Some(Box::new(TransientShort {
                room: 2,
                failed_once: false,
                calls: Arc::clone(&calls2),
            }));
            st.size = 0;
        }
        let n = w.write(b"12345").unwrap();
        assert_eq!(n, 2);
        assert_eq!(writer.inner.lock().unwrap().size, 2);
    }

    #[test]
    fn r9_empty_write_all_does_not_rotate_or_fail_when_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.log");
        // Seed an already over-cap live log (11 bytes > 8-byte cap) with no backup yet.
        std::fs::write(&path, b"0123456789\n").unwrap();
        let writer = RotatingLogWriter::new(&path, 8);
        let mut w = &writer;

        // Empty write_all must return Ok(()) immediately without rotating.
        w.write_all(&[]).unwrap();
        assert!(
            !writer.rotated_path().exists(),
            "empty write_all must not rotate an over-cap log"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"0123456789\n");

        // Non-empty write still rotates as usual.
        w.write_all(b"next\n").unwrap();
        assert!(writer.rotated_path().exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"next\n");

        // Empty write_all on a closed writer must also return Ok(()), matching std::io::Write::write_all.
        writer.close().unwrap();
        w.write_all(&[]).unwrap();
    }
}
