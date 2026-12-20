//! The real host for the root roles: what Go reaches directly through `os`,
//! `syscall`, `net` and `net/http`. Only this file uses `unsafe` (libc calls
//! with no safe std form: `geteuid`, `getpwnam_r`, `statfs`, `sigaction`).
#![allow(unsafe_code)]

use crate::host::{Canary, Capture, MacHost, NetIf, ProofNet, RootLock, as_owner_args};
use crate::image::open_log;
use crate::status::Install;
use cashpilot_securevm_core::{
    Clock, Ctx, CtxError, Exec, RunError, Runner, SystemClock, WallTime,
};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// `os.Geteuid()`.
pub fn geteuid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

static TERM: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term(_: libc::c_int) {
    TERM.store(true, Ordering::SeqCst);
}

/// `signal.NotifyContext(ctx, SIGTERM, os.Interrupt)`: a context that ends
/// on the first SIGTERM or SIGINT.
pub fn term_ctx() -> Ctx {
    // SAFETY: the handler only stores to an atomic, which is signal safe.
    unsafe {
        let h = on_term as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::signal(libc::SIGTERM, h);
        libc::signal(libc::SIGINT, h);
    }
    let ctx = Ctx::background();
    let flag = ctx.cancel_flag();
    std::thread::spawn(move || {
        while !TERM.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }
        flag.store(true, Ordering::SeqCst);
    });
    ctx
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b
}

/// The product host.
#[derive(Default)]
pub struct RealMacHost {
    exec: Exec,
    clock: SystemClock,
    net: RealNet,
}

impl Runner for RealMacHost {
    fn run_input(
        &self,
        ctx: &Ctx,
        stdin: Option<&str>,
        name: &str,
        args: &[String],
    ) -> Result<String, RunError> {
        self.exec.run_input(ctx, stdin, name, args)
    }
}

impl Clock for RealMacHost {
    fn now(&self) -> WallTime {
        self.clock.now()
    }
    fn sleep(&self, ctx: &Ctx, d: Duration) -> Result<(), CtxError> {
        self.clock.sleep(ctx, d)
    }
}

/// daemon.go:186 `echoServices`.
pub const ECHO_SERVICES: [&str; 3] = [
    "https://api.ipify.org",
    "https://ipv4.icanhazip.com",
    "https://checkip.amazonaws.com",
];

impl MacHost for RealMacHost {
    fn pid(&self) -> u32 {
        std::process::id()
    }

    /// daemon.go:189 `PublicIPv4`. Go's `net/http` client is `curl` here,
    /// with the same services, 10-second cap, 64-byte answer cap and IPv4
    /// check; `-f` refuses an error page as Go's status check does.
    fn public_ips(&self, ctx: &Ctx) -> Option<Result<Vec<Ipv4Addr>, String>> {
        let mut out: Vec<Ipv4Addr> = Vec::new();
        let mut last = String::new();
        for u in ECHO_SERVICES {
            let r = self.exec.run(
                ctx,
                "/usr/bin/curl",
                &[
                    "-fsSL",
                    "-m",
                    "10",
                    "--proto",
                    "=https",
                    "--max-filesize",
                    "64",
                    u,
                ],
            );
            let b = match r {
                Ok(b) => b,
                Err(e) => {
                    last = e.message;
                    continue;
                }
            };
            if b.len() > 64 {
                last = format!("{u} gave no IPv4 address");
                continue;
            }
            match b.trim().parse::<Ipv4Addr>() {
                Ok(a) => {
                    if !out.contains(&a) {
                        out.push(a);
                    }
                }
                Err(_) => last = format!("{u} gave no IPv4 address"),
            }
        }
        if out.is_empty() {
            return Some(Err(last));
        }
        Some(Ok(out))
    }

    /// daemon.go:243 `HostBuild`.
    fn host_build(&self, ctx: &Ctx) -> Option<Result<String, String>> {
        Some(
            self.exec
                .run(ctx, "/usr/bin/sw_vers", &["-buildVersion"])
                .map(|s| s.trim().to_owned())
                .map_err(|e| e.message),
        )
    }

