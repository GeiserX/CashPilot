//! Runs the real `scripts/cashpilot-vm` with made-up host facts.
//!
//! The script runs as root on the user's host, so these tests only source it and call
//! its functions. Every path it writes as root is under a folder of the test, and
//! `docs/secure-vm.md` has the proof on a real host.

use regex::Regex;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, mpsc};
use std::time::Duration;
use tempfile::TempDir;

/// The script kills processes by PID, and the tests hand it made-up ones (4242, 5151):
/// a real kill would reach whatever runs under that PID on the test box. Every bash a
/// test starts sources `kill_guard.sh` first (`BASH_ENV`), and `PATH` has a kill and a
/// pkill that do the same. See that file for what passes.
const KILL_GUARD: &str = include_str!("kill_guard.sh");

static SHIMS: LazyLock<TempDir> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("guard.sh"), KILL_GUARD).unwrap();
    for name in ["kill", "pkill"] {
        executable(
            &dir.path().join(name),
            &format!("#!/bin/bash\n{name} \"$@\"\n"),
        );
    }
    dir
});

/// The first program of that name on the `PATH` of the test run.
pub fn which(name: &str) -> Option<PathBuf> {
    which_in(name, &std::env::var("PATH").unwrap_or_default())
}

pub fn which_in(name: &str, path: &str) -> Option<PathBuf> {
    path.split(':')
        .map(|dir| Path::new(dir).join(name))
        .find(|file| fs::metadata(file).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0))
}

pub fn executable(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// The script under test. `mutants.rs` points the variable at a broken copy.
pub fn script() -> PathBuf {
    std::env::var_os("CPVM_SCRIPT_UNDER_TEST").map_or_else(
        || root().join("scripts/cashpilot-vm").canonicalize().unwrap(),
        PathBuf::from,
    )
}

pub fn script_path() -> String {
    path_str(&script())
}

pub fn script_text() -> String {
    read(&script())
}

pub fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

pub fn path_str(path: &Path) -> String {
    path.to_str().unwrap().to_string()
}

fn uid() -> u32 {
    fs::metadata("/proc/self").unwrap().uid()
}

/// An owner for a Desktop install: this user, or nobody when the tests run as root.
pub fn owner() -> String {
    match uid() {
        0 => "65534".to_string(),
        uid => uid.to_string(),
    }
}

pub fn is_root() -> bool {
    uid() == 0
}

/// One finished bash.
pub struct Done {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Done {
    #[track_caller]
    pub fn ok(&self) -> String {
        assert_eq!(self.code, 0, "{}{}", self.stdout, self.stderr);
        self.stdout.clone()
    }
}

/// One bash of a test, with the kill guard loaded and a `TMPDIR` that goes with it.
pub struct Bash {
    command: Command,
    input: Option<String>,
    limit: u64,
    guard: TempDir,
    _tmp: TempDir,
}

impl Bash {
    pub fn new(args: &[&str]) -> Self {
        Self::start("bash", args)
    }

    fn start(program: &str, args: &[&str]) -> Self {
        let shims = SHIMS.path();
        let (guard, tmp) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for name in ["refused", "seen"] {
            fs::write(guard.path().join(name), "").unwrap();
        }
        let token = guard.path().file_name().unwrap().to_str().unwrap();
        let mut command = Command::new(program);
        command
            .args(args)
            .env("TMPDIR", tmp.path())
            .env("CASHPILOT_VM_TEST", "1")
            .env("BASH_ENV", shims.join("guard.sh"))
            .env("CPVM_TEST_TOKEN", token)
            .env("CPVM_KILL_SEEN", guard.path().join("seen"))
            .env("CPVM_KILL_LOG", guard.path().join("refused"))
            .env(
                "CPVM_REAL_PKILL",
                which("pkill").unwrap_or_else(|| "/bin/false".into()),
            )
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    shims.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            );
        Self {
            command,
            input: None,
            limit: 300,
            guard,
            _tmp: tmp,
        }
    }

    pub fn env(mut self, key: &str, value: &str) -> Self {
        self.command.env(key, value);
        self
    }

    pub fn clean_env(mut self) -> Self {
        self.command.env_clear();
        self
    }

    pub fn current_dir(mut self, dir: &Path) -> Self {
        self.command.current_dir(dir);
        self
    }

    pub fn input(mut self, text: &str) -> Self {
        self.input = Some(text.to_string());
        self
    }

    pub fn limit(mut self, seconds: u64) -> Self {
        self.limit = seconds;
        self
    }

    /// Runs it, and fails when the script signalled a process that the test did not start.
    #[track_caller]
    pub fn done(mut self) -> Done {
        let mut child = self
            .command
            .stdin(if self.input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(text) = &self.input {
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(text.as_bytes()).unwrap();
        }
        let pid = child.id().to_string();
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let mut stderr = child.stderr.take().unwrap();
            let errors = std::thread::spawn(move || {
                let mut bytes = Vec::new();
                stderr.read_to_end(&mut bytes).map(|_| bytes)
            });
            let mut stdout = Vec::new();
            child.stdout.take().unwrap().read_to_end(&mut stdout).ok();
            let _ = send.send((child.wait(), stdout, errors.join()));
        });
        let Ok((status, stdout, stderr)) = receive.recv_timeout(Duration::from_secs(self.limit))
        else {
            let _ = Command::new("kill").args(["-KILL", &pid]).status();
            panic!("the script did not end in {} s", self.limit);
        };
        let refused = read(&self.guard.path().join("refused"));
        assert!(
            refused.is_empty(),
            "the script signalled a process this test did not start:\n{refused}"
        );
        Done {
            code: status.unwrap().code().unwrap_or(-1),
            stdout: String::from_utf8(stdout).unwrap(),
            stderr: String::from_utf8_lossy(&stderr.unwrap().unwrap()).into_owned(),
        }
    }
}

