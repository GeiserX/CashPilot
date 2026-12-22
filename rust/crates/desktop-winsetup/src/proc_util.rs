//! Bounded child-process runner that kills the process at its deadline
//! (matching Go `exec.CommandContext`, M5).

use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Error from running a bounded child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedExecError {
    TimedOut,
    Io(String),
}

/// How long the output readers get to finish once every process that could hold the
/// pipes is gone (or, without a job object, once the deadline has passed).
const READER_GRACE: Duration = Duration::from_millis(500);

/// Spawn `cmd` with piped stdout/stderr, read both streams without pipe deadlock,
/// and kill + reap the child if it runs past `timeout`.
///
/// On Windows the child starts suspended with `CREATE_NO_WINDOW | CREATE_SUSPENDED`
/// (this replaces any creation flags the caller set). It is put in its own job object
/// before it runs, so it cannot start a process outside the job. If the job cannot be
/// made, the call fails closed: the still-suspended child is killed and an error is
/// returned. When the call ends, the job is terminated, so no process `powershell.exe`
/// or `wsl.exe` started outlives it.
///
/// The call returns by the deadline plus [`READER_GRACE`], even when a process that
/// inherited the output pipes keeps them open: the readers are waited for with a bound
/// and abandoned after it.
pub fn run_command_bounded(
    cmd: &mut Command,
    timeout: Duration,
) -> Result<Output, BoundedExecError> {
    #[cfg(windows)]
    {
        run_command_bounded_with(cmd, timeout, win_job::Job::contain)
    }
    #[cfg(not(windows))]
    {
        run_command_bounded_with(cmd, timeout, |_: &Child| Ok(NoJob))
    }
}

/// What holds the child's process tree for [`run_command_bounded_with`].
pub(crate) trait ProcessTree {
    /// Kill every process in the tree.
    fn terminate(&self);
}

/// No job object (non-Windows): only the direct child is killed.
#[cfg(not(windows))]
pub(crate) struct NoJob;

#[cfg(not(windows))]
impl ProcessTree for NoJob {
    fn terminate(&self) {}
}

/// [`run_command_bounded`] with the job step injected, so tests can make it fail.
pub(crate) fn run_command_bounded_with<J, F>(
    cmd: &mut Command,
    timeout: Duration,
    contain: F,
) -> Result<Output, BoundedExecError>
where
    J: ProcessTree,
    F: FnOnce(&Child) -> Result<J, String>,
{
    let deadline = Instant::now() + timeout;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| BoundedExecError::Io(e.to_string()))?;
    let job = match contain(&child) {
        Ok(job) => job,
        Err(e) => {
            // Fail closed. On Windows the child is still suspended, so it has
            // started nothing yet and killing it ends the whole tree.
            let _ = child.kill();
            let _ = child.wait();
            return Err(BoundedExecError::Io(format!(
                "could not put the child process in a job object: {e}"
            )));
        }
    };

    let mut readers = Readers {
        stdout: Stream::Reading(spawn_reader(child.stdout.take())),
        stderr: Stream::Reading(spawn_reader(child.stderr.take())),
    };

    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    timed_out = true;
                    break None;
                }
                thread::sleep((deadline - now).min(Duration::from_millis(25)));
            }
            Err(e) => {
                job.terminate();
                let _ = child.kill();
                let _ = child.wait();
                readers.wait(Instant::now() + READER_GRACE);
                return Err(BoundedExecError::Io(e.to_string()));
            }
        }
    };
    if timed_out {
        job.terminate();
        let _ = child.kill();
        let _ = child.wait();
        readers.wait(Instant::now() + READER_GRACE);
        return Err(BoundedExecError::TimedOut);
    }
    let status = status.expect("child exited");

    // The child has exited. A process it started may still hold the pipes: wait for
    // the readers until the deadline, then end the tree and give them a short grace.
    // A stream that has already ended is kept: its reader sends only once.
    if !readers.wait(deadline) {
        job.terminate();
        readers.wait(Instant::now() + READER_GRACE);
    }
    job.terminate();
    match (readers.stdout, readers.stderr) {
        (Stream::Ended(stdout), Stream::Ended(stderr)) => Ok(Output {
            status,
            stdout,
            stderr,
        }),
        _ => Err(BoundedExecError::TimedOut),
    }
}