    /// host.go:87 `startDetached`.
    fn start_tart(
        &self,
        inst: &Install,
        bin: &Path,
        log_path: &Path,
        args: &[String],
    ) -> Result<(), String> {
        let log = open_log(log_path, 0o600)
            .map_err(|e| cashpilot_securevm_core::gojson::path_err("open", log_path, &e))?;
        let log2 = log.try_clone().map_err(|e| e.to_string())?;
        let mut child = Command::new("/bin/launchctl")
            .args(as_owner_args(inst, bin, args))
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(log2)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("fork/exec /bin/launchctl: {e}"))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    /// `user.Lookup`.
    fn lookup_user(&self, name: &str) -> Result<(String, String), String> {
        let c = std::ffi::CString::new(name).map_err(|_| format!("user: unknown user {name}"))?;
        let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buf = vec![0 as libc::c_char; 16384];
        let mut res: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call and buf outlives pw.
        let rc =
            unsafe { libc::getpwnam_r(c.as_ptr(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut res) };
        if res.is_null() {
            if rc != 0 {
                return Err(format!(
                    "user: lookup username {name}: {}",
                    std::io::Error::from_raw_os_error(rc)
                ));
            }
            return Err(format!("user: unknown user {name}"));
        }
        // SAFETY: getpwnam_r filled pw_dir with a NUL-terminated string in buf.
        let home = unsafe { std::ffi::CStr::from_ptr(pw.pw_dir) }
            .to_string_lossy()
            .into_owned();
        Ok((pw.pw_uid.to_string(), home))
    }

    fn chown(&self, path: &Path, uid: i64, gid: i64) -> std::io::Result<()> {
        std::os::unix::fs::chown(path, id(uid), id(gid))
    }

    fn lchown(&self, path: &Path, uid: i64, gid: i64) -> std::io::Result<()> {
        std::os::unix::fs::lchown(path, id(uid), id(gid))
    }

    /// sys_unix.go:36 `rootLock`: `flock(LOCK_EX)` on the folder.
    fn root_lock(&self, dir: &Path) -> Result<RootLock, String> {
        let f = std::fs::File::open(dir)
            .map_err(|e| cashpilot_securevm_core::gojson::path_err("open", dir, &e))?;
        f.lock().map_err(|e| e.to_string())?;
        Ok(RootLock::held(f))
    }

    fn executable(&self) -> Result<PathBuf, String> {
        let p = std::env::current_exe().map_err(|e| e.to_string())?;
        std::fs::canonicalize(&p)
            .map_err(|e| cashpilot_securevm_core::gojson::path_err("lstat", &p, &e))
    }

    /// sys_unix.go:10 `freeBytes`.
    fn free_bytes(&self, path: &Path) -> Result<i64, String> {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        let mut s: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: c is NUL-terminated and s is a valid out pointer.
        if unsafe { libc::statfs(c.as_ptr(), &mut s) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(s.f_bavail as i64 * s.f_bsize as i64)
    }

    fn file_uid(&self, path: &Path) -> std::io::Result<u32> {
        use std::os::unix::fs::MetadataExt;
        Ok(std::fs::metadata(path)?.uid())
    }

    fn proof_net(&self) -> &dyn ProofNet {
        &self.net
    }
}

fn id(v: i64) -> Option<u32> {
    if v < 0 { None } else { Some(v as u32) }
}

/// The real proof network: sockets, tcpdump and the interface list.
#[derive(Default)]
pub struct RealNet;

impl ProofNet for RealNet {
    fn random_port(&self) -> u16 {
        let b = random_bytes(2);
        40000 + u16::from_be_bytes([b[0], b[1]]) % 20000
    }

    fn new_token(&self) -> String {
        format!("cpm-{}", hex::encode(random_bytes(8)))
    }

    fn canary(&self, port: u16) -> Result<Box<dyn Canary>, String> {
        RealCanary::open(port).map(|c| Box::new(c) as Box<dyn Canary>)
    }

    fn send_control(&self, port: u16, token: &str) {
        let addr = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        if let Ok(mut c) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
            let _ = writeln!(c, "{token}-control/tcp");
        }
        if let Ok(u) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
            let _ = u.send_to(format!("{token}-control/udp\n").as_bytes(), addr);
        }
    }

