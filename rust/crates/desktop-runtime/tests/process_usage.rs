//! What a program and the processes that it started use, read from the real system. The program is
//! this file again, so it runs on every system.

use cashpilot_desktop_runtime::process_probe::configure_detached_process_group;
use cashpilot_desktop_runtime::process_usage::{Usage, UsageMeter};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const ROLE: &str = "CASHPILOT_TEST_USAGE_ROLE";
const LONG: Duration = Duration::from_secs(60);
const HELD_MB: usize = 64;

/// This file as the program (`leader`) or as what the program starts (`helper`). Each ends when
/// the one that started it does.
#[test]
fn as_the_program() {
    let Ok(role) = std::env::var(ROLE) else {
        return;
    };
    let held = std::hint::black_box(vec![1u8; HELD_MB << 20]);
    if role == "helper" {
        std::thread::spawn(|| {
            let _ = std::io::stdin().read_to_end(&mut Vec::new());
            std::process::exit(0);
        });
        println!("ready");
        loop {
            std::hint::black_box(&held);
        }
    }
    let mut helper = again("helper").spawn().unwrap();
    wait_for(&lines(&mut helper), "ready");
    println!("ready");
    for line in std::io::stdin().lines() {
        if line.unwrap() == "end the helper" {
            helper.kill().unwrap();
            helper.wait().unwrap();
            println!("ended");
        }
    }
    std::hint::black_box(&held);
}

fn again(role: &str) -> Command {
    let mut again = Command::new(std::env::current_exe().unwrap());
    again.args(["--exact", "as_the_program", "--nocapture"]);
    again.env(ROLE, role);
    again.stdin(Stdio::piped()).stdout(Stdio::piped());
    again
}

fn lines(of: &mut Child) -> Receiver<String> {
    let out = BufReader::new(of.stdout.take().unwrap());
    let (send, lines) = channel();
    std::thread::spawn(move || {
        for line in out.lines().map_while(Result::ok) {
            let _ = send.send(line);
        }
    });
    lines
}

/// The harness of the tests can write in the same line.
fn wait_for(lines: &Receiver<String>, word: &str) {
    while !lines.recv_timeout(LONG).unwrap().contains(word) {}
}

struct Program {
    child: Child,
    to: ChildStdin,
    lines: Receiver<String>,
}

impl Program {
    fn start() -> Self {
        let mut program = again("leader");
        configure_detached_process_group(&mut program);
        let mut child = program.spawn().unwrap();
        let lines = lines(&mut child);
        wait_for(&lines, "ready");
        let to = child.stdin.take().unwrap();
        Self { child, to, lines }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn end_the_helper(&mut self) {
        writeln!(self.to, "end the helper").unwrap();
        wait_for(&self.lines, "ended");
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Look until the processor is as asked for.
fn until(meter: &UsageMeter, pid: u32, is: impl Fn(f64) -> bool) -> Usage {
    let late = Instant::now() + LONG;
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let now = meter.measure(pid, true);
        if now.cpu_percent.is_some_and(&is) {
            return now;
        }
        assert!(Instant::now() < late, "{now:?}");
    }
}

#[test]
fn a_busy_helper_counts_until_it_ends() {
    let mut program = Program::start();
    let pid = program.pid();
    let (group, alone) = (UsageMeter::default(), UsageMeter::default());
    let first = group.measure(pid, true);
    let first_alone = alone.measure(pid, false);
    assert_eq!((first.cpu_percent, first_alone.cpu_percent), (None, None));
    let (both, one) = (first.memory_mb.unwrap(), first_alone.memory_mb.unwrap());
    let half = HELD_MB as f64 / 2.0;
    assert!(
        one > half && both > one + half && both < 1024.0,
        "{both} {one}"
    );

    // One thread is busy. A computer with much other work gives it less than a whole core.
    let busy = until(&group, pid, |cpu| cpu > 10.0);
    assert!(busy.cpu_percent.unwrap() < 150.0, "{busy:?}");
    let idle = alone.measure(pid, false).cpu_percent.unwrap();
    assert!(idle < 5.0, "the program alone: {idle}");

    program.end_the_helper();
    let left = group.measure(pid, true);
    assert!(left.memory_mb.unwrap() < both - half, "{left:?} {both}");
    until(&group, pid, |cpu| cpu < 5.0);
}

#[test]
fn a_program_that_ended_has_no_figures() {
    let mut program = Program::start();
    let meter = UsageMeter::default();
    let first = meter.measure(program.pid(), true);
    assert!(first.memory_mb.is_some());
    program.child.kill().unwrap();
    program.child.wait().unwrap();
    // The handle of an ended child keeps its number on Windows, and nothing is left in it.
    let now = meter.measure(program.pid(), true);
    if cfg!(unix) {
        assert_eq!(now, Usage::default());
    }
    assert_eq!(now.cpu_percent, None);

    let own = std::process::id();
    let looks = |forget: bool| {
        meter.measure(own, false);
        if forget {
            meter.keep_only(&[]);
        }
        std::thread::sleep(Duration::from_millis(1100));
        meter.measure(own, false).cpu_percent
    };
    assert!(looks(false).is_some());
    assert_eq!(looks(true), None);
}
