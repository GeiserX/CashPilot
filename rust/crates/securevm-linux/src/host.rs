//! The Linux Secure VM as Desktop reaches it. Desktop runs as the user and never as root: it reads
//! the files root writes, asks the guest's worker, and shows or starts the few root steps. The
//! first install is a command that the user runs with sudo. After it, Start, Stop and Remove go
//! through `pkexec` and the program that root installed, which takes one word.

use crate::client::{
    self, Answer, Container, DeployError, Presence, Removal as Removed, Target, WorkerError,
};
use crate::files::{
    self, Guest, Phase, Removal, Route, Tap, is_commit, parse_install, parse_removal, parse_status,
    probe_owner, read_owned,
};
use crate::status::{HostView, Readings, WRAPPER, freshness, map, map_proof, rows, sudo_line};
use crate::{LinuxAppSpec, PowerVerb};
use cashpilot_desktop_app::i18n;
use cashpilot_desktop_app::securevm::{
    PlaceError, Placement, ProgressFn, SecureVmStatus, VmDeploy,
};
use cashpilot_securevm_core::Ctx;
use cashpilot_securevm_core::types::{FENCE_HELD, NET_CONNECTED, Proof, RemoveResult, UndoPlan};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The script that makes the VM, as this repository has it.
const SCRIPT: &[u8] = include_bytes!("../../../../scripts/cashpilot-vm");
/// See `build.rs`. "" for a build without git.
const BUILD_COMMIT: &str = env!("CASHPILOT_BUILD_COMMIT");

const DESKTOP_DIR: &str = "/var/lib/cashpilot-vm-desktop";
const INSTALL_FILE: &str = "/var/lib/cashpilot-vm-desktop/install.json";
const KEY_FILE: &str = "/var/lib/cashpilot-vm-desktop/worker.key";
const FORWARD_POLICY_MARKER: &str = "/var/lib/cashpilot-vm-desktop/forward_policy_set";
const STATUS_FILE: &str = "/run/cashpilot-vm-status/status.json";
const REMOVE_FILE: &str = "/run/cashpilot-vm-status/remove.json";
const INSTALL_LOCK: &str = "/run/cashpilot-vm.install.lock";
const SERVER_UNIT: &str = "/etc/systemd/system/cashpilot-vm.service";
const SYSTEMD_DIR: &str = "/run/systemd/system";
const INSTALLED_SCRIPT: &str = "/usr/local/sbin/cashpilot-vm";

/// How long an answer of the worker counts.
const WORKER_FRESH: Duration = Duration::from_secs(10);
/// The worker reads its list again every ten minutes. For that long, what was done here counts more.
const LIST_AGE: Duration = Duration::from_secs(660);
/// The guard starts a proof within 75 s, and a proof takes up to 120 s.
const VERIFY_WAIT: Duration = Duration::from_secs(195);
const VERIFY_POLL: Duration = Duration::from_secs(3);

/// What root runs. It copies the script to a folder of its own, checks that copy and runs that
/// copy, so nobody can change the file between the check and the run. The values come as
/// parameters and never as part of this text. The folder is always in `/tmp`: a `TMPDIR` of the
/// user that came through sudo would put it where the user can change it, or put its name into a
/// command.
const INSTALL_SCRIPT: &str = r#"set -e && d=$(mktemp -d /tmp/cashpilot-vm.XXXXXX) && trap 'rm -rf -- "$d"' EXIT && cp -- "$1" "$d/cashpilot-vm" && echo "$2  $d/cashpilot-vm" | sha256sum -c --quiet - && bash "$d/cashpilot-vm" install --desktop --owner "$3" --ref "$4" --yes"#;

