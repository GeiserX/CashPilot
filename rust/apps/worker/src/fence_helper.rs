//! `cashpilot-worker fence-helper <apply|read>` subcommand.
//!
//! Runs inside the one-shot helper container (host networking, `NET_ADMIN` + `NET_RAW`,
//! read-only rootfs, no Python) and prints one JSON object matching 3.x
//! `app/lan_fence.py:HELPER_SCRIPT`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::net::{Ipv6Addr, UdpSocket};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use cashpilot_lan_fence::{
    EGRESS_PREFIX, PROC_IF_INET6, PROC_IPV6, PROC_ROUTE, TABLE, connected_subnets, egress_target,
    exit_targets, parse_iptables_counters, parse_nft_counters, parse_tunnels, render_iptables,
    render_nft, rule_names, tunnel_allows,
};
use serde_json::json;

const CMD_TIMEOUT: Duration = Duration::from_secs(10);

fn run_cmd(argv: &[&str], stdin_data: Option<&str>) -> (i32, String, String) {
    let Some((&program, args)) = argv.split_first() else {
        return (127, String::new(), "empty command".to_owned());
    };
    let mut cmd = Command::new(program);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => return (127, String::new(), err.to_string()),
    };
    if let Some(data) = stdin_data
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(data.as_bytes());
    }
    // Drain stdout/stderr on background threads so large output cannot deadlock wait.
    let stdout_handle = child.stdout.take().map(|mut r| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut r, &mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        })
    });
    let stderr_handle = child.stderr.take().map(|mut r| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut r, &mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        })
    });

    let deadline = Instant::now() + CMD_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                break None;
            }
        }
    };

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    match status {
        Some(st) => (st.code().unwrap_or(1), stdout, stderr.trim().to_owned()),
        None => (
            127,
            stdout,
            format!(
                "command `{program}` timed out after {}s",
                CMD_TIMEOUT.as_secs()
            ),
        ),
    }
}

fn select_backend(want: &str) -> &'static str {
    match want {
        "nft" => "nft",
        "legacy" => "legacy",
        _ => {
            if run_cmd(&["nft", "list", "tables"], None).0 == 0 {
                "nft"
            } else {
                "legacy"
            }
        }
    }
}

fn is_local_ip(ip: &str) -> bool {
    UdpSocket::bind((ip, 0)).is_ok()
}

fn bridge_ipv6(iface: &str, proc_if_inet6: &str) -> Option<String> {
    let text = std::fs::read_to_string(proc_if_inet6).ok()?;
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() == 6 && parts[5] == iface && parts[0].starts_with("fe80") {
            let bytes = hex::decode(parts[0]).ok()?;
            if bytes.len() == 16 {
                let arr: [u8; 16] = bytes.try_into().ok()?;
                return Some(Ipv6Addr::from(arr).to_string());
            }
        }
    }
    None
}

