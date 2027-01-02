//! The worker image that Desktop runs as its helper answers as the Python programs did that it
//! replaced. Their answers are in `python-answers`. This needs Linux with Docker, and the kernel's
//! firewall is changed only in containers without a network. A container cannot load a kernel
//! module, so the tables of the old iptables must be there first. One test needs them to be away:
//!
//! ```sh
//! cargo test -p cashpilot-desktop-start --test published_helpers -- --ignored only_nftables
//! sudo modprobe -a iptable_mangle iptable_nat ip6table_mangle
//! cargo test -p cashpilot-desktop-start --test published_helpers -- --ignored --skip only_nftables
//! ```
#![cfg(target_os = "linux")]

use cashpilot_desktop_activity::{ProbeSpec, probe_config};
use cashpilot_desktop_fence::lanfence::{
    FENCE_HELPER_IMAGE, FenceExits, fence_helper_spec, parse_fence_result,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write;
use std::process::{Command, Stdio};

const ANSWERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/python-answers");

fn read(file: &str) -> Value {
    let text = std::fs::read_to_string(format!("{ANSWERS}/{file}")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// What `docker` printed, and whether it ended well.
fn docker(args: &[String], stdin: &str) -> (bool, String) {
    let mut child = Command::new("docker")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut to = child.stdin.take().unwrap();
    to.write_all(stdin.as_bytes()).unwrap();
    drop(to);
    let done = child.wait_with_output().unwrap();
    (
        done.status.success(),
        String::from_utf8(done.stdout).unwrap(),
    )
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

/// A network of its own, for one case. The container only keeps it.
struct Netns(String);

impl Netns {
    fn new(case: &str) -> Self {
        let name = format!("cashpilot-test-{case}-{}", std::process::id());
        let run = format!(
            "run -d --name {name} --network none --cap-add NET_ADMIN --entrypoint sleep {FENCE_HELPER_IMAGE} 300"
        );
        assert!(docker(&words(&run), "").0, "{case}");
        Self(name)
    }

    fn inside(&self, command: &str, stdin: &str) -> String {
        let (ok, out) = docker(&words(&format!("exec -i {} {command}", self.0)), stdin);
        assert!(ok, "{command}: {out}");
        out
    }

    /// The kernel can make each of these tables. If not, name the module that it lacks.
    fn needs(&self, tables: &Value) {
        for (key, tool, module) in [
            ("v4", "iptables-legacy", "iptable"),
            ("v6", "ip6tables-legacy", "ip6table"),
        ] {
            let text = tables[key].as_str().unwrap_or_default();
            for table in text.lines().filter_map(|l| l.strip_prefix('*')) {
                let list = format!("exec {} {tool} -t {table} -S", self.0);
                let there = docker(&words(&list), "").0;
                assert!(there, "first run: sudo modprobe {module}_{table}");
            }
        }
    }

    fn load(&self, tables: &Value) {
        for (key, command) in [
            ("nft", "nft -f -"),
            ("v4", "iptables-legacy-restore"),
            ("v6", "ip6tables-legacy-restore"),
        ] {
            if let Some(table) = tables[key].as_str() {
                self.inside(command, table);
            }
        }
    }

    /// The tables of the kernel have the recorded rules, in the recorded order.
    fn has(&self, tables: &Value, case: &str) {
        for (key, command) in [
            ("nft", "nft list ruleset"),
            ("v4", "iptables-legacy-save"),
            ("v6", "ip6tables-legacy-save"),
        ] {
            if let Some(want) = tables[key].as_str() {
                let now = rules(&self.inside(command, ""));
                assert_eq!(now, rules(want), "{case} {key}");
            }
        }
    }

    /// Run the helper as Desktop does, but in this network and not in that of the host.
    fn helper(&self, env: &Value) -> String {
        let spec = fence_helper_spec("apply", "172.30.0.0/16", &FenceExits::default(), true);
        assert_eq!(spec.network_mode, "host");
        let mut args = words(&format!(
            "run --rm --network container:{} --user {} --pids-limit {} --memory {}",
            self.0, spec.user, spec.pids_limit, spec.memory
        ));
        let mut add = |name: &str, value: String| args.extend([name.to_owned(), value]);
        spec.cap_drop.into_iter().for_each(|c| add("--cap-drop", c));
        spec.cap_add.into_iter().for_each(|c| add("--cap-add", c));
        for opt in spec.security_opt {
            add("--security-opt", opt);
        }
        for (at, opts) in spec.tmpfs {
            add("--tmpfs", format!("{at}:{opts}"));
        }
        add("--volume", format!("{ANSWERS}/files:/fixed:ro"));
        for e in env.as_array().unwrap() {
            add("--env", e.as_str().unwrap().to_owned());
        }
        assert!(spec.readonly_rootfs && !spec.privileged);
        args.push("--read-only".into());
        finish(args, &spec.image, &spec.entrypoint, &spec.cmd)
    }
}

impl Drop for Netns {
    fn drop(&mut self) {
        docker(&words(&format!("rm --force {}", self.0)), "");
    }
}

fn finish(mut args: Vec<String>, image: &str, entrypoint: &[String], cmd: &[String]) -> String {
    args.extend(["--entrypoint".to_owned(), entrypoint[0].clone()]);
    args.push(image.to_owned());
    args.extend_from_slice(&entrypoint[1..]);
    args.extend_from_slice(cmd);
    let (ok, out) = docker(&args, "");
    assert!(ok, "{out}");
    out
}

/// The rules of each table, without the numbers that count packets and without comments. The old
/// iptables prints its tables in an order that depends on the kernel, so they are kept by name.
/// The order of the rules in a table decides what the fence does, so it stays.
fn rules(text: &str) -> BTreeMap<String, Vec<String>> {
    let counts = regex::Regex::new(r"packets \d+ bytes \d+|\[\d+:\d+\]").unwrap();
    let mut tables = BTreeMap::<_, Vec<_>>::new();
    let mut table = String::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        if line.starts_with('*') {
            table = line.to_owned();
        }
        let rule = counts.replace_all(line, "").trim().to_owned();
        tables.entry(table.clone()).or_default().push(rule);
    }
    tables
}

#[test]
fn only_the_order_of_the_tables_is_free() {
    let cases = read("fence.json");
    let saved = cases["legacy-full"]["tables"]["v4"].as_str().unwrap();
    let want = rules(saved);
    assert_eq!(want.len(), 2);
    let (mangle, nat) = saved.split_at(saved.find("*nat").unwrap());
    assert_eq!(rules(&format!("{nat}{mangle}")), want);

    assert_ne!(rules(mangle), want, "a table is missing");
    let more = format!("{saved}*raw\n:OUTPUT ACCEPT [0:0]\nCOMMIT\n");
    assert_ne!(rules(&more), want, "a table too many");
    let mut lines: Vec<&str> = saved.lines().collect();
    let first = lines
        .iter()
        .position(|l| l.contains("rfc1918-10 "))
        .unwrap();
    lines.swap(first, first + 1);
    assert_ne!(rules(&lines.join("\n")), want, "two rules are swapped");
}

/// The text of an error is the system's own in each language, so only its presence counts.
fn same(got: &str, want: &Value, case: &str) {
    let mut got: Value = serde_json::from_str(got.trim()).unwrap();
    let mut want = want.clone();
    let told = |v: &mut Value| v["error"].take().as_str().is_some_and(|e| !e.is_empty());
    assert_eq!(told(&mut got), told(&mut want), "{case}");
    assert_eq!(got, want, "{case}");
}

/// Each set of rules on an empty table, or on the one that Python left.
#[test]
#[ignore = "needs Docker and the published image"]
fn the_fence_helper_writes_what_python_wrote() {
    let cases = read("fence.json");
    let cases = cases.as_object().unwrap();
    assert_eq!(cases.len(), 13);
    for (name, case) in cases {
        let net = Netns::new(name);
        net.needs(&case["tables"]);
        if let Some(before) = case["before"].as_str() {
            net.load(&cases[before]["tables"]);
        }
        let printed = net.helper(&case["env"]);
        same(&printed, &case["answer"], name);
        net.has(&case["tables"], name);
        let ok = parse_fence_result(&printed).unwrap().ok;
        assert_eq!(ok, !name.ends_with("-no-routes"), "{name}");
    }
}

/// A new Linux has nftables and not the tables of the old iptables. The helper, which Desktop lets
/// choose, writes the fence with nftables there, as Python did. The old way fails on that kernel
/// and says so.
#[test]
#[ignore = "needs Docker, the published image and a kernel without the old tables"]
fn a_kernel_with_only_nftables_gets_the_fence() {
    let case = &read("fence.json")["auto-full"];
    let net = Netns::new("only-nftables");
    let mut env = case["env"].clone();
    for e in env.as_array_mut().unwrap() {
        if e == "FENCE_BACKEND=auto" {
            *e = "FENCE_BACKEND=legacy".into();
        }
    }
    let old = parse_fence_result(&net.helper(&env)).unwrap();
    assert!(!old.ok, "this kernel has the old tables: {old:?}");
    assert!(!old.matches && !old.error.is_empty(), "{old:?}");

    let printed = net.helper(&case["env"]);
    same(&printed, &case["answer"], "only-nftables");
    net.has(&case["tables"], "only-nftables");
    assert!(parse_fence_result(&printed).unwrap().ok);
}

/// An update finds the table of 4.0.7 in the kernel. The first check of the new version reads it
/// and writes nothing, so there is no moment without rules. When a rule is missing, it writes the
/// table again.
#[test]
#[ignore = "needs Docker and the published image"]
fn the_table_of_the_old_version_stays_as_it_is() {
    let cases = read("fence.json");
    for (name, key, rule) in [
        ("nft-full", "nft", "ip daddr 192.168.0.0/16"),
        ("legacy-full", "v4", "-A FORWARD -i cp-isolated -j CP-FWD"),
    ] {
        let case = &cases[name];
        let net = Netns::new(&format!("{name}-update"));
        net.needs(&case["tables"]);
        net.load(&case["tables"]);
        let result = parse_fence_result(&net.helper(&case["env"])).unwrap();
        assert!(result.ok && result.matches, "{name}: {result:?}");
        assert!(!result.changed, "{name}: {result:?}");
        net.has(&case["tables"], name);

        let whole = case["tables"][key].as_str().unwrap();
        let less: Vec<&str> = whole.lines().filter(|l| !l.contains(rule)).collect();
        assert_eq!(less.len() + 1, whole.lines().count(), "{name}");
        let mut broken = case["tables"].clone();
        broken[key] = (less.join("\n") + "\n").into();
        let net = Netns::new(&format!("{name}-broken"));
        net.load(&broken);
        let result = parse_fence_result(&net.helper(&case["env"])).unwrap();
        assert!(result.ok && result.changed, "{name}: {result:?}");
        net.has(&case["tables"], name);
    }
}

#[test]
#[ignore = "needs Docker and the published image"]
fn the_activity_probe_reads_what_python_read() {
    let cases = read("probe.json");
    let cases = cases.as_object().unwrap();
    assert_eq!(cases.len(), 7);
    for (name, case) in cases {
        let config = probe_config(&ProbeSpec {
            name: "x".into(),
            owner_id: "x".into(),
            kind: "netns".into(),
            worker: "x".into(),
            context: Default::default(),
        })
        .unwrap();
        let mut args = words(&format!(
            "run --rm --network none --user {} --pids-limit {} --memory {} --read-only",
            config.user, config.pids_limit, config.memory_bytes
        ));
        let mut add = |name: &str, value: String| args.extend([name.to_owned(), value]);
        config
            .cap_drop
            .into_iter()
            .for_each(|c| add("--cap-drop", c));
        let files = case["files"].as_str().unwrap();
        add("--volume", format!("{ANSWERS}/proc/{files}:/fixed:ro"));
        add("--env", "PROBE_PROC_ROOT=/fixed".into());
        add("--env", "PROBE_CGROUP_ROOT=/fixed/cgroup".into());
        for (key, value) in case["env"].as_object().unwrap() {
            add("--env", format!("{key}={}", value.as_str().unwrap()));
        }
        let printed = finish(args, &config.image, &config.entrypoint, &[]);
        let got: Value = serde_json::from_str(printed.trim()).unwrap();
        assert_eq!(got, case["answer"], "{name}");
    }
}
