use super::*;
use std::process::Command;

#[test]
fn proxyrack_checks_the_download_and_registration_before_use() {
    let script = text(&entry("proxyrack")["docker"]["entrypoint"][2]);
    assert!(
        Command::new("bash")
            .args(["-n", "-c", script])
            .status()
            .unwrap()
            .success()
    );
    fn valid(script: &str) -> bool {
        let mut rest = script;
        for step in [
            "DEVICE_NAME:-\"Device-$UUID\"",
            "JSON.stringify({device_id: process.env.UUID, device_name: process.env.device_name})",
            "if response=$(curl -fsS",
            r#"-d "$payload""#,
            r#"[ -n "$response" ] && ! echo "$response" | grep -Eq '"status" *: *"error"'"#,
            "Device added successfully!",
            "touch /app/api.cfg",
            "sleep 60",
            "-O script.new.js",
            "[ -s script.new.js ] && node --check script.new.js",
            "mv -f script.new.js script.js",
            r#"version=$(curl -fsS -m 30 "$url/version.txt")"#,
            r#"if [ -s script.js ] && [ -n "$version" ]; then"#,
            "rm -f PoP_go go_version.txt",
            r#"node script.js --homeIp point-of-presence.sock.sh --homePort 443 --id "$UUID" --version "$version" --clientKey proxyrack-pop-client --clientType PoP"#,
            "ProxyRack's client stopped",
            "sleep 300",
        ] {
            let Some((_, tail)) = rest.split_once(step) else {
                return false;
            };
            rest = tail;
        }
        script.trim_end().ends_with("done")
            && !script.contains("exec node")
            && !script.contains("rm -rf script.js")
            && !script.contains("rm -f script.js\n")
    }
    assert!(valid(script));
    assert!(!valid(&script.replace("node --check", "true")));
    assert!(!valid(
        &script.replace("if response=$(curl", "response=$(curl")
    ));
}