/// Every path the script writes as root goes under a folder of the test's own: CI runs
/// these tests without root, and as root they must not touch the host.
pub const ROOT_PATHS: &str = r#"
_RP=$(mktemp -d)
RUN_DIR=$_RP/run; DESKTOP_DIR=$_RP/desktop; STATUS_DIR=$_RP/status; WRAPPER=$_RP/wrapper; BIN=$_RP/bin
CONF_DIR=$_RP/conf; CONF=$_RP/conf/config; NETNS_ETC=$_RP/netns; UNIT_DIR=$_RP/units
"#;

const RUN: &str = r#"
# The real egress_ip, for the tests of its own rules.
eval "orig_$(declare -f egress_ip)"
NET_BASE=10.213.0; derive_net
UI_IP=192.168.1.50; UI_PORT=8080; HOST_PORT=18081
STATE=$(mktemp -d)/cashpilot-vm; mkdir -p "$STATE"
host_addrs() { printf '%s\n' 192.168.1.10 100.101.102.103; }
host_connected_public() { echo 203.0.113.0/24; }
egress_ip() { echo 198.51.100.7; }
# No guest process unless a test says so: the host's own processes, or a
# missing pgrep, never decide a test.
pgrep() { return 1; }
"#;

/// Sources `script`, then runs `body` with `args` as `$1`, `$2`...
#[track_caller]
pub fn bash(body: &str, script: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
    let script = path_str(script);
    let mut run = Bash::new(&[&["-c", body, "bash", &script], args].concat());
    for (key, value) in env {
        run = run.env(key, value);
    }
    run.done().ok()
}

/// Sources the script in server mode with stubbed host facts, then runs `body`.
#[track_caller]
pub fn run(body: &str, args: &[&str]) -> String {
    let body = [
        "\nset -euo pipefail\nsource \"$1\"; shift\n",
        ROOT_PATHS,
        RUN,
        body,
    ]
    .concat();
    bash(&body, &script(), args, &[])
}

const DESKTOP: &str = r#"
set -euo pipefail
source "$1"; shift
T=$(mktemp -d)
DESKTOP=1; OWNER_UID=$(id -u)
DESKTOP_DIR=$T/desktop; WRAPPER=$T/wrapper; BIN=$T/bin; RUN_DIR=$T/run; STATUS_DIR=$T/status; UNIT_DIR=$T/units
CONF_DIR=$T/conf; CONF=$T/conf/config; NETNS_ETC=$T/netns
STATE=$T/state/cashpilot-vm; mkdir -p "$STATE" "$RUN_DIR"
NET_BASE=10.213.0; derive_net
pgrep() { return 1; }
# A netwatch run publishes its count, as on a running install.
echo "ab 0" >"$RUN_DIR/net.events"
"#;

/// Sources the script in Desktop mode with every root path under `$T`, then runs `body`.
pub struct Desktop {
    body: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    detached: bool,
}

pub fn desktop(body: &str, args: &[&str]) -> Desktop {
    Desktop {
        body: [DESKTOP, body].concat(),
        args: args.iter().map(ToString::to_string).collect(),
        env: Vec::new(),
        detached: false,
    }
}

impl Desktop {
    pub fn env(mut self, key: &str, value: &str) -> Self {
        self.env.push((key.to_string(), value.to_string()));
        self
    }

    /// In a session of its own, so the script has no terminal.
    pub fn detached(mut self) -> Self {
        self.detached = true;
        self
    }

    #[track_caller]
    pub fn done(self) -> Done {
        let script = script_path();
        let mut args = vec!["-c", &self.body, "bash", &script];
        args.extend(self.args.iter().map(String::as_str));
        let mut run = if self.detached {
            args.insert(0, "bash");
            Bash::start("setsid", &args)
        } else {
            Bash::new(&args)
        };
        for key in ["CASHPILOT_API_KEY", "SUDO_UID"] {
            run.command.env_remove(key);
        }
        for (key, value) in &self.env {
            run = run.env(key, value);
        }
        run.done()
    }

    #[track_caller]
    pub fn ok(self) -> String {
        self.done().ok()
    }
}

// --- reading what a run printed

pub trait Text {
    fn text(&self) -> &str;

    fn split_lines(&self) -> Vec<String> {
        self.text().lines().map(str::to_string).collect()
    }

    fn words(&self) -> Vec<String> {
        self.text().split_whitespace().map(str::to_string).collect()
    }

