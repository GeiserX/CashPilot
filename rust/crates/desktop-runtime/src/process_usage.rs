//! The processor and the memory of a program and of every process in its group.
//!
//! Go `gopsutilStats` (native.go:1015-1036) looks twice at the one process that it started and
//! waits 200 ms between. Here the difference is taken to the look before, so nobody waits, and the
//! processes that the program started count too. What cannot be read is not known, and never 0.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Two looks that are closer than this give no useful difference.
const APART: Duration = Duration::from_secs(1);

/// A process by its number and its start in the units of the system: a number is given out again.
type Id = (u32, u64);
type Members = BTreeMap<Id, Used>;

/// What one process used since its start, and has in memory now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Used {
    processor: Duration,
    memory: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// In % of one core, so four busy cores are 400.
    pub cpu_percent: Option<f64>,
    pub memory_mb: Option<f64>,
}

struct Look {
    at: Instant,
    leader: Id,
    members: Members,
    cpu_percent: Option<f64>,
}

/// Remembers the last look at each program.
#[derive(Default)]
pub struct UsageMeter(Mutex<BTreeMap<u32, Look>>);

impl UsageMeter {
    /// What the program `pid` uses, with its whole group when `with_group`. The first look at a
    /// program has no processor yet.
    pub fn measure(&self, pid: u32, with_group: bool) -> Usage {
        let mut looks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let before = looks.remove(&pid);
        let known = before.iter().flat_map(|l| l.members.keys().copied());
        let known = known.collect::<Vec<_>>();
        let at = Instant::now();
        let Some(members) = system::members(pid, with_group, &known) else {
            return Usage::default();
        };
        let Some(look) = next_look(before, pid, at, members) else {
            return Usage::default();
        };
        let (look, memory) = look;
        let cpu_percent = look.cpu_percent;
        looks.insert(pid, look);
        Usage {
            cpu_percent,
            memory_mb: Some(memory as f64 / 1024.0 / 1024.0),
        }
    }

    /// Forget every program that is not one of `pids`.
    pub fn keep_only(&self, pids: &[u32]) {
        let mut looks = self.0.lock().unwrap_or_else(|e| e.into_inner());
        looks.retain(|pid, _| pids.contains(pid));
    }
}

/// The look that the next one is compared with, and the memory now.
fn next_look(before: Option<Look>, pid: u32, at: Instant, members: Members) -> Option<(Look, u64)> {
    let leader = *members.keys().find(|(of, _)| *of == pid)?;
    let memory = members.values().map(|m| m.memory).sum();
    // Another program can have the number now.
    let before = before.filter(|b| b.leader == leader);
    if let Some(before) = before {
        let apart = at.saturating_duration_since(before.at);
        if apart < APART {
            return Some((before, memory));
        }
        let cpu_percent = Some(percent(&before.members, &members, apart));
        let look = Look {
            at,
            leader,
            members,
            cpu_percent,
        };
        return Some((look, memory));
    }
    let look = Look {
        at,
        leader,
        members,
        cpu_percent: None,
    };
    Some((look, memory))
}

/// Each process is compared with itself. One that is new started since then, so all of its time
/// counts. What one used that ended meanwhile is not known, and it takes nothing from the others.
fn percent(before: &Members, now: &Members, apart: Duration) -> f64 {
    let used = now.iter().map(|(id, now)| {
        let then = before.get(id).map(|b| b.processor).unwrap_or_default();
        now.processor.saturating_sub(then)
    });
    used.sum::<Duration>().as_secs_f64() / apart.as_secs_f64() * 100.0
}

