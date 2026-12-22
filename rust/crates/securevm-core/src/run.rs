//! Go's `Runner` seam: run a program, get its standard output, or an error
//! that carries its standard error (`internal/macvm/host.go:15-52`).
//!
//! Every root step goes through a [`Runner`], so a test replays the exact
//! argument vectors Go runs, with a fake that records them, and no tool ever
//! starts in a test.

use crate::ctx::Ctx;
use std::fmt;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// A failed run. `message` is Go's `fmt.Errorf("%s %s: %w: %s", ...)` text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunError {
    /// The exit code when the program ran and exited; `None` when it could not
    /// start, was killed, or the context ended first.
    pub exit_code: Option<i32>,
    pub message: String,
    /// What the program printed before it failed: Go's `Exec.Run` returns
    /// `out.String()` beside the error, and callers read it.
    pub stdout: String,
}

impl RunError {
    pub fn new(exit_code: Option<i32>, message: impl Into<String>) -> Self {
        Self {
            exit_code,
            message: message.into(),
            stdout: String::new(),
        }
    }
}

/// Go's `out, err := r.Run(...)` when the caller uses `out` either way.
pub fn output(r: &Result<String, RunError>) -> &str {
    match r {
        Ok(s) => s,
        Err(e) => &e.stdout,
    }
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RunError {}

/// Runs a program and returns its standard output.
pub trait Runner {
    /// Runs `name` with `args`, `stdin` on its standard input when given.
    fn run_input(
        &self,
        ctx: &Ctx,
        stdin: Option<&str>,
        name: &str,
        args: &[String],
    ) -> Result<String, RunError>;

    /// Go's `Runner.Run(ctx, name, args...)`.
    fn run(&self, ctx: &Ctx, name: &str, args: &[&str]) -> Result<String, RunError> {
        let owned: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        self.run_input(ctx, None, name, &owned)
    }
}

/// Go's `redactArgs`: keeps a long script out of an error message.
pub fn redact_args(args: &[String]) -> Vec<String> {
    args.iter()
        .map(|a| {
            if a.len() > 120 {
                let mut cut = 60;
                while !a.is_char_boundary(cut) {
                    cut -= 1;
                }
                format!("{}…", &a[..cut])
            } else {
                a.clone()
            }
        })
        .collect()
}

/// Keeps the last `n` bytes of `s` on a char boundary (Go slices bytes).
pub fn tail(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut start = s.len() - n;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// Go's `cmd.WaitDelay` for every run (`internal/macvm/host.go:27`,
/// `proof.go:370`): once the program exited or was killed, its pipes get 5 s
/// to close. A grandchild that keeps a pipe open cannot hold the caller.
pub const WAIT_DELAY: Duration = Duration::from_secs(5);

/// The real runner (`Exec` in Go): waits for the program, kills it when the
/// context ends, and gives its pipes [`WAIT_DELAY`] to close.
#[derive(Clone, Copy, Debug, Default)]
pub struct Exec;

/// What [`read_pipe`] reads: a pipe that [`readable`] can wait on.
#[cfg(unix)]
trait PipeEnd: Read + std::os::fd::AsFd + Send + 'static {}
#[cfg(unix)]
impl<T: Read + std::os::fd::AsFd + Send + 'static> PipeEnd for T {}
#[cfg(not(unix))]
trait PipeEnd: Read + Send + 'static {}
#[cfg(not(unix))]
impl<T: Read + Send + 'static> PipeEnd for T {}

/// How often a reader that waits for output looks at its stop flag.
#[cfg(unix)]
const STOP_POLL: rustix::event::Timespec = rustix::event::Timespec {
    tv_sec: 0,
    tv_nsec: 50_000_000,
};

/// Waits until a read of `r` cannot block; false when `stop` came first.
#[cfg(unix)]
fn readable(r: &impl PipeEnd, stop: &AtomicBool) -> bool {
    use rustix::event::{PollFd, PollFlags, poll};
    while !stop.load(Ordering::SeqCst) {
        let mut fds = [PollFd::new(r, PollFlags::IN)];
        match poll(&mut fds, Some(&STOP_POLL)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => {}
            // Data, the end of the pipe or an error: the read says which.
            _ => return true,
        }
    }
    false
}

/// Without a wait on the pipe the read itself blocks, and only the end of the
/// pipe ends it.
#[cfg(not(unix))]
fn readable(_: &impl PipeEnd, stop: &AtomicBool) -> bool {
    !stop.load(Ordering::SeqCst)
}

/// One pipe, read on its own thread into a shared buffer, so a caller can
/// take what arrived even when the pipe never closes.
struct Pipe {
    buf: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
    stop: Arc<AtomicBool>,
    reader: std::thread::JoinHandle<()>,
}

fn read_pipe(mut r: impl PipeEnd, limit: Option<usize>, over: Arc<AtomicBool>) -> Pipe {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let (tx, done) = mpsc::channel();
    let b2 = buf.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let reader = std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while readable(&r, &stop2) {
            match r.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut b = b2.lock().unwrap();
                    b.extend_from_slice(&chunk[..n]);
                    if limit.is_some_and(|l| b.len() > l) {
                        over.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            }
        }
        // Closed before the reader says it is done.
        drop(r);
        let _ = tx.send(());
    });
    Pipe {
        buf,
        done,
        stop,
        reader,
    }
}

