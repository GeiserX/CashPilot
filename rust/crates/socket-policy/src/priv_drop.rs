//! Privilege-drop helpers for offline server commands (`app/users.py:_drop_privileges`).
//!
//! When a container command runs as root (for example via `docker exec`), dropping to the
//! uid and gid that own the database file avoids leaving root-owned `-wal`/`-shm` or
//! `.secret_key` files behind that the non-root server cannot write.

use std::fs::File;
use std::io;
use std::path::Path;

/// If running as root on Unix and `path` is owned by a non-root uid, drop supplementary
/// groups and switch effective/real gid and uid to `path`'s owner.
///
/// No-op when non-root, when `path` is root-owned, or on non-Unix platforms.
#[cfg(unix)]
pub fn drop_privileges_to_owner(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    // SAFETY: `geteuid` has no preconditions and never fails.
    if unsafe { libc::geteuid() } != 0 {
        return Ok(());
    }
    let meta = std::fs::metadata(path)?;
    let uid = meta.uid();
    let gid = meta.gid();
    if uid == 0 {
        return Ok(());
    }
    // SAFETY: passing count=0 and a null pointer clears supplementary groups per POSIX/BSD/Linux.
    if unsafe { libc::setgroups(0, std::ptr::null()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `gid` came from `stat` of the database file.
    if unsafe { libc::setgid(gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `uid` came from `stat` of the database file.
    if unsafe { libc::setuid(uid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn drop_privileges_to_owner(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// If still running as root on Unix (which happens when `owner_of` is root-owned),
/// `fchown` `file` to match `owner_of`'s uid and gid.
#[cfg(unix)]
pub fn fchown_if_root(file: &File, owner_of: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    // SAFETY: `geteuid` has no preconditions and never fails.
    if unsafe { libc::geteuid() } != 0 {
        return Ok(());
    }
    let meta = std::fs::metadata(owner_of)?;
    // SAFETY: `file` is a valid open file descriptor.
    if unsafe { libc::fchown(file.as_raw_fd(), meta.uid(), meta.gid()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn fchown_if_root(_file: &File, _owner_of: &Path) -> io::Result<()> {
    Ok(())
}

/// Read one secret line from stdin: disables terminal echo when stdin is a TTY,
/// or reads one line plainly when piped (`app/state_backup.py:655`).
#[cfg(unix)]
static SECRET_PROMPT_INTERRUPTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn secret_prompt_sigint_handler(_sig: libc::c_int) {
    SECRET_PROMPT_INTERRUPTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(unix)]
pub fn read_secret_line(prompt: &str) -> io::Result<String> {
    use std::io::{BufRead, IsTerminal, Write};
    use std::os::fd::AsRawFd;
    use std::sync::atomic::Ordering;

    let stdin = io::stdin();
    if !stdin.is_terminal() {
        let mut line = String::new();
        stdin.lock().read_line(&mut line)?;
        return Ok(line.trim_end_matches(['\r', '\n']).to_owned());
    }

    let fd = stdin.as_raw_fd();
    let mut orig: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is stdin's open file descriptor and `orig` is valid writable memory.
    if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut noecho = orig;
    noecho.c_lflag &= !libc::ECHO;

    // Install a non-restarting SIGINT handler so Ctrl-C interrupts the read and
    // we always restore terminal echo before exiting.
    SECRET_PROMPT_INTERRUPTED.store(false, Ordering::SeqCst);
    let mut prev_sa: libc::sigaction = unsafe { std::mem::zeroed() };
    let mut new_sa: libc::sigaction = unsafe { std::mem::zeroed() };
    new_sa.sa_sigaction = secret_prompt_sigint_handler as *const () as usize;
    new_sa.sa_flags = 0;
    // SAFETY: `new_sa` and `prev_sa` are valid `sigaction` structs and handler is async-signal-safe.
    let sa_installed = unsafe { libc::sigaction(libc::SIGINT, &new_sa, &mut prev_sa) } == 0;

    // Disable echo BEFORE writing the prompt (matching Python's `getpass`), so
    // any input typed or pasted as soon as the prompt appears is never echoed
    // and never discarded by the initial `TCSAFLUSH`.
    // SAFETY: restoring `orig` unconditionally below.
    if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &noecho) } != 0 {
        let err = io::Error::last_os_error();
        if sa_installed {
            let _ = unsafe { libc::sigaction(libc::SIGINT, &prev_sa, std::ptr::null_mut()) };
        }
        if SECRET_PROMPT_INTERRUPTED.swap(false, Ordering::SeqCst) {
            let _ = unsafe { libc::raise(libc::SIGINT) };
        }
        return Err(err);
    }

    let mut stderr = io::stderr();
    let prompt_res = write!(stderr, "{prompt}").and_then(|()| stderr.flush());
    let read_res = match prompt_res {
        Ok(()) => read_tty_line_interruptible(fd, None),
        Err(err) => Err(err),
    };
    // SAFETY: restore original terminal flags (`TCSAFLUSH` discards any trailing
    // bytes after the first newline, e.g. from a two-line paste, matching Python's
    // `getpass`) and restore the previous SIGINT disposition unconditionally.
    let _ = unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &orig) };
    if sa_installed {
        let _ = unsafe { libc::sigaction(libc::SIGINT, &prev_sa, std::ptr::null_mut()) };
    }
    let _ = writeln!(stderr);
    if SECRET_PROMPT_INTERRUPTED.swap(false, Ordering::SeqCst) {
        // Match 3.x Python's KeyboardInterrupt termination (re-raise SIGINT after restoring TTY).
        // SAFETY: `prev_sa` has been restored above.
        let _ = unsafe { libc::raise(libc::SIGINT) };
        return Err(io::Error::new(io::ErrorKind::Interrupted, "aborted"));
    }
    let raw = read_res?;
    let line = String::from_utf8(raw)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "input is not valid UTF-8"))?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

/// Read one line from a TTY file descriptor using `poll` (200 ms) + `libc::read`.
/// Checking `SECRET_PROMPT_INTERRUPTED` around a bounded `poll` ensures a `SIGINT`
/// that arrives between the flag check and `poll` wakes within 200 ms instead of
/// hanging in `read` until Enter.
#[cfg(unix)]
fn read_tty_line_interruptible(
    fd: libc::c_int,
    before_poll: Option<&dyn Fn()>,
) -> io::Result<Vec<u8>> {
    use std::sync::atomic::Ordering;

    let mut raw = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if SECRET_PROMPT_INTERRUPTED.load(Ordering::SeqCst) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "aborted"));
        }
        if let Some(hook) = before_poll {
            hook();
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid single-element `pollfd` array.
        let ready = unsafe { libc::poll(&mut pfd, 1, 200) };
        if ready == 0 {
            continue;
        }
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        // SAFETY: `fd` is open and `byte` is 1 writable byte.
        let n = unsafe { libc::read(fd, byte.as_mut_ptr().cast(), 1) };
        if n > 0 {
            if byte[0] == b'\n' {
                return Ok(raw);
            }
            raw.push(byte[0]);
        } else if n == 0 {
            return Ok(raw);
        } else {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// Forced-gap test: if `SIGINT` sets `SECRET_PROMPT_INTERRUPTED`
    /// *after* the top-of-loop check and *before* `poll` starts, the 200 ms
    /// `poll` timeout still wakes and returns `Interrupted` without waiting
    /// for Enter. Runs in a thread with a bounded wait so a regression fails
    /// promptly instead of hanging the test runner.
    #[test]
    fn forced_gap_sigint_before_poll_exits_promptly() {
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (rfd, wfd) = (fds[0], fds[1]);

        SECRET_PROMPT_INTERRUPTED.store(false, Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::channel();
        let start = Instant::now();
        let handle = std::thread::spawn(move || {
            let fired = AtomicBool::new(false);
            let hook = || {
                if !fired.swap(true, Ordering::SeqCst) {
                    SECRET_PROMPT_INTERRUPTED.store(true, Ordering::SeqCst);
                }
            };
            let res = read_tty_line_interruptible(rfd, Some(&hook));
            let _ = tx.send((res, start.elapsed()));
        });

        let outcome = rx.recv_timeout(Duration::from_secs(20));
        // Always close the write end first so a hung reader unblocks instead of leaking.
        unsafe {
            libc::close(wfd);
        }
        let _ = handle.join();
        SECRET_PROMPT_INTERRUPTED.store(false, Ordering::SeqCst);
        unsafe {
            libc::close(rfd);
        }

        let (res, elapsed) = outcome
            .expect("forced-gap SIGINT hung past 20 s instead of waking from bounded poll timeout");
        let err = res.expect_err("expected Interrupted error");
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(
            elapsed < Duration::from_secs(20),
            "forced-gap SIGINT should wake within ~200 ms, took {elapsed:?}"
        );
    }
}

#[cfg(not(unix))]
pub fn read_secret_line(prompt: &str) -> io::Result<String> {
    use std::io::{BufRead, IsTerminal, Write};

    let stdin = io::stdin();
    if stdin.is_terminal() {
        let mut stderr = io::stderr();
        write!(stderr, "{prompt}")?;
        stderr.flush()?;
    }
    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}
