//! Local Docker Desktop detection and named-pipe HTTP `/_ping` probing
//! (Go `internal/runtime/engine_local.go:11-78` and `engine_local_windows.go:10-27`).

use crate::engine_state::{REASON_ACCESS_DENIED, REASON_RUNNING, REASON_WINDOWS_CONTAINERS};
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

pub const DOCKER_DESKTOP_WINDOWS_PIPE: &str = "dockerDesktopWindowsEngine";

/// Prefer the pipes named by Docker Desktop's own contexts, then try the default
/// pipe, which Docker Desktop can use in either container mode
/// (Go `internal/runtime/engine_local.go:15-19`).
pub const DOCKER_DESKTOP_PIPES: [&str; 3] = [
    "dockerDesktopLinuxEngine",
    DOCKER_DESKTOP_WINDOWS_PIPE,
    "docker_engine",
];

/// Docker Desktop's own context names (Go `internal/runtime/engine_local.go:23-28`).
fn is_docker_desktop_context(docker_context: &str) -> bool {
    matches!(
        docker_context.trim().to_ascii_lowercase().as_str(),
        "" | "default" | "desktop-linux" | "desktop-windows"
    )
}

/// Whether the engine reached is this PC's own Docker Desktop
/// (Go `runtime.LocalDockerDesktop`, `internal/runtime/engine_local.go:35-58`).
pub fn local_docker_desktop(docker_host: &str, docker_context: &str) -> bool {
    if !is_docker_desktop_context(docker_context) {
        return false;
    }
    let host = docker_host.trim();
    if host.is_empty() {
        return true;
    }
    let lower = host.to_ascii_lowercase();
    if !lower.starts_with("npipe://") {
        return false;
    }
    // npipe:////./pipe/<name>: "." is this machine.
    let without_scheme = lower.strip_prefix("npipe:").unwrap_or("");
    let trimmed = without_scheme.trim_start_matches('/');
    let Some(name) = trimmed.strip_prefix("./pipe/") else {
        return false;
    };
    DOCKER_DESKTOP_PIPES
        .iter()
        .any(|pipe| name.eq_ignore_ascii_case(pipe))
}

/// Outcome of pinging a single Docker Desktop named pipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipePingResult {
    /// The engine answered `/_ping` the way moby's `client.Ping` accepts (HEAD 200, or
    /// GET 2xx/3xx), with the daemon's `Ostype` header (e.g. `"linux"` or `"windows"`).
    Ok { os_type: String },
    /// Pipe exists, but the current account received access denied (`fs.ErrPermission`).
    PermissionDenied,
    /// Pipe absent, a status moby rejects (e.g. 500 while the VM is still starting),
    /// an I/O error, or the deadline passed before the response headers arrived.
    Unavailable,
}

/// Callback that pings one Docker Desktop pipe host (`npipe:////./pipe/<name>`).
pub type PipePingFn = Arc<dyn Fn(&str) -> PipePingResult + Send + Sync>;

/// Status line and `Ostype` header of one `/_ping` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PingHttpResponse {
    pub status: u16,
    pub os_type: String,
}

/// Why a connection to a pipe could not be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipeConnectError {
    /// The pipe exists but this account may not open it (ERROR_ACCESS_DENIED).
    PermissionDenied,
    /// The pipe is absent, stayed busy until the deadline, or failed another way.
    Unavailable,
}

const MAX_HEAD_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;

