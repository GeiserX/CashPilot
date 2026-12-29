//! The processor and the memory of one program.
//!
//! Go `gopsutilStats` (native.go:1015-1036) looks twice at the process that it started and waits
//! 200 ms between. Here the difference is taken to the look before, so nobody waits. What the
//! program started itself does not count, as there. What cannot be read is not known, and never 0.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Two looks that are closer than this give no useful difference.
const APART: Duration = Duration::from_secs(1);

/// What a process used since its start, and has in memory now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Used {
    /// In the units of the system. With it the process is known, as a number is given out again.
    start: u64,
    processor: Duration,
    memory: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// In % of one core, so four busy cores are 400.
    pub cpu_percent: Option<f64>,
    pub memory_mb: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
struct Look {
    at: Instant,
    used: Used,
    cpu_percent: Option<f64>,
}

/// Remembers the last look at each program.
#[derive(Default)]
pub struct UsageMeter(Mutex<BTreeMap<u32, Look>>);

impl UsageMeter {
    /// What the process `pid` uses. The first look at one has no processor yet.
    pub fn measure(&self, pid: u32) -> Usage {
        let mut looks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let before = looks.remove(&pid);
        let at = Instant::now();
        let Some(used) = system::read(pid) else {
            return Usage::default();
        };
        let look = next_look(before, at, used);
        looks.insert(pid, look);
        Usage {
            cpu_percent: look.cpu_percent,
            memory_mb: Some(used.memory as f64 / 1024.0 / 1024.0),
        }
    }

    /// Forget every program that is not one of `pids`.
    pub fn keep_only(&self, pids: &[u32]) {
        let mut looks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        looks.retain(|pid, _| pids.contains(pid));
    }
}

/// The look that the next one is compared with.
fn next_look(before: Option<Look>, at: Instant, used: Used) -> Look {
    let mut cpu_percent = None;
    // Another process can have the number now.
    if let Some(before) = before.filter(|b| b.used.start == used.start) {
        let apart = at.saturating_duration_since(before.at);
        if apart < APART {
            return before;
        }
        let busy = used.processor.saturating_sub(before.used.processor);
        cpu_percent = Some(busy.as_secs_f64() / apart.as_secs_f64() * 100.0);
    }
    Look {
        at,
        used,
        cpu_percent,
    }
}

