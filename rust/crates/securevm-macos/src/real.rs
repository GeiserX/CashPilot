//! The real host for the root roles: what Go reaches directly through `os`,
//! `syscall`, `net` and `net/http`. Only this file uses `unsafe` (libc calls
//! with no safe std form: `geteuid`, `getpwnam_r`, `statfs`, `sigaction`).
#![allow(unsafe_code)]

use crate::host::{Canary, Capture, MacHost, NetIf, Peer, ProofNet, RootLock, as_owner_args};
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

/// daemon.go:212: an address is at most 15 bytes and a newline; Go reads
/// 65 and refuses more than 64.
pub const ECHO_READ_LIMIT: usize = 65;

/// The `curl` arguments for one echo service.
pub fn curl_args(u: &str) -> Vec<String> {
    [
        "-q",
        "-fsSL",
        "-m",
        "10",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-filesize",
        "64",
        u,
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

impl MacHost for RealMacHost {
    fn pid(&self) -> u32 {
        std::process::id()
    }

    /// daemon.go:189 `PublicIPv4`. Go's `net/http` client is `curl` here,
    /// with the same services, 10-second cap and IPv4 check. `-q` comes first
    /// so no `.curlrc` is read as root; redirects stay on https; `-f` refuses
    /// an error page as Go's status check does; and [`ECHO_READ_LIMIT`] bounds
    /// the body whatever its transfer encoding, as Go's `LimitReader` does.
    fn public_ips(&self, ctx: &Ctx) -> Option<Result<Vec<Ipv4Addr>, String>> {
        let mut out: Vec<Ipv4Addr> = Vec::new();
        let mut last = String::new();
        for u in ECHO_SERVICES {
            let r = self
                .exec
                .run_capped(ctx, "/usr/bin/curl", &curl_args(u), ECHO_READ_LIMIT);
            let b = match r {
                Ok(b) => b,
                Err(e) if e.exit_code.is_none() && e.message.contains(": output passed ") => {
                    last = format!("{u} gave no IPv4 address");
                    continue;
                }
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

    fn fchown(&self, f: &std::fs::File, uid: i64, gid: i64) -> std::io::Result<()> {
        std::os::unix::fs::fchown(f, id(uid), id(gid))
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
            // One write for the whole line: `writeln!` makes one for each part.
            let _ = c.write_all(format!("{token}-control/tcp\n").as_bytes());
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
        read_interfaces().map_err(|e| e.to_string())
    }
}

/// Every interface with all its addresses, also the link-local ones that
/// `if-addrs` leaves out.
fn read_interfaces() -> std::io::Result<Vec<NetIf>> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: head is a valid out pointer.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut all: Vec<NetIf> = Vec::new();
    let mut next = head;
    while !next.is_null() {
        // SAFETY: getifaddrs made the list, and it is freed only after the loop.
        let i = unsafe { &*next };
        next = i.ifa_next;
        // SAFETY: ifa_name is a NUL-terminated string of the same list.
        let name = unsafe { std::ffi::CStr::from_ptr(i.ifa_name) }.to_string_lossy();
        let has = |flag: libc::c_int| i.ifa_flags & flag as libc::c_uint != 0;
        let at = match all.iter().position(|x| x.name == name) {
            Some(at) => at,
            None => {
                all.push(NetIf {
                    name: name.into_owned(),
                    up: has(libc::IFF_RUNNING),
                    loopback: has(libc::IFF_LOOPBACK),
                    addrs: Vec::new(),
                });
                all.len() - 1
            }
        };
        // SAFETY: both are null or a sockaddr of the list.
        if let Some(addr) = unsafe { read_addr(i.ifa_addr, i.ifa_netmask) } {
            all[at].addrs.push(addr);
        }
    }
    // SAFETY: head came from getifaddrs, and nothing points into it any more.
    unsafe { libc::freeifaddrs(head) };
    Ok(all)
}

/// An IP address and its prefix length; `None` for any other kind of address.
///
/// # Safety
/// Each pointer is null or points to a sockaddr with `sa_len` readable bytes.
unsafe fn read_addr(
    addr: *const libc::sockaddr,
    mask: *const libc::sockaddr,
) -> Option<(IpAddr, u8)> {
    if addr.is_null() {
        return None;
    }
    // SAFETY: the caller's promise; `sa_family` tells the full type.
    let (ip, at, size) = unsafe {
        match libc::c_int::from((*addr).sa_family) {
            libc::AF_INET => {
                let a = std::ptr::read_unaligned(addr.cast::<libc::sockaddr_in>());
                let ip = Ipv4Addr::from(a.sin_addr.s_addr.to_ne_bytes());
                (IpAddr::V4(ip), 4, 4)
            }
            libc::AF_INET6 => {
                let a = std::ptr::read_unaligned(addr.cast::<libc::sockaddr_in6>());
                let ip = std::net::Ipv6Addr::from(a.sin6_addr.s6_addr);
                (IpAddr::V6(ip), 8, 16)
            }
            _ => return None,
        }
    };
    let ip = match ip {
        IpAddr::V6(a) => IpAddr::V6(unscoped(a)),
        v4 => v4,
    };
    let mut bits = 0;
    if !mask.is_null() {
        // The kernel may cut the zero bytes at the end of a mask.
        // SAFETY: only bytes inside `sa_len` are read.
        bits = unsafe {
            let end = usize::from((*mask).sa_len).min(at + size);
            (at..end)
                .map(|k| *mask.cast::<u8>().add(k))
                .map(|b| b.count_ones() as u8)
                .sum()
        };
    }
    Some((ip, bits))
}

/// The address as a peer shows it. The kernel can keep the number of the
/// interface in the second group of a link-local address.
fn unscoped(a: std::net::Ipv6Addr) -> std::net::Ipv6Addr {
    let mut s = a.segments();
    if a.is_unicast_link_local() {
        s[1] = 0;
    }
    s.into()
}

/// proof.go:131 `maxLabels`, :403 `tokenLen`.
use crate::proof::{MAX_LABELS, TOKEN_LEN};

#[derive(Default)]
struct Seen {
    got: BTreeSet<String>,
    want: BTreeMap<String, usize>,
    peers: BTreeSet<Peer>,
}

/// proof.go:99 `canary`: four sockets, as Go opens them (proof.go:108-129):
/// `tcp4`, `tcp6`, `udp4` and `udp6` on every address. The IPv6 ones are
/// IPv6-only, so the IPv4 ones hear IPv4 whatever `net.inet6.ip6.v6only`
/// says. Any one that cannot open fails the canary, as in Go.
struct RealCanary {
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

/// The name of an interface by its index, or its number when it is gone.
fn iface_name(index: u32) -> String {
    let mut b = [0u8; libc::IF_NAMESIZE];
    // SAFETY: the buffer has the IF_NAMESIZE bytes that the call asks for.
    let named = unsafe { !libc::if_indextoname(index, b.as_mut_ptr().cast()).is_null() };
    match std::ffi::CStr::from_bytes_until_nul(&b) {
        Ok(name) if named => name.to_string_lossy().into_owned(),
        _ => index.to_string(),
    }
}

/// Keeps who connected or sent a datagram, before any data is read.
fn note_peer(seen: &Mutex<Seen>, from: std::net::SocketAddr, proto: &'static str) {
    let zone = match from {
        std::net::SocketAddr::V6(a) if a.scope_id() != 0 => iface_name(a.scope_id()),
        _ => String::new(),
    };
    seen.lock().unwrap().peers.insert(Peer {
        addr: from.ip(),
        zone,
        proto,
    });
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

/// One canary socket: Go's `net.Listen`/`net.ListenPacket` on `:port`.
fn canary_socket(v6: bool, stream: bool, port: u16) -> std::io::Result<socket2::Socket> {
    use socket2::{Domain, Protocol, SockAddr, Socket, Type};
    let (dom, addr): (Domain, std::net::SocketAddr) = if v6 {
        (Domain::IPV6, (std::net::Ipv6Addr::UNSPECIFIED, port).into())
    } else {
        (Domain::IPV4, (Ipv4Addr::UNSPECIFIED, port).into())
    };
    let (ty, proto) = if stream {
        (Type::STREAM, Protocol::TCP)
    } else {
        (Type::DGRAM, Protocol::UDP)
    };
    let s = Socket::new(dom, ty, Some(proto))?;
    if v6 {
        s.set_only_v6(true)?;
    }
    if stream {
        s.set_reuse_address(true)?;
    }
    s.bind(&SockAddr::from(addr))?;
    if stream {
        s.listen(128)?;
    }
    Ok(s)
}

/// How often a canary thread looks at its stop flag: drop waits for every
/// thread, so the ports are free when drop returns.
const CANARY_POLL: Duration = Duration::from_millis(20);

/// What one connection may send, and how long it may take in all.
const LINE_MAX: usize = 256;
const LINE_TIME: Duration = Duration::from_secs(5);
/// How long the rest of a line may take after a part of it. Shorter than
/// `PROOF_WAIT`, so a line that stays half is noted before the verdict.
const LINE_GAP: Duration = Duration::from_secs(1);

/// The first line of a connection, however many pieces it comes in. It ends at
/// the line end, when the sender closes, at `LINE_MAX` bytes, after `time`, or
/// when no more follows a part for `LINE_GAP`.
/// What came until then always counts: half a line from the guest is a leak too.
fn read_line(mut c: &TcpStream, time: Duration) -> Vec<u8> {
    let end = Instant::now() + time;
    let mut b = [0u8; LINE_MAX];
    let mut n = 0;
    while n < b.len() && !b[..n].contains(&b'\n') {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        // macOS refuses this once the sender has closed, and then no read waits.
        let wait = if n == 0 { left } else { left.min(LINE_GAP) };
        let _ = c.set_read_timeout(Some(wait));
        match c.read(&mut b[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    b[..n].to_vec()
}

impl RealCanary {
    fn open(port: u16) -> Result<Self, String> {
        Self::open_with(port, CANARY_POLL)
    }

    fn open_with(port: u16, poll: Duration) -> Result<Self, String> {
        // Every socket is ready before the first thread starts: when one fails,
        // the others close here and no thread is left.
        let mut listeners = Vec::new();
        let mut sockets = Vec::new();
        for (nw, v6, stream) in [
            ("tcp4", false, true),
            ("tcp6", true, true),
            ("udp4", false, false),
            ("udp6", true, false),
        ] {
            let s =
                canary_socket(v6, stream, port).map_err(|e| format!("listen {nw} :{port}: {e}"))?;
            if stream {
                let l: TcpListener = s.into();
                l.set_nonblocking(true).map_err(|e| e.to_string())?;
                listeners.push(l);
            } else {
                let u: UdpSocket = s.into();
                u.set_read_timeout(Some(poll)).map_err(|e| e.to_string())?;
                sockets.push(u);
            }
        }
        let seen = Arc::new(Mutex::new(Seen::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        for l in listeners {
            let (seen, stop) = (seen.clone(), stop.clone());
            threads.push(std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match l.accept() {
                        Ok((c, from)) => {
                            note_peer(&seen, from, "tcp");
                            let seen = seen.clone();
                            std::thread::spawn(move || {
                                let _ = c.set_nonblocking(false);
                                note(&seen, &read_line(&c, LINE_TIME));
                            });
                        }
                        Err(_) => std::thread::sleep(poll),
                    }
                }
            }));
        }
        for u in sockets {
            let (seen, stop) = (seen.clone(), stop.clone());
            threads.push(std::thread::spawn(move || {
                let mut b = [0u8; 512];
                while !stop.load(Ordering::SeqCst) {
                    if let Ok((n, from)) = u.recv_from(&mut b) {
                        note_peer(&seen, from, "udp");
                        note(&seen, &b[..n]);
                    }
                }
            }));
        }
        Ok(Self {
            seen,
            stop,
            threads,
        })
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

    fn take_peers(&self) -> Vec<Peer> {
        std::mem::take(&mut self.seen.lock().unwrap().peers)
            .into_iter()
            .collect()
    }
}

impl Drop for RealCanary {
    /// proof.go:200 `close`: the sockets close before drop returns.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_reads_no_curlrc_and_stays_on_https() {
        let a = curl_args("https://api.ipify.org");
        assert_eq!(a[0], "-q");
        assert_eq!(
            a,
            [
                "-q",
                "-fsSL",
                "-m",
                "10",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-filesize",
                "64",
                "https://api.ipify.org"
            ]
        );
    }

    /// TCP may hand over one line in pieces, wherever the sender or the network
    /// cut it. Each of these cuts must still give the whole label.
    #[test]
    fn canary_hears_a_line_that_comes_in_two_parts() {
        let net = RealNet;
        let port = net.random_port();
        let c = net.canary(port).expect("canary");
        for cut in [1, TOKEN_LEN - 1, TOKEN_LEN, TOKEN_LEN + 1, TOKEN_LEN + 6] {
            let tok = net.new_token();
            c.expect(&tok);
            let line = format!("{tok}-probe/tcp\n");
            let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            s.set_nodelay(true).unwrap();
            s.write_all(&line.as_bytes()[..cut]).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            // A receiver that is gone already is what this test is about.
            let _ = s.write_all(&line.as_bytes()[cut..]);
            let end = Instant::now() + Duration::from_secs(5);
            while c.arrived(&tok).is_empty() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(c.arrived(&tok), ["probe/tcp"], "cut after {cut} bytes");
        }
    }

    #[test]
    fn a_line_has_a_size_and_a_time_limit() {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let pair = || {
            let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
            (s, l.accept().unwrap().0)
        };
        let long = Duration::from_secs(5);

        let (mut s, c) = pair();
        s.write_all(&[b'x'; LINE_MAX * 2]).unwrap();
        assert_eq!(read_line(&c, long).len(), LINE_MAX);

        // Half a line counts when the sender closes and when the time is over.
        let (mut s, c) = pair();
        s.write_all(b"half").unwrap();
        drop(s);
        assert_eq!(read_line(&c, long), b"half");

        // Half a line from a sender that stays silent is not held back.
        let (mut s, c) = pair();
        s.write_all(b"half").unwrap();
        let start = Instant::now();
        assert_eq!(read_line(&c, long), b"half");
        assert!(start.elapsed() < Duration::from_secs(3));

        // A sender that keeps on sending does not get more time.
        let (mut s, c) = pair();
        let slow = std::thread::spawn(move || {
            for _ in 0..40 {
                if s.write_all(b"y").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let start = Instant::now();
        let got = read_line(&c, Duration::from_millis(300));
        assert!(!got.is_empty() && got.len() < 40, "{}", got.len());
        assert!(start.elapsed() < Duration::from_millis(1500));
        drop(c);
        slow.join().unwrap();
    }

    /// The loopback has the same addresses on every Mac, a link-local too.
    #[test]
    fn interfaces_have_their_link_local_addresses() {
        let all = RealNet.interfaces().unwrap();
        let lo = all.iter().find(|i| i.name == "lo0").unwrap();
        assert!(lo.up && lo.loopback);
        for want in [("127.0.0.1", 8), ("::1", 128), ("fe80::1", 64)] {
            let want = (want.0.parse().unwrap(), want.1);
            assert!(lo.addrs.contains(&want), "{want:?}: {:?}", lo.addrs);
        }
        let plain = |a: &str| unscoped(a.parse().unwrap()).to_string();
        assert_eq!(plain("fe80:1d::1cf6:4cff"), "fe80::1cf6:4cff");
        assert_eq!(plain("fd00:97::1"), "fd00:97::1");
    }

    /// The system refuses a wait of zero, and that is set only after both TCP
    /// sockets listen.
    #[test]
    fn a_canary_that_cannot_start_leaves_no_socket_open() {
        let port = RealNet.random_port();
        assert!(RealCanary::open_with(port, Duration::ZERO).is_err());
        let e = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::ConnectionRefused);
        drop(RealCanary::open(port).expect("the ports are free"));
    }

    /// A connection without data and an empty datagram have a peer as well.
    #[test]
    fn canary_keeps_every_peer_also_without_data() {
        let net = RealNet;
        let port = net.random_port();
        let c = net.canary(port).expect("canary");
        let peer = |ip: &str, proto| Peer {
            addr: ip.parse().unwrap(),
            zone: String::new(),
            proto,
        };
        for ip in ["127.0.0.1", "::1"] {
            let to = std::net::SocketAddr::new(ip.parse().unwrap(), port);
            let wait = |want: Peer| {
                let end = Instant::now() + Duration::from_secs(5);
                let mut got = Vec::new();
                while got.is_empty() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(20));
                    got = c.take_peers();
                }
                assert_eq!(got, [want]);
            };
            // Counted while it is still open, not only at its end.
            let open = TcpStream::connect(to).unwrap();
            wait(peer(ip, "tcp"));
            drop(open);
            let u = UdpSocket::bind(std::net::SocketAddr::new(ip.parse().unwrap(), 0)).unwrap();
            u.send_to(&[], to).unwrap();
            wait(peer(ip, "udp"));
        }
        assert!(c.take_peers().is_empty());
        assert_eq!(iface_name(0), "0");
    }

    #[test]
    fn canary_hears_the_host_control_and_frees_its_ports_on_drop() {
        let net = RealNet;
        let port = net.random_port();
        let c = net.canary(port).expect("canary");
        let tok = net.new_token();
        c.expect(&tok);
        net.send_control(port, &tok);
        let end = Instant::now() + Duration::from_secs(5);
        while c.arrived(&tok).len() < 2 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(c.arrived(&tok), ["control/tcp", "control/udp"]);
        // A token nobody registered is not kept.
        let stranger = format!("cpm-{}", "f".repeat(16));
        net.send_control(port, &stranger);
        std::thread::sleep(Duration::from_millis(200));
        assert!(c.arrived(&stranger).is_empty());
        drop(c);
        // Every port is free again the moment drop returns.
        let again = net.canary(port).expect("ports released on drop");
        drop(again);
    }
}