/// Send `<method> /_ping HTTP/1.1` over a connected stream and read the whole
/// response: the headers, then the body by `Content-Length`, by chunked framing, or to
/// EOF (`Connection: close`). A HEAD response, 1xx, 204 and 304 have no body.
///
/// The response headers decide the answer. A body that stops early (EOF, an I/O
/// error, or the stream's own deadline expiring) ends the drain without changing the
/// answer, which matches moby's `Ping`: it reads the headers, then
/// `ensureReaderClosed` discards the body until the context ends
/// (moby/client v0.6.4 `ping.go:108-144`).
pub fn http_ping_stream<S: Read + Write>(
    stream: &mut S,
    method: &str,
) -> Result<PingHttpResponse, String> {
    let req = format!("{method} /_ping HTTP/1.1\r\nHost: docker\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| format!("write /_ping request: {e}"))?;

    let mut buf: Vec<u8> = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    let head_end = loop {
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > MAX_HEAD_BYTES {
            return Err("response headers too large".to_owned());
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err("connection closed before the response headers".to_owned()),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("read /_ping response: {e}")),
        }
    };
    let head = parse_response_head(&buf[..head_end])?;
    let mut body = buf.split_off(head_end);
    let no_body = method.eq_ignore_ascii_case("HEAD")
        || (100..200).contains(&head.status)
        || head.status == 204
        || head.status == 304;
    if !no_body {
        drain_body(stream, &mut body, &head);
    }
    Ok(PingHttpResponse {
        status: head.status,
        os_type: head.os_type,
    })
}