/// The line of `/proc/<pid>/stat`.
#[cfg(any(target_os = "linux", test))]
fn from_stat(line: &str, ticks_a_second: u64, page: u64) -> Option<Used> {
    // The name of the program can have spaces and brackets.
    let (_, rest) = line.rsplit_once(')')?;
    let rest: Vec<&str> = rest.split_whitespace().collect();
    // It has ended, and only its line is left until its parent asks for the result.
    if matches!(rest.first(), Some(&("Z" | "X"))) {
        return None;
    }
    let number = |at: usize| rest.get(at)?.parse::<u64>().ok();
    let ticks = number(11)? + number(12)?;
    Some(Used {
        start: number(19)?,
        processor: Duration::from_secs_f64(ticks as f64 / ticks_a_second as f64),
        memory: number(21)? * page,
    })
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod system {
    fn setting(name: i32) -> Option<u64> {
        // SAFETY: it only answers a number.
        let value = unsafe { libc::sysconf(name) };
        u64::try_from(value).ok().filter(|v| *v > 0)
    }

    pub fn read(pid: u32) -> Option<super::Used> {
        let line = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
        super::from_stat(
            &String::from_utf8_lossy(&line),
            setting(libc::_SC_CLK_TCK)?,
            setting(libc::_SC_PAGESIZE)?,
        )
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod system {
    use std::time::Duration;

    /// The system counts the time of a process in ticks, and only an Intel processor has one a
    /// nanosecond.
    #[allow(deprecated)]
    fn time(ticks: u64) -> Option<Duration> {
        let mut base = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: `base` is written once.
        if unsafe { libc::mach_timebase_info(&mut base) } != 0 || base.denom == 0 {
            return None;
        }
        let nanos = u128::from(ticks) * u128::from(base.numer) / u128::from(base.denom);
        Some(Duration::from_nanos(nanos.try_into().ok()?))
    }

    pub fn read(pid: u32) -> Option<super::Used> {
        let pid = pid.try_into().ok()?;
        // SAFETY: a zeroed one is valid, and this flavour writes exactly this struct.
        let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        let done =
            unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, (&raw mut info).cast()) };
        if done != 0 {
            return None;
        }
        Some(super::Used {
            start: info.ri_proc_start_abstime,
            processor: time(info.ri_user_time.checked_add(info.ri_system_time)?)?,
            memory: info.ri_resident_size,
        })
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod system {
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, STILL_ACTIVE};
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    fn number(time: FILETIME) -> u64 {
        u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
    }

    pub fn read(pid: u32) -> Option<super::Used> {
        // SAFETY: the handle is closed below, and each answer is written into a value of its type.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return None;
            }
            let [mut start, mut end, mut kernel, mut user]: [FILETIME; 4] = std::mem::zeroed();
            let mut memory: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let mut code = 0;
            // The system answers for an ended process too, as long as any program has a handle of
            // it. So this is asked last: the process can end between the questions. One that ends
            // with the code 259, which is STILL_ACTIVE, still counts as running.
            let done = GetProcessTimes(process, &mut start, &mut end, &mut kernel, &mut user) != 0
                && K32GetProcessMemoryInfo(process, &mut memory, size) != 0
                && GetExitCodeProcess(process, &mut code) != 0
                && code == STILL_ACTIVE as u32;
            CloseHandle(process);
            done.then(|| super::Used {
                start: number(start),
                // The system counts in steps of 100 ns.
                processor: Duration::from_nanos((number(kernel) + number(user)) * 100),
                memory: memory.WorkingSetSize as u64,
            })
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod system {
    pub fn read(_: u32) -> Option<super::Used> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The processor at each look: seconds since the first one, the start of the process, and the
    /// seconds that it was busy since then.
    fn looks(all: &[(u64, u64, u64)]) -> Vec<Option<f64>> {
        let first = Instant::now();
        let mut before = None;
        let mut out = Vec::new();
        for (after, start, busy) in all {
            let used = Used {
                start: *start,
                processor: Duration::from_secs(*busy),
                memory: 5,
            };
            let look = next_look(before, first + Duration::from_secs(*after), used);
            out.push(look.cpu_percent);
            before = Some(look);
        }
        out
    }

    #[test]
    fn the_processor_is_the_difference_to_the_look_before() {
        let all = [(0, 1, 500), (10, 1, 506), (20, 1, 506), (30, 1, 546)];
        assert_eq!(looks(&all), [None, Some(60.0), Some(0.0), Some(400.0)]);
    }

    #[test]
    fn a_number_that_was_given_out_again_is_another_process() {
        let all = [(0, 1, 5), (10, 9, 50), (20, 9, 51)];
        assert_eq!(looks(&all), [None, None, Some(10.0)]);
    }

    #[test]
    fn two_looks_at_the_same_moment_give_one_answer() {
        let all = [(0, 1, 5), (10, 1, 6), (10, 1, 9), (20, 1, 9)];
        assert_eq!(looks(&all), [None, Some(10.0), Some(10.0), Some(30.0)]);
    }

    #[test]
    fn a_line_of_linux_has_the_page_size_and_the_clock_of_the_system() {
        let line = "42 (a ) b) S 1 40 40 0 -1 4194560 9 0 0 0 150 50 7 7 20 0 3 0 777 1000 100 18";
        let used = Used {
            start: 777,
            processor: Duration::from_secs(2),
            memory: 100 * 16_384,
        };
        assert_eq!(from_stat(line, 100, 16_384), Some(used));
        assert_eq!(from_stat("42 (a) S 1 40", 100, 4096), None);
        for ended in ["b) Z 1", "b) X 1"] {
            assert_eq!(from_stat(&line.replace("b) S 1", ended), 100, 4096), None);
        }
    }

    /// Read from the real system: this process, and one that ended while its handle is still open.
    #[test]
    fn a_process_is_measured_while_it_runs() {
        let meter = UsageMeter::default();
        let own = std::process::id();
        let later = || {
            std::thread::sleep(APART + Duration::from_millis(100));
            meter.measure(own)
        };
        let first = meter.measure(own);
        assert_eq!(first.cpu_percent, None);
        let memory = first.memory_mb.unwrap();
        assert!((1.0..4096.0).contains(&memory), "{memory}");
        assert!(later().cpu_percent.is_some());
        meter.keep_only(&[]);
        assert_eq!(later().cpu_percent, None, "it was forgotten");

        let mut ended = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = ended.id();
        ended.wait().unwrap();
        assert_eq!(meter.measure(pid), Usage::default());
        drop(ended);
    }
}
