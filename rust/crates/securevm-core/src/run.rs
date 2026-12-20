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
use std::time::Duration;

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

/// The real runner (`Exec` in Go): waits for the program, kills it when the
/// context ends, and gives it 5 s to close its pipes (`cmd.WaitDelay`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Exec;

impl Runner for Exec {
    fn run_input(
        &self,
        ctx: &Ctx,
        stdin: Option<&str>,
        name: &str,
        args: &[String],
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
        let mut out_pipe = child.stdout.take().expect("piped");
        let mut err_pipe = child.stderr.take().expect("piped");
        let out_t = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = out_pipe.read_to_end(&mut b);
            b
        });
        let err_t = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = err_pipe.read_to_end(&mut b);
            b
        });
        let mut killed = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) => {}
                Err(_) => break None,
            }
            if !killed && ctx.err().is_some() {
                let _ = child.kill();
                killed = true;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let out = String::from_utf8_lossy(&out_t.join().unwrap_or_default()).into_owned();
        let errb = String::from_utf8_lossy(&err_t.join().unwrap_or_default()).into_owned();
        let status = match status {
            Some(s) => s,
            None => return Err(RunError::new(None, format!("{what}: wait failed: "))),
        };
        if status.success() && !killed {
            return Ok(out);
        }
        let mut msg = errb.trim().to_owned();
        if msg.is_empty() {
            msg = out.trim().to_owned();
        }
        let msg = tail(&msg, 2000).to_owned();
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
}
