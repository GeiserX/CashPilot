//! `cashpilot-worker stun-ports`: does the router in front of this machine keep UDP
//! source ports, or rewrite some?
//!
//! A Mysterium node advertises the UDP ports it listens on and expects buyers' packets
//! to reach it, and its answers to leave, on those same ports. Some routers switch a port
//! to an address-dependent mapping once any packet from outside has arrived on it, and
//! some also reserve ports in pairs (P and P XOR 1). This sends a STUN request from pairs
//! of neighbouring source ports and prints the port the internet saw for each.
//! `docs/guides/mysterium.md`, "Routers that rewrite UDP source ports", has the steps.
//!
//! Exit status: 0 when every pair was tested and every port kept its number, 1 when one
//! was rewritten, 2 when no STUN server answered, 3 when no port was rewritten but some
//! pair could not be tested in full, 4 when --start and --pairs do not give real ports,
//! and 5 when the machine would not open a socket before any rewrite was seen.

use std::io::{self, ErrorKind, Write};
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const MAGIC: u32 = 0x2112_A442;
const SERVERS: [&str; 2] = ["stun.l.google.com:19302", "stun.cloudflare.com:3478"];
const TRIES: usize = 3;
const WAIT: Duration = Duration::from_secs(2);
const USAGE: &str = "usage: cashpilot-worker stun-ports [--start PORT] [--pairs COUNT]\n\
    Asks a public STUN server which source port it sees for neighbouring UDP ports.\n\
    --start PORT   first port to test (default 34100)\n\
    --pairs COUNT  neighbouring pairs to test (default 4)";

/// The part of a UDP socket the test uses.
trait Port {
    fn send(&self, data: &[u8], server: SocketAddr) -> io::Result<()>;
    /// One datagram within `wait`.
    fn receive(&self, data: &mut [u8], wait: Duration) -> io::Result<usize>;
}

impl Port for UdpSocket {
    fn send(&self, data: &[u8], server: SocketAddr) -> io::Result<()> {
        self.send_to(data, server).map(drop)
    }

    fn receive(&self, data: &mut [u8], wait: Duration) -> io::Result<usize> {
        self.set_read_timeout(Some(wait))?;
        self.recv_from(data).map(|(size, _)| size)
    }
}

/// Why a port could not be used.
enum Refused {
    /// The port is taken: the test goes on without it.
    Bind(io::Error),
    /// The machine gives no more sockets: the test ends.
    Socket(io::Error),
}

/// A socket on a chosen source port. It only sends to the STUN server.
fn open(port: u16) -> Result<UdpSocket, Refused> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).map_err(|error| match error.raw_os_error() {
        // EPERM, ENFILE, EMFILE, ENOBUFS and ENOMEM on Linux. A port below 1024 that
        // needs root fails with EACCES, which is about the port.
        Some(1 | 12 | 23 | 24 | 105) => Refused::Socket(error),
        _ => Refused::Bind(error),
    })
}

fn be16(data: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([data[at], data[at + 1]])
}

/// The port in a STUN binding success response.
fn mapped_port(data: &[u8], id: &[u8; 12]) -> Option<u16> {
    if data.len() < 20
        || be16(data, 0) != 0x0101
        || data[4..8] != MAGIC.to_be_bytes()
        || data[8..20] != id[..]
    {
        return None;
    }
    let end = data.len().min(20 + usize::from(be16(data, 2)));
    let (mut at, mut plain) = (20, None);
    while at + 4 <= end {
        let (kind, size) = (be16(data, at), usize::from(be16(data, at + 2)));
        if size >= 4 && at + 8 <= data.len() {
            let port = be16(data, at + 6);
            match kind {
                // XOR-MAPPED-ADDRESS, then MAPPED-ADDRESS.
                0x0020 => return Some(port ^ (MAGIC >> 16) as u16),
                0x0001 => plain = Some(port),
                _ => {}
            }
        }
        at += 4 + size.next_multiple_of(4);
    }
    plain
}