    fn start_capture(
        &self,
        ctx: &Ctx,
        iface: &str,
        port: u16,
        addrs: &[IpAddr],
    ) -> Result<Box<dyn Capture>, String> {
        RealCapture::start(ctx, iface, port, addrs).map(|c| Box::new(c) as Box<dyn Capture>)
    }

    fn interfaces(&self) -> Result<Vec<NetIf>, String> {
        let all = if_addrs::get_if_addrs().map_err(|e| e.to_string())?;
        let mut by: BTreeMap<String, NetIf> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        for i in all {
            let e = by.entry(i.name.clone()).or_insert_with(|| {
                order.push(i.name.clone());
                NetIf {
                    name: i.name.clone(),
                    up: i.is_oper_up(),
                    loopback: i.is_loopback(),
                    addrs: Vec::new(),
                }
            });
            let (ip, bits) = match &i.addr {
                if_addrs::IfAddr::V4(a) => (IpAddr::V4(a.ip), a.prefixlen),
                if_addrs::IfAddr::V6(a) => (IpAddr::V6(a.ip), a.prefixlen),
            };
            e.addrs.push((ip, bits));
        }
        Ok(order.into_iter().filter_map(|n| by.remove(&n)).collect())
    }
}

/// proof.go:131 `maxLabels`, :403 `tokenLen`.
use crate::proof::{MAX_LABELS, TOKEN_LEN};

#[derive(Default)]
struct Seen {
    got: BTreeSet<String>,
    want: BTreeMap<String, usize>,
}

/// proof.go:99 `canary`. One dual-stack socket per protocol listens on every
/// address, as Go's tcp4+tcp6 and udp4+udp6 pairs do.
struct RealCanary {
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
}

fn note(seen: &Mutex<Seen>, b: &[u8]) {
    let s = String::from_utf8_lossy(b);
    for line in s.split_whitespace() {
        if line.len() <= TOKEN_LEN
            || line.as_bytes()[TOKEN_LEN] != b'-'
            || !line.is_char_boundary(TOKEN_LEN)
        {
            continue;
        }
        let token = &line[..TOKEN_LEN];
        let mut g = seen.lock().unwrap();
        let n = g.want.get(token).copied();
        if let Some(n) = n
            && n < MAX_LABELS
            && !g.got.contains(line)
        {
            g.got.insert(line.to_owned());
            g.want.insert(token.to_owned(), n + 1);
        }
    }
}

impl RealCanary {
    fn open(port: u16) -> Result<Self, String> {
        let tcp =
            TcpListener::bind(("::", port)).map_err(|e| format!("listen tcp :{port}: {e}"))?;
        let udp = UdpSocket::bind(("::", port)).map_err(|e| format!("listen udp :{port}: {e}"))?;
        tcp.set_nonblocking(true).map_err(|e| e.to_string())?;
        udp.set_read_timeout(Some(Duration::from_millis(100)))
            .map_err(|e| e.to_string())?;
        let seen = Arc::new(Mutex::new(Seen::default()));
        let stop = Arc::new(AtomicBool::new(false));
        {
            let (seen, stop) = (seen.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match tcp.accept() {
                        Ok((mut c, _)) => {
                            let seen = seen.clone();
                            std::thread::spawn(move || {
                                let _ = c.set_nonblocking(false);
                                let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
                                let mut b = [0u8; 256];
                                let n = c.read(&mut b).unwrap_or(0);
                                note(&seen, &b[..n]);
                            });
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(20)),
                    }
                }
            });
        }
        {
            let (seen, stop) = (seen.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut b = [0u8; 512];
                while !stop.load(Ordering::SeqCst) {
                    if let Ok((n, _)) = udp.recv_from(&mut b) {
                        note(&seen, &b[..n]);
                    }
                }
            });
        }
        Ok(Self { seen, stop })
    }
}

impl Canary for RealCanary {
    fn expect(&self, token: &str) {
        self.seen.lock().unwrap().want.insert(token.to_owned(), 0);
    }

    fn arrived(&self, token: &str) -> Vec<String> {
        let g = self.seen.lock().unwrap();
        let pre = format!("{token}-");
        g.got
            .iter()
            .filter_map(|k| k.strip_prefix(&pre).map(str::to_owned))
            .collect()
    }
}

