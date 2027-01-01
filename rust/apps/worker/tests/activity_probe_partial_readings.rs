//! A reading of the activity probe that missed something says so. Ported from
//! `tests/test_procnet.py`; `worker_gpu_miners_activity.rs` has the parsers and the classes.
// A cgroup is found by its inode, which only Unix has.
#![cfg(unix)]

use cashpilot_worker::procnet::{self, SocketRow};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

type Dumped = io::Result<(Vec<SocketRow>, bool)>;
type Keep<'a> = &'a mut dyn FnMut(&SocketRow) -> bool;

fn cid() -> String {
    "ab".repeat(32)
}

fn sock(lport: u16, cgroup: Option<u64>) -> SocketRow {
    SocketRow {
        proto: "tcp".into(),
        lip: "10.0.0.5".into(),
        lport,
        rip: "1.1.1.1".into(),
        rport: 443,
        state: "est".into(),
        cgroup,
    }
}

/// A dump that applies the caller's filter, as the one of the kernel does.
fn kept(all: &[SocketRow], keep: Keep<'_>) -> Vec<SocketRow> {
    all.iter().filter(|s| keep(s)).cloned().collect()
}

// --- sock_diag messages -------------------------------------------------------------------------

fn message(kind: u16, flags: u16, body: &[u8]) -> Vec<u8> {
    let mut out = (16 + body.len() as u32).to_ne_bytes().to_vec();
    out.extend(kind.to_ne_bytes());
    out.extend(flags.to_ne_bytes());
    out.extend(1u32.to_ne_bytes());
    out.extend(0u32.to_ne_bytes());
    out.extend(body);
    out
}

struct Row {
    family: u8,
    state: u8,
    ports: (u16, u16),
    addresses: ([u8; 16], [u8; 16]),
}

fn v4(ip: [u8; 4]) -> [u8; 16] {
    let mut raw = [0; 16];
    raw[..4].copy_from_slice(&ip);
    raw
}

fn row(r: &Row, attributes: &[u8]) -> Vec<u8> {
    let mut body = vec![r.family, r.state, 0, 0];
    body.extend(r.ports.0.to_be_bytes());
    body.extend(r.ports.1.to_be_bytes());
    body.extend(r.addresses.0);
    body.extend(r.addresses.1);
    body.resize(72, 0);
    body.extend(attributes);
    message(procnet::SOCK_DIAG_BY_FAMILY, 2, &body)
}

fn cgroup(id: u64) -> Vec<u8> {
    let mut out = 12u16.to_ne_bytes().to_vec();
    out.extend(procnet::INET_DIAG_CGROUP_ID.to_ne_bytes());
    out.extend(id.to_ne_bytes());
    out
}

fn plain() -> Row {
    Row {
        family: procnet::AF_INET_NUM,
        state: 1,
        ports: (40000, 443),
        addresses: (v4([10, 0, 0, 5]), v4([1, 1, 1, 1])),
    }
}

#[test]
fn a_dump_that_the_kernel_ended_with_an_error_is_an_error() {
    let end = |kind, flags, errno: i32| {
        let data = message(kind, flags, &errno.to_ne_bytes());
        let (found, done, error, interrupted) = procnet::parse_diag(&data, "tcp");
        assert!(found.is_empty());
        (done, error, interrupted)
    };
    assert_eq!(end(procnet::NLMSG_ERROR, 0, -13), (true, 13, false));
    // A dump that the kernel breaks off ends with DONE and an errno.
    assert_eq!(end(procnet::NLMSG_DONE, 2, -16), (true, 16, false));
    assert_eq!(end(procnet::NLMSG_DONE, 2, 0), (true, 0, false));
    let changed = 2 | procnet::NLM_F_DUMP_INTR;
    assert_eq!(end(procnet::NLMSG_DONE, changed, 0), (true, 0, true));
    // Without a body: an error is still one, and an end is a good one.
    let bare = |kind| procnet::parse_diag(&message(kind, 0, &[]), "tcp").2;
    assert_eq!(bare(procnet::NLMSG_ERROR), -1);
    assert_eq!(bare(procnet::NLMSG_DONE), 0);
}

#[test]
fn a_cut_message_ends_the_dump_with_an_error() {
    let whole = row(&plain(), &cgroup(3));
    let (found, done, error, _) = procnet::parse_diag(&whole, "tcp");
    assert_eq!((found.len(), done, error), (1, false, 0));
    let (found, done, error, _) = procnet::parse_diag(&whole[..whole.len() - 4], "tcp");
    assert_eq!((found.len(), done, error), (0, true, -1));
    // What came before the cut stays.
    let two = [whole.clone(), whole[..whole.len() - 4].to_vec()].concat();
    let (found, done, error, _) = procnet::parse_diag(&two, "tcp");
    assert_eq!((found.len(), done, error), (1, true, -1));
}

