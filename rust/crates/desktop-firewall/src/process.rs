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

async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Some(mut pipe) = pipe {
        let _ = pipe.read_to_end(&mut buf).await;
    }
    buf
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
                None => Err(FirewallError::Failed(format!(
                    "{label} timed out after {}s",
                    timeout.map_or(0, |t| t.as_secs())
                ))),
            },
        }
    };
    match stopped {
        Ok((status, stdout, stderr)) => {
            let status = status
                .map_err(|e| FirewallError::Failed(format!("{label} execution failed: {e}")))?;
            Ok(Output {
                status,
                stdout,
                stderr,
            })
        }
        Err(err) => {
            // Kill and reap the direct child before reporting.
            let _ = child.kill().await;
            Err(err)
        }
    }
}