/// How a program ended.
#[derive(Clone, Debug, Default)]
pub struct Ended {
    /// `None`: a signal ended it.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// What Desktop asks the computer, beside the files root writes. A test has its own.
pub trait Machine: Send + Sync {
    fn x86_64(&self) -> bool {
        std::env::consts::ARCH == "x86_64"
    }
    fn uid(&self) -> u32 {
        rustix::process::getuid().as_raw()
    }
    /// Who writes the files of root. Only a test, which is not root, says another.
    fn root_uid(&self) -> u32 {
        0
    }
    fn kvm(&self) -> bool {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata("/dev/kvm").is_ok_and(|m| m.file_type().is_char_device())
    }
    fn uptime(&self) -> Option<f64> {
        let text = std::fs::read_to_string("/proc/uptime").ok()?;
        text.split_whitespace().next()?.parse().ok()
    }
    fn boot_id(&self) -> Option<String> {
        let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(id.trim().to_owned()).filter(|id| !id.is_empty())
    }
    /// Only root may open the lock, so the list of the kernel says whether someone holds it.
    fn lock_held(&self, path: &Path) -> Result<bool, String> {
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.to_string()),
        };
        let locks = std::fs::read_to_string("/proc/locks").map_err(|e| e.to_string())?;
        // `dev_t` has another width on other systems.
        #[allow(clippy::unnecessary_cast)]
        let dev = meta.dev() as rustix::fs::Dev;
        let (major, minor) = (rustix::fs::major(dev), rustix::fs::minor(dev));
        Ok(flock_held(&locks, major, minor, meta.ino()))
    }
    /// The commands of `path_json` and `host_addrs` in the script, so both sides read alike.
    fn host_view(&self, net_base: &str) -> Result<HostView, String> {
        let ip = |args: &[&str]| {
            let mut argv = vec![program("ip")];
            argv.extend(args.iter().map(|a| (*a).to_owned()));
            let out = self.run(&argv).map_err(|e| format!("ip: {e}"))?;
            if out.code != Some(0) {
                return Err(format!("ip {}: {}", args.join(" "), last_line(&out.stderr)));
            }
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        };
        let routes = ip(&["-4", "route", "show", "default", "table", "main"])?;
        let addrs = ip(&["-4", "-o", "addr", "show"])?;
        Ok(HostView {
            main_default: main_default(&routes),
            addrs: host_addrs(&addrs, net_base),
        })
    }
    fn ask(&self, target: &Target, key: &Path, uid: u32) -> Result<Answer, WorkerError> {
        client::ask(target, key, uid)
    }
    fn presence(
        &self,
        target: &Target,
        key: &Path,
        uid: u32,
        slug: &str,
    ) -> Result<Presence, WorkerError> {
        client::presence(target, key, uid, slug)
    }
    fn deploy(
        &self,
        target: &Target,
        key: &Path,
        uid: u32,
        slug: &str,
        deploy: &VmDeploy,
    ) -> Result<(), DeployError> {
        client::deploy(target, key, uid, slug, deploy)
    }
    fn remove(
        &self,
        target: &Target,
        key: &Path,
        uid: u32,
        slug: &str,
    ) -> Result<Removed, WorkerError> {
        client::remove(target, key, uid, slug)
    }
    /// Without a shell and without input: `pkexec` asks in a window.
    fn run(&self, argv: &[String]) -> std::io::Result<Ended> {
        let out = Command::new(&argv[0])
            .args(&argv[1..])
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()?;
        Ok(Ended {
            code: out.status.code(),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
    /// `$XDG_CACHE_HOME`, or `~/.cache`.
    fn cache_dir(&self) -> Option<PathBuf> {
        let xdg = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from);
        xdg.filter(|dir| dir.is_absolute())
            .or_else(|| Some(std::env::home_dir()?.join(".cache")))
    }
}

/// The real computer.
pub struct ThisComputer;
impl Machine for ThisComputer {}

/// The PATH of a desktop session often has no `/usr/sbin`.
fn program(name: &str) -> String {
    let mut all = ["/usr/sbin", "/sbin", "/usr/bin", "/bin"]
        .map(|dir| format!("{dir}/{name}"))
        .into_iter();
    all.find(|path| Path::new(path).is_file())
        .unwrap_or_else(|| name.to_owned())
}

/// A line of `/proc/locks` is `1: FLOCK ADVISORY WRITE 1234 00:19:5678 0 EOF`. One that waits for
/// the lock has `->` after the number, and holds nothing.
fn flock_held(locks: &str, major: u32, minor: u32, inode: u64) -> bool {
    let file = format!("{major:02x}:{minor:02x}:{inode}");
    locks.lines().any(|line| {
        let mut words = line.split_whitespace().skip(1);
        words.next() == Some("FLOCK") && words.nth(3) == Some(&file)
    })
}

/// The first line alone, read as `path_json` of the script reads it: the words after `dev` and
/// `via`. `None`: there is no default route.
fn main_default(routes: &str) -> Option<Route> {
    let words: Vec<&str> = routes.lines().next()?.split_whitespace().collect();
    let after = |name: &str| {
        let mut pairs = words.windows(2).skip(1).filter(|pair| pair[0] == name);
        pairs.next_back().map_or("", |pair| pair[1])
    };
    // The shell drops a blank in front: without a device, the gateway is read as the device.
    let read = format!("{} {}", after("dev"), after("via"));
    let mut read = read.split_whitespace().map(str::to_owned);
    Some(Route {
        dev: read.next().unwrap_or_default(),
        gateway: read.next().unwrap_or_default(),
    })
}

/// Every IPv4 address, without this computer's own loop and without the VM's network.
fn host_addrs(shown: &str, net_base: &str) -> Vec<String> {
    let guest = format!("{net_base}.");
    let addrs = shown.lines().filter_map(|line| {
        let addr = line.split_whitespace().nth(3)?.split('/').next()?;
        (!addr.starts_with("127.") && !addr.starts_with(&guest)).then(|| addr.to_owned())
    });
    let mut addrs: Vec<String> = addrs.collect();
    addrs.sort();
    addrs.dedup();
    addrs
}

fn last_line(text: &[u8]) -> String {
    let text = String::from_utf8_lossy(text);
    let last = text.lines().rev().map(str::trim).find(|l| !l.is_empty());
    last.unwrap_or_default().to_owned()
}

/// One word of a shell.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn install_command(script: &Path, sha: &str, uid: u32, commit: &str) -> Result<String, String> {
    let path = script.to_str().filter(|path| {
        // A line break would split the command where the user pastes it.
        path.starts_with('/') && !path.chars().any(char::is_control)
    });
    let path = path.ok_or("the folder for the script has a name that a command cannot carry")?;
    if uid == 0 {
        return Err("the Secure VM cannot belong to root".into());
    }
    if !is_commit(commit) {
        return Err("this build of the app does not name the commit that it comes from".into());
    }
    let values = [path, sha, &uid.to_string(), commit].map(quote).join(" ");
    Ok(format!("sudo sh -c {} sh {values}", quote(INSTALL_SCRIPT)))
}