impl Drop for RealCanary {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// proof.go:216 `captureReady`.
const CAPTURE_READY: Duration = Duration::from_secs(10);

/// proof.go:205 `capture`.
struct RealCapture {
    child: Option<Child>,
    seen: Arc<Mutex<BTreeSet<String>>>,
    scan: Arc<Mutex<Option<String>>>,
    pipes: Vec<std::thread::JoinHandle<()>>,
}

impl RealCapture {
    fn start(ctx: &Ctx, iface: &str, port: u16, addrs: &[IpAddr]) -> Result<Self, String> {
        let empty = Self {
            child: None,
            seen: Arc::default(),
            scan: Arc::default(),
            pipes: Vec::new(),
        };
        if iface.is_empty() || addrs.is_empty() {
            return Ok(empty);
        }
        let hosts: Vec<String> = addrs.iter().map(|a| format!("dst host {a}")).collect();
        let filter = format!(
            "({}) and (tcp or udp) and dst port {port}",
            hosts.join(" or ")
        );
        let mut child = Command::new("/usr/sbin/tcpdump")
            .args(["-n", "-l", "-i", iface, &filter])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("fork/exec /usr/sbin/tcpdump: {e}"))?;
        let out = child.stdout.take().unwrap();
        let err = child.stderr.take().unwrap();
        let seen: Arc<Mutex<BTreeSet<String>>> = Arc::default();
        let scan: Arc<Mutex<Option<String>>> = Arc::default();
        let (ready_tx, ready_rx) = mpsc::channel::<bool>();
        let mut pipes = Vec::new();
        {
            let (seen, scan, addrs) = (seen.clone(), scan.clone(), addrs.to_vec());
            pipes.push(std::thread::spawn(move || {
                for l in BufReader::new(out).lines() {
                    let l = match l {
                        Ok(l) => l,
                        Err(e) => {
                            *scan.lock().unwrap() = Some(e.to_string());
                            return;
                        }
                    };
                    let proto = if l.contains(": UDP") { "/udp" } else { "/tcp" };
                    for a in &addrs {
                        if l.contains(&format!("> {a}.")) {
                            seen.lock().unwrap().insert(format!("{a}{proto}"));
                        }
                    }
                }
            }));
        }
        {
            let tx = ready_tx.clone();
            pipes.push(std::thread::spawn(move || {
                let mut said = false;
                for l in BufReader::new(err).lines().map_while(Result::ok) {
                    if !said && l.contains("listening on") {
                        said = true;
                        let _ = tx.send(true);
                    }
                }
                let _ = tx.send(false);
            }));
        }
        drop(ready_tx);
        let start = Instant::now();
        loop {
            match ready_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(true) => {
                    return Ok(Self {
                        child: Some(child),
                        seen,
                        scan,
                        pipes,
                    });
                }
                Ok(false) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let st = child.wait().map(|s| s.to_string()).unwrap_or_default();
                    return Err(format!(
                        "tcpdump stopped before it listened on {iface}: {st}"
                    ));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if let Some(e) = ctx.err() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.to_string());
            }
            if start.elapsed() > CAPTURE_READY {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("tcpdump did not start listening on {iface}"));
            }
        }
    }
}

impl Capture for RealCapture {
    /// proof.go:308 `stop`.
    fn stop(mut self: Box<Self>) -> Result<BTreeSet<String>, String> {
        let Some(mut child) = self.child.take() else {
            return Ok(self.seen.lock().unwrap().clone());
        };
        let early = matches!(child.try_wait(), Ok(Some(_)));
        if !early {
            let _ = child.kill();
        }
        let st = child.wait();
        for p in self.pipes.drain(..) {
            let _ = p.join();
        }
        let killed = st.as_ref().is_ok_and(|s| s.signal() == Some(libc::SIGKILL));
        if early || !killed {
            let why = match st {
                Ok(s) => s.to_string(),
                Err(e) => e.to_string(),
            };
            return Err(format!("packet capture stopped during the step: {why}"));
        }
        if let Some(e) = self.scan.lock().unwrap().clone() {
            return Err(format!("could not read the packet capture: {e}"));
        }
        Ok(self.seen.lock().unwrap().clone())
    }
}