/// The source port the server saw, `None` for no answer. A network error is no answer
/// too. Each try ends `wait` after its request, whatever arrives meanwhile.
fn probe(socket: &impl Port, server: SocketAddr, tries: usize, wait: Duration) -> Option<u16> {
    for _ in 0..tries {
        let id: [u8; 12] = uuid::Uuid::new_v4().as_bytes()[..12].try_into().ok()?;
        let request = [&[0, 1, 0, 0][..], &MAGIC.to_be_bytes()[..], &id[..]].concat();
        let end = Instant::now() + wait;
        socket.send(&request, server).ok()?;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let mut data = [0; 2048];
            match socket.receive(&mut data, left) {
                Ok(size) => {
                    if let Some(port) = mapped_port(&data[..size], &id) {
                        return Some(port);
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }
    None
}

#[derive(Debug, Default, PartialEq)]
struct Seen {
    answered: u32,
    rewritten: u32,
    /// Pairs with both ports answered.
    complete: u32,
    /// Why the machine gave no more sockets.
    no_socket: Option<String>,
}

/// Tests `pairs` neighbouring pairs from `first` against one server.
fn run<P>(
    first: u16,
    pairs: u16,
    open: impl Fn(u16) -> Result<P, Refused>,
    probe: impl Fn(&P) -> Option<u16>,
    out: &mut dyn Write,
) -> io::Result<Seen> {
    let mut seen = Seen::default();
    for even in (0..pairs).map(|n| first + 2 * n) {
        let mut both = true;
        // The odd port first, then its even partner while the first is still open: a
        // router that reserves pairs gives the second one away. Only one pair is open at
        // a time, so --pairs never runs out of sockets.
        let mut sockets = Vec::new();
        for port in [even + 1, even] {
            let socket = match open(port) {
                Ok(socket) => socket,
                Err(Refused::Socket(error)) => {
                    seen.no_socket = Some(error.to_string());
                    return Ok(seen);
                }
                Err(Refused::Bind(error)) => {
                    writeln!(out, "{port}: could not bind ({error}), skipped")?;
                    both = false;
                    continue;
                }
            };
            let mapped = probe(&socket);
            sockets.push(socket);
            let Some(mapped) = mapped else {
                writeln!(out, "{port}: no answer")?;
                both = false;
                continue;
            };
            seen.answered += 1;
            let kept = mapped == port;
            seen.rewritten += u32::from(!kept);
            let word = if kept { "kept" } else { "REWRITTEN" };
            writeln!(out, "{port} -> {mapped}  {word}")?;
        }
        seen.complete += u32::from(both);
    }
    Ok(seen)
}

/// Asks the servers in order, stops at the first that answers, and gives the verdict.
fn verdict(
    servers: &[SocketAddr],
    pairs: u16,
    mut run: impl FnMut(SocketAddr, &mut dyn Write) -> io::Result<Seen>,
    out: &mut dyn Write,
) -> io::Result<u8> {
    if servers.is_empty() {
        writeln!(
            out,
            "No STUN server could be resolved: check this namespace's DNS."
        )?;
        return Ok(2);
    }
    let mut seen = Seen::default();
    for server in servers {
        seen = run(*server, out)?;
        if let Some(why) = &seen.no_socket {
            if seen.rewritten == 0 {
                writeln!(
                    out,
                    "Could not open a UDP socket ({why}): the test did not finish."
                )?;
                return Ok(5);
            }
            // A rewrite already seen is the verdict, whatever was left untested.
            writeln!(
                out,
                "Could not open a UDP socket ({why}): the test stopped early."
            )?;
            break;
        }
        if seen.answered > 0 {
            break;
        }
        writeln!(out, "No answer from {server}.")?;
    }
    let Seen {
        answered,
        rewritten,
        complete,
        ..
    } = seen;
    if answered == 0 {
        writeln!(out, "No STUN server answered: outbound UDP may be blocked.")?;
        return Ok(2);
    }
    if rewritten == answered {
        writeln!(
            out,
            "\nAll {answered} ports left with a different number. Something in the path rewrites \
             every UDP source port: a symmetric NAT, carrier-grade NAT, a VPN, or Docker Desktop's \
             own NAT (run this on a Linux host with Docker Engine, not Docker Desktop). This \
             only measures ports with no forward: whether a forward of UDP_PORTS reaches the \
             node is a separate check, and the node's own port check is the one to read."
        )?;
        return Ok(1);
    }
    if rewritten > 0 {
        writeln!(
            out,
            "\n{rewritten} of {answered} ports left with a different number while others kept \
             theirs. If a packet from outside reached those ports first, the router rewrites the \
             source port of later flows from a port that got inbound traffic, and a Mysterium \
             node behind it fails its sessions. If nothing came in first, the router reserves \
             ports in pairs, or this machine's own NAT clashed once: run it again, a clash does \
             not repeat (the guide shows how to check the host and the decisive test)."
        )?;
        return Ok(1);
    }
    if complete < u32::from(pairs) {
        writeln!(
            out,
            "\nEvery port that answered kept its number, but only {complete} of {pairs} pairs \
             were tested in full, so the pairing was not checked. Run it again with another --start."
        )?;
        return Ok(3);
    }
    writeln!(out, "\nAll {answered} ports kept their number.")?;
    Ok(0)
}

/// The first even port and the count of pairs, when they give real ports.
fn arguments(args: &[String]) -> Result<(u16, u16), String> {
    let (mut start, mut pairs) = (34100u32, 4u32);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (arg.as_str(), args.next().cloned()),
        };
        let into = match name {
            "--start" => &mut start,
            "--pairs" => &mut pairs,
            _ => return Err(format!("unknown argument {arg}")),
        };
        *into = value
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| format!("{name} needs a number"))?;
    }
    let first = start & !1;
    let last = pairs.checked_mul(2).and_then(|n| n.checked_add(first));
    match (u16::try_from(first), u16::try_from(pairs), last) {
        (Ok(first @ 1..), Ok(pairs @ 1..), Some(last)) if last <= 65536 => Ok((first, pairs)),
        _ => Err(
            "--start and --pairs must give ports from 1 to 65535 (pairs start on an even port)"
                .to_string(),
        ),
    }
}