    fn parts(&self, at: &str) -> Vec<String> {
        self.text().split(at).map(str::to_string).collect()
    }

    /// At most `cuts` cuts, from the left.
    fn parts_n(&self, at: &str, cuts: usize) -> Vec<String> {
        self.text()
            .splitn(cuts + 1, at)
            .map(str::to_string)
            .collect()
    }

    /// At most `cuts` cuts, from the right, with the parts in reading order.
    fn rparts_n(&self, at: &str, cuts: usize) -> Vec<String> {
        let mut parts: Vec<_> = self
            .text()
            .rsplitn(cuts + 1, at)
            .map(str::to_string)
            .collect();
        parts.reverse();
        parts
    }
}

impl<T: AsRef<str> + ?Sized> Text for T {
    fn text(&self) -> &str {
        self.as_ref()
    }
}

pub trait Lines {
    fn lines(&self) -> &[String];

    fn has(&self, line: &str) -> bool {
        self.lines().iter().any(|l| l == line)
    }

    fn has_all(&self, lines: &[&str]) -> bool {
        lines.iter().all(|l| self.has(l))
    }

    /// Where the first such line is.
    #[track_caller]
    fn at(&self, line: &str) -> usize {
        let found = self.lines().iter().position(|l| l == line);
        found.unwrap_or_else(|| panic!("no {line:?} in {:?}", self.lines()))
    }

    fn times(&self, line: &str) -> usize {
        self.lines().iter().filter(|l| *l == line).count()
    }

    /// What follows `start` in each line that begins with it.
    fn tails(&self, start: &str) -> Vec<String> {
        let tails = self.lines().iter().filter_map(|l| l.strip_prefix(start));
        tails.map(str::to_string).collect()
    }

    /// What follows `start` in the first line that begins with it.
    #[track_caller]
    fn tail(&self, start: &str) -> String {
        let tails = self.tails(start);
        let first = tails.into_iter().next();
        first.unwrap_or_else(|| panic!("no {start:?} in {:?}", self.lines()))
    }
}

impl Lines for [String] {
    fn lines(&self) -> &[String] {
        self
    }
}

/// A list of lines, from anything that prints.
macro_rules! lines {
    ($($line:expr),* $(,)?) => { vec![$($line.to_string()),*] };
}
pub(crate) use lines;

/// One test for each case of a table: `name(arguments);` runs the function above it.
macro_rules! cases {
    ($check:ident { $($case:ident($($arg:expr),* $(,)?);)+ }) => {
        mod $check {
            #[allow(unused_imports)]
            use super::*;
            $(
                #[test]
                fn $case() {
                    super::$check($($arg),*);
                }
            )+
        }
    };
}
pub(crate) use cases;

#[track_caller]
pub fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text:?}"))
}

#[track_caller]
pub fn items(value: &Value) -> &Vec<Value> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("no list: {value}"))
}

#[track_caller]
pub fn texts(value: &Value) -> Vec<String> {
    let text = |v: &Value| v.as_str().unwrap_or_else(|| panic!("{value}")).to_string();
    items(value).iter().map(text).collect()
}

#[track_caller]
pub fn int(text: &str) -> i64 {
    text.trim()
        .parse()
        .unwrap_or_else(|e| panic!("{e}: {text:?}"))
}

#[track_caller]
pub fn float(text: &str) -> f64 {
    text.trim()
        .parse()
        .unwrap_or_else(|e| panic!("{e}: {text:?}"))
}

/// Exactly `N` parts.
#[track_caller]
pub fn take<T: std::fmt::Debug, const N: usize>(parts: Vec<T>) -> [T; N] {
    parts.try_into().unwrap()
}

#[track_caller]
pub fn head(mut lines: Vec<String>) -> (String, Vec<String>) {
    let first = lines.remove(0);
    (first, lines)
}

pub fn sorted(mut lines: Vec<String>) -> Vec<String> {
    lines.sort();
    lines
}

pub fn set_of<T: AsRef<str>>(lines: &[T]) -> BTreeSet<String> {
    lines.iter().map(|l| l.as_ref().to_string()).collect()
}

pub fn search(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).unwrap().is_match(text)
}

pub fn full_match(pattern: &str, text: &str) -> bool {
    search(&format!("^(?:{pattern})$"), text) && !text.ends_with('\n')
}

/// The first group of the first match.
#[track_caller]
pub fn group(pattern: &str, text: &str) -> String {
    let found = Regex::new(pattern).unwrap().captures(text);
    found.unwrap_or_else(|| panic!("no {pattern:?} in {text:?}"))[1].to_string()
}

pub fn sub(pattern: &str, with: &str, text: &str) -> String {
    let pattern = Regex::new(pattern).unwrap();
    pattern.replace_all(text, with).into_owned()
}

/// A `readonly` value of the script, as it is written.
#[track_caller]
pub fn pin_in(name: &str, script: &str) -> String {
    group(&format!(r"(?m)^readonly {name}=(\S+)$"), script)
}

#[track_caller]
pub fn pin(name: &str) -> String {
    pin_in(name, &script_text())
}