/// Which file is at a path. Each result of a removal is a new file, and the wall clock can go
/// back, so its time alone does not tell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileId {
    Absent,
    Unread,
    Present {
        dev: u64,
        ino: u64,
        size: u64,
        ctime: (i64, i64),
    },
}

impl FileId {
    fn at(path: &Path) -> Self {
        match std::fs::symlink_metadata(path) {
            Ok(m) => Self::Present {
                dev: m.dev(),
                ino: m.ino(),
                size: m.size(),
                ctime: (m.ctime(), m.ctime_nsec()),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::Absent,
            Err(_) => Self::Unread,
        }
    }

    /// Nobody can say that a file is new when the earlier look failed.
    fn is_new_since(self, before: Self) -> bool {
        matches!(self, Self::Present { .. }) && before != Self::Unread && self != before
    }
}

/// What the last action left on the page.
#[derive(Default)]
struct Shown {
    command: String,
    /// The result file as it was before the page showed the sudo line for a removal.
    before: Option<FileId>,
    /// What that line did, once the user ran it, and what is wrong with it.
    removal: Option<(RemoveResult, String)>,
}

/// The last look at the worker. It counts for [`WORKER_FRESH`], and only for the same boot, install,
/// rules, guest and link.
struct Look {
    of: (String, String, i64, Guest, Tap),
    at: Instant,
    answer: Result<Answer, WorkerError>,
}

/// What an answer about one container said, or an action did. It is kept in memory alone: after a
/// start the worker's list is all there is, and that is old for ten minutes at most.
struct Note {
    install: String,
    slug: String,
    inside: bool,
    at: Instant,
}

#[derive(Default)]
struct Looks {
    last: Option<Look>,
    notes: Vec<Note>,
    /// The last list that was read, with its install: the question before a removal names what is
    /// in the VM also when the worker is silent by then.
    listed: Option<(String, Vec<Container>)>,
}

impl Looks {
    /// The worker's list, with what this app knows better.
    fn corrected(&self, install: &str, mut list: Vec<Container>) -> Vec<Container> {
        let notes = self.notes.iter();
        for note in notes.filter(|n| n.install == install && n.at.elapsed() <= LIST_AGE) {
            let there = list.iter().any(|c| c.slug == note.slug);
            if note.inside && !there {
                list.push(Container {
                    slug: note.slug.clone(),
                    name: format!("cashpilot-{}", note.slug),
                    status: String::new(),
                });
            } else if !note.inside {
                list.retain(|c| c.slug != note.slug);
            }
        }
        list
    }