struct ResponseHead {
    status: u16,
    os_type: String,
    content_length: Option<usize>,
    chunked: bool,
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn parse_response_head(raw: &[u8]) -> Result<ResponseHead, String> {
    let text = String::from_utf8_lossy(raw);
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let proto = parts.next().unwrap_or("");
    let code = parts.next().unwrap_or("");
    if !proto.starts_with("HTTP/1.") || code.len() != 3 {
        return Err(format!("malformed status line {status_line:?}"));
    }
    let status: u16 = code
        .parse()
        .map_err(|_| format!("malformed status line {status_line:?}"))?;
    let mut head = ResponseHead {
        status,
        os_type: String::new(),
        content_length: None,
        chunked: false,
    };
    let mut os_type_seen = false;
    for line in lines {
        let Some((name, val)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let val = val.trim();
        if name.eq_ignore_ascii_case("ostype") && !os_type_seen {
            // http.Header.Get returns the first value.
            head.os_type = val.to_owned();
            os_type_seen = true;
        } else if name.eq_ignore_ascii_case("content-length") {
            head.content_length = val.parse().ok();
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            head.chunked = val
                .split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("chunked"));
        }
    }
    Ok(head)
}

/// Read the rest of the body (bounded by [`MAX_BODY_BYTES`]); stops at the first
/// EOF, error, or deadline.
fn drain_body<S: Read>(stream: &mut S, body: &mut Vec<u8>, head: &ResponseHead) {
    let mut chunk = [0u8; 1024];
    let complete = |body: &[u8]| -> bool {
        if head.chunked {
            chunked_complete(body)
        } else if let Some(n) = head.content_length {
            body.len() >= n
        } else {
            false
        }
    };
    while !complete(body.as_slice()) && body.len() <= MAX_BODY_BYTES {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

/// Whether `body` holds a complete chunked body: chunks up to the zero-size chunk
/// and the blank line after the (optional) trailers.
fn chunked_complete(body: &[u8]) -> bool {
    let mut pos = 0usize;
    loop {
        let Some(line_end) = find_subslice(&body[pos..], b"\r\n") else {
            return false;
        };
        let size_line = String::from_utf8_lossy(&body[pos..pos + line_end]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            // Malformed framing: nothing more will make it complete.
            return true;
        };
        pos += line_end + 2;
        if size == 0 {
            // No trailers: an empty line. Trailers: they end with an empty line.
            let rest = &body[pos..];
            return rest.starts_with(b"\r\n") || find_subslice(rest, b"\r\n\r\n").is_some();
        }
        if body.len() < pos + size + 2 {
            return false;
        }
        pos += size + 2;
    }
}

/// Parse an HTTP/1.x `GET /_ping` response held in memory: success for 2xx/3xx
/// (moby `checkResponseErr`), with the first `Ostype` header.
pub fn parse_ping_http_response(raw: &[u8]) -> PipePingResult {
    let end = find_subslice(raw, b"\r\n\r\n").map_or(raw.len(), |p| p + 4);
    match parse_response_head(&raw[..end]) {
        Ok(head) if (200..400).contains(&head.status) => PipePingResult::Ok {
            os_type: head.os_type,
        },
        _ => PipePingResult::Unavailable,
    }
}

/// moby `client.Ping` over fresh connections from `connect`
/// (moby/client v0.6.4 `ping.go:108-144`): `HEAD /_ping` first, where only 200
/// succeeds; on any other answer or error, `GET /_ping`, where any 2xx/3xx succeeds
/// (`checkResponseErr`). The caller's deadline bounds both requests through the
/// connections it returns. An open refused with access denied is
/// [`PipePingResult::PermissionDenied`], as Go's `probeEndpoint` check after a failed
/// ping reports `fs.ErrPermission` (`engine_local_windows.go:16-27`).
pub fn ping_with_connect<S, C>(mut connect: C) -> PipePingResult
where
    S: Read + Write,
    C: FnMut() -> Result<S, PipeConnectError>,
{
    match connect() {
        Ok(mut conn) => {
            if let Ok(resp) = http_ping_stream(&mut conn, "HEAD")
                && resp.status == 200
            {
                return PipePingResult::Ok {
                    os_type: resp.os_type,
                };
            }
        }
        Err(PipeConnectError::PermissionDenied) => return PipePingResult::PermissionDenied,
        Err(PipeConnectError::Unavailable) => return PipePingResult::Unavailable,
    }
    match connect() {
        Ok(mut conn) => match http_ping_stream(&mut conn, "GET") {
            Ok(resp) if (200..400).contains(&resp.status) => PipePingResult::Ok {
                os_type: resp.os_type,
            },
            _ => PipePingResult::Unavailable,
        },
        Err(PipeConnectError::PermissionDenied) => PipePingResult::PermissionDenied,
        Err(PipeConnectError::Unavailable) => PipePingResult::Unavailable,
    }
}

/// Probe Docker Desktop's three local named pipes in Go's exact order
/// (Go `probeDockerDesktopPipes`, `internal/runtime/engine_local.go:60-78`).
pub fn probe_docker_desktop_pipes<F>(mut ping: F) -> &'static str
where
    F: FnMut(&str) -> PipePingResult,
{
    let mut denied = false;
    for pipe in DOCKER_DESKTOP_PIPES {
        let host = format!("npipe:////./pipe/{pipe}");
        match ping(&host) {
            PipePingResult::Ok { os_type } => {
                if pipe == DOCKER_DESKTOP_WINDOWS_PIPE || os_type.eq_ignore_ascii_case("windows") {
                    return REASON_WINDOWS_CONTAINERS;
                }
                return REASON_RUNNING;
            }
            PipePingResult::PermissionDenied => {
                denied = true;
            }
            PipePingResult::Unavailable => {}
        }
    }
    if denied {
        return REASON_ACCESS_DENIED;
    }
    ""
}

/// Probe Docker Desktop's own named pipes on Windows with moby's `/_ping`
/// ([`ping_named_pipe`]), each pipe bounded by `per_pipe_timeout` (1 s in Go
/// `engine_local.go:63`). On non-Windows hosts this always returns `""`.
pub fn docker_desktop_engine_reason(per_pipe_timeout: Duration) -> &'static str {
    #[cfg(windows)]
    {
        probe_docker_desktop_pipes(|host| ping_named_pipe(host, per_pipe_timeout))
    }
    #[cfg(not(windows))]
    {
        let _ = per_pipe_timeout;
        ""
    }
}

/// [`docker_desktop_engine_reason`] inside a caller's deadline: each pipe gets 1 s or
/// the time left, whichever is less, as Go's per-pipe context derived from the
/// reading's context does (`engine_local.go:62-63`). Used by the host probe so the
/// three pings never outlast the snapshot deadline.
pub fn docker_desktop_engine_reason_by(deadline: std::time::Instant) -> &'static str {
    #[cfg(windows)]
    {
        probe_docker_desktop_pipes(|host| {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return PipePingResult::Unavailable;
            }
            ping_named_pipe(host, left.min(Duration::from_secs(1)))
        })
    }
    #[cfg(not(windows))]
    {
        let _ = deadline;
        ""
    }
}