#[test]
fn a_socket_without_a_cgroup_has_none() {
    // An attribute of 5 bytes, padded to 8, comes before the cgroup.
    let mut other = 5u16.to_ne_bytes().to_vec();
    other.extend(99u16.to_ne_bytes());
    other.extend(*b"x\0\0\0");
    let of = |attributes: &[u8]| {
        let (found, ..) = procnet::parse_diag(&row(&plain(), attributes), "tcp");
        found[0].cgroup
    };
    assert_eq!(of(&[other, cgroup(4242)].concat()), Some(4242));
    assert_eq!(of(&[]), None);
    assert_eq!(of(&cgroup(0)), None);

    let listener = Row {
        family: procnet::AF_INET6_NUM,
        state: 10,
        ports: (4449, 0),
        addresses: ([0; 16], [0; 16]),
    };
    let (found, ..) = procnet::parse_diag(&row(&listener, &[]), "tcp");
    let l = &found[0];
    assert_eq!((&*l.lip, l.lport, &*l.state), ("::", 4449, "listen"));
}

#[test]
fn a_udp_socket_is_connected_or_not() {
    let open = Row {
        state: 7,
        ports: (5001, 0),
        addresses: ([0; 16], [0; 16]),
        ..plain()
    };
    let data = [row(&plain(), &[]), row(&open, &[])].concat();
    let (found, ..) = procnet::parse_diag(&data, "udp");
    let states: Vec<&str> = found.iter().map(|s| &*s.state).collect();
    assert_eq!(states, ["est", "other"]);
}

/// TIME_WAIT and NEW_SYN_RECV never have a cgroup: to ask for them only fills the memory.
#[test]
fn the_request_leaves_out_states_without_a_cgroup() {
    let request = procnet::build_diag_request(procnet::AF_INET_NUM, 6);
    let states = u32::from_ne_bytes(request[20..24].try_into().unwrap());
    for (state, wanted) in [
        (1, true),
        (2, true),
        (6, false),
        (7, true),
        (10, true),
        (12, false),
    ] {
        assert_eq!(states & (1 << state) != 0, wanted, "state {state}");
    }
}

// --- the cgroups of a container -----------------------------------------------------------------

/// A cgroup v2 tree with these directories.
fn tree(dirs: &[PathBuf]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("cgroup.controllers"), "cpu memory\n").unwrap();
    for dir in dirs {
        fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    root
}

fn inodes(root: &Path, dirs: &[PathBuf]) -> BTreeSet<u64> {
    let inode = |d| fs::metadata(root.join(d)).unwrap().ino();
    dirs.iter().map(inode).collect()
}

fn children(of: &Path, count: usize) -> Vec<PathBuf> {
    (0..count).map(|i| of.join(format!("c{i:02}"))).collect()
}

#[test]
fn a_walk_that_is_cut_inside_the_container_is_partial() {
    let mine = PathBuf::from(cid());
    let below = Path::new("a").join(cid());
    let init = below.join("init");

    // Its child is past the last depth that is read.
    let t = tree(std::slice::from_ref(&init));
    let found = procnet::cgroup_ids(&cid(), t.path(), 2, 5000);
    let own = inodes(t.path(), std::slice::from_ref(&below));
    assert_eq!(found, (own.clone(), "cgroup_partial"));
    let found = procnet::cgroup_ids(&cid(), t.path(), 3, 5000);
    assert_eq!(found, (inodes(t.path(), &[below.clone(), init]), ""));

    // It has no child, so nothing is cut.
    let t = tree(std::slice::from_ref(&below));
    let found = procnet::cgroup_ids(&cid(), t.path(), 2, 5000);
    assert_eq!(found, (inodes(t.path(), &[below]), ""));

    // The limit of directories is reached inside it, also at the last depth.
    let t = tree(&children(&mine, 50));
    for depth in [6, 2] {
        let (ids, reason) = procnet::cgroup_ids(&cid(), t.path(), depth, 5);
        assert!((1..=5).contains(&ids.len()), "{}", ids.len());
        assert_eq!(reason, "cgroup_partial", "depth {depth}");
    }

    // The directories of the root use the limit up, and its child waits.
    let mut dirs = children(Path::new(""), 3);
    dirs.push(mine.join("init"));
    let t = tree(&dirs);
    let found = procnet::cgroup_ids(&cid(), t.path(), 6, 4);
    assert_eq!(found, (inodes(t.path(), &[mine]), "cgroup_partial"));
}