    /// What is in the VM, as far as anybody said it since this app began.
    fn known(&self, install: &str) -> Vec<Container> {
        let listed = match &self.listed {
            Some((of, all)) if of == install => all.clone(),
            _ => Vec::new(),
        };
        self.corrected(install, listed)
    }
}

/// Makes the deploy of an earner for the worker with this client id, from what the user saved.
pub type DeployFn = Box<dyn Fn(&str, &str) -> Result<VmDeploy, String> + Send + Sync>;

/// The files, the worker and the root steps of the VM on this computer.
pub struct Host {
    machine: Box<dyn Machine>,
    /// In front of each path of root. "/" in the product.
    root: PathBuf,
    commit: String,
    script_sha: String,
    verify_wait: Duration,
    verify_poll: Duration,
    /// `None`: no earner can be put in.
    deploys: Option<DeployFn>,
    shown: Mutex<Shown>,
    looks: Mutex<Looks>,
}

fn t(key: &str, args: &[(&str, &str)]) -> String {
    i18n::t(&i18n::current(), key, args)
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Default for Host {
    fn default() -> Self {
        Self::new(Box::new(ThisComputer), "/".into(), BUILD_COMMIT)
    }
}

impl Host {
    pub fn new(machine: Box<dyn Machine>, root: PathBuf, commit: &str) -> Self {
        let sha = Sha256::digest(SCRIPT);
        Self {
            machine,
            root,
            commit: commit.to_owned(),
            script_sha: sha.iter().map(|b| format!("{b:02x}")).collect(),
            verify_wait: VERIFY_WAIT,
            verify_poll: VERIFY_POLL,
            deploys: None,
            shown: Mutex::default(),
            looks: Mutex::default(),
        }
    }

    pub fn with_verify_times(mut self, wait: Duration, poll: Duration) -> Self {
        (self.verify_wait, self.verify_poll) = (wait, poll);
        self
    }

    pub fn with_deploys(mut self, deploys: DeployFn) -> Self {
        self.deploys = Some(deploys);
        self
    }

    pub fn script_sha(&self) -> &str {
        &self.script_sha
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path.trim_start_matches('/'))
    }

    fn is(&self, path: &str, what: fn(&std::fs::Metadata) -> bool) -> bool {
        std::fs::symlink_metadata(self.path(path)).is_ok_and(|meta| what(&meta))
    }

    /// The command and the result on the page belong to the last action.
    pub fn begin(&self) {
        *locked(&self.shown) = Shown::default();
    }

    pub fn status(&self, apps: &[LinuxAppSpec]) -> SecureVmStatus {
        let result = self.result_of_the_sudo_line();
        let r = self.read();
        let mut st = map(&i18n::current(), &r);
        if st.available {
            let id = r.installed().map_or("", |install| &install.install_id);
            let known = locked(&self.looks).known(id);
            st.apps = Some(rows(&i18n::current(), &r, &known, apps));
        }
        if let Some((removal, error)) = result {
            (st.removal, st.last_error) = (Some(removal), error);
        }
        st
    }

    /// What the user's own run of the sudo line removed. A second run of it takes the place of the
    /// first one.
    fn result_of_the_sudo_line(&self) -> Option<(RemoveResult, String)> {
        let mut shown = locked(&self.shown);
        if let Some(before) = shown.before
            && let Some((removal, id)) = self.new_result(before)
        {
            let error = match removal.left.is_empty() {
                true => String::new(),
                false => t("go.linuxvm.leftBehind", &[]),
            };
            shown.before = Some(id);
            shown.removal = Some((page_removal(removal), error));
        }
        shown.removal.clone()
    }

    fn new_result(&self, before: FileId) -> Option<(Removal, FileId)> {
        let path = self.path(REMOVE_FILE);
        let id = FileId::at(&path);
        if !id.is_new_since(before) {
            return None;
        }
        let bytes = self.read_root(&path).ok()??;
        Some((parse_removal(&bytes).ok()?, id))
    }

    fn read(&self) -> Readings {
        let machine = &self.machine;
        let mut r = Readings {
            x86_64: machine.x86_64(),
            kvm: machine.kvm(),
            systemd: self.is(SYSTEMD_DIR, |m| m.is_dir()),
            server_unit: self.is(SERVER_UNIT, |_| true),
            desktop_dir: self.is(DESKTOP_DIR, |m| m.is_dir()),
            uid: machine.uid(),
            install: Ok(None),
            install_owner: None,
            status: self
                .read_root(&self.path(STATUS_FILE))
                .and_then(|bytes| bytes.map(|b| parse_status(&b)).transpose()),
            boot_id: machine.boot_id(),
            uptime: machine.uptime(),
            lock_held: Ok(false),
            host: None,
            worker: None,
            script_sha: self.script_sha.clone(),
            admin_command: locked(&self.shown).command.clone(),
        };
        r.install = self.read_root(&self.path(INSTALL_FILE)).and_then(|bytes| {
            let Some(bytes) = bytes else { return Ok(None) };
            parse_install(&bytes)
                .map(Some)
                .inspect_err(|_| r.install_owner = probe_owner(&bytes))
        });
        let Some(install) = r.installed().cloned() else {
            return r;
        };
        r.lock_held = machine.lock_held(&self.path(INSTALL_LOCK));
        if install.owner_uid != Some(r.uid) || install.phase != Phase::Ready {
            return r;
        }
        // Also for a VM of another version of the script: its earners can be taken out, and the
        // question before its removal names them.
        let Some(s) = r.report().cloned() else {
            return r;
        };
        if r.boot_id.as_ref() != Some(&s.boot_id) || s.install_id != install.install_id {
            return r;
        }
        r.host = Some(machine.host_view(&install.net_base));
        if !s.stopped && s.tap == Tap::Up && s.guest == Guest::Running {
            let mut answer = self.look(&install, &s, r.uid);
            if let Ok(Answer {
                containers: Ok(all),
                ..
            }) = &mut answer
            {
                let looks = locked(&self.looks);
                *all = looks.corrected(&install.install_id, std::mem::take(all));
            }
            r.worker = Some(answer);
        }
        r
    }

    /// One look at a time: a second reader waits for the first and takes its answer.
    fn look(
        &self,
        install: &files::Install,
        s: &files::GuardStatus,
        uid: u32,
    ) -> Result<Answer, WorkerError> {
        let of = (
            s.boot_id.clone(),
            install.install_id.clone(),
            s.r#gen,
            s.guest,
            s.tap,
        );
        let mut looks = locked(&self.looks);
        if let Some(last) = &looks.last
            && last.of == of
            && last.at.elapsed() <= WORKER_FRESH
        {
            return last.answer.clone();
        }
        let at = Instant::now();
        let answer = Target::of(install)
            .map_err(WorkerError::Other)
            .and_then(|target| self.machine.ask(&target, &self.path(KEY_FILE), uid));
        if let Ok(Answer {
            containers: Ok(all),
            ..
        }) = &answer
        {
            looks.listed = Some((install.install_id.clone(), all.clone()));
        }
        looks.last = Some(Look {
            of,
            at,
            answer: answer.clone(),
        });
        answer
    }

    /// Shows the one command that installs the VM as root. It does not wait for the user to run
    /// it: from then on the status alone moves the page.
    pub fn install(&self, _: &Ctx, _: &ProgressFn<'_>) -> Result<(), String> {
        let r = self.read();
        let st = map(&i18n::current(), &r);
        if !st.available {
            return Err(st.unavailable);
        }
        if r.desktop_dir || !matches!(r.install, Ok(None)) {
            // The script stops while its folder is there.
            return Err(t("go.linuxvm.undoFirst", &[]));
        }
        let failed = |why: String| t("go.linuxvm.cacheFailed", &[("error", &why)]);
        let script = self.write_script().map_err(|e| failed(e.to_string()))?;
        let command = install_command(&script, &self.script_sha, r.uid, &self.commit);
        locked(&self.shown).command = command.map_err(failed)?;
        Ok(())
    }

    /// A file that root wrote.
    fn read_root(&self, path: &Path) -> Result<Option<Vec<u8>>, String> {
        read_owned(path, self.machine.root_uid())
    }

    /// Whole or not at all. Root reads it through sudo and checks its own copy.
    fn write_script(&self) -> std::io::Result<PathBuf> {
        let cache = self.machine.cache_dir();
        let dir = cache.ok_or(std::io::ErrorKind::NotFound)?.join("cashpilot");
        std::fs::create_dir_all(&dir)?;
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(SCRIPT)?;
        file.as_file().sync_all()?;
        let path = dir.join(format!("cashpilot-vm-{}", self.script_sha));
        let file = file.persist(&path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o644))?;
        Ok(path)
    }