/// Ping one named pipe (`npipe:////./pipe/<name>` or `npipe://./pipe/<name>`) the way
/// Go's `pingDockerDesktopPipe` does (`engine_local_windows.go:16-27`), with every
/// open, write and read bounded by one deadline `timeout` from now.
///
/// The pipe is opened with `FILE_FLAG_OVERLAPPED` and every read and write is
/// overlapped I/O waited on with the time left. At the deadline the pending I/O is
/// cancelled (`CancelIoEx`), its completion is awaited, and the handle is closed
/// before this returns, so no thread or handle outlives the call. A busy pipe is
/// retried every 10 ms until the deadline, as go-winio's `DialPipeContext` does.
#[cfg(windows)]
pub fn ping_named_pipe(host: &str, timeout: Duration) -> PipePingResult {
    let Some(name) = host
        .strip_prefix("npipe:////./pipe/")
        .or_else(|| host.strip_prefix("npipe://./pipe/"))
    else {
        return PipePingResult::Unavailable;
    };
    let path = format!(r"\\.\pipe\{name}");
    let deadline = std::time::Instant::now() + timeout;
    ping_with_connect(|| win_pipe::PipeConn::open(&path, deadline))
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win_pipe {
    use super::PipeConnectError;
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING,
        ERROR_MORE_DATA, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY,
        ERROR_PIPE_NOT_CONNECTED, FALSE, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, STATUS_PENDING, TRUE, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile, SECURITY_ANONYMOUS,
        SECURITY_SQOS_PRESENT, WriteFile,
    };
    use windows_sys::Win32::System::IO::{
        CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
    };
    use windows_sys::Win32::System::Threading::CreateEventW;

    /// One client connection to a named pipe. Every operation is bounded by
    /// `deadline`; dropping it closes the pipe and event handles.
    pub(super) struct PipeConn {
        pipe: HANDLE,
        event: HANDLE,
        deadline: Instant,
    }

    // The handles are owned by this value alone and used by one thread at a time.
    unsafe impl Send for PipeConn {}

    impl PipeConn {
        pub(super) fn open(path: &str, deadline: Instant) -> Result<Self, PipeConnectError> {
            let wide: Vec<u16> = OsStr::new(path).encode_wide().chain(Some(0)).collect();
            let pipe = loop {
                // go-winio tryDialPipe: overlapped, anonymous impersonation level.
                let h = unsafe {
                    CreateFileW(
                        wide.as_ptr(),
                        GENERIC_READ | GENERIC_WRITE,
                        0,
                        ptr::null(),
                        OPEN_EXISTING,
                        FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
                        ptr::null_mut(),
                    )
                };
                if h != INVALID_HANDLE_VALUE {
                    break h;
                }
                match unsafe { GetLastError() } {
                    ERROR_ACCESS_DENIED => return Err(PipeConnectError::PermissionDenied),
                    ERROR_PIPE_BUSY if Instant::now() < deadline => {
                        let left = deadline.saturating_duration_since(Instant::now());
                        std::thread::sleep(left.min(Duration::from_millis(10)));
                    }
                    _ => return Err(PipeConnectError::Unavailable),
                }
            };
            let event = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
            if event.is_null() {
                unsafe { CloseHandle(pipe) };
                return Err(PipeConnectError::Unavailable);
            }
            Ok(Self {
                pipe,
                event,
                deadline,
            })
        }

        /// Run one overlapped read or write and wait for it until the deadline. On
        /// timeout the I/O is cancelled and its completion awaited before returning,
        /// so `buf` and the OVERLAPPED are never used after this frame ends.
        fn overlapped(&mut self, write: bool, buf: *mut u8, len: usize) -> io::Result<usize> {
            let len = u32::try_from(len).unwrap_or(u32::MAX);
            let mut ov = OVERLAPPED {
                hEvent: self.event,
                ..OVERLAPPED::default()
            };
            let started = unsafe {
                if write {
                    WriteFile(self.pipe, buf, len, ptr::null_mut(), &mut ov)
                } else {
                    ReadFile(self.pipe, buf, len, ptr::null_mut(), &mut ov)
                }
            };
            if started == 0 {
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    return finish_error(write, err, 0);
                }
            }
            let left = self.deadline.saturating_duration_since(Instant::now());
            let ms = u32::try_from(left.as_millis()).unwrap_or(u32::MAX - 1);
            let mut n: u32 = 0;
            if unsafe { GetOverlappedResultEx(self.pipe, &ov, &mut n, ms, FALSE) } != 0 {
                return Ok(n as usize);
            }
            let err = unsafe { GetLastError() };
            // A wait of 0 ms on a pending operation reports ERROR_IO_INCOMPLETE.
            if err == WAIT_TIMEOUT || err == ERROR_IO_INCOMPLETE {
                // Cancel, then wait until the kernel is done with `buf` and `ov`.
                // CancelIoEx fails with ERROR_NOT_FOUND when the I/O completed first;
                // either way the blocking GetOverlappedResult returns its real result.
                unsafe { CancelIoEx(self.pipe, &ov) };
                let completed = unsafe { GetOverlappedResult(self.pipe, &ov, &mut n, TRUE) } != 0;
                let wait_err = if completed {
                    0
                } else {
                    unsafe { GetLastError() }
                };
                // HasOverlappedIoCompleted. Returning while the kernel still owns the
                // buffer would let it write into freed memory, so a still-pending
                // operation here is fatal rather than an error.
                let status = unsafe { ptr::read_volatile(&raw const ov.Internal) };
                if status == STATUS_PENDING as usize {
                    eprintln!("named pipe I/O still pending after cancellation; aborting");
                    std::process::abort();
                }
                return cancel_outcome(write, completed, n, wait_err);
            }
            finish_error(write, err, n)
        }
    }

    /// The result of an operation cancelled at the deadline, from what the blocking
    /// `GetOverlappedResult` reported: done before the cancel took effect (its
    /// bytes count), cancelled (a timeout), or ended with its own error.
    pub(super) fn cancel_outcome(
        write: bool,
        completed: bool,
        n: u32,
        wait_err: u32,
    ) -> io::Result<usize> {
        if completed {
            return Ok(n as usize);
        }
        if wait_err == ERROR_OPERATION_ABORTED {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "named pipe deadline passed",
            ));
        }
        finish_error(write, wait_err, n)
    }

    fn finish_error(write: bool, err: u32, n: u32) -> io::Result<usize> {
        match err {
            ERROR_MORE_DATA => Ok(n as usize),
            ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA if !write => Ok(0),
            _ => Err(io::Error::from_raw_os_error(err as i32)),
        }
    }

    impl io::Read for PipeConn {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            self.overlapped(false, buf.as_mut_ptr(), buf.len())
        }
    }

    impl io::Write for PipeConn {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            self.overlapped(true, buf.as_ptr().cast_mut(), buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for PipeConn {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.pipe);
                CloseHandle(self.event);
            }
        }
    }
}