#[test]
fn a_container_that_the_walk_does_not_reach_is_missing() {
    let deep = Path::new("a/b/c").join(cid());
    let t = tree(std::slice::from_ref(&deep));
    let reason = |t: &Path, depth, dirs| procnet::cgroup_ids(&cid(), t, depth, dirs).1;
    assert_eq!(reason(t.path(), 3, 5000), "cgroup_missing");
    assert_eq!(reason(t.path(), 4, 5000), "");
    let mut dirs = children(Path::new(""), 20);
    dirs.push(deep);
    assert_eq!(reason(tree(&dirs).path(), 6, 5), "cgroup_missing");

    let t = tree(&[Path::new("docker").join(cid())]);
    for id in [
        String::new(),
        "ab".repeat(6),
        "zz".repeat(32),
        "ab".repeat(33),
    ] {
        let found = procnet::cgroup_ids(&id, t.path(), 6, 5000);
        assert_eq!(found, (BTreeSet::new(), "cgroup_missing"), "{id:?}");
    }
}

#[test]
fn an_unreadable_directory_counts_only_inside_the_container() {
    let mine = PathBuf::from(cid());
    let t = tree(&[mine.join("init"), "other".into()]);
    let mode = |dir: &Path, mode| {
        fs::set_permissions(t.path().join(dir), fs::Permissions::from_mode(mode)).unwrap();
    };
    let other = Path::new("other");
    mode(other, 0o000);
    if fs::read_dir(t.path().join(other)).is_ok() {
        // Root reads everything, so there is nothing to see here.
        return mode(other, 0o755);
    }
    let all = inodes(t.path(), &[mine.clone(), mine.join("init")]);
    let outside = procnet::cgroup_ids(&cid(), t.path(), 6, 5000);
    mode(&mine, 0o000);
    let inside = procnet::cgroup_ids(&cid(), t.path(), 6, 5000);
    mode(&mine, 0o755);
    mode(other, 0o755);
    assert_eq!(outside, (all, ""));
    assert_eq!(inside, (inodes(t.path(), &[mine]), "cgroup_partial"));
}

// --- one snapshot -------------------------------------------------------------------------------

/// A snapshot of the cgroups 10 and 11, in which only the first dump has sockets.
fn snapshot(all: &[SocketRow], truncated: bool) -> (Vec<u16>, bool, usize, bool) {
    let first = Cell::new(true);
    let dump = |_: &str, _: u8, _: u8, keep: Keep<'_>, _: usize| -> Dumped {
        match first.replace(false) {
            true => Ok((kept(all, keep), truncated)),
            false => Ok((vec![], false)),
        }
    };
    let (mine, tagged, worked, partial) = procnet::cgroup_snapshot(&[10, 11].into(), &dump);
    assert!(mine.iter().all(|s| s.cgroup.is_none()));
    let ports = mine.iter().map(|s| s.lport).collect();
    (ports, tagged, worked, partial)
}

#[test]
fn a_snapshot_has_only_the_sockets_of_the_container() {
    let all = [
        sock(1, Some(10)),
        sock(2, Some(11)),
        sock(3, Some(99)),
        sock(4, None),
    ];
    assert_eq!(snapshot(&all, false), (vec![1, 2], true, 4, false));
}

#[test]
fn a_snapshot_says_whether_the_kernel_names_cgroups() {
    // Every socket is in the root cgroup, or none has one: nobody can tell them apart.
    let root = [sock(1, Some(1)), sock(2, Some(1))];
    assert_eq!(snapshot(&root, false), (vec![], false, 4, false));
    assert_eq!(snapshot(&[sock(1, None)], false), (vec![], false, 4, false));
    // No socket at all says nothing against the kernel.
    assert_eq!(snapshot(&[], false), (vec![], true, 4, false));
}

#[test]
fn a_snapshot_that_missed_sockets_is_partial() {
    let (ports, _, _, partial) = snapshot(&[sock(1, Some(10))], true);
    assert_eq!((ports, partial), (vec![1], true));

    let ids = BTreeSet::from([10]);
    let no_udp = |proto: &str, _: u8, _: u8, keep: Keep<'_>, _: usize| -> Dumped {
        match proto.starts_with("udp") {
            true => Err(io::Error::from_raw_os_error(2)),
            false => Ok((kept(&[sock(1, Some(10))], keep), false)),
        }
    };
    let (mine, _, worked, partial) = procnet::cgroup_snapshot(&ids, &no_udp);
    assert_eq!((mine.len(), worked, partial), (2, 2, true));

    let busy = |_: &str, _: u8, _: u8, _: Keep<'_>, _: usize| -> Dumped {
        Err(io::Error::from_raw_os_error(16))
    };
    let (mine, _, worked, partial) = procnet::cgroup_snapshot(&ids, &busy);
    assert_eq!((mine.len(), worked, partial), (0, 0, true));
}