/// Read a pipe to its end on a thread; the bytes arrive on the returned channel.
fn spawn_reader<R: Read + Send + 'static>(pipe: Option<R>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = pipe {
            let _ = r.read_to_end(&mut buf);
        }
        // The receiver is gone when the caller gave up on this reader.
        let _ = tx.send(buf);
    });
    rx
}

/// One output pipe: still being read, or all its bytes.
enum Stream {
    Reading(mpsc::Receiver<Vec<u8>>),
    Ended(Vec<u8>),
}

impl Stream {
    /// Wait until `until` for the end of the pipe, unless it already ended.
    fn wait(&mut self, until: Instant) -> bool {
        if let Self::Reading(rx) = self
            && let Ok(bytes) = rx.recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            *self = Self::Ended(bytes);
        }
        matches!(self, Self::Ended(_))
    }
}

/// The child's two output pipes.
struct Readers {
    stdout: Stream,
    stderr: Stream,
}

impl Readers {
    /// Whether both pipes ended by `until`. It may be called again with a later time;
    /// a pipe that ended keeps its bytes. A reader still blocked when the caller gives
    /// up is abandoned; it ends when the last pipe holder exits.
    fn wait(&mut self, until: Instant) -> bool {
        let stdout = self.stdout.wait(until);
        let stderr = self.stderr.wait(until);
        stdout && stderr
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) mod win_job {
    use super::ProcessTree;
    use std::os::windows::io::AsRawHandle;
    use std::ptr;
    use windows_sys::Win32::Foundation::{CloseHandle, FALSE, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_LIMIT_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    /// An unnamed job holding one child and every process it starts. The job is
    /// created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so closing its last handle
    /// (a drop, an early return or an unwind) ends every process still in it.
    pub(crate) struct Job(HANDLE);

    impl Job {
        /// Put a child started with `CREATE_SUSPENDED` in a new kill-on-close job, then
        /// let it run. Any failure is an error; the caller then kills the
        /// still-suspended child.
        pub(crate) fn contain(child: &std::process::Child) -> Result<Self, String> {
            let h = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if h.is_null() {
                return Err(format!(
                    "CreateJobObjectW: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let job = Self(h);
            let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
                BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
                ..Default::default()
            };
            let set = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if set == 0 {
                return Err(format!(
                    "SetInformationJobObject(KILL_ON_JOB_CLOSE): {}",
                    std::io::Error::last_os_error()
                ));
            }
            if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0 {
                return Err(format!(
                    "AssignProcessToJobObject: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if let Err(e) = resume_threads(child.id()) {
                // The child may already run; end the whole job before failing.
                job.terminate();
                return Err(e);
            }
            Ok(job)
        }
    }

    impl ProcessTree for Job {
        fn terminate(&self) {
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Resume every thread of process `pid` (a new suspended process has one).
    fn resume_threads(pid: u32) -> Result<(), String> {
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snap == INVALID_HANDLE_VALUE {
            return Err(format!(
                "CreateToolhelp32Snapshot: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut resumed = 0usize;
        let mut failed: Option<String> = None;
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..THREADENTRY32::default()
        };
        let mut more = unsafe { Thread32First(snap, &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                let th = unsafe { OpenThread(THREAD_SUSPEND_RESUME, FALSE, entry.th32ThreadID) };
                if th.is_null() {
                    failed = Some(format!("OpenThread: {}", std::io::Error::last_os_error()));
                } else {
                    if unsafe { ResumeThread(th) } == u32::MAX {
                        failed = Some(format!("ResumeThread: {}", std::io::Error::last_os_error()));
                    } else {
                        resumed += 1;
                    }
                    unsafe { CloseHandle(th) };
                }
            }
            more = unsafe { Thread32Next(snap, &mut entry) } != 0;
        }
        unsafe { CloseHandle(snap) };
        if let Some(e) = failed {
            return Err(e);
        }
        if resumed == 0 {
            return Err("no thread of the child process was found to resume".to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A job step that always fails, as `AssignProcessToJobObject` can.
    struct NeverJob;
    impl ProcessTree for NeverJob {
        fn terminate(&self) {}
    }

    fn long_running() -> Command {
        #[cfg(windows)]
        {
            let mut c = Command::new("cmd");
            c.args(["/C", "echo started& ping -n 30 127.0.0.1 >NUL"]);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = Command::new("sh");
            c.args(["-c", "echo started; exec sleep 30"]);
            c
        }
    }

    #[test]
    fn a_failed_job_step_fails_closed_and_kills_the_child() {
        let start = Instant::now();
        let res = run_command_bounded_with(
            &mut long_running(),
            Duration::from_secs(20),
            |_: &Child| -> Result<NeverJob, String> { Err("assignment refused".to_owned()) },
        );
        match res {
            Err(BoundedExecError::Io(msg)) => {
                assert!(msg.contains("job object"), "{msg}");
                assert!(msg.contains("assignment refused"), "{msg}");
            }
            other => panic!("expected a fail-closed error, got {other:?}"),
        }
        // The child was killed and reaped, not left to run for 30 s.
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
    }

    /// Closing the job handle without `terminate` (a drop or an unwind) still ends
    /// every process in the tree: the child `cmd.exe` and the `ping.exe` it started,
    /// which holds the stdout pipe.
    #[cfg(windows)]
    #[test]
    fn closing_the_job_handle_kills_the_whole_tree() {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
        let mut child = Command::new("cmd")
            .args(["/C", "ping -n 30 127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()
            .unwrap();
        let job = win_job::Job::contain(&child).expect("job with kill-on-close");
        let mut stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            // The first byte shows ping is running and holds the pipe.
            let mut first = [0u8; 1];
            let started = stdout.read_exact(&mut first).is_ok();
            tx.send(("started", started)).ok();
            let mut rest = Vec::new();
            let _ = stdout.read_to_end(&mut rest);
            tx.send(("eof", true)).ok();
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap(),
            ("started", true)
        );
        let closed_at = Instant::now();
        drop(job);
        // EOF needs every holder of the pipe gone, ping.exe included.
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("the tree must die when the job handle closes"),
            ("eof", true)
        );
        assert!(closed_at.elapsed() < Duration::from_secs(5));
        // The child itself is gone too. (Kill-on-close ends processes with exit
        // code 0, so the status says nothing about how it ended.)
        let waited = Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(
                waited.elapsed() < Duration::from_secs(5),
                "cmd.exe still runs after the job handle closed"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The child exits at once but leaves a process holding the output pipes for 30 s.
    #[test]
    fn a_descendant_holding_the_pipes_cannot_hold_the_call_past_its_deadline() {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.args(["/C", "start /B ping -n 30 127.0.0.1& echo parent done"]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new("sh");
            c.args(["-c", "sleep 30 & echo parent done"]);
            c
        };
        let start = Instant::now();
        let res = run_command_bounded(&mut cmd, Duration::from_secs(2));
        let took = start.elapsed();
        assert!(
            took < Duration::from_secs(2) + READER_GRACE + Duration::from_secs(2),
            "took {took:?}"
        );
        // On Windows the job ends the pipe holder, so the output is complete.
        #[cfg(windows)]
        {
            let out = res.expect("output after the job ended the pipe holder");
            assert!(
                String::from_utf8_lossy(&out.stdout).contains("parent done"),
                "{:?}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
        #[cfg(not(windows))]
        assert_eq!(res.unwrap_err(), BoundedExecError::TimedOut);
    }

    /// The child exits and its stdout ends, but a process it started keeps stderr
    /// open until the tree is ended. The stdout read before that is not lost.
    #[cfg(unix)]
    #[test]
    fn output_read_before_the_tree_ends_is_kept() {
        /// Ends the one process whose PID the child wrote to a file.
        struct PidFileTree(std::path::PathBuf);
        impl ProcessTree for PidFileTree {
            fn terminate(&self) {
                // Taken once, so a second call cannot signal a reused PID.
                if let Ok(pid) = std::fs::read_to_string(&self.0) {
                    let _ = std::fs::remove_file(&self.0);
                    let _ = Command::new("kill").arg(pid.trim()).status();
                }
            }
        }
        let pid_file =
            std::env::temp_dir().join(format!("cp-winsetup-stderr-holder-{}", std::process::id()));
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            r#"sleep 30 >/dev/null & echo "$!" > "$1"; echo out; echo err >&2"#,
            "sh",
        ])
        .arg(&pid_file);
        let tree = PidFileTree(pid_file.clone());
        let res = run_command_bounded_with(&mut cmd, Duration::from_secs(2), |_: &Child| Ok(tree));
        let out = res.expect("both streams ended once the tree was gone");
        assert!(out.status.success());
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.stderr, b"err\n");
        assert!(!pid_file.exists(), "the tree was not ended");
    }
}