impl Pipe {
    /// Waits for the pipe to close until `deadline`; false when it did not.
    fn wait(&self, deadline: Instant) -> bool {
        let left = deadline.saturating_duration_since(Instant::now());
        !matches!(
            self.done.recv_timeout(left),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    }

    /// Stops the reader, which closes the pipe, and gives what arrived. On
    /// Unix it also waits for the reader's thread to end.
    fn finish(self) -> String {
        self.stop.store(true, Ordering::SeqCst);
        if cfg!(unix) {
            let _ = self.reader.join();
        }
        String::from_utf8_lossy(&self.buf.lock().unwrap()).into_owned()
    }
}

impl Exec {
    /// `run_input` that stops reading and kills the program once more than
    /// `max_stdout` bytes arrived, as Go's `io.LimitReader` bounds a body
    /// whatever its transfer encoding (`daemon.go:212`).
    pub fn run_capped(
        &self,
        ctx: &Ctx,
        name: &str,
        args: &[String],
        max_stdout: usize,
    ) -> Result<String, RunError> {
        self.exec(ctx, None, name, args, Some(max_stdout))
    }

    fn exec(
        &self,
        ctx: &Ctx,
        stdin: Option<&str>,
        name: &str,
        args: &[String],
        limit: Option<usize>,
    ) -> Result<String, RunError> {
        let what = format!("{} {}", name, redact_args(args).join(" "));
        if let Some(e) = ctx.err() {
            return Err(RunError::new(None, format!("{what}: {e}")));
        }
        let mut cmd = Command::new(name);
        cmd.args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                return Err(RunError::new(
                    None,
                    format!(
                        "{what}: fork/exec {name}: {}: ",
                        crate::gojson::go_io_text(&e)
                    ),
                ));
            }
        };
        if let (Some(text), Some(mut w)) = (stdin, child.stdin.take()) {
            let text = text.to_owned();
            std::thread::spawn(move || {
                let _ = w.write_all(text.as_bytes());
            });
        }
        let over = Arc::new(AtomicBool::new(false));
        let out_p = read_pipe(child.stdout.take().expect("piped"), limit, over.clone());
        let err_p = read_pipe(child.stderr.take().expect("piped"), None, over.clone());
        let mut killed = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) => {}
                Err(_) => break None,
            }
            if !killed && (ctx.err().is_some() || over.load(Ordering::SeqCst)) {
                let _ = child.kill();
                killed = true;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let deadline = Instant::now() + WAIT_DELAY;
        let drained = out_p.wait(deadline) & err_p.wait(deadline);
        let out = out_p.finish();
        let errb = err_p.finish();
        let status = match status {
            Some(s) => s,
            None => return Err(RunError::new(None, format!("{what}: wait failed: "))),
        };
        let mut msg = errb.trim().to_owned();
        if msg.is_empty() {
            msg = out.trim().to_owned();
        }
        let msg = tail(&msg, 2000).to_owned();
        if over.load(Ordering::SeqCst) {
            return Err(RunError {
                exit_code: None,
                message: format!(
                    "{what}: output passed {} bytes: {msg}",
                    limit.unwrap_or_default()
                ),
                stdout: out,
            });
        }
        if status.success() && !killed {
            if !drained {
                // Go: `exec.ErrWaitDelay` when only the pipes outlived the program.
                return Err(RunError {
                    exit_code: None,
                    message: format!("{what}: exec: WaitDelay expired before I/O complete: {msg}"),
                    stdout: out,
                });
            }
            return Ok(out);
        }
        let code = status.code();
        let exit = match code {
            Some(c) => format!("exit status {c}"),
            None => {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    match status.signal() {
                        Some(9) => "signal: killed".to_owned(),
                        Some(s) => format!("signal: {s}"),
                        None => "exit status -1".to_owned(),
                    }
                }
                #[cfg(not(unix))]
                {
                    "exit status -1".to_owned()
                }
            }
        };
        Err(RunError {
            exit_code: code,
            message: format!("{what}: {exit}: {msg}"),
            stdout: out,
        })
    }
}