/// One line of `/proc/<pid>/stat`: the group of the process, its start, and what it uses.
#[cfg(any(target_os = "linux", test))]
fn from_stat(line: &str, ticks_a_second: u64, page: u64) -> Option<(u32, u64, Used)> {
    // The name of the program can have spaces and brackets.
    let (_, rest) = line.rsplit_once(')')?;
    let rest: Vec<&str> = rest.split_whitespace().collect();
    let number = |at: usize| rest.get(at)?.parse::<u64>().ok();
    let ticks = number(11)? + number(12)?;
    let used = Used {
        processor: Duration::from_secs_f64(ticks as f64 / ticks_a_second as f64),
        memory: number(21)? * page,
    };
    Some((rest.get(2)?.parse().ok()?, number(19)?, used))
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod system {
    use super::{Id, Members, from_stat};

    fn setting(name: i32) -> Option<u64> {
        // SAFETY: it only answers a number.
        let value = unsafe { libc::sysconf(name) };
        u64::try_from(value).ok().filter(|v| *v > 0)
    }

    /// `None` when one of them cannot be read.
    pub fn members(pid: u32, with_group: bool, _known: &[Id]) -> Option<Members> {
        let ticks = setting(libc::_SC_CLK_TCK)?;
        let page = setting(libc::_SC_PAGESIZE)?;
        let mut all = Members::new();
        let mut add = |of: u32| -> Option<()> {
            let line = match std::fs::read(format!("/proc/{of}/stat")) {
                Ok(line) => line,
                // It ended after the list was read.
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        || e.raw_os_error() == Some(libc::ESRCH) =>
                {
                    return Some(());
                }
                Err(_) => return None,
            };
            let line = String::from_utf8_lossy(&line);
            let (group, start, used) = from_stat(&line, ticks, page)?;
            if of == pid || group == pid {
                all.insert((of, start), used);
            }
            Some(())
        };
        if with_group {
            for entry in std::fs::read_dir("/proc").ok()? {
                if let Ok(of) = entry.ok()?.file_name().to_string_lossy().parse() {
                    add(of)?;
                }
            }
        } else {
            add(pid)?;
        }
        Some(all)
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod system {
    use super::{Id, Members, Used};
    use std::time::Duration;

    fn group(pid: u32) -> Option<Vec<i32>> {
        let mut pids = vec![0i32; 64];
        loop {
            let size = i32::try_from(std::mem::size_of_val(pids.as_slice())).ok()?;
            // SAFETY: the system writes at most `size` bytes into `pids`.
            let count = unsafe {
                libc::proc_listpgrppids(pid.try_into().ok()?, pids.as_mut_ptr().cast(), size)
            };
            let count = usize::try_from(count).ok()?;
            if count < pids.len() {
                pids.truncate(count);
                return Some(pids);
            }
            pids.resize(pids.len() * 2, 0);
        }
    }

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

    /// `None` when one of them cannot be read.
    pub fn members(pid: u32, with_group: bool, _known: &[Id]) -> Option<Members> {
        let mut pids = match with_group {
            true => group(pid)?,
            false => Vec::new(),
        };
        pids.push(pid.try_into().ok()?);
        let mut all = Members::new();
        for of in pids {
            // SAFETY: a zeroed one is valid, and this flavour writes exactly this struct.
            let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
            let done =
                unsafe { libc::proc_pid_rusage(of, libc::RUSAGE_INFO_V2, (&raw mut info).cast()) };
            if done != 0 {
                // It ended after the list was read.
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                    continue;
                }
                return None;
            }
            let used = Used {
                processor: time(info.ri_user_time.checked_add(info.ri_system_time)?)?,
                memory: info.ri_resident_size,
            };
            all.insert((of.try_into().ok()?, info.ri_proc_start_abstime), used);
        }
        Some(all)
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod system {
    use super::{Id, Members, Used};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, GetLastError, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// Each process with the one that started it.
    fn parents() -> Option<Vec<(u32, u32)>> {
        // SAFETY: the handle is closed below, and `entry` has the size that the system asks for.
        unsafe {
            let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if list == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut all = Vec::new();
            let mut more = Process32FirstW(list, &mut entry);
            while more != 0 {
                all.push((entry.th32ProcessID, entry.th32ParentProcessID));
                more = Process32NextW(list, &mut entry);
            }
            CloseHandle(list);
            Some(all)
        }
    }

    fn number(time: FILETIME) -> u64 {
        u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
    }

    /// The start of a process and what it uses, or `Some(None)` when it ended.
    fn read(pid: u32) -> Option<Option<(u64, Used)>> {
        // SAFETY: the handle is closed below, and each answer is written into a value of its type.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return (GetLastError() == ERROR_INVALID_PARAMETER).then_some(None);
            }
            let [mut start, mut end, mut kernel, mut user]: [FILETIME; 4] = std::mem::zeroed();
            let mut memory: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let done = GetProcessTimes(process, &mut start, &mut end, &mut kernel, &mut user) != 0
                && K32GetProcessMemoryInfo(process, &mut memory, size) != 0;
            CloseHandle(process);
            let used = Used {
                // The system counts in steps of 100 ns.
                processor: Duration::from_nanos((number(kernel) + number(user)) * 100),
                memory: memory.WorkingSetSize as u64,
            };
            done.then_some(Some((number(start), used)))
        }
    }

    /// Windows has no groups, so these are the processes that `pid` started, and those that they
    /// started. One of `known` stays when the process between them ended. `None` when one of them
    /// cannot be read.
    pub fn members(pid: u32, with_group: bool, known: &[Id]) -> Option<Members> {
        let (start, used) = read(pid)??;
        let mut all = Members::from([((pid, start), used)]);
        if !with_group {
            return Some(all);
        }
        for id in known {
            if let Some((start, used)) = read(id.0)?
                && start == id.1
            {
                all.insert(*id, used);
            }
        }
        let parents = parents()?;
        let mut next: Vec<Id> = all.keys().copied().collect();
        while let Some((parent, parent_start)) = next.pop() {
            for (child, _) in parents
                .iter()
                .filter(|(of, by)| *by == parent && *of != parent)
            {
                if all.keys().any(|(of, _)| of == child) {
                    continue;
                }
                // One that is older got its number from an earlier process.
                if let Some((start, used)) = read(*child)?
                    && start >= parent_start
                {
                    all.insert((*child, start), used);
                    next.push((*child, start));
                }
            }
        }
        Some(all)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod system {
    pub fn members(_: u32, _: bool, _: &[super::Id]) -> Option<super::Members> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEADER: Id = (10, 1);
    const HELPER: Id = (11, 2);

    fn of(all: &[(Id, u64)]) -> Members {
        let used = |seconds: &u64| Used {
            processor: Duration::from_secs(*seconds),
            memory: 5,
        };
        all.iter().map(|(id, s)| (*id, used(s))).collect()
    }

    /// The figures of the looks at `10`, each with the seconds since the first one.
    fn looks(all: &[(u64, Members)]) -> Vec<Option<f64>> {
        let start = Instant::now();
        let mut before = None;
        let mut out = Vec::new();
        for (after, members) in all {
            let at = start + Duration::from_secs(*after);
            let (look, memory) = next_look(before.take(), 10, at, members.clone()).unwrap();
            assert_eq!(memory, 5 * members.len() as u64);
            out.push(look.cpu_percent);
            before = Some(look);
        }
        out
    }

    #[test]
    fn the_first_look_has_no_processor() {
        let all = [
            (0, of(&[(LEADER, 500), (HELPER, 7)])),
            (10, of(&[(LEADER, 501), (HELPER, 12)])),
            (20, of(&[(LEADER, 501), (HELPER, 12)])),
        ];
        assert_eq!(looks(&all), [None, Some(60.0), Some(0.0)]);
    }

    #[test]
    fn a_helper_that_ended_takes_nothing_from_the_others() {
        let all = [
            (0, of(&[(LEADER, 5), (HELPER, 100)])),
            (10, of(&[(LEADER, 6)])),
        ];
        assert_eq!(looks(&all), [None, Some(10.0)]);
    }

    #[test]
    fn a_number_that_was_given_out_again_is_another_process() {
        // A new helper has the number of an ended one: all of its time is new.
        let again = (HELPER.0, 9);
        let all = [
            (0, of(&[(LEADER, 5), (HELPER, 1)])),
            (10, of(&[(LEADER, 5), (again, 2)])),
        ];
        assert_eq!(looks(&all), [None, Some(20.0)]);
        // Another program has the number of the leader: nothing is known of it yet.
        let all = [
            (0, of(&[(LEADER, 5)])),
            (10, of(&[((LEADER.0, 9), 50)])),
            (20, of(&[((LEADER.0, 9), 51)])),
        ];
        assert_eq!(looks(&all), [None, None, Some(10.0)]);
    }

    #[test]
    fn two_looks_at_the_same_moment_give_one_answer() {
        let all = [
            (0, of(&[(LEADER, 5)])),
            (10, of(&[(LEADER, 6)])),
            (10, of(&[(LEADER, 9)])),
            (20, of(&[(LEADER, 9)])),
        ];
        assert_eq!(looks(&all), [None, Some(10.0), Some(10.0), Some(30.0)]);
    }

    #[test]
    fn a_line_of_linux_has_the_page_size_and_the_clock_of_the_system() {
        let line = "42 (a ) b) S 1 40 40 0 -1 4194560 9 0 0 0 150 50 7 7 20 0 3 0 777 1000 100 18";
        let (group, start, used) = from_stat(line, 100, 16_384).unwrap();
        assert_eq!((group, start), (40, 777));
        assert_eq!(used.processor, Duration::from_secs(2));
        assert_eq!(used.memory, 100 * 16_384);
        assert_eq!(from_stat("42 (a) S 1 40", 100, 4096), None);
    }
}
