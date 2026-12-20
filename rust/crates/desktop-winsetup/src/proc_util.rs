//! Bounded child-process runner that kills the process at its deadline
//! (matching Go `exec.CommandContext`, M5).

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Error from running a bounded child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedExecError {
    TimedOut,
    Io(String),
}

/// Spawn `cmd` with piped stdout/stderr, read both streams without pipe deadlock,
/// and kill + reap the child if it runs past `timeout`.
///
/// On Windows the child is put in its own job object, and the deadline terminates the
/// whole job, so a process `powershell.exe` or `wsl.exe` started cannot keep the
/// output pipes open (and this call waiting) after the deadline. Every path returns
/// only after the child is reaped and both reader threads have ended.
pub fn run_command_bounded(
    cmd: &mut Command,
    timeout: Duration,
) -> Result<Output, BoundedExecError> {
    let deadline = Instant::now() + timeout;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| BoundedExecError::Io(e.to_string()))?;
    #[cfg(windows)]
    let job = win_job::Job::assign(&child);

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stdout_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stderr_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });

    let kill = |child: &mut std::process::Child| {
        #[cfg(windows)]
        if let Some(ref job) = job {
            job.terminate();
        }
        let _ = child.kill();
        let _ = child.wait();
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    kill(&mut child);
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return Err(BoundedExecError::TimedOut);
                }
                thread::sleep((deadline - now).min(Duration::from_millis(25)));
            }
            Err(e) => {
                kill(&mut child);
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err(BoundedExecError::Io(e.to_string()));
            }
        }
    };

    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win_job {
    use std::os::windows::io::AsRawHandle;
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };

    /// An unnamed job holding one child and every process it starts.
    pub(super) struct Job(HANDLE);

    impl Job {
        /// Create a job and put `child` in it. `None` when either call fails; the
        /// caller then still kills the child itself.
        pub(super) fn assign(child: &std::process::Child) -> Option<Self> {
            let h = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if h.is_null() {
                return None;
            }
            let job = Self(h);
            if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0 {
                return None;
            }
            Some(job)
        }

        pub(super) fn terminate(&self) {
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
}