impl Runner for Exec {
    fn run_input(
        &self,
        ctx: &Ctx,
        stdin: Option<&str>,
        name: &str,
        args: &[String],
    ) -> Result<String, RunError> {
        self.exec(ctx, stdin, name, args, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_long_args_like_go() {
        let long = "x".repeat(130);
        let r = redact_args(&[long, "short".into()]);
        assert_eq!(r[0], format!("{}…", "x".repeat(60)));
        assert_eq!(r[1], "short");
    }

    #[cfg(unix)]
    #[test]
    fn exec_error_carries_exit_code_and_stderr() {
        let e = Exec
            .run(
                &Ctx::background(),
                "/bin/sh",
                &["-c", "echo nope >&2; exit 113"],
            )
            .unwrap_err();
        assert_eq!(e.exit_code, Some(113));
        assert_eq!(
            e.message,
            "/bin/sh -c echo nope >&2; exit 113: exit status 113: nope"
        );
        let ok = Exec
            .run_input(&Ctx::background(), Some("abc"), "/bin/cat", &[])
            .unwrap();
        assert_eq!(ok, "abc");
    }

    #[cfg(unix)]
    #[test]
    fn a_grandchild_holding_the_pipe_cannot_hold_the_caller() {
        // The shell exits at once; its background child keeps stdout open
        // for 30 s. Go's WaitDelay returns after 5 s with ErrWaitDelay.
        let t = Instant::now();
        let e = Exec
            .run(
                &Ctx::background(),
                "/bin/sh",
                &["-c", "echo hi; sleep 30 &"],
            )
            .unwrap_err();
        assert!(t.elapsed() < Duration::from_secs(15), "{:?}", t.elapsed());
        assert!(
            e.message
                .contains("exec: WaitDelay expired before I/O complete"),
            "{}",
            e.message
        );
        assert_eq!(e.stdout, "hi\n");
    }

    /// A write to a pipe whose reader is gone fails, so the background child
    /// itself reports whether the runner closed both pipes.
    #[cfg(unix)]
    #[test]
    fn both_pipes_are_closed_when_the_wait_ends() {
        let d = tempfile::tempdir().unwrap();
        let args = [
            "-c".to_owned(),
            "( trap '' PIPE; while [ ! -e \"$1/go\" ]; do sleep 0.1; done; \
              echo late && : >\"$1/stdout-open\"; \
              echo late >&2 && : >\"$1/stderr-open\"; \
              : >\"$1/end\" ) & echo hi"
                .to_owned(),
            "sh".to_owned(),
            d.path().display().to_string(),
        ];
        let e = Exec
            .run_input(&Ctx::background(), None, "/bin/sh", &args)
            .unwrap_err();
        assert_eq!(e.stdout, "hi\n");
        std::fs::write(d.path().join("go"), "").unwrap();
        let t = Instant::now();
        while !d.path().join("end").exists() && t.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(d.path().join("end").exists());
        for f in ["stdout-open", "stderr-open"] {
            assert!(!d.path().join(f).exists(), "{f}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn capped_output_stops_the_program() {
        let t = Instant::now();
        let args = [
            "-c".to_owned(),
            "while :; do echo 1234567890; done".to_owned(),
        ];
        let e = Exec
            .run_capped(&Ctx::background(), "/bin/sh", &args, 65)
            .unwrap_err();
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        assert!(
            e.message.contains("output passed 65 bytes"),
            "{}",
            e.message
        );
        let ok = Exec
            .run_capped(
                &Ctx::background(),
                "/bin/sh",
                &["-c".into(), "echo 203.0.113.7".into()],
                65,
            )
            .unwrap();
        assert_eq!(ok, "203.0.113.7\n");
    }
}