    /// Waits for the guard's own proof: Desktop cannot ask root for one. Only a proof of the rules
    /// that hold now counts.
    pub fn verify(&self, ctx: &Ctx, progress: &ProgressFn<'_>) -> Result<Proof, String> {
        let end = Instant::now() + self.verify_wait;
        loop {
            if let Some(why) = ctx.err() {
                return Err(why.to_string());
            }
            let r = self.read();
            let st = map(&i18n::current(), &r);
            if !st.available {
                return Err(st.unavailable);
            }
            if !st.installed {
                return Err(t("go.linuxvm.notInstalled", &[]));
            }
            if st.update_needed {
                return Err(st.reason);
            }
            let fresh = freshness(&i18n::current(), &r);
            let report = r.report().filter(|_| fresh.is_ok());
            if report.is_some_and(|s| s.stopped) {
                return Err(t("go.linuxvm.stopped", &[]));
            }
            if let Some(s) = report.filter(|s| !s.proof_running)
                && let Some(proof) = s.proof.as_ref().filter(|p| p.r#gen == s.r#gen)
            {
                return Ok(map_proof(&i18n::current(), proof));
            }
            if Instant::now() >= end {
                let docker_waits = matches!(&r.worker, Some(Ok(answer)) if !answer.status.docker);
                return Err(match (fresh, report) {
                    (Err(why), _) => why,
                    // The guard starts a proof only with the link up and Docker ready.
                    (_, Some(s)) if s.tap == Tap::Down => {
                        format!("{} {}", st.reason, st.hint).trim().to_owned()
                    }
                    _ if docker_waits => t("go.linuxvm.proofWaitsDocker", &[]),
                    _ => t("go.linuxvm.proofTimeout", &[]),
                });
            }
            progress(&t("go.linuxvm.waitingProof", &[]), -1.0);
            std::thread::sleep(self.verify_poll);
        }
    }

    pub fn power(&self, _: &Ctx, verb: PowerVerb) -> Result<(), String> {
        let st = self.status(&[]);
        if !st.available {
            return Err(st.unavailable);
        }
        let (code, out) = self.wrapper(verb.as_str())?;
        match code {
            0 => Ok(()),
            _ => Err(failed(code, &out.stderr)),
        }
    }

    /// Puts an earner in the VM, or takes it out. It never touches one on this computer. The worker
    /// is asked first and last, so an earlier try that nobody saw the end of settles here too.
    pub fn place(
        &self,
        _: &Ctx,
        slug: &str,
        place: Placement,
        progress: &ProgressFn<'_>,
    ) -> Result<(), PlaceError> {
        let r = self.read();
        let st = map(&i18n::current(), &r);
        let no = |why: String| Err(PlaceError::Other(why));
        let install = match r.installed() {
            Some(install) if st.available && st.installed => install,
            _ if !st.available => return no(st.unavailable),
            _ if st.unfinished => return no(st.reason),
            _ => return no(t("go.linuxvm.notInstalled", &[])),
        };
        let needs_held = || {
            let first = t("go.linuxvm.placeNeedsHeld", &[]);
            no(format!("{first} {}", st.reason).trim().to_owned())
        };
        let client_id = match &r.worker {
            Some(Ok(answer)) => &answer.status.client_id,
            _ if place == Placement::Vm => return needs_held(),
            _ if st.reason.is_empty() => return no(t("go.linuxvm.workerSilent", &[])),
            _ => return no(st.reason),
        };
        let target = Target::of(install).map_err(PlaceError::Other)?;
        let key = self.path(KEY_FILE);
        let there = || match self.machine.presence(&target, &key, r.uid, slug) {
            Ok(Presence::TooOld) => Err(t("go.linuxvm.workerTooOld", &[])),
            Ok(presence) => Ok(presence == Presence::There),
            Err(e) => Err(silent(e)),
        };
        let note = |inside| self.note(&install.install_id, slug, inside);

        if place == Placement::Vm {
            if there().map_err(PlaceError::Other)? {
                note(true);
                return Ok(());
            }
            if st.fence != FENCE_HELD || st.network != NET_CONNECTED {
                return needs_held();
            }
            let Some(deploys) = &self.deploys else {
                return no(t("go.securevm.unavailable", &[]));
            };
            let deploy = deploys(slug, client_id).map_err(PlaceError::Other)?;
            let placing = t("go.linuxvm.app.placing", &[]);
            progress(&placing, -1.0);
            let sent = self
                .machine
                .deploy(&target, &key, r.uid, slug, &deploy)
                .map_err(|e| match e {
                    DeployError::BadKey(why) => PlaceError::Other(silent(WorkerError::BadKey(why))),
                    DeployError::Refused(why) => PlaceError::Other(why),
                    DeployError::Unknown(why) => {
                        PlaceError::MayStillRun(format!("{placing} ({why})"))
                    }
                });
            sent?;
            note(true);
            return Ok(());
        }

        progress(&t("go.linuxvm.app.removing", &[]), -1.0);
        let removed = self.machine.remove(&target, &key, r.uid, slug);
        match removed.map_err(|e| PlaceError::Other(silent(e)))? {
            // A 404 can also mean that the worker does not know the service. The question below
            // tells the two apart.
            Removed::Done | Removed::Code(404) => {}
            Removed::Partly(left) => {
                return no(t("go.linuxvm.removeIncomplete", &[("detail", &left)]));
            }
            Removed::Code(code) => {
                let code = code.to_string();
                return no(t("go.linuxvm.removeAnswered", &[("status", &code)]));
            }
        }
        if there().map_err(PlaceError::Other)? {
            return no(t("go.linuxvm.stillInVM", &[]));
        }
        note(false);
        Ok(())
    }

    /// Whether `slug` is in the VM now, asked of its worker. `None`: nobody can say, because the VM
    /// is off or silent.
    pub fn inside(&self, slug: &str) -> Option<bool> {
        let bytes = self.read_root(&self.path(INSTALL_FILE)).ok()?;
        let Some(bytes) = bytes else {
            return Some(false);
        };
        let install = parse_install(&bytes).ok()?;
        match install.phase {
            // Nothing is put in before the setup is done.
            Phase::Installing | Phase::Removed => return Some(false),
            Phase::Ready | Phase::Removing => {}
        }
        let target = Target::of(&install).ok()?;
        let (key, uid) = (self.path(KEY_FILE), self.machine.uid());
        match self.machine.presence(&target, &key, uid, slug).ok()? {
            Presence::TooOld => None,
            presence => Some(presence == Presence::There),
        }
    }

    fn note(&self, install: &str, slug: &str, inside: bool) {
        let mut looks = locked(&self.looks);
        looks
            .notes
            .retain(|n| n.slug != slug && n.install == install);
        looks.notes.push(Note {
            install: install.to_owned(),
            slug: slug.to_owned(),
            inside,
            at: Instant::now(),
        });
    }

    /// Runs the wrapper as root. `Err`: it did not run, and this says why.
    fn wrapper(&self, verb: &str) -> Result<(i32, Ended), String> {
        let line = sudo_line(verb);
        let no_prompt = || {
            locked(&self.shown).command.clone_from(&line);
            Err(t("go.linuxvm.noAgent", &[("command", &line)]))
        };
        let argv = ["pkexec", WRAPPER, verb].map(str::to_owned);
        let out = match self.machine.run(&argv) {
            Ok(out) => out,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return no_prompt(),
            Err(e) => {
                let why = e.to_string();
                return Err(t("go.linuxvm.runFailed", &[("error", &why)]));
            }
        };
        match out.code.unwrap_or(-1) {
            126 => Err(t("go.linuxvm.adminCancelled", &[])),
            // Also when the script that the wrapper starts is gone, and sudo does not help then.
            127 if !self.is(INSTALLED_SCRIPT, |m| m.is_file())
                || !self.is(WRAPPER, |m| m.is_file()) =>
            {
                Err(t("go.linuxvm.brokenInstall", &[]))
            }
            127 => no_prompt(),
            // The wrapper's own: a wrong word, or no folder of root.
            code @ (2 | 3) => {
                let code = code.to_string();
                Err(t("go.linuxvm.badWrapper", &[("code", &code)]))
            }
            code => Ok((code, out)),
        }
    }

    pub fn undo(&self, _: &Ctx, progress: &ProgressFn<'_>) -> (RemoveResult, Result<(), String>) {
        let none = |why: String| (RemoveResult::default(), Err(why));
        // The VM of another user is not this user's to remove.
        let st = self.status(&[]);
        if !st.available {
            return none(st.unavailable);
        }
        progress(&t("go.linuxvm.removing", &[]), -1.0);
        let before = FileId::at(&self.path(REMOVE_FILE));
        let (code, out) = match self.wrapper("remove") {
            Ok(ended) => ended,
            Err(why) => {
                let mut shown = locked(&self.shown);
                if !shown.command.is_empty() {
                    shown.before = Some(before);
                }
                return none(why);
            }
        };
        // Only this run printed that. A file counts only when this run printed something that
        // cannot be read, and only a new file: an older one stays until the next start.
        let result = match (code, out.stdout.trim_ascii()) {
            (0 | 1, printed) if !printed.is_empty() => parse_removal(printed)
                .ok()
                .or_else(|| Some(self.new_result(before)?.0)),
            _ => None,
        };
        if let Some(result) = result {
            let end = if !result.left.is_empty() {
                Err(t("go.linuxvm.leftBehind", &[]))
            } else if code != 0 {
                Err(failed(code, &out.stderr))
            } else {
                Ok(())
            };
            return (page_removal(result), end);
        }
        none(match code {
            0 => t("go.linuxvm.noResult", &[]),
            1 if self.machine.lock_held(&self.path(INSTALL_LOCK)) == Ok(true) => {
                t("go.linuxvm.otherRunning", &[])
            }
            _ => failed(code, &out.stderr),
        })
    }

    /// What a removal deletes and what it leaves, read before the user confirms it.
    pub fn undo_plan(&self, _: &Ctx) -> Result<UndoPlan, String> {
        let r = self.read();
        let mut plan = UndoPlan::default();
        let Some(install) = r.installed() else {
            return Ok(plan);
        };
        // A list that nobody could read is not an empty one.
        plan.earners_unread = install.phase != Phase::Installing && r.listing().is_none();
        let inside = locked(&self.looks).known(&install.install_id);
        plan.earners = inside.into_iter().map(|c| c.slug).collect();
        let ledger = &install.ledger;
        let mut keep = |what: String, undo: String| plan.kept.push(format!("{what}: {undo}"));
        if ledger.forward_policy_set || self.is(FORWARD_POLICY_MARKER, |_| true) {
            keep(
                t("go.linuxvm.kept.forwardPolicy", &[]),
                "sudo sysctl -w net.ipv4.ip_forward=0 && sudo iptables -P FORWARD ACCEPT".into(),
            );
        } else if ledger.ip_forward_was == Some(0) {
            keep(
                t("go.linuxvm.kept.forward", &[]),
                "sudo sysctl -w net.ipv4.ip_forward=0".into(),
            );
        }
        let manager = ledger.pkg_manager.as_str();
        let here = ledger.pkgs.iter().filter(|p| self.has_package(manager, p));
        let here: Vec<&str> = here.map(String::as_str).collect();
        if !here.is_empty() {
            let pkgs = here.join(" ");
            let undo = match manager {
                "apt" => "sudo apt-get remove",
                "dnf" => "sudo dnf remove",
                _ => "sudo pacman -R",
            };
            keep(
                t("go.linuxvm.kept.pkgs", &[("pkgs", &pkgs)]),
                format!("{undo} {pkgs}"),
            );
        }
        let kmod = ledger.kernel_modules_extra.as_str();
        if self.has_package("dnf", kmod) {
            keep(
                t("go.linuxvm.kept.kmod", &[("name", kmod)]),
                format!("sudo dnf remove {kmod}"),
            );
        }
        Ok(plan)
    }

    /// As `pkg_present` of the script. The name goes into a command that the user may copy, so an
    /// odd one is left out.
    fn has_package(&self, manager: &str, name: &str) -> bool {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+._-".contains(&b);
        let starts = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        if !name.as_bytes().first().is_some_and(starts) || !name.bytes().all(plain) {
            return false;
        }
        let ask: &[&str] = match manager {
            "apt" => &["dpkg-query", "-W", "--showformat=${Status}", "--"],
            "dnf" => &["rpm", "-q", "--quiet", "--"],
            "pacman" => &["pacman", "-Q", "--"],
            _ => return false,
        };
        let mut argv: Vec<String> = ask.iter().map(|a| (*a).to_owned()).collect();
        argv.push(name.to_owned());
        let Ok(out) = self.machine.run(&argv) else {
            return false;
        };
        let on_disk = [
            "installed",
            "unpacked",
            "half-configured",
            "half-installed",
            "triggers-awaited",
            "triggers-pending",
        ];
        let text = String::from_utf8_lossy(&out.stdout);
        let state = text.split_whitespace().last().unwrap_or_default();
        out.code == Some(0) && (manager != "apt" || on_disk.contains(&state))
    }
}

/// No answer from the worker, in words.
fn silent(e: WorkerError) -> String {
    match e {
        WorkerError::BadKey(_) => t("go.linuxvm.badKey", &[]),
        WorkerError::Other(why) => format!("{} ({why})", t("go.linuxvm.workerSilent", &[])),
    }
}

/// The script ends with its reason on the last line.
fn failed(code: i32, stderr: &[u8]) -> String {
    let (code, detail) = (code.to_string(), last_line(stderr));
    match detail.as_str() {
        "" => t("go.linuxvm.failedSilent", &[("code", &code)]),
        detail => t("go.linuxvm.failed", &[("code", &code), ("detail", detail)]),
    }
}

/// Each thing that stays, with the command that undoes it.
fn page_removal(r: Removal) -> RemoveResult {
    let kept = r.kept.iter().map(|k| format!("{}: {}", k.what, k.undo));
    RemoveResult {
        kept: Some(kept.collect()),
        removed: Some(r.removed),
        left: Some(r.left),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_is_held_by_its_owner_and_not_by_one_who_waits() {
        let locks = "1: FLOCK  ADVISORY  WRITE 1234 00:19:5678 0 EOF\n\
                     1: -> FLOCK  ADVISORY  WRITE 9 00:1a:7 0 EOF\n\
                     2: POSIX  ADVISORY  WRITE 1234 fd:01:42 0 EOF\n";
        assert!(flock_held(locks, 0, 0x19, 5678));
        for (major, minor, inode) in [(0, 0x19, 567), (0, 0x1a, 7), (0xfd, 1, 42)] {
            assert!(!flock_held(locks, major, minor, inode));
        }
    }

    #[test]
    fn the_own_network_is_read_as_the_script_reads_it() {
        let route = |dev: &str, gateway: &str| {
            let (dev, gateway) = (dev.to_owned(), gateway.to_owned());
            Some(Route { dev, gateway })
        };
        for (shown, read) in [
            ("", None),
            (
                "default via 192.0.2.1 dev eth0 proto dhcp metric 100 \ndefault dev x",
                route("eth0", "192.0.2.1"),
            ),
            ("default dev wg0 scope link", route("wg0", "")),
            (
                "default proto static metric 100\n\tnexthop via 192.0.2.1",
                route("", ""),
            ),
            ("default via 192.0.2.1 onlink", route("192.0.2.1", "")),
        ] {
            assert_eq!(main_default(shown), read, "{shown}");
        }
        let shown = "1: lo    inet 127.0.0.1/8 scope host lo\n\
                     2: eth0    inet 198.51.100.7/24 brd 198.51.100.255 scope global eth0\n\
                     2: eth0    inet 192.0.2.10/24 scope global eth0\n\
                     3: cpvm-host    inet 10.213.0.5/30 scope global cpvm-host\n\
                     4: x    inet 10.213.1.5/30 scope global x\n";
        let addrs = host_addrs(shown, "10.213.0");
        assert_eq!(addrs, ["10.213.1.5", "192.0.2.10", "198.51.100.7"]);
    }

    #[test]
    fn the_install_command_carries_its_values_as_quoted_words() {
        let (sha, commit) = ("a".repeat(64), "b".repeat(40));
        let of =
            |path: &str, uid, commit: &str| install_command(Path::new(path), &sha, uid, commit);
        let command = of("/home/it's/x", 1000, &commit).unwrap();
        assert!(command.starts_with("sudo sh -c 'set -e && "));
        assert!(command.ends_with(&format!(
            r"' sh '/home/it'\''s/x' '{sha}' '1000' '{commit}'"
        )));
        for (path, uid, commit) in [
            ("/a\nb", 1000, commit.as_str()),
            ("a/b", 1000, &commit),
            ("/a", 0, &commit),
            ("/a", 1000, ""),
            ("/a", 1000, "v4.1.0"),
        ] {
            assert!(of(path, uid, commit).is_err(), "{path:?} {uid} {commit}");
        }
    }

    /// Root runs exactly the script that was checked, with the four values. `sudo` is left out.
    #[test]
    #[cfg(target_os = "linux")]
    fn the_command_runs_only_the_script_with_the_right_hash() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("it's the script");
        std::fs::write(&script, "echo \"$@\"\n").unwrap();
        let sha = |bytes: &[u8]| -> String {
            let sum = Sha256::digest(bytes);
            sum.iter().map(|b| format!("{b:02x}")).collect()
        };
        let commit = "b".repeat(40);
        let run = |sha: &str| {
            let command = install_command(&script, sha, 1000, &commit).unwrap();
            let command = command.strip_prefix("sudo ").unwrap().to_owned();
            Command::new("sh").arg("-c").arg(command).output().unwrap()
        };
        let good = run(&sha(b"echo \"$@\"\n"));
        let said = String::from_utf8(good.stdout).unwrap();
        let expected = format!("install --desktop --owner 1000 --ref {commit} --yes\n");
        assert_eq!((good.status.success(), said), (true, expected));
        let bad = run(&sha(b"another script"));
        // The one line is of `sha256sum`. The script would have written its own.
        let said = String::from_utf8(bad.stdout).unwrap();
        assert!(!bad.status.success());
        assert!(said.ends_with("/cashpilot-vm: FAILED\n"), "{said}");
        assert_eq!(said.lines().count(), 1, "{said}");
    }

    #[test]
    fn this_build_names_a_commit() {
        assert!(BUILD_COMMIT.is_empty() || is_commit(BUILD_COMMIT));
    }
}