#[test]
fn all_cpu_miners_use_the_same_wrapper() {
    let wrapper = &entry("xmrig")["docker"]["entrypoint"];
    let script = text(&wrapper[2]);
    assert_eq!(wrapper[0], "/bin/sh");
    assert_eq!(wrapper[1], "-c");
    assert_eq!(wrapper[3], "--");
    assert_eq!(script.matches("/usr/local/bin/xmrig").count(), 1);
    assert!(
        script
            .trim_end()
            .ends_with(r#"exec /usr/local/bin/xmrig "$@""#)
    );
    assert_eq!(
        script
            .matches("/sys/devices/system/cpu/cpu[0-9]*/cache/index[0-9]*/size")
            .count(),
        1
    );
    assert!(
        fs::read_to_string(root().join("images/xmrig/Dockerfile"))
            .unwrap()
            .contains(r#"ENTRYPOINT ["/usr/local/bin/xmrig"]"#)
    );
    let valid = |d: &Value| {
        &d["entrypoint"] == wrapper
            && text(&d["command"]).contains("--cpu-max-threads-hint=${CPU_PERCENT}")
    };
    let mut count = 0;
    for svc in CATALOG.services() {
        let d = &svc.data()["docker"];
        if text(&d["image"]).contains("cashpilot-xmrig")
            && list(&d["env"]).iter().any(|v| v["key"] == "CPU_PERCENT")
        {
            assert!(valid(d), "{}", svc.slug());
            count += 1;
        }
    }
    assert!(count >= 3);
    let mut bad = entry("xmrig")["docker"].clone();
    bad["entrypoint"] = json!([]);
    assert!(!valid(&bad));
}

// Exercise the actual entrypoint with a private CPU tree. Shell functions
// stand in for nproc and uname. The final exec only prints its arguments.
fn threads(
    machine: &str,
    percent: &str,
    nproc: &str,
    visible: usize,
    cache: Option<(usize, &str, &str)>,
) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..visible {
        fs::create_dir(dir.path().join(format!("cpu{i}"))).unwrap()
    }
    if let Some((cpu, level, size)) = cache {
        let index = dir.path().join(format!("cpu{cpu}/cache/index3"));
        fs::create_dir_all(&index).unwrap();
        for (name, value) in [("level", level), ("size", size)] {
            if !value.is_empty() {
                fs::write(index.join(name), format!("{value}\n")).unwrap()
            }
        }
    }
    let ep = &entry("xmrig")["docker"]["entrypoint"];
    let script = text(&ep[2])
        .replace("/sys/devices/system/cpu", "./")
        .replace("/usr/local/bin/xmrig", r#"/usr/bin/printf '%s\n'"#);
    let script = format!(
        r#"nproc() {{ echo "$CPUS"; }}
uname() {{ echo "$MACHINE"; }}
{script}"#
    );
    let mut cmd = Command::new(text(&ep[0]));
    cmd.current_dir(dir.path())
        .env_clear()
        .env("MACHINE", machine)
        .env("CPUS", nproc);
    if percent != "unset" {
        cmd.env("CPU_PERCENT", percent);
    }
    let result = cmd
        .args([
            text(&ep[1]),
            &script,
            text(&ep[3]),
            "--url=pool:1",
            "--no-color",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut args: Vec<_> = String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        args.drain(..2).collect::<Vec<_>>(),
        ["--url=pool:1", "--no-color"]
    );
    args
}
const L3: Option<(usize, &str, &str)> = Some((0, "3", "24576K"));
#[test]
fn arm_and_unknown_cpus_use_a_thread_count() {
    for machine in ["aarch64", "armv8l", ""] {
        for (percent, n, count) in [
            ("17", 6, 1),
            ("1", 6, 1),
            ("50", 6, 3),
            ("99", 6, 5),
            ("17", 12, 2),
            ("50", 1, 1),
            ("33", 64, 21),
        ] {
            assert_eq!(
                threads(machine, percent, &n.to_string(), n, L3),
                [format!("--threads={count}")],
                "{machine} {percent}% of {n}"
            );
        }
    }
}

#[test]
fn x86_hint_rounds_to_the_capped_count() {
    for n in [1usize, 2, 6, 12, 16, 24, 32, 64, 99, 100] {
        for percent in [1, 17, 25, 33, 50, 75, 99] {
            let args = threads("x86_64", &percent.to_string(), &n.to_string(), n, L3);
            let [arg] = args.as_slice() else {
                panic!("{args:?}")
            };
            let hint = arg
                .strip_prefix("--cpu-max-threads-hint=")
                .unwrap()
                .parse::<usize>()
                .unwrap();
            assert_eq!(
                ((n * hint + 50) / 100).max(1),
                (n * percent / 100).max(1),
                "{percent}% of {n}"
            );
        }
    }
    for cache in [(0, "3", "2048K"), (11, "3", "24576K")] {
        assert_eq!(
            threads("x86_64", "17", "12", 12, Some(cache)),
            ["--cpu-max-threads-hint=17"]
        );
    }
}

#[test]
fn x86_falls_back_when_the_hint_is_too_coarse_or_cache_or_cpus_are_hidden() {
    for cache in [
        None,
        Some((0, "1", "48K")),
        Some((0, "2", "0K")),
        Some((0, "2", "")),
        Some((0, "", "24576K")),
        Some((0, "2", "4096K")),
        Some((0, "3", "0K")),
        Some((0, "3", "1024K")),
        Some((0, "3", "2047K")),
        Some((0, "3", "2M")),
    ] {
        for (percent, n, count) in [("17", 8, 1), ("50", 8, 4), ("75", 20, 15)] {
            assert_eq!(
                threads("x86_64", percent, &n.to_string(), n, cache),
                [format!("--threads={count}")],
                "{cache:?}"
            );
        }
    }
    for (percent, n, visible, count) in [
        ("50", "101", 101, 50),
        ("50", "8", 16, 4),
        ("17", "6", 12, 1),
        ("75", "4", 64, 3),
    ] {
        assert_eq!(
            threads("x86_64", percent, n, visible, L3),
            [format!("--threads={count}")]
        );
    }
}

#[test]
fn no_cap_or_invalid_cpu_input_preserves_the_command() {
    for machine in ["aarch64", "x86_64"] {
        for (percent, n) in [
            ("100", "6"),
            ("unset", "6"),
            ("", "6"),
            ("0", "6"),
            ("abc", "6"),
            ("50", ""),
            ("50", "x"),
        ] {
            assert!(
                threads(machine, percent, n, 6, L3).is_empty(),
                "{machine} {percent} {n}"
            );
        }
    }
}