pub fn run_cli(args: &[String]) -> ExitCode {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let (first, pairs) = match arguments(args) {
        Ok(ports) => ports,
        Err(problem) => {
            eprintln!("{USAGE}\nerror: {problem}");
            return ExitCode::from(4);
        }
    };
    let servers: Vec<SocketAddr> = SERVERS
        .iter()
        .filter_map(|server| server.to_socket_addrs().ok()?.find(SocketAddr::is_ipv4))
        .collect();
    let test = |server, out: &mut dyn Write| {
        run(first, pairs, open, |s| probe(s, server, TRIES, WAIT), out)
    };
    match verdict(&servers, pairs, test, &mut io::stdout()) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("the result could not be printed: {error}");
            ExitCode::from(5)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn server(last: u8) -> SocketAddr {
        SocketAddr::from(([192, 0, 2, last], 3478))
    }

    fn seen(answered: u32, rewritten: u32, complete: u32) -> Seen {
        Seen {
            answered,
            rewritten,
            complete,
            no_socket: None,
        }
    }

    /// The exit status and the text, for a run that measured `result`.
    fn told(result: fn() -> Seen) -> (u8, String) {
        let mut out = Vec::new();
        let code = verdict(&[server(1)], 4, |_, _| Ok(result()), &mut out).unwrap();
        (code, String::from_utf8(out).unwrap())
    }

    fn args(args: &[&str]) -> Result<(u16, u16), String> {
        arguments(&args.iter().map(ToString::to_string).collect::<Vec<_>>())
    }

    /// Fails to send, or to receive.
    struct Broken {
        send: bool,
    }

    impl Port for Broken {
        fn send(&self, _: &[u8], _: SocketAddr) -> io::Result<()> {
            if self.send {
                return Err(io::Error::from_raw_os_error(101));
            }
            Ok(())
        }

        fn receive(&self, _: &mut [u8], _: Duration) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(111))
        }
    }

    #[test]
    fn a_network_error_is_no_answer_not_a_rewritten_port() {
        for send in [true, false] {
            assert_eq!(probe(&Broken { send }, server(1), 3, WAIT), None);
        }
    }

    /// Receives at once, again and again, something that is no STUN answer.
    struct Noisy;

    impl Port for Noisy {
        fn send(&self, _: &[u8], _: SocketAddr) -> io::Result<()> {
            Ok(())
        }

        fn receive(&self, data: &mut [u8], _: Duration) -> io::Result<usize> {
            data[..8].copy_from_slice(b"not stun");
            Ok(8)
        }
    }

    #[test]
    fn stray_datagrams_cannot_keep_a_try_waiting() {
        let start = Instant::now();
        let wait = Duration::from_millis(200);
        assert_eq!(probe(&Noisy, server(1), 2, wait), None);
        assert!(start.elapsed() < Duration::from_millis(1500));
    }

    /// A real exchange over loopback, with the answer in each of its two forms.
    #[test]
    fn a_real_answer_gives_the_port_the_server_saw() {
        for (kind, port) in [(0x0020u16, 23011 ^ 0x2112u16), (0x0001, 23011)] {
            let stun = UdpSocket::bind("127.0.0.1:0").unwrap();
            let address = stun.local_addr().unwrap();
            let answer = std::thread::spawn(move || {
                let mut data = [0; 64];
                let (size, from) = stun.recv_from(&mut data).unwrap();
                assert_eq!((size, &data[..4]), (20, &[0, 1, 0, 0][..]));
                // An attribute of an odd length comes first, so the padding counts.
                let mut reply = vec![1, 1, 0, 20];
                reply.extend_from_slice(&data[4..20]);
                reply.extend_from_slice(&[0x80, 0x22, 0, 3, b'a', b'b', b'c', 0]);
                reply.extend_from_slice(&kind.to_be_bytes());
                reply.extend_from_slice(&[0, 8, 0, 1]);
                reply.extend_from_slice(&port.to_be_bytes());
                reply.extend_from_slice(&[203, 0, 113, 9]);
                // One for another request first: it is not the answer.
                let mut other = reply.clone();
                other[8] ^= 0xff;
                stun.send_to(&other, from).unwrap();
                stun.send_to(&reply, from).unwrap();
            });
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            assert_eq!(probe(&socket, address, 1, WAIT), Some(23011));
            answer.join().unwrap();
        }
    }

    #[test]
    fn a_silent_stun_server_falls_back_to_the_next() {
        let servers = [server(1), server(2)];
        let mut tried = Vec::new();
        let run = |to: SocketAddr, _: &mut dyn Write| {
            tried.push(to);
            Ok(if to == servers[0] {
                seen(0, 0, 0)
            } else {
                seen(8, 0, 4)
            })
        };
        assert_eq!(verdict(&servers, 4, run, &mut Vec::new()).unwrap(), 0);
        assert_eq!(tried, servers);
        assert_eq!(told(|| seen(0, 0, 0)).0, 2);
        let none =
            |_: SocketAddr, _: &mut dyn Write| -> io::Result<Seen> { panic!("there is no server") };
        assert_eq!(verdict(&[], 4, none, &mut Vec::new()).unwrap(), 2);
    }

    #[test]
    fn an_incomplete_pair_is_inconclusive_not_clean() {
        assert_eq!(told(|| seen(8, 0, 4)).0, 0);
        assert_eq!(told(|| seen(6, 0, 2)).0, 3);
        assert_eq!(told(|| seen(4, 0, 0)).0, 3);
        assert_eq!(told(|| seen(6, 1, 2)).0, 1);
        assert_eq!(told(|| seen(8, 8, 4)).0, 1);
    }

    #[test]
    fn ports_that_do_not_exist_are_an_input_error_not_a_verdict() {
        for bad in [
            &["--start", "1"][..],
            &["--start", "65535", "--pairs", "2"],
            &["--pairs", "0"],
            &["--start", "70000"],
            &["--pairs", "4294967295"],
            &["--start"],
            &["--start", "x"],
            &["--port", "1"],
        ] {
            assert!(args(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_highest_real_pair_is_still_tested() {
        assert_eq!(args(&["--start", "65534", "--pairs", "1"]), Ok((65534, 1)));
        assert_eq!(args(&["--start=23011", "--pairs=1"]), Ok((23010, 1)));
        assert_eq!(args(&[]), Ok((34100, 4)));
        let result = run(65534, 1, Ok, |port: &u16| Some(*port), &mut Vec::new());
        assert_eq!(result.unwrap(), seen(2, 0, 1));
    }

    /// Counts how many are open at once.
    struct Counted(u16, Rc<Cell<u32>>);

    impl Drop for Counted {
        fn drop(&mut self) {
            self.1.set(self.1.get() - 1);
        }
    }

    #[test]
    fn no_socket_is_its_own_status_and_pairs_close_as_they_go() {
        let none = |_| Err::<u16, _>(Refused::Socket(io::Error::from_raw_os_error(24)));
        let test = |_, out: &mut dyn Write| run(34100, 4, none, |port: &u16| Some(*port), out);
        assert_eq!(verdict(&[server(1)], 4, test, &mut Vec::new()).unwrap(), 5);

        let (now, peak) = (Rc::new(Cell::new(0)), Cell::new(0));
        let open = |port| {
            now.set(now.get() + 1);
            peak.set(peak.get().max(now.get()));
            Ok(Counted(port, Rc::clone(&now)))
        };
        let result = run(30000, 50, open, |s| Some(s.0), &mut Vec::new()).unwrap();
        assert_eq!(result, seen(100, 0, 50));
        assert_eq!((peak.get(), now.get()), (2, 0));
    }

    #[test]
    fn a_rewrite_seen_before_the_sockets_ran_out_still_counts() {
        let opened = Cell::new(0);
        let open = |port: u16| {
            opened.set(opened.get() + 1);
            if opened.get() > 2 {
                return Err(Refused::Socket(io::Error::from_raw_os_error(24)));
            }
            Ok(port)
        };
        // The odd port goes out first and comes back rewritten; its partner keeps its number.
        let probe = |port: &u16| Some(if port % 2 == 1 { port + 100 } else { *port });
        let mut out = Vec::new();
        let test = |_, out: &mut dyn Write| run(34100, 4, open, probe, out);
        assert_eq!(verdict(&[server(1)], 4, test, &mut out).unwrap(), 1);
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("34101 -> 34201  REWRITTEN\n34100 -> 34100  kept\n"));
    }

    #[test]
    fn a_port_in_use_is_skipped_and_the_pair_is_incomplete() {
        let taken = UdpSocket::bind("0.0.0.0:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        assert!(matches!(open(port), Err(Refused::Bind(_))));
        let open = |p: u16| {
            if p == 34101 {
                return Err(Refused::Bind(io::Error::from_raw_os_error(98)));
            }
            Ok(p)
        };
        let result = run(34100, 2, open, |port: &u16| Some(*port), &mut Vec::new());
        assert_eq!(result.unwrap(), seen(3, 0, 1));
    }

    #[test]
    fn every_port_rewritten_makes_no_claim_about_a_forward() {
        let (code, text) = told(|| seen(8, 8, 4));
        assert_eq!(code, 1);
        assert!(!text.contains("cannot work"));
        assert!(text.contains("only measures ports with no forward"));
        assert!(!text.contains("or a VPN"), "some VPNs forward UDP ports");
    }

    /// A plain docker stop is not a stop the worker knows about: it can start the node
    /// again in the middle of the test.
    #[test]
    fn the_guide_stops_the_node_from_the_dashboard_for_the_decisive_test() {
        let guide = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../docs/guides/mysterium.md"
        );
        let guide = std::fs::read_to_string(guide).unwrap();
        let (_, section) = guide.split_once("**Confirm it.**").unwrap();
        let (section, _) = section.split_once("**Fix.**").unwrap();
        assert!(!section.contains("docker stop cashpilot"));
        assert!(!section.contains("docker start cashpilot"));
        assert!(section.contains("**Stop**") && section.contains("**Start**"));
        assert!(!guide.contains("port-check-servers") && guide.contains("Tried without success"));
    }
}