/// The production pipe ping against real named pipes this test creates
/// (Windows only; the in-memory tests in `tests/go_parity.rs` cover the HTTP rules).
#[cfg(all(test, windows))]
#[allow(unsafe_code)]
mod windows_pipe_tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_WAIT, PeekNamedPipe,
    };

    /// One server pipe instance, served by a test thread.
    struct Server(HANDLE);
    unsafe impl Send for Server {}

    impl Server {
        fn create(name: &str) -> Self {
            let path: Vec<u16> = OsStr::new(&format!(r"\\.\pipe\{name}"))
                .encode_wide()
                .chain(Some(0))
                .collect();
            let h = unsafe {
                CreateNamedPipeW(
                    path.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    1,
                    4096,
                    4096,
                    0,
                    ptr::null(),
                )
            };
            assert_ne!(h, INVALID_HANDLE_VALUE, "CreateNamedPipeW failed");
            Self(h)
        }

        fn accept(&self) {
            if unsafe { ConnectNamedPipe(self.0, ptr::null_mut()) } == 0 {
                assert_eq!(unsafe { GetLastError() }, ERROR_PIPE_CONNECTED);
            }
        }

        /// Read one request head; returns its request line.
        fn read_request(&self) -> String {
            let mut req = Vec::new();
            let mut b = [0u8; 512];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut n = 0u32;
                if unsafe {
                    ReadFile(
                        self.0,
                        b.as_mut_ptr(),
                        b.len() as u32,
                        &mut n,
                        ptr::null_mut(),
                    )
                } == 0
                    || n == 0
                {
                    break;
                }
                req.extend_from_slice(&b[..n as usize]);
            }
            String::from_utf8_lossy(&req)
                .lines()
                .next()
                .unwrap_or("")
                .to_owned()
        }

        fn write(&self, bytes: &[u8]) -> bool {
            let mut n = 0u32;
            let ok = unsafe {
                WriteFile(
                    self.0,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    &mut n,
                    ptr::null_mut(),
                )
            };
            ok != 0 && n as usize == bytes.len()
        }

        /// Wait (bounded) until the client closes its end; true when it did.
        fn client_closed_within(&self, limit: Duration) -> bool {
            let start = Instant::now();
            while start.elapsed() < limit {
                let mut avail = 0u32;
                if unsafe {
                    PeekNamedPipe(
                        self.0,
                        ptr::null_mut(),
                        0,
                        ptr::null_mut(),
                        &mut avail,
                        ptr::null_mut(),
                    )
                } == 0
                {
                    return true;
                }
                thread::sleep(Duration::from_millis(10));
            }
            false
        }

        fn next_client(&self) {
            unsafe { DisconnectNamedPipe(self.0) };
            self.accept();
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    fn pipe_name(label: &str) -> String {
        static N: AtomicUsize = AtomicUsize::new(0);
        format!(
            "cp-winsetup-{label}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        )
    }

    #[test]
    fn a_cancelled_operation_reports_its_real_result() {
        use super::win_pipe::cancel_outcome;
        use windows_sys::Win32::Foundation::{
            ERROR_BROKEN_PIPE, ERROR_INVALID_PARAMETER, ERROR_OPERATION_ABORTED,
        };
        // Done before the cancel: its bytes count.
        assert_eq!(cancel_outcome(false, true, 7, 0).unwrap(), 7);
        // Cancelled: a timeout.
        assert_eq!(
            cancel_outcome(false, false, 0, ERROR_OPERATION_ABORTED)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::TimedOut
        );
        // Ended on its own: the server closed the pipe (end of a read) or a real error.
        assert_eq!(
            cancel_outcome(false, false, 0, ERROR_BROKEN_PIPE).unwrap(),
            0
        );
        assert_eq!(
            cancel_outcome(true, false, 0, ERROR_INVALID_PARAMETER)
                .unwrap_err()
                .raw_os_error(),
            Some(ERROR_INVALID_PARAMETER as i32)
        );
    }

    #[test]
    fn ping_reads_the_whole_get_response_after_a_non_200_head() {
        let name = pipe_name("full");
        let server = Server::create(&name);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            server.accept();
            let head = server.read_request();
            server.write(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n");
            server.client_closed_within(Duration::from_secs(5));
            server.next_client();
            let get = server.read_request();
            server.write(b"HTTP/1.1 200 OK\r\nOstype: linux\r\nContent-Length: 2\r\n\r\n");
            // The body comes later; a client that stopped at the headers has gone.
            thread::sleep(Duration::from_millis(300));
            let body_written = server.write(b"OK");
            let closed = server.client_closed_within(Duration::from_secs(5));
            let _ = tx.send((head, get, body_written, closed));
        });
        let res = ping_named_pipe(&format!("npipe:////./pipe/{name}"), Duration::from_secs(3));
        assert_eq!(
            res,
            PipePingResult::Ok {
                os_type: "linux".to_owned()
            }
        );
        let (head, get, body_written, closed) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(head, "HEAD /_ping HTTP/1.1");
        assert_eq!(get, "GET /_ping HTTP/1.1");
        assert!(
            body_written,
            "the client must still be reading when the body arrives"
        );
        assert!(
            closed,
            "the client closes its handle once the response is read"
        );
    }

    #[test]
    fn ping_times_out_and_closes_the_handle_when_the_engine_never_answers() {
        let name = pipe_name("silent");
        let server = Server::create(&name);
        let (tx, rx) = mpsc::channel();
        let start = Instant::now();
        thread::spawn(move || {
            server.accept();
            let _ = server.read_request();
            // Never answer: only the client's deadline ends this.
            let closed = server.client_closed_within(Duration::from_secs(5));
            let _ = tx.send((closed, start.elapsed()));
        });
        let timeout = Duration::from_millis(400);
        let res = ping_named_pipe(&format!("npipe:////./pipe/{name}"), timeout);
        let returned = start.elapsed();
        assert_eq!(res, PipePingResult::Unavailable);
        assert!(
            returned < Duration::from_millis(1500),
            "ping took {returned:?}"
        );
        let (closed, closed_at) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            closed,
            "the pipe handle must be closed at the deadline, not leaked"
        );
        assert!(
            closed_at < Duration::from_millis(1500),
            "handle closed after {closed_at:?}"
        );
    }

    #[test]
    fn ping_returns_at_the_deadline_when_the_body_stalls_and_keeps_the_head_verdict() {
        let name = pipe_name("stall");
        let server = Server::create(&name);
        let (tx, rx) = mpsc::channel();
        let start = Instant::now();
        thread::spawn(move || {
            server.accept();
            let _ = server.read_request();
            server.write(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            server.client_closed_within(Duration::from_secs(5));
            server.next_client();
            let _ = server.read_request();
            server.write(b"HTTP/1.1 200 OK\r\nOstype: windows\r\nContent-Length: 2\r\n\r\n");
            let closed = server.client_closed_within(Duration::from_secs(5));
            let _ = tx.send((closed, start.elapsed()));
        });
        let res = ping_named_pipe(
            &format!("npipe:////./pipe/{name}"),
            Duration::from_millis(500),
        );
        assert_eq!(
            res,
            PipePingResult::Ok {
                os_type: "windows".to_owned()
            }
        );
        assert!(start.elapsed() < Duration::from_millis(1500));
        let (closed, closed_at) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(closed);
        assert!(
            closed_at < Duration::from_millis(1500),
            "handle closed after {closed_at:?}"
        );
    }

    #[test]
    fn ping_reports_500_as_unavailable_and_a_missing_pipe_at_once() {
        let name = pipe_name("starting");
        let server = Server::create(&name);
        thread::spawn(move || {
            server.accept();
            for round in 0..2 {
                let _ = server.read_request();
                server.write(
                    b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 8\r\n\r\nstarting",
                );
                server.client_closed_within(Duration::from_secs(5));
                if round == 0 {
                    server.next_client();
                }
            }
        });
        let res = ping_named_pipe(&format!("npipe:////./pipe/{name}"), Duration::from_secs(3));
        assert_eq!(res, PipePingResult::Unavailable);

        let start = Instant::now();
        let missing = ping_named_pipe(
            &format!("npipe:////./pipe/{}", pipe_name("absent")),
            Duration::from_secs(3),
        );
        assert_eq!(missing, PipePingResult::Unavailable);
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
