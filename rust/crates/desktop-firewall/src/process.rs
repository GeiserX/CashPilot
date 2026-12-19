//! Run a helper process to completion, and stop it when the call is cancelled or
//! times out (Go `exec.CommandContext`).
//!
//! Dropping tokio's `wait_with_output` future leaves the process running. A firewall
//! read could then outlive its timeout, and a firewall change could still land after
//! the caller was told it was cancelled. Here the direct child is killed and reaped
//! before the call returns.

use cashpilot_desktop_app::FirewallError;
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

/// Drain `pipe` to its end. A read error is returned, never a partial buffer, so a
/// zero exit status cannot pass incomplete output off as the whole of it.
async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut buf).await?;
    }
    Ok(buf)
}

/// Run `cmd` and collect its output. On `cancel` the result is
/// [`FirewallError::Cancelled`]; after `timeout` it is a failure naming the limit. In
/// both cases the process is killed and waited for first. `label` names the program
/// in error messages.
pub async fn run_to_output(
    mut cmd: Command,
    label: &str,
    timeout: Option<Duration>,
    cancel: CancellationToken,
) -> Result<Output, FirewallError> {
    if cancel.is_cancelled() {
        return Err(FirewallError::Cancelled);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // A backstop if this future itself is dropped mid-wait.
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| FirewallError::Failed(format!("failed to start {label}: {e}")))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let stopped = {
        let run = async { tokio::join!(child.wait(), read_all(stdout), read_all(stderr)) };
        let limited = async {
            match timeout {
                Some(limit) => tokio::time::timeout(limit, run).await.ok(),
                None => Some(run.await),
            }
        };
        tokio::select! {
            _ = cancel.cancelled() => Err(FirewallError::Cancelled),
            res = limited => match res {
                Some((status, out, err)) => Ok((status, out, err)),
                // The limit as given (`200ms`, `8s`), as Go's `time.Duration` prints it.
                None => Err(FirewallError::Failed(format!(
                    "{label} timed out after {:?}",
                    timeout.unwrap_or_default()
                ))),
            },
        }
    };
    let collected = stopped.and_then(|(status, stdout, stderr)| {
        let status =
            status.map_err(|e| FirewallError::Failed(format!("{label} execution failed: {e}")))?;
        let stdout = stdout
            .map_err(|e| FirewallError::Failed(format!("could not read {label} output: {e}")))?;
        let stderr = stderr
            .map_err(|e| FirewallError::Failed(format!("could not read {label} errors: {e}")))?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    });
    if collected.is_err() {
        // Kill and reap the direct child before reporting (a no-op once it exited).
        let _ = child.kill().await;
    }
    collected
}

#[cfg(test)]
mod tests {
    use super::read_all;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::{AsyncRead, ReadBuf};

    /// Hands out some bytes, then fails.
    struct FailsAfterBytes(bool);

    impl AsyncRead for FailsAfterBytes {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            if self.0 {
                return Poll::Ready(Err(std::io::Error::other("pipe broke")));
            }
            self.0 = true;
            buf.put_slice(b"partial");
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn a_pipe_that_fails_after_some_bytes_is_an_error() {
        let res = read_all(Some(FailsAfterBytes(false))).await;
        assert!(res.is_err(), "partial output passed as complete: {res:?}");
    }
}