fn read_tables(
    backend: &str,
    ipv6: bool,
    iface: &str,
    subnet: &str,
) -> (BTreeMap<String, i64>, bool) {
    if backend == "nft" {
        let (rc, out, _) = run_cmd(&["nft", "list", "table", "ip", TABLE], None);
        let mut counters = if rc == 0 {
            parse_nft_counters(&out)
        } else {
            BTreeMap::new()
        };
        if ipv6 {
            let (rc6, out6, _) = run_cmd(&["nft", "list", "table", "ip6", TABLE], None);
            if rc6 == 0 {
                counters.extend(parse_nft_counters(&out6));
            }
        }
        return (counters, rc == 0);
    }

    let mut counters = BTreeMap::new();
    let mut present = false;
    let mut chains: Vec<(&str, &str, &str, &str, [&str; 2])> = vec![
        (
            "iptables-legacy",
            "nat",
            "CP-POST",
            "POSTROUTING",
            ["-s", subnet],
        ),
        (
            "iptables-legacy",
            "mangle",
            "CP-FWD",
            "FORWARD",
            ["-i", iface],
        ),
        ("iptables-legacy", "mangle", "CP-IN", "INPUT", ["-i", iface]),
    ];
    if ipv6 {
        chains.push((
            "ip6tables-legacy",
            "mangle",
            "CP6-FWD",
            "FORWARD",
            ["-i", iface],
        ));
        chains.push((
            "ip6tables-legacy",
            "mangle",
            "CP6-IN",
            "INPUT",
            ["-i", iface],
        ));
    }
    for (tool, table, chain, hook, m) in chains {
        let (rc, out, _) = run_cmd(
            &[tool, "-w", "-t", table, "-L", chain, "-v", "-x", "-n"],
            None,
        );
        if rc != 0 {
            continue;
        }
        if tool == "iptables-legacy" {
            present = true;
        }
        // Only count rules when the hook still jumps into our chain.
        let (rc_jump, _, _) = run_cmd(
            &[tool, "-w", "-t", table, "-C", hook, m[0], m[1], "-j", chain],
            None,
        );
        if rc_jump == 0 {
            counters.extend(parse_iptables_counters(&out));
        }
    }
    (counters, present)
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

/// Entrypoint for `cashpilot-worker fence-helper <apply|read>`.
pub fn run_cli(action: &str) -> ExitCode {
    if action != "apply" && action != "read" {
        eprintln!("usage: cashpilot-worker fence-helper <apply|read>");
        return ExitCode::from(64);
    }
    let Some(iface) = env_non_empty("FENCE_IFACE") else {
        eprintln!("FENCE_IFACE is required");
        return ExitCode::FAILURE;
    };
    let Some(subnet) = env_non_empty("FENCE_SUBNET") else {
        eprintln!("FENCE_SUBNET is required");
        return ExitCode::FAILURE;
    };
    let filtered = std::env::var("FENCE_FILTER")
        .map(|v| v == "1")
        .unwrap_or(true);
    let own = egress_target(std::env::var("FENCE_EGRESS").ok().as_deref());
    let others_raw: Vec<String> = std::env::var("FENCE_EXITS")
        .unwrap_or_default()
        .split(',')
        .map(ToOwned::to_owned)
        .collect();
    let others = exit_targets(&others_raw);
    let complete = std::env::var("FENCE_EXITS_COMPLETE")
        .map(|v| v == "1")
        .unwrap_or(true);
    let tunnels = match parse_tunnels(std::env::var("FENCE_TUNNELS").ok().as_deref(), &subnet) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("invalid FENCE_SUBNET: {err}");
            return ExitCode::FAILURE;
        }
    };
    let proc_ipv6 = env_non_empty("FENCE_PROC_IPV6").unwrap_or_else(|| PROC_IPV6.to_owned());
    let proc_route = env_non_empty("FENCE_PROC_ROUTE").unwrap_or_else(|| PROC_ROUTE.to_owned());
    let proc_if_inet6 =
        env_non_empty("FENCE_PROC_IF_INET6").unwrap_or_else(|| PROC_IF_INET6.to_owned());

    let ipv6 = Path::new(&proc_ipv6).is_dir();
    let (extras, route_error) = match std::fs::read_to_string(&proc_route) {
        Ok(text) => (connected_subnets(&text), String::new()),
        Err(err) => (
            Vec::new(),
            format!("could not read the host's routes ({err})"),
        ),
    };

    let want_backend = std::env::var("FENCE_BACKEND").unwrap_or_else(|_| "auto".to_owned());
    let backend = select_backend(&want_backend);
    let (mut counters, mut present) = read_tables(backend, ipv6, &iface, &subnet);

    let mut wanted = Vec::new();
    if let Some(ref ip) = own {
        wanted.push(ip.clone());
    }
    wanted.extend(others.iter().cloned());
    if own.is_none() || !complete {
        for name in counters.keys() {
            if let Some(ip) = name.strip_prefix(EGRESS_PREFIX) {
                wanted.push(ip.to_owned());
            }
        }
    }
    let exits: Vec<String> = exit_targets(&wanted)
        .into_iter()
        .filter(|ip| !is_local_ip(ip))
        .collect();
    let egress = if let Some(ref ip) = own
        && exits.contains(ip)
    {
        Some(ip.clone())
    } else if own.is_none() && others.is_empty() && exits.len() == 1 {
        Some(exits[0].clone())
    } else {
        None
    };

    let allow = tunnel_allows(&tunnels, &exits);
    let expected = match rule_names(&subnet, &extras, filtered, &exits, ipv6, &allow) {
        Ok(set) => set,
        Err(err) => {
            eprintln!("could not build expected rule names: {err}");
            return ExitCode::FAILURE;
        }
    };

    let mut ok = true;
    let mut changed = false;
    let mut error = String::new();

    let current_keys: BTreeSet<String> = counters.keys().cloned().collect();
    if action == "apply" && filtered && !route_error.is_empty() {
        ok = false;
        error = format!("{route_error}; the table was not changed");
    } else if action == "apply" && current_keys != expected {
        let (rc, _o, err) = if backend == "nft" {
            match render_nft(&iface, &subnet, &extras, filtered, &exits, ipv6, &allow) {
                Ok(script) => run_cmd(&["nft", "-f", "-"], Some(&script)),
                Err(e) => (1, String::new(), e),
            }
        } else {
            match render_iptables(&iface, &subnet, &extras, filtered, &exits, ipv6, &allow) {
                Ok(script) => run_cmd(&["sh", "-c", &script], None),
                Err(e) => (1, String::new(), e),
            }
        };
        changed = true;
        if rc != 0 {
            ok = false;
            let raw = if err.is_empty() {
                format!("exit status {rc}")
            } else {
                err
            };
            error = raw.chars().take(400).collect();
        }
        (counters, present) = read_tables(backend, ipv6, &iface, &subnet);
    }

    let final_keys: BTreeSet<String> = counters.keys().cloned().collect();
    let matches = final_keys == expected;
    let bridge_v6 = if ipv6 {
        bridge_ipv6(&iface, &proc_if_inet6)
    } else {
        None
    };
    if action == "apply" && ok && !matches {
        ok = false;
        if error.is_empty() {
            error = "the table was written but does not hold the expected rules".to_owned();
        }
    }

    let out = json!({
        "backend": backend,
        "ok": ok,
        "changed": changed,
        "error": error,
        "extra_subnets": extras,
        "egress": egress,
        "exits": exits,
        "ipv6": ipv6,
        "present": present,
        "counters": counters,
        "matches": matches,
        "bridge_ipv6": bridge_v6,
    });
    println!("{out}");
    ExitCode::SUCCESS
}