// --- the whole probe ----------------------------------------------------------------------------

/// What the probe prints in cgroup mode, in a process of its own, because it reads the
/// environment.
fn probe(case: &str, context: Option<&str>) -> Value {
    let out = tempfile::NamedTempFile::new().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "probe_child", "--ignored"])
        .env("CP_TEST_CASE", case)
        .env("CP_TEST_OUT", out.path())
        .env("PROBE_MODE", "cgroup")
        .env("PROBE_CONTAINER", cid())
        .env("PROBE_SNAPSHOTS", "2")
        .env("PROBE_GAP", "0")
        .env_remove("PROBE_CTX");
    if let Some(context) = context {
        child.env("PROBE_CTX", context);
    }
    let done = child.output().unwrap();
    assert!(done.status.success(), "{case}: {done:?}");
    serde_json::from_slice(&fs::read(out.path()).unwrap()).unwrap()
}

#[test]
#[ignore = "run by the tests below, with a case in its environment"]
fn probe_child() {
    let case = std::env::var("CP_TEST_CASE").unwrap();
    let mine = PathBuf::from(cid());
    let dirs = match &*case {
        "missing" => vec![PathBuf::from("other")],
        "cut walk" => children(&mine, procnet::CGROUP_MAX_DIRS + 1),
        _ => vec![mine.clone()],
    };
    let t = tree(&dirs);
    if case == "v1" {
        fs::remove_file(t.path().join("cgroup.controllers")).unwrap();
    }
    let id = fs::metadata(t.path().join(&mine)).map_or(0, |m| m.ino());
    let dump = |proto: &str, family: u8, _: u8, keep: Keep<'_>, _: usize| -> Dumped {
        if case == "refused" {
            return Err(io::Error::from_raw_os_error(13));
        }
        if (proto, family) != ("tcp", procnet::AF_INET_NUM) {
            return Ok((vec![], false));
        }
        let mut lan = sock(2, Some(id));
        lan.rip = "192.168.1.1".into();
        let all = match &*case {
            "untagged" => vec![sock(1, Some(1))],
            _ => vec![sock(1, Some(id)), lan],
        };
        Ok((kept(&all, keep), case == "capped"))
    };
    let out = procnet::run_probe_mode(t.path(), t.path(), &dump);
    fs::write(std::env::var("CP_TEST_OUT").unwrap(), out.to_string()).unwrap();
}

#[test]
fn a_probe_without_a_reading_says_why() {
    for (case, reason) in [
        ("v1", "cgroup_v1"),
        ("missing", "cgroup_missing"),
        ("refused", "sock_diag_refused"),
        ("untagged", "kernel_no_cgroup_id"),
    ] {
        let out = probe(case, None);
        assert_eq!(out["attribution"], "cgroup", "{case}");
        assert_eq!(out["reason"], reason, "{case}");
        assert_eq!(out["summary"]["out"], json!([]), "{case}");
        assert_eq!(out["summary"]["truncated"], false, "{case}");
    }
}

#[test]
fn a_partial_probe_is_marked_and_a_whole_one_is_not() {
    for (case, truncated) in [("whole", false), ("capped", true), ("cut walk", true)] {
        let out = probe(case, None);
        assert_eq!(out["reason"], "", "{case}");
        assert_eq!(out["summary"]["truncated"], truncated, "{case}");
        assert_eq!(out["summary"]["est_max"], 2, "{case}");
        assert_eq!(out["snapshots"], 2, "{case}");
        // The counters and the namespace are those of the machine, not of the earner.
        for key in ["netns", "snmp_start", "snmp_end"] {
            assert_eq!(out[key], Value::Null, "{case} {key}");
        }
    }
}

#[test]
fn a_probe_classifies_only_with_a_readable_context() {
    let context = r#"{"gateways": [], "dns": [], "subnets": [], "peers": []}"#;
    let out = probe("whole", Some(context));
    assert_eq!(out["classified"], true);
    let rows = out["summary"]["out"].as_array().unwrap().iter();
    let classes: BTreeSet<_> = rows.map(|r| (r[1].as_str(), r[3].as_str())).collect();
    let want = [("1.1.1.1", "public"), ("192.168.1.1", "lan")];
    assert_eq!(classes, want.map(|(a, b)| (Some(a), Some(b))).into());
    for unreadable in ["", "not json", "[1, 2]"] {
        let out = probe("whole", Some(unreadable));
        assert_eq!(out.get("classified"), None, "{unreadable:?}");
    }
}
