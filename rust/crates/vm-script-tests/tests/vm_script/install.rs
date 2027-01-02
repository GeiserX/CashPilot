//! Install: its pins, its inputs, the seed of the guest and what a stopped install leaves.

use super::lab::*;
use super::stubs::*;
use regex::Regex;
use serde_json::json;
use std::collections::{BTreeSet, HashMap};

/// write_seed with fixed keys and clock, for a UI given by address and by name.
fn seed_body() -> String {
    ["\nset -euo pipefail\nsource \"$1\"; shift\n", ROOT_PATHS, r####"
NET_BASE=10.213.0; derive_net
STATE=$(mktemp -d)/cashpilot-vm; mkdir -p "$STATE/ssh"
printf 'ssh-ed25519 AAAAhostkey cashpilot-vm-host\n' >"$STATE/ssh/id_ed25519.pub"
printf -- '-----BEGIN OPENSSH PRIVATE KEY-----\nGUESTKEY\n-----END OPENSSH PRIVATE KEY-----\n' >"$STATE/ssh/guest_host_ed25519"
printf 'ssh-ed25519 AAAAguestkey cashpilot-vm-guest\n' >"$STATE/ssh/guest_host_ed25519.pub"
date() { echo 1700000000; }
mkfs.vfat() { touch "${@: -2:1}"; }; chown() { :; }; chmod() { :; }
mcopy() { shift 2; for f in "$@"; do [ "$f" = :: ] || { echo "### $(basename "$f")"; cat "$f"; }; done; }
UI_URL=http://192.168.1.50:8080; UI_IP=192.168.1.50; WORKER_NAME=nas-secure-vm; HOST_WORKER=nas
WORKER_URL=http://192.168.1.10:18081; REF=v1.2.3
UI_HOST=192.168.1.50; write_seed 0123456789abcdef0123
UI_URL=http://ui.lan:8080; UI_HOST=ui.lan; write_seed 0123456789abcdef0123
"####].concat()
}

const KEY: &str = "Abc_def-0123456789Abc_def-0123456789Abc_def";

#[test]
fn compose_pin_matches_the_worker_compose_file() {
    // The guest downloads docker-compose.worker.yml from the release tag and
    // refuses it unless it hashes to this pin. Change both together.
    let actual = sha256(&read(&root().join("docker-compose.worker.yml")));
    assert_eq!(
        pin("COMPOSE_SHA256"),
        actual,
        "docker-compose.worker.yml changed: set COMPOSE_SHA256 in scripts/cashpilot-vm to {actual}"
    );
}

fn sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn the_release_moves_the_compose_pin_with_the_image_pins() {
    // The release bumps the image pins in docker-compose.worker.yml on main
    // after the tag. If the hash did not move with them, the test above would
    // fail on main after every minor release. Run the step's own lines on a copy.
    let workflow = yaml(&read(&root().join(".github/workflows/release.yml")));
    let steps = workflow["jobs"].as_object().unwrap().values();
    let mut steps = steps.filter_map(|job| job["steps"].as_array()).flatten();
    let bump = steps
        .find(|s| s["name"] == "Bump the example compose pins to this series")
        .unwrap();
    let lines = bump["run"].as_str().unwrap().split_lines();
    let starts = |ln: &String| ln.trim().starts_with("HASH=$(sha256sum");
    let start = lines.iter().position(starts).unwrap();
    let end = start
        + lines[start..]
            .iter()
            .position(|ln| ln.trim() == "fi")
            .unwrap();
    let snippet = lines[start..=end].join("\n");
    let add = lines.iter().find(|ln| ln.trim().starts_with("git add"));
    assert!(add.unwrap().contains("scripts/cashpilot-vm"));

    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("scripts")).unwrap();
    let copy = tmp.path().join("scripts/cashpilot-vm");
    std::fs::write(&copy, script_text()).unwrap();
    let compose = read(&root().join("docker-compose.worker.yml")) + "# moved\n";
    std::fs::write(tmp.path().join("docker-compose.worker.yml"), &compose).unwrap();
    let out = Bash::new(&["-euo", "pipefail", "-c", &snippet])
        .current_dir(tmp.path())
        .done();
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert_eq!(pin_in("COMPOSE_SHA256", &read(&copy)), sha256(&compose));
}

#[test]
fn image_and_gvisor_are_pinned_by_full_checksums() {
    assert!(full_match("[0-9a-f]{128}", &pin("IMAGE_SHA512_AMD64")));
    assert!(full_match("[0-9a-f]{128}", &pin("GVISOR_SHA512_X86_64")));
    assert!(full_match(r"\d{8}-\d+", &pin("IMAGE_SERIAL")));
    assert!(!pin("GVISOR_RELEASE").contains("latest"));
}

#[test]
fn state_folder_must_end_in_cashpilot_vm() {
    // remove deletes it with rm -rf, so a stray CPVM_HOME must never reach it.
    let out = Bash::new(&[&script_path(), "version"])
        .env("CPVM_HOME", "/")
        .done();
    assert_ne!(out.code, 0);
    assert!(
        out.stderr
            .contains("must be an absolute path ending in /cashpilot-vm")
    );
}

#[test]
fn ui_url_parsing() {
    let out = run(
        r#"parse_url http://ui.lan:8088; echo "$UI_SCHEME $UI_HOST $UI_PORT";parse_url https://cashpilot.example.com; echo "$UI_SCHEME $UI_HOST $UI_PORT""#,
        &[],
    );
    assert_eq!(
        out.parts("\n")[..2],
        ["http ui.lan 8088", "https cashpilot.example.com 443"]
    );
}

#[test]
fn no_function_shadows_a_command() {
    // A function named like a command replaces it for the whole script. One
    // called cut() once took the guest's link down wherever the script meant
    // coreutils cut, and left the pinned guest host key empty.
    let text = script_text();
    let names = Regex::new(r"(?m)^([a-z_][a-z0-9_]*)\(\) \{").unwrap();
    let names: Vec<_> = names
        .captures_iter(&text)
        .map(|c| c[1].to_string())
        .collect();
    assert!(!names.is_empty());
    let path = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
    let shadowed: Vec<_> = names
        .iter()
        .filter(|n| which_in(n, path).is_some())
        .collect();
    assert!(shadowed.is_empty(), "{shadowed:?}");
}

#[test]
fn the_guests_first_boot_script_is_valid_bash() {
    // The provisioning script sits in an unquoted heredoc, so one missing
    // backslash runs a command on the host or breaks the guest's first boot.
    let out = tempfile::tempdir().unwrap();
    let body = r#"
OUT=$1
UI_HOST=192.168.1.50; UI_URL=http://192.168.1.50:8080; WORKER_NAME=nas-secure-vm; HOST_WORKER=nas
WORKER_URL=http://192.168.1.10:18081; REF=v1.2.3
ssh-keygen -q -t ed25519 -N "" -f "$STATE/ssh/id_ed25519" 2>/dev/null || { mkdir -p "$STATE/ssh"; ssh-keygen -q -t ed25519 -N "" -f "$STATE/ssh/id_ed25519"; }
ssh-keygen -q -t ed25519 -N "" -f "$STATE/ssh/guest_host_ed25519"
mkfs.vfat() { touch "${@: -2:1}"; }; chown() { :; }
mcopy() { shift 2; for f in "$@"; do [ "$f" = :: ] || cp "$f" "$OUT"/; done; }
write_seed 0123456789abcdef0123
"#;
    run(body, &[&path_str(out.path())]);
    let files = seed_files(&read(&out.path().join("user-data")));
    let provision = &files["/usr/local/sbin/cashpilot-vm-provision"];
    let check = Bash::new(&["-n"]).input(provision).done();
    assert_eq!(check.code, 0, "{}", check.stderr);
    // Runtime values stay for the guest to expand, never the host.
    assert!(provision.contains("$(date -Is)"));
    assert!(provision.contains("\"$@\""));
    // Nothing is pulled unpinned: the gVisor check reuses the worker's image.
    assert!(!provision.contains("hello-world"));
    assert!(!provision.contains(":latest"));
    // Every download retries on any error: curl --retry skips a connection reset.
    let lines = provision.split_lines();
    let lines = lines.iter().map(|ln| ln.trim());
    let downloads: Vec<_> = lines
        .filter(|ln| ln.contains("curl ") && !ln.starts_with('#'))
        .collect();
    assert!(!downloads.is_empty());
    assert!(
        downloads.iter().all(|ln| ln.starts_with("retry curl ")),
        "{downloads:?}"
    );
    // Under pipefail, a reader that stops early fails the command that feeds it.
    assert!(!search(r"\|\s*(grep -m|head\b)", provision));
}

/// The files that the guest's cloud-init writes, by path.
fn seed_files(user_data: &str) -> HashMap<String, String> {
    let data = yaml(user_data.split_once('\n').unwrap().1);
    let text = |v: &serde_json::Value| v.as_str().unwrap().to_string();
    let files = items(&data["write_files"]).iter();
    files
        .map(|f| (text(&f["path"]), text(&f["content"])))
        .collect()
}

fn yaml(text: &str) -> serde_json::Value {
    serde_norway::from_str(text).unwrap()
}

fn the_guest_disk_on_unraid_follows_the_domains_share(share_use: &str, pool_dir: bool, want: &str) {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("user/domains")).unwrap();
    if pool_dir {
        std::fs::create_dir_all(tmp.path().join("cache/domains")).unwrap();
    }
    let cfg = tmp.path().join("domains.cfg");
    // Unraid writes its .cfg files with CRLF line ends.
    let text = format!(
        "shareUseCache=\"{share_use}\"\r\nshareCachePool=\"cache\"\r\nshareCachePool2=\"\"\r\n"
    );
    std::fs::write(&cfg, text).unwrap();
    let base = path_str(tmp.path());
    let out = run("unraid_home \"$1\" \"$2\"", &[&path_str(&cfg), &base]);
    assert_eq!(out.trim(), format!("{base}/{want}"));
}

cases!(the_guest_disk_on_unraid_follows_the_domains_share {
    // The share stays on its pool: write to the pool, past the FUSE layer.
    only_pool_dir_cache_domains_cashpilot_vm("only", true, "cache/domains/cashpilot-vm");
    prefer_pool_dir_cache_domains_cashpilot_vm("prefer", true, "cache/domains/cashpilot-vm");
    // The mover moves files of a "yes" share to the array: go through /mnt/user.
    yes_pool_dir_user_domains_cashpilot_vm("yes", true, "user/domains/cashpilot-vm");
    no_not_pool_dir_user_domains_cashpilot_vm("no", false, "user/domains/cashpilot-vm");
    // The pool holds no domains folder yet: never make one beside the share.
    only_not_pool_dir_user_domains_cashpilot_vm("only", false, "user/domains/cashpilot-vm");
});

#[test]
fn no_domains_share_on_unraid_means_no_disk() {
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(
        run(
            r#"unraid_home "$1" "$2""#,
            &[
                &path_str(&tmp.path().join("missing.cfg")),
                &path_str(tmp.path())
            ]
        )
        .trim(),
        ""
    );
}

#[test]
fn the_config_reads_back_exactly_what_install_wrote() {
    let tmp = tempfile::tempdir().unwrap();
    // load_conf sources the config as bash, so every value must come back as
    // written, and none may run as a command.
    let conf = tmp.path().join("config");
    let out = run(
        r#"
CPVM_HOME="/srv/a b/cashpilot-vm" UI_URL='http://ui.lan:8080/$(touch "$2/pwned")' UI_IP=192.168.1.50 UI_PORT=8080 \
  UI_LOCAL=0 HOST_WORKER="nas 1" WORKER_NAME="nas 1-secure-vm" HOST_PORT=18081 NET_BASE=10.213.0 \
  VM_RAM_MB=2048 VM_CPUS=2 VM_DISK_GB=20 REF='v1.2.3;id' write_conf >"$1"
unset CPVM_HOME UI_URL HOST_WORKER REF
CONF=$1 load_conf
printf '%s|%s|%s|%s|%s\n' "$CPVM_HOME" "$STATE" "$UI_URL" "$HOST_WORKER" "$REF"
"#,
        &[&path_str(&conf), &path_str(tmp.path())],
    );
    assert_eq!(
        out.trim(),
        r#"/srv/a b/cashpilot-vm|/srv/a b/cashpilot-vm|http://ui.lan:8080/$(touch "$2/pwned")|nas 1|v1.2.3;id"#
    );
    assert!(!tmp.path().join("pwned").exists());
}

#[test]
fn state_on_unraid_without_a_domains_share_is_empty() {
    // The root file system is in RAM on Unraid: no share and no CPVM_HOME
    // means no disk, never /var/lib.
    let out = run(
        r#"is_unraid() { true; }; unset CPVM_HOME; set_state; echo "[$STATE]";is_unraid() { false; }; set_state; echo "[$STATE]";CPVM_HOME=/srv/x/cashpilot-vm; set_state; echo "[$STATE]""#,
        &[],
    );
    assert_eq!(
        out.words(),
        ["[]", "[/var/lib/cashpilot-vm]", "[/srv/x/cashpilot-vm]"]
    );
}

#[test]
fn an_explicit_port_in_use_is_refused() {
    let out = run(
        r#"ss() { echo "LISTEN 0 4096 0.0.0.0:18081 0.0.0.0:*"; };HOST_PORT=18081; if (pick_host_port) 2>/dev/null; then echo took; else echo refused; fi;ss() { :; }; HOST_PORT=18555; pick_host_port; echo "$HOST_PORT""#,
        &[],
    );
    assert_eq!(out.words(), ["refused", "18555"]);
}

fn the_seed_folder_with_the_fleet_key_never_stays_behind(fail: &str) {
    // write_seed stages the fleet key in plain text before it copies it onto
    // the seed disk. The folder must go when a step fails, too.
    let out = run(
        r#"
FAIL=$1
UI_HOST=192.168.1.50; UI_URL=http://192.168.1.50:8080; WORKER_NAME=nas-secure-vm; HOST_WORKER=nas
WORKER_URL=http://192.168.1.10:18081; REF=v1.2.3
mkdir -p "$STATE/ssh"
ssh-keygen -q -t ed25519 -N "" -f "$STATE/ssh/id_ed25519"
ssh-keygen -q -t ed25519 -N "" -f "$STATE/ssh/guest_host_ed25519"
mkfs.vfat() { [ "$FAIL" != mkfs.vfat ] && touch "${@: -2:1}"; }
mcopy() { [ "$FAIL" != mcopy ]; }
chown() { :; }
SEED_DIR=$(command mktemp -d)/seed
mktemp() { mkdir "$SEED_DIR" && echo "$SEED_DIR"; }
# A background job keeps set -e on inside, as at the real call; an if would turn it off.
write_seed 0123456789abcdef0123 2>/dev/null &
if wait $!; then echo WROTE; else echo FAILED; fi
[ -e "$SEED_DIR" ] || echo NOTHING-LEFT
"#,
        &[fail],
    );
    assert_eq!(
        out.words(),
        [
            if fail == "none" { "WROTE" } else { "FAILED" },
            "NOTHING-LEFT"
        ]
    );
}

cases!(the_seed_folder_with_the_fleet_key_never_stays_behind {
    mkfs_vfat("mkfs.vfat");
    mcopy("mcopy");
    none("none");
});

#[test]
fn an_install_that_stops_before_the_first_boot_is_over_deletes_the_seed() {
    // The seed disk holds the fleet key in plain text.
    let out = run(
        r#"
CALLS=$(mktemp); is_unraid() { return 1; }; systemctl() { echo "systemctl $*" >>"$CALLS"; }
guest_stop() { echo guest_stop >>"$CALLS"; }
mkdir -p "$RUN_DIR.seed/build.x"; echo key >"$RUN_DIR.seed/seed.img"; echo key >"$RUN_DIR.seed/build.x/user-data"
install_failed >/dev/null
[ -e "$RUN_DIR.seed" ] && echo SEED=left || echo SEED=gone
cat "$CALLS"
"#,
        &[],
    );
    assert_eq!(
        out.split_lines(),
        ["SEED=gone", "systemctl stop cashpilot-vm.service"]
    );
    // The trap covers the whole stretch the seed exists, and goes once it is deleted.
    let text = script_text();
    let body = &text[text.find("\ncmd_install() {").unwrap()..];
    assert!(
        body.find("trap install_failed EXIT").unwrap()
            < body.find(r#"write_seed "$api_key""#).unwrap()
    );
    assert!(
        body.find("rm -rf \"$RUN_DIR.seed\"\n  trap - EXIT")
            .unwrap()
            > body.find(r#"write_seed "$api_key""#).unwrap()
    );
}

#[test]
fn the_run_folder_is_on_memory_and_holds_the_seed() {
    // A power cut runs no trap. /run is empty after a boot, so the seed goes
    // with it only while it, and the files it is built from, stay there.
    assert!(search(r"(?m)^RUN_DIR=/run/", &script_text()));
    let out = run(
        r#"
mkdir -p "$STATE/ssh"; echo 'ssh-ed25519 AAAAhost h' >"$STATE/ssh/id_ed25519.pub"
echo KEY >"$STATE/ssh/guest_host_ed25519"; echo 'ssh-ed25519 AAAAguest g' >"$STATE/ssh/guest_host_ed25519.pub"
UI_HOST=ui.example; UI_URL=http://ui.example:8080; WORKER_URL=http://192.168.1.10:18081; VM_CPUS=2; VM_RAM_MB=2048; VM_DISK_GB=20; WORKER_NAME=secure-vm; HOST_WORKER=host; REF=0123456789abcdef0123456789abcdef01234567
chown() { :; }; mkfs.vfat() { :; }
mcopy() { cat "$3" >"$2"; echo "BUILT_IN=$(dirname "$(dirname "$3")")"; }
KEY=Abc_def-0123456789Abc_def
write_seed "$KEY"
echo "SEED_DIR=$RUN_DIR.seed"
grep -rl -- "$KEY" "$STATE" "$RUN_DIR.seed" "$TMPDIR" | sort -u
qemu_args_seed() { is_unraid() { return 1; }; qemu_args "$1" | tr '\0' '\n' | grep seed; }
printf '#!/bin/sh\necho -run-with user=\n' >"$STATE/q"; chmod +x "$STATE/q"; qemu_args_seed "$STATE/q"
"#,
        &[],
    );
    let lines = out.split_lines();
    let seed_dir = lines.tail("SEED_DIR=");
    assert_eq!(lines.tail("BUILT_IN="), seed_dir, "{out}");
    // The key is in the seed and nowhere else once write_seed is over.
    let holders: Vec<_> = lines.iter().filter(|ln| ln.starts_with('/')).collect();
    assert_eq!(holders, [&format!("{seed_dir}/seed.img")], "{out}");
    let drive = format!("file={seed_dir}/seed.img,if=virtio,format=raw,readonly=on");
    assert!(lines.has(&drive), "{out}");
}

fn a_stalled_image_download_ends_instead_of_holding_the_install(curl_rc: i64) {
    let out = run(
        r#"
curl() { printf 'ARG %s\n' "$@"; local o; while [ $# -gt 0 ]; do [ "$1" != -o ] || o=$2; shift; done; echo x >"$o"; return "$CURL_RC"; }
sha512sum() { cat >/dev/null; }
CURL_RC=$1; rc=0; (download_image) 2>&1 || rc=$?
echo "RC=$rc"; find "$STATE/image" -type f | sed 's|.*[.]|FILE |'
"#,
        &[&curl_rc.to_string()],
    );
    let args = out.split_lines().tails("ARG ");
    for (flag, value) in [
        ("--connect-timeout", "30"),
        ("--speed-limit", "1024"),
        ("--speed-time", "60"),
        ("--retry", "3"),
        ("--proto", "=https"),
        ("--proto-redir", "=https"),
    ] {
        assert_eq!(args[args.at(flag) + 1], value, "{args:?}");
    }
    // No total limit: a slow line that still moves must finish.
    assert!(!args.has("--max-time") && !args.has("-m"), "{args:?}");
    if curl_rc != 0 {
        assert!(
            out.contains("RC=1") && out.contains("could not be downloaded"),
            "{out}"
        );
        assert!(!out.contains("FILE"), "{out}");
    } else {
        assert!(out.contains("RC=0") && out.contains("FILE qcow2"), "{out}");
    }
}

cases!(a_stalled_image_download_ends_instead_of_holding_the_install {
    curl_rc_0(0);
    curl_rc_28(28);
});

#[test]
fn a_state_path_with_a_comma_is_refused() {
    // QEMU would read the comma in -drive file=... as the next option.
    let out = Bash::new(&["-c", "source \"$1\"", "bash", &script_path()])
        .env("CPVM_HOME", "/srv/vms,archive/cashpilot-vm")
        .done();
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("must not contain a comma"));
}

#[test]
fn the_guest_counts_as_provisioned_before_the_enrolment_wait() {
    // An enrolment that only finishes after the wait times out must still get
    // the fence state and the UI's self-tests.
    let text = script_text();
    let install = &text[text.find("\ncmd_install() {").unwrap()..];
    assert!(
        install.find(r#"date -Is >"$STATE/provisioned""#).unwrap()
            < install
                .find(r#"wait_for 300 "the worker to enrol""#)
                .unwrap()
    );
    assert!(
        install.find("trap - EXIT").unwrap()
            < install.find(r#"date -Is >"$STATE/provisioned""#).unwrap()
    );
}

fn trim_matches_the_apps_fleet_key_rule(raw: &str, trimmed: &str) {
    // A CASHPILOT_API_KEY of spaces must count as unset, so install asks for it.
    assert_eq!(
        run(r#"printf "[%s]" "$(trim "$1")""#, &[raw]),
        format!("[{trimmed}]")
    );
}

cases!(trim_matches_the_apps_fleet_key_rule {
    raw_blank_trimmed_empty("   ", "");
    raw_blank_trimmed_empty_2("\t\n", "");
    key_123_key_123("  key-123  ", "key-123");
    key_123_key_123_2("key-123", "key-123");
    raw_empty_trimmed_empty("", "");
});

fn server_mode_seeds_the_guest_as_before(bumped: bool) {
    // Captured with _SEED_BODY from scripts/cashpilot-vm at e5555b66, main's
    // last change to it before Desktop mode (2ac5cf98 pins another compose
    // checksum, so it seeds differently): the .env, the override, the
    // tmpfiles entry and the first-boot script of a server-mode guest. The
    // compose checksum is a placeholder there, filled from the script: a
    // release moves the pin in the script alone ("bumped" does what
    // release.yml does), and test_compose_pin_matches_the_worker_compose_file checks the pin.
    let tmp = tempfile::tempdir().unwrap();
    let copy = tmp.path().join("cashpilot-vm");
    let pin = Regex::new(r"(?m)^readonly COMPOSE_SHA256=\w+$").unwrap();
    let other = format!("readonly COMPOSE_SHA256={}", "a".repeat(64));
    let text = match bumped {
        true => pin.replace_all(&script_text(), other).into_owned(),
        false => script_text(),
    };
    std::fs::write(&copy, &text).unwrap();
    let golden =
        read(&root().join("rust/crates/vm-script-tests/tests/vm_script/golden/server_seed.golden"));
    assert_eq!(golden.matches("@COMPOSE_SHA256@").count(), 2);
    let golden = golden.replace("@COMPOSE_SHA256@", &pin_in("COMPOSE_SHA256", &text));
    assert_eq!(bash(&seed_body(), &copy, &[], &[]), golden);
}

cases!(server_mode_seeds_the_guest_as_before {
    as_is(false);
    bumped(true);
});

#[test]
fn the_desktop_seed_runs_the_worker_without_a_ui_on_one_pinned_image() {
    let out = tempfile::tempdir().unwrap();
    let body = r#"
OUT=$1
DESKTOP=1; WORKER_NAME=desktop-secure-vm; HOST_WORKER=desktop; REF=0123456789abcdef0123456789abcdef01234567
unset UI_IP UI_PORT
mkdir -p "$STATE/ssh"
printf 'ssh-ed25519 AAAAhostkey h\n' >"$STATE/ssh/id_ed25519.pub"
printf 'KEY\n' >"$STATE/ssh/guest_host_ed25519"; printf 'ssh-ed25519 AAAAguestkey g\n' >"$STATE/ssh/guest_host_ed25519.pub"
mkfs.vfat() { touch "${@: -2:1}"; }; chown() { :; }
mcopy() { shift 2; for f in "$@"; do [ "$f" = :: ] || cp "$f" "$OUT"/; done; }
write_seed Abc_def-0123456789Abc_def-0123456789Abc_def
"#;
    run(body, &[&path_str(out.path())]);
    let text = read(&out.path().join("user-data"));
    let files = seed_files(&text);
    let env = set_of(&files["/opt/cashpilot/.env"].words());
    // The generated key, and nothing that points at a UI or the host.
    let want = [
        "CASHPILOT_API_KEY=Abc_def-0123456789Abc_def-0123456789Abc_def",
        "CASHPILOT_WORKER_NAME=desktop-secure-vm",
        "CASHPILOT_WORKER_BIND_ADDR=0.0.0.0",
        "CASHPILOT_COMPOSE_DIR=/opt/cashpilot",
    ];
    assert_eq!(env, set_of(&want));
    let services = &yaml(&files["/opt/cashpilot/docker-compose.override.yml"])["services"];
    for (name, image) in [
        ("cashpilot-worker", pin("WORKER_IMAGE")),
        ("cashpilot-socket-proxy", pin("PROXY_IMAGE")),
    ] {
        assert_eq!(services[name]["image"], image.trim_matches('"'));
        assert_eq!(services[name]["pull_policy"], "missing");
    }
    // Empty, not missing: the base file turns a missing or empty value into
    // http://server-a:8080, and the worker would send its key there.
    let worker = &services["cashpilot-worker"];
    let worker_env = texts(&worker["environment"]);
    assert!(worker_env.has("CASHPILOT_UI_URL="));
    assert!(
        !worker_env
            .iter()
            .any(|e| e.starts_with("CASHPILOT_SECURE_VM_OF"))
    );
    assert!(worker.get("volumes").is_none());
    // The bind, the tmpfiles entry and the provisioner's lines for them go
    // together: the provisioner runs under set -e.
    assert!(!files.contains_key("/etc/tmpfiles.d/cashpilot-vm.conf"));
    for gone in [
        "cashpilot-vm-ask",
        "/run/cashpilot-vm",
        "CASHPILOT_PROXY_BIND_MOUNTS",
        "systemd-tmpfiles",
    ] {
        assert!(!text.contains(gone), "{gone}");
    }
    let provision = &files["/usr/local/sbin/cashpilot-vm-provision"];
    let check = Bash::new(&["-n"]).input(provision).done();
    assert_eq!(check.code, 0, "{}", check.stderr);
    assert!(
        provision.contains("0123456789abcdef0123456789abcdef01234567/docker-compose.worker.yml")
    );
}

fn the_desktop_images_are_pinned_by_digest(pin: &str, name: &str) {
    assert!(full_match(
        &format!(r#""drumsergio/cashpilot-{name}:\d+\.\d+\.\d+@sha256:[0-9a-f]{{64}}""#),
        &super::lab::pin(pin)
    ));
}

cases!(the_desktop_images_are_pinned_by_digest {
    worker_image_worker("WORKER_IMAGE", "worker");
    proxy_image_socket_proxy("PROXY_IMAGE", "socket-proxy");
});

fn desktop_mode_takes_the_first_free_guest_network(routes: &str, want: &str) {
    let body = r#"ip() { [ "$*" = "-4 route show table all" ] && printf "%b\n" "$ROUTES"; true; }; desktop_pick_net 0; echo "$NET_BASE $VN_IP""#;
    assert_eq!(
        desktop(body, &[]).env("ROUTES", routes).ok().words(),
        lines![want, format!("{want}.6")]
    );
}

cases!(desktop_mode_takes_the_first_free_guest_network {
    routes_empty_want_10_213_0("", "10.213.0");
    // Covers the whole /29 with a shorter prefix: an office VPN's 10/8.
    routes_10_0_0_0_8_dev_tun0_proto_static_want_10_213_0("10.0.0.0/8 dev tun0 proto static", "10.213.0");
    routes_10_213_0_0_24_dev_eth5_proto_kernel_want_10_213_0("10.213.0.0/24 dev eth5 proto kernel scope link", "10.213.0");
    // Overlaps with a longer prefix: the next base.
    routes_10_213_0_4_30_dev_vnet0_proto_want_10_214_0("10.213.0.4/30 dev vnet0 proto kernel scope link", "10.214.0");
    local_10_213_0_1_dev_vnet0_table_want_10_214_0("local 10.213.0.1 dev vnet0 table local proto kernel scope host", "10.214.0");
    routes_10_213_0_0_29_dev_vnet0_10_214_0_6_want_10_215_0("10.213.0.0/29 dev vnet0\n10.214.0.6 dev vnet1", "10.215.0");
});

fn a_typed_route_is_read_by_its_address_not_its_type(routes: &str, want: &str) {
    let body = r#"ip() { [ "$*" = "-4 route show table all" ] && printf "%b\n" "$ROUTES"; true; }; desktop_pick_net 0; echo "$NET_BASE""#;
    let proc = desktop(body, &[]).env("ROUTES", routes).done();
    assert_eq!(proc.ok().words(), [want]);
    // Every pass of the guard reads these: no shell error on a type word.
    assert!(!proc.stderr.contains("unbound variable"));
}

cases!(a_typed_route_is_read_by_its_address_not_its_type {
    // tailscale's table 52: throw routes send the lookup on; they take no address.
    throw_10_213_0_0_29_table_52_proto_want_10_213_0("throw 10.213.0.0/29 table 52 proto static\nthrow 127.0.0.0/8 table 52", "10.213.0");
    // A multipath route's next hops sit on lines of their own.
    routes_192_0_2_0_24_proto_static_nexthop_want_10_213_0("192.0.2.0/24 proto static\n	nexthop via 10.213.0.1 dev eth0 weight 1", "10.213.0");
    // A blackhole on the guest's /29 takes it like any route.
    blackhole_10_213_0_0_29_proto_static_want_10_214_0("blackhole 10.213.0.0/29 proto static", "10.214.0");
    unreachable_10_213_0_0_30_table_7_want_10_214_0("unreachable 10.213.0.0/30 table 7", "10.214.0");
});

#[test]
fn json_strings_carry_no_raw_control_byte() {
    // A guest that owns its worker can put any byte in what it reports.
    let out = run(
        r#"json_str $'tab\there\nnew\rcr\x01one\x1fus "q" back\\slash'"#,
        &[],
    );
    assert_eq!(
        json(&out),
        r#"tab	here
newcroneus "q" back\slash"#
    );
    // The control: printable text passes as it is.
    assert_eq!(
        json(&run(
            r#"json_str "ok    gVisor registered (runc runsc)""#,
            &[]
        )),
        "ok    gVisor registered (runc runsc)"
    );
}

#[test]
fn desktop_mode_refuses_when_every_guest_network_is_taken_and_names_the_routes() {
    let routes = r"10.213.0.4/30 dev vnet0
10.214.0.0/29 dev vnet1
10.215.0.3 dev vnet2";
    let body = r#"ip() { [ "$*" = "-4 route show table all" ] && printf "%b\n" "$ROUTES"; true; }; desktop_pick_net 0"#;
    let proc = desktop(body, &[]).env("ROUTES", routes).done();
    assert_eq!(proc.code, 1);
    for route in ["10.213.0.4/30", "10.214.0.0/29", "10.215.0.3/32"] {
        assert!(proc.stderr.contains(route));
    }
}

fn desktop_mode_checks_that_qemu_can_use_kvm(rc: i64, ok: bool) {
    let body = r#"
CALLS=$(mktemp); RC=$1
qemu_bin() { echo /usr/bin/qemu-system-x86_64; }
timeout() { echo "$*" >"$CALLS"; [ "$RC" = 124 ] || echo "Could not access KVM kernel module: Permission denied" >&2; return "$RC"; }
kvm_usable; cat "$CALLS"
"#;
    let proc = desktop(body, &[&rc.to_string()]).done();
    if ok {
        assert_eq!(
            proc.ok().trim(),
            "5 /usr/bin/qemu-system-x86_64 -machine none,accel=kvm -nodefaults -display none -S -monitor none -serial none"
        );
    } else {
        assert_eq!(proc.code, 1);
        assert!(
            proc.stderr
                .contains("Could not access KVM kernel module: Permission denied")
        );
    }
}

cases!(desktop_mode_checks_that_qemu_can_use_kvm {
    rc_124_ok(124, true);
    rc_1_not_ok(1, false);
});

#[test]
fn the_wrapper_takes_one_word_and_fixed_arguments() {
    let body = r#"
printf '#!/bin/sh\necho "ARGS $*"\n' >"$BIN"; chmod 755 "$BIN"
render_wrapper >"$T/w"; mkdir -p "$DESKTOP_DIR"
run() { local rc=0; sh "$T/w" "$@" || rc=$?; echo "rc=$rc"; }
run start; run stop; run remove
run verify --prove-red; run remove extra; run; run install; run verify; run "start stop"
rmdir "$DESKTOP_DIR"; run start
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        [
            "ARGS start",
            "rc=0",
            "ARGS stop",
            "rc=0",
            "ARGS remove --yes --json",
            "rc=0",
            "rc=2",
            "rc=2",
            "rc=2",
            "rc=2",
            "rc=2",
            "rc=2",
            "rc=3"
        ]
    );
}

#[test]
fn install_json_is_valid_json_that_the_script_reads_back() {
    let tmp = tempfile::tempdir().unwrap();
    let body = r#"
mkdir -p "$DESKTOP_DIR"
INSTALL_ID=0123456789abcdef0123456789abcdef OWNER_UID=1000 INSTALL_PHASE=installing INSTALL_STEP=packages
INSTALL_PID=4242 BOOT_ID=b-1 SCRIPT_SHA=abc VM_RAM_MB=2048 VM_CPUS=2 VM_DISK_GB=20 NET_BASE=10.214.0
L_PKG_MANAGER=apt L_PKGS="qemu-utils mtools" L_KMOD="" L_IP_FORWARD_WAS=0 L_FORWARD_POLICY_SET=true
L_FIREWALLD_BEFORE=false L_USER_CREATED=true L_HOST_FW_STARTED=true
write_install_json
cp "$DESKTOP_DIR/install.json" "$1"; stat -c %a "$DESKTOP_DIR/install.json" 2>/dev/null || stat -f %Lp "$DESKTOP_DIR/install.json"
INSTALL_ID="" NET_BASE="" L_PKGS="" L_USER_CREATED="" L_HOST_FW_STARTED=""
ij_load "$DESKTOP_DIR/install.json"
echo "$INSTALL_ID|$NET_BASE|$L_PKGS|$L_USER_CREATED|$L_IP_FORWARD_WAS|$INSTALL_PHASE|$L_HOST_FW_STARTED"
"#;
    let out = desktop(body, &[&path_str(&tmp.path().join("install.json"))])
        .ok()
        .split_lines();
    assert_eq!(out[0], "644");
    assert_eq!(
        out[1],
        "0123456789abcdef0123456789abcdef|10.214.0|qemu-utils mtools|true|0|installing|true"
    );
    let data = json(&read(&tmp.path().join("install.json")));
    assert_eq!(data["worker_url"], "http://10.214.0.6:8081");
    assert_eq!(data["owner_uid"], 1000);
    assert_eq!(data["phase"], "installing");
    assert_eq!(data["step"], "packages");
    assert_eq!(
        data["ledger"],
        json!({"pkg_manager": "apt", "pkgs": ["qemu-utils", "mtools"], "kernel_modules_extra": "", "ip_forward_was": 0, "forward_policy_set": true, "firewalld_trusted_before": false, "user_created": true, "host_firewall_started": true})
    );
}

#[test]
fn install_json_writes_numbers_given_with_leading_zeros_as_json_numbers() {
    let tmp = tempfile::tempdir().unwrap();
    // --cpus 02 passes validation; a 02 in install.json is not JSON, and
    // Desktop could not read the install or its recovery state.
    let body = r#"
mkdir -p "$DESKTOP_DIR"
INSTALL_ID=0123456789abcdef0123456789abcdef OWNER_UID=1000 INSTALL_PHASE=installing INSTALL_STEP=packages
INSTALL_PID=4242 BOOT_ID=b-1 SCRIPT_SHA=abc VM_RAM_MB=02048 VM_CPUS=02 VM_DISK_GB=020 NET_BASE=10.214.0
L_PKG_MANAGER=apt L_PKGS="" L_KMOD="" L_IP_FORWARD_WAS=00 L_FORWARD_POLICY_SET=true
L_FIREWALLD_BEFORE=false L_USER_CREATED=true
write_install_json
cp "$DESKTOP_DIR/install.json" "$1"
"#;
    desktop(body, &[&path_str(&tmp.path().join("install.json"))]).ok();
    let data = json(&read(&tmp.path().join("install.json")));
    assert_eq!(data["ram_mb"], 2048);
    assert_eq!(data["cpus"], 2);
    assert_eq!(data["disk_gb"], 20);
    assert_eq!(data["ledger"]["ip_forward_was"], 0);
}

#[test]
fn install_takes_sizes_with_leading_zeros_as_decimal() {
    let tmp = tempfile::tempdir().unwrap();
    // 02048 must be 2048 MB everywhere, never octal in the size arithmetic.
    let owner = owner();
    let body = [
        INSTALL_STUBS,
        r#"
check_resources() { echo "sizes $VM_RAM_MB $VM_CPUS $VM_DISK_GB $((VM_RAM_MB + 512))" >>"$LOG"; }
cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes \
  --ram 02048 --cpus 08 --disk 020 >/dev/null
grep '^sizes ' "$LOG"; grep '^VM_' "$CONF"
"#,
    ]
    .concat();
    let out = desktop(&body, &[&owner, &script_path(), &path_str(tmp.path())])
        .detached()
        .ok()
        .split_lines();
    assert_eq!(out[0], "sizes 2048 8 20 2560");
    assert!(
        set_of(&["VM_RAM_MB=2048", "VM_CPUS=8", "VM_DISK_GB=20"]).is_subset(
            &out[1..]
                .iter()
                .map(|line| line.replace("'", ""))
                .collect::<BTreeSet<_>>()
        )
    );
}

fn the_guests_path_is_checked_before_its_first_boot(step: &str) {
    let body = r#"
STEP=$1; CALLS=$(mktemp)
guest_path() { [ "$STEP" != route ] && echo "eth0 192.168.1.1"; }
render_ns_rules() { echo rules; }; apply_ns_rules() { echo apply >>"$CALLS"; }; link_cut() { echo cut >>"$CALLS"; }
# The host's NSS asks systemd-resolved first, as Fedora's does.
NSSWITCH_CONF=$T/nsswitch.conf
printf 'passwd: files systemd\nhosts: mymachines resolve [!UNAVAIL=return] files myhostname dns\n' >"$NSSWITCH_CONF"
nsx() {
  echo "nsx $*" >>"$CALLS"
  # What a lookup in the namespace would use for names.
  [ "$1" = getent ] && grep '^hosts:' "$NETNS_ETC/cashpilot-vm/nsswitch.conf" >>"$CALLS"
  case "$1" in getent) [ "$STEP" != dns ] ;; curl) [ "$STEP" != https ] ;; esac
}
desktop_netns_resolv
(desktop_path_check) 2>"$T/err" && echo RC=0 || echo RC=1
cat "$CALLS"; cat "$NETNS_ETC/cashpilot-vm/resolv.conf"; cat "$T/err"
# Only for the check: nothing the guest or the guard runs later sees it.
[ -e "$NETNS_ETC/cashpilot-vm/nsswitch.conf" ] && echo NSSWITCH-STAYED >&2 || true
"#;
    let proc = desktop(body, &[step]).done();
    assert!(!proc.stderr.contains("NSSWITCH-STAYED"));
    let out = proc.ok();
    let lines = out
        .split_lines()
        .iter()
        .filter(|ln| !ln.starts_with("hosts:"))
        .cloned()
        .collect::<Vec<_>>();
    if step != "route" {
        // The lookup goes straight to the guest's resolvers, never through
        // the host's systemd-resolved.
        assert!(out.split_lines().has("hosts: files dns"));
    }
    if step == "none" {
        assert_eq!(
            lines[..5],
            [
                "RC=0",
                "apply",
                "cut",
                "nsx getent ahostsv4 deb.debian.org",
                "nsx curl -q -fsS --noproxy * --max-time 10 -o /dev/null https://deb.debian.org/"
            ]
        );
        // The guest's own resolvers, for the namespace.
        assert_eq!(lines[5..7], ["nameserver 1.1.1.1", "nameserver 9.9.9.9"]);
    } else {
        assert_eq!(lines[0], "RC=1");
        assert!(out.contains("a firewall or VPN on this computer blocks the VM's internet"));
        assert!(out.contains(match step {
            "route" => "no forwarding path",
            "dns" => "does not resolve",
            "https" => "HTTPS request",
            _ => unreachable!(),
        }));
        if step == "route" {
            assert!(!out.contains("nsx"));
        }
    }
}

cases!(the_guests_path_is_checked_before_its_first_boot {
    route("route");
    dns("dns");
    https("https");
    none("none");
});

#[test]
fn the_install_gate_asks_the_worker_with_desktops_key_and_path() {
    let body = r#"
mkdir -p "$DESKTOP_DIR"; printf '%s' "$KEY" >"$DESKTOP_DIR/worker.key"
curl() { printf '%s\n' "$*" >"$T/argv"; cat >"$T/stdin"; printf '%s' "$BODY"; }
BODY='{"client_id": "c-1", "docker_available": true}'; worker_status_ok && echo ANSWERS
BODY='{"detail": "Invalid API key"}'; worker_status_ok || echo REFUSED
cat "$T/argv" "$T/stdin"
"#;
    let key = "Abc_def-0123456789Abc_def-0123456789Abc_def";
    let out = desktop(body, &[]).env("KEY", key).ok().split_lines();
    assert_eq!(out[..2], ["ANSWERS", "REFUSED"]);
    let argv = &out[2];
    let header = &out[3];
    // Never in argv, where any local user can read it.
    assert!(!argv.contains(key));
    assert!(argv.starts_with("-q -K - --noproxy * --interface cpvm-host "));
    assert!(argv.ends_with("http://10.213.0.6:8081/api/status"));
    assert_eq!(
        *header,
        format!(r#"header = "Authorization: Bearer {key}""#)
    );
}

fn root_sends_curl_only_a_key_in_the_installers_format(content: &str) {
    let body = r#"
mkdir -p "$DESKTOP_DIR"; printf '%s' "$CONTENT" >"$DESKTOP_DIR/worker.key"
curl() { cat >>"$T/curl"; printf '%s' '{"client_id": "c-1", "docker_available": true}'; }
if worker_status_ok; then echo ANSWERS; else echo REFUSED; fi
if [ -e "$T/curl" ]; then echo CURL; cat "$T/curl"; else echo NO-CURL; fi
"#;
    let proc = desktop(body, &[]).env("CONTENT", content).done();
    let out = proc.ok().split_lines();
    assert_eq!(out, ["REFUSED", "NO-CURL"], "{out:?}");
    assert!(proc.stderr.contains("worker.key"));
    // The control: the installer's own format reaches curl, on stdin only.
    let out = desktop(body, &[]).env("CONTENT", KEY).ok().split_lines();
    assert_eq!(
        out,
        lines![
            "ANSWERS",
            "CURL",
            format!(r#"header = "Authorization: Bearer {}""#, KEY)
        ],
        "{out:?}"
    );
}

cases!(root_sends_curl_only_a_key_in_the_installers_format {
    // The Desktop owner owns worker.key: a newline and a curl directive
    // would run as root in curl's config.
    abc_def_0123456789abc_def(r#"Abc_def-0123456789Abc_def-0123456789Abc_def
url = "file:///etc/shadow""#);
    abc_def_0123456789abc_def_2("Abc_def-0123456789Abc_def-0123456789Abc_def\n");
    abc_def_0123456789abc_def_3("Abc_def-0123456789Abc_def-0123456789Abc_de");
    abc_def_0123456789abc_def_4("Abc_def-0123456789Abc_def-0123456789Abc_defA");
    abc_def_0123456789abc_def_5("Abc_def-0123456789Abc_def-0123456789Abc_de=");
});

fn a_server_install_writes_bin_as_a_file_or_stops(bin: &str) {
    let tmp = tempfile::tempdir().unwrap();
    // The guest's units run $BIN. A folder there would take the script inside
    // it and pass, and the units would run nothing: the install stops BEFORE
    // publishing $CONF or writing units, so fixing $BIN lets a retry succeed.
    let owner = owner();
    let body = [INSTALL_STUBS, r#"
[ "$4" = absent ] || mkdir "$BIN"
resolve_ui() { UI_IP=192.168.1.5; UI_PORT=8080; }; check_net_free() { :; }; pick_host_port() { HOST_PORT=18081; }
ip() {
  case "$*" in
    "-4 -o addr show") echo "2: eth0    inet 192.168.1.10/24 brd 192.168.1.255 scope global eth0" ;;
    "-4 route get 192.168.1.5") echo "192.168.1.5 dev eth0 src 192.168.1.10 uid 0" ;;
    "-4 route show table all") echo "default via 192.168.1.1 dev eth0" ;;
  esac
  true
}
curl() { :; }; install_failed() { :; }
rc=0; ( CASHPILOT_API_KEY=0123456789abcdef0123 cmd_install --ui http://192.168.1.5:8080 --yes >/dev/null 2>"$T/err" ) || rc=$?
echo "rc=$rc"
grep -qx svc_install "$LOG" && echo UNITS-WRITTEN
[ -f "$BIN" ] && [ -x "$BIN" ] && echo BIN-RUNS
[ -e "$CONF" ] && echo CONF-WRITTEN
grep -q "could not write $BIN" "$T/err" && echo SAID-SO
if [ "$4" = folder ]; then
  rmdir "$BIN"
  : >"$LOG"
  rc2=0; ( CASHPILOT_API_KEY=0123456789abcdef0123 cmd_install --ui http://192.168.1.5:8080 --yes >/dev/null 2>"$T/err2" ) || rc2=$?
  grep -qx svc_install "$LOG" && echo RETRY-UNITS
  [ -f "$CONF" ] && [ -f "$BIN" ] && [ -x "$BIN" ] && echo RETRY-OK
fi
true
"#].concat();
    let out = desktop(&body, &[&owner, &script_path(), &path_str(tmp.path()), bin])
        .detached()
        .ok()
        .split_lines();
    if bin == "absent" {
        // The control: the same install gets past $BIN to $CONF and the units.
        assert!(
            out.has_all(&["UNITS-WRITTEN", "BIN-RUNS", "CONF-WRITTEN"]),
            "{out:?}"
        );
    } else {
        assert_ne!(out[0], "rc=0", "{out:?}");
        assert!(out.has("SAID-SO"), "{out:?}");
        assert!(!out.has("UNITS-WRITTEN"), "{out:?}");
        assert!(!out.has("BIN-RUNS"), "{out:?}");
        assert!(!out.has("CONF-WRITTEN"), "{out:?}");
        assert!(out.has_all(&["RETRY-UNITS", "RETRY-OK"]), "{out:?}");
    }
}

cases!(a_server_install_writes_bin_as_a_file_or_stops {
    absent("absent");
    folder("folder");
});

#[test]
fn an_install_without_flock_says_so_before_it_starts() {
    // The install lock comes before the package install, so a missing flock
    // must not read as "another install is still running".
    let out = run(
        r#"
has() { [ "$1" != flock ]; }
rc=0; (pkg_plan) 2>&1 || rc=$?; echo "RC=$rc"
"#,
        &[],
    );
    assert!(out.contains("util-linux"), "{out:?}");
    assert!(out.contains("RC=1"), "{out:?}");
}

fn a_second_server_install_changes_nothing(lock: &str) {
    let tmp = tempfile::tempdir().unwrap();
    // The first-boot disk has one place on the computer, so two installs with
    // different CPVM_HOME folders must not run at once: the second stops at
    // the lock, or finds the first one's config once it has the lock.
    let owner = owner();
    let body = [INSTALL_STUBS, r#"
resolve_ui() { UI_IP=192.168.1.5; UI_PORT=8080; }; check_net_free() { :; }; pick_host_port() { HOST_PORT=18081; }
ip() {
  case "$*" in
    "-4 -o addr show") echo "2: eth0    inet 192.168.1.10/24 brd 192.168.1.255 scope global eth0" ;;
    "-4 route get 192.168.1.5") echo "192.168.1.5 dev eth0 src 192.168.1.10 uid 0" ;;
    "-4 route show table all") echo "default via 192.168.1.1 dev eth0" ;;
  esac
  true
}
curl() { :; }
if [ "$4" = held ]; then
  exec 5>"$RUN_DIR.install.lock"; flock -n 5
else
  eval "real_$(declare -f install_lock)"; install_lock() { load_conf() { :; }; real_install_lock; }
fi
rc=0; ( CASHPILOT_API_KEY=0123456789abcdef0123 cmd_install --ui http://192.168.1.5:8080 --yes >/dev/null 2>"$T/err" ) || rc=$?
echo "rc=$rc"; cat "$LOG" 2>/dev/null; grep -oE "still running|already installed" "$T/err"
"#].concat();
    let out = desktop(
        &body,
        &[&owner, &script_path(), &path_str(tmp.path()), lock],
    )
    .detached()
    .ok()
    .split_lines();
    assert_eq!(
        out,
        [
            "rc=1",
            if lock == "held" {
                "still running"
            } else {
                "already installed"
            }
        ],
        "{out:?}"
    );
}

cases!(a_second_server_install_changes_nothing {
    held("held");
    finished("finished");
});

fn a_second_desktop_install_checks_again_under_the_install_lock(first: &str) {
    let tmp = tempfile::tempdir().unwrap();
    // Two installs pass preflight; the first takes the lock, finishes and
    // lets it go before the second takes it. The second must find the first
    // under the lock and change nothing: not its ledger, not its worker key.
    let owner = owner();
    let body = [INSTALL_STUBS, r#"
FIRST=$4
eval "real_$(declare -f install_lock)"
install_lock() {
  case "$FIRST" in
    finished) mkdir -p "$DESKTOP_DIR"; printf first-key >"$DESKTOP_DIR/worker.key" ;;
    configured) load_conf() { :; } ;;
    removing) mkdir -p "$CONF_DIR"; : >"$CONF.removing" ;;
  esac
  real_install_lock
}
rc=0; ( cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null 2>"$T/err" ) || rc=$?
echo "rc=$rc"; grep -c pkg_install "$LOG" || true
[ -e "$DESKTOP_DIR/install.json" ] && echo LEDGER-WRITTEN
[ -e "$DESKTOP_DIR/worker.key" ] && echo "key=$(cat "$DESKTOP_DIR/worker.key")"
true
"#].concat();
    let out = desktop(
        &body,
        &[&owner, &script_path(), &path_str(tmp.path()), first],
    )
    .detached()
    .ok()
    .split_lines();
    if first == "none" {
        assert_eq!(out[..3], ["rc=0", "1", "LEDGER-WRITTEN"], "{out:?}");
    } else {
        if first == "finished" {
            assert_eq!(out, ["rc=1", "0", "key=first-key"], "{out:?}");
        } else {
            assert_eq!(out, ["rc=1", "0"], "{out:?}");
        }
    }
}

cases!(a_second_desktop_install_checks_again_under_the_install_lock {
    none("none");
    finished("finished");
    configured("configured");
    removing("removing");
});

#[test]
fn a_desktop_install_whose_path_check_fails_enables_nothing_for_boot() {
    let tmp = tempfile::tempdir().unwrap();
    // The path is checked before the guest ever boots. Units enabled before
    // that check would boot a failed install's guest on every restart.
    let owner = owner();
    let body = [r#"
mkdir -p "$T/units"
eval "$(declare -f svc_install | sed "1s/^svc_install/real_svc_install/")"
"#, INSTALL_STUBS, r#"
svc_install() { real_svc_install; }
desktop_path_check() { echo path_check >>"$LOG"; die "blocked"; }
( cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null 2>&1 ) || true
grep path_check "$LOG"; grep '^systemctl enable' "$LOG" || echo NOTHING-ENABLED
"#].concat();
    let out = desktop(&body, &[&owner, &script_path(), &path_str(tmp.path())])
        .detached()
        .ok()
        .split_lines();
    assert_eq!(out, ["path_check", "NOTHING-ENABLED"]);
}

fn a_desktop_install_that_fails_mid_package_keeps_what_it_added_in_the_ledger(fails: &str) {
    let tmp = tempfile::tempdir().unwrap();
    // The package manager added qemu-utils and then failed, or dnf added
    // kernel-modules-extra and a module still would not load. Undo reads the
    // ledger in install.json, so both must be there when install stops.
    let owner = owner();
    let body = ["eval \"orig_$(declare -f netfilter_modules)\"\n", INSTALL_STUBS, r#"
FAILS=$4
if [ "$FAILS" = pkg_install ]; then
  pkg_install() { echo " curl qemu-utils " >"$T/have"; die "the package install failed"; }
else
  netfilter_modules() { orig_netfilter_modules; }
  modprobe() { return 1; }; rpm() { [ -e "$T/kmod" ]; }; dnf() { touch "$T/kmod"; }
fi
( cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null 2>&1 ) && echo INSTALLED
cp "$DESKTOP_DIR/install.json" "$3/install.json"
"#].concat();
    let out = desktop(
        &body,
        &[&owner, &script_path(), &path_str(tmp.path()), fails],
    )
    .detached()
    .ok()
    .split_lines();
    assert!(out.is_empty());
    let ledger = json(&read(&tmp.path().join("install.json")))["ledger"].clone();
    assert_eq!(ledger["pkgs"], json!(["qemu-utils"]));
    if fails == "modprobe" {
        assert_eq!(
            ledger["kernel_modules_extra"],
            "kernel-modules-extra-x86_64"
        );
    }
}

cases!(a_desktop_install_that_fails_mid_package_keeps_what_it_added_in_the_ledger {
    pkg_install("pkg_install");
    modprobe("modprobe");
});

fn a_desktop_install_killed_right_after_a_change_has_it_in_the_ledger(crash: &str) {
    let tmp = tempfile::tempdir().unwrap();
    // The install is killed (SIGKILL, a closed terminal) right after the
    // package manager added a package, useradd made the user or dnf added
    // kernel-modules-extra, before any later write. Undo reads only the
    // ledger, so each must be in it before the change is made.
    let owner = owner();
    let body = ["eval \"orig_$(declare -f netfilter_modules)\"\n", INSTALL_STUBS, r#"
CRASH=$4
die_now() { kill -9 "$(cat "$T/pid")"; sleep 5; }
case "$CRASH" in
  pkg_install) pkg_install() { echo " curl qemu-utils " >"$T/have"; die_now; } ;;
  ensure_user) ensure_user() { touch "$T/user"; die_now; } ;;
  dnf)
    netfilter_modules() { orig_netfilter_modules; }
    modprobe() { return 1; }; rpm() { [ -e "$T/kmod" ]; }; dnf() { touch "$T/kmod"; die_now; } ;;
esac
( echo "$BASHPID" >"$T/pid"; cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null 2>&1 ) && echo INSTALLED
cp "$DESKTOP_DIR/install.json" "$3/install.json"
"#].concat();
    let out = desktop(
        &body,
        &[&owner, &script_path(), &path_str(tmp.path()), crash],
    )
    .detached()
    .ok()
    .split_lines();
    assert!(out.is_empty());
    let ledger = json(&read(&tmp.path().join("install.json")))["ledger"].clone();
    if crash == "pkg_install" {
        assert_eq!(ledger["pkgs"], json!(["qemu-utils"]), "{ledger:?}");
    } else {
        if crash == "ensure_user" {
            assert_eq!(ledger["user_created"], true, "{ledger:?}");
        } else {
            assert_eq!(
                ledger["kernel_modules_extra"], "kernel-modules-extra-x86_64",
                "{ledger:?}"
            );
        }
    }
}

cases!(a_desktop_install_killed_right_after_a_change_has_it_in_the_ledger {
    pkg_install("pkg_install");
    ensure_user("ensure_user");
    dnf("dnf");
});

fn a_debian_package_whose_files_are_on_disk_counts_for_the_ledger(status: &str, present: bool) {
    // apt unpacked a package and its configuration failed: its files are on
    // disk, so the failed install's ledger must name it for Undo.
    let body = r#"
STATUS=$1; PKG_MANAGER=apt
dpkg-query() { [ -n "$STATUS" ] || return 1; printf '%s' "$STATUS"; }
pkg_present qemu-utils && echo PRESENT || echo ABSENT
"#;
    assert_eq!(
        desktop(body, &[status]).ok().words(),
        [if present { "PRESENT" } else { "ABSENT" }]
    );
}

cases!(a_debian_package_whose_files_are_on_disk_counts_for_the_ledger {
    install_ok_installed_present("install ok installed", true);
    install_ok_unpacked_present("install ok unpacked", true);
    install_ok_half_configured_present("install ok half-configured", true);
    install_reinstreq_half_installed_present("install reinstreq half-installed", true);
    install_ok_triggers_awaited_present("install ok triggers-awaited", true);
    install_ok_triggers_pending_present("install ok triggers-pending", true);
    deinstall_ok_config_files_not_present("deinstall ok config-files", false);
    unknown_ok_not_installed_not_present("unknown ok not-installed", false);
    status_empty_not_present("", false);
});

#[test]
fn a_desktop_install_runs_without_a_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    // The exact argv Desktop prints, run with no controlling terminal and
    // stdin from /dev/null: it must never reach a prompt.
    let owner = owner();
    // The real unit writer, into the test's folder, so the boot enable names
    // the units it wrote.
    let body = [r#"
mkdir -p "$T/units"
eval "$(declare -f svc_install | sed "1s/^svc_install/real_svc_install/")"
"#, INSTALL_STUBS, r#"
svc_install() { echo svc_install >>"$LOG"; real_svc_install; }
cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null
cp "$DESKTOP_DIR/install.json" "$3/install.json"; cp "$CONF" "$3/config"
key=$(cat "$DESKTOP_DIR/worker.key")
echo "key=${#key} $(stat -c '%a %u' "$DESKTOP_DIR/worker.key")"
echo "dir=$(stat -c '%a' "$DESKTOP_DIR") wrapper=$(stat -c '%a' "$WRAPPER") bin=$([ -x "$BIN" ] && echo yes)"
grep -q "^seed $key\$" "$LOG" && echo "seed has the key"
grep -v '^seed ' "$LOG"
"#].concat();
    let proc = desktop(&body, &[&owner, &script_path(), &path_str(tmp.path())])
        .detached()
        .done();
    let out = proc.ok().split_lines();
    assert_eq!(out[0], format!("key=43 400 {owner}"));
    assert_eq!(out[1], "dir=755 wrapper=755 bin=yes");
    assert_eq!(out[2], "seed has the key");
    // The order that matters: packages, then KVM, then the path check before the first boot.
    // Enabled for boot only once the path checked out: the network, the
    // guest, the guard's timer and the network watcher.
    // One proof before the install calls itself ready.
    assert_eq!(
        out[3..],
        [
            "pkg_install",
            "kvm_usable",
            "svc_install",
            "systemctl daemon-reload",
            "netns_resolv",
            "net_up",
            "path_check",
            "systemctl enable -q cashpilot-vm-net.service cashpilot-vm.service cashpilot-vm-guard.timer cashpilot-vm-sleep.service cashpilot-vm-netwatch.service",
            "svc_start",
            "wait tap_up",
            "wait first_boot_over",
            "wait worker_status_ok",
            "wait install_guard_ok",
            "systemctl start cashpilot-vm-proof.service"
        ]
    );
    let data = json(&read(&tmp.path().join("install.json")));
    assert_eq!(data["phase"], "ready");
    assert_eq!(data["step"], "ready");
    assert_eq!(data["owner_uid"], int(&owner));
    assert_eq!(data["net_base"], "10.213.0");
    assert!(full_match(
        "[0-9a-f]{32}",
        data["install_id"].as_str().unwrap()
    ));
    assert!(full_match(
        "[0-9a-f]{64}",
        data["script_sha"].as_str().unwrap()
    ));
    // Only what the install added, and the host as it was before.
    assert_eq!(
        data["ledger"],
        json!({"pkg_manager": "apt", "pkgs": ["qemu-utils"], "kernel_modules_extra": "", "ip_forward_was": 0, "forward_policy_set": true, "firewalld_trusted_before": false, "user_created": true, "host_firewall_started": true})
    );
    let config = read(&tmp.path().join("config"));
    assert!(config.contains("DESKTOP=1\n"));
    assert!(config.contains(&format!("OWNER_UID={owner}\n")));
}

fn desktop_install_refuses_what_it_cannot_honour(args: &[&str], sudo_uid: &str, error: &str) {
    let body = r#"
[ -z "$SUDO_UID" ] && unset SUDO_UID
getent() { [ "$2" = 1000 ]; }; preflight() { echo PREFLIGHT; }; is_unraid() { return 1; }
(cmd_install "$@") 2>&1 || true
"#;
    let proc = desktop(body, args).env("SUDO_UID", sudo_uid).done();
    assert!(
        proc.stdout.contains(error),
        "{}{}",
        proc.stdout,
        proc.stderr
    );
    assert!(!proc.stdout.contains("PREFLIGHT"));
}

cases!(desktop_install_refuses_what_it_cannot_honour {
    desktop_owner_1000_ref_sudo_uid_empty_desktop_takes_no_ui(&["--desktop", "--owner", "1000", "--ref", "0123456789abcdef0123456789abcdef01234567", "--yes", "--ui", "http://192.168.1.50:8080"], "", "--desktop takes no --ui");
    desktop_owner_1000_ref_sudo_uid_empty_desktop_takes_no_port(&["--desktop", "--owner", "1000", "--ref", "0123456789abcdef0123456789abcdef01234567", "--yes", "--port", "18081"], "", "--desktop takes no --port");
    desktop_owner_1000_ref_sudo_uid_empty_desktop_takes_no_worker_url(&["--desktop", "--owner", "1000", "--ref", "0123456789abcdef0123456789abcdef01234567", "--yes", "--worker-url", "http://192.168.1.10:18081"], "", "--desktop takes no --worker-url");
    desktop_owner_1000_ref_sudo_uid_empty_desktop_takes_no_host_worker(&["--desktop", "--owner", "1000", "--ref", "0123456789abcdef0123456789abcdef01234567", "--yes", "--host-worker", "nas"], "", "--desktop takes no --host-worker");
    desktop_owner_1000_ref_sudo_uid_empty_desktop_needs_yes(&["--desktop", "--owner", "1000", "--ref", "0123456789abcdef0123456789abcdef01234567"], "", "--desktop needs --yes");
    desktop_owner_1000_ref_main_yes_sudo_uid_empty_error_40_hex_commit(&["--desktop", "--owner", "1000", "--ref", "main", "--yes"], "", "40-hex commit");
    desktop_owner_0_ref_sudo_uid_empty_not_root_s(&["--desktop", "--owner", "0", "--ref", "0123456789abcdef0123456789abcdef01234567", "--yes"], "", "not root's");
    desktop_owner_4242_ref_sudo_uid_empty_no_user_on_this_computer_has_uid(&["--desktop", "--owner", "4242", "--ref", "0123456789abcdef0123456789abcdef01234567", "--yes"], "", "no user on this computer has uid 4242");
    desktop_owner_1000_ref_sudo_uid_1001_is_not_the_user_who_ran_sudo(&["--desktop", "--owner", "1000", "--ref", "0123456789abcdef0123456789abcdef01234567", "--yes"], "1001", "is not the user who ran sudo");
    ui_http_192_168_1_50_8080_owner_1000_sudo_uid_empty_owner_goes_with(&["--ui", "http://192.168.1.50:8080", "--owner", "1000"], "", "--owner goes with --desktop");
});

#[test]
fn a_desktop_install_records_firewall_setup_before_its_first_host_rule() {
    let tmp = tempfile::tempdir().unwrap();
    // Undo trusts a missing iptables only while the ledger proves that host
    // firewall setup never started, so the mark is on disk before net_up puts
    // in the first host rule, and not before.
    let owner = owner();
    let body = [INSTALL_STUBS, r#"
OUT=$3
pkg_install() { cp "$DESKTOP_DIR/install.json" "$OUT/at-packages.json"; echo " curl qemu-utils " >"$T/have"; }
net_up() { cp "$DESKTOP_DIR/install.json" "$OUT/at-net-up.json"; die "stop here"; }
( cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null 2>&1 ) || true
"#].concat();
    desktop(&body, &[&owner, &script_path(), &path_str(tmp.path())])
        .detached()
        .ok();
    let before = json(&read(&tmp.path().join("at-packages.json")))["ledger"].clone();
    let at_net_up = json(&read(&tmp.path().join("at-net-up.json")))["ledger"].clone();
    assert_eq!(before["host_firewall_started"], false);
    assert_eq!(at_net_up["host_firewall_started"], true);
}

#[test]
fn a_host_without_pgrep_gets_it_with_the_packages() {
    // The guard lists the guest's QEMU with pgrep, and a list it cannot read
    // proves no cut, so install puts pgrep in when it is missing.
    let body = r#"
is_unraid() { return 1; }  # a systemd host, even on an Unraid test runner
has() { [ "$1" != pgrep ] && [ "$1" != dnf ] && [ "$1" != pacman ]; }; qemu_bin() { echo q; }
pkg_plan; echo "${PKGS[*]}"
"#;
    assert!(desktop(body, &[]).ok().words().has("procps"));
}

fn a_desktop_install_takes_the_firewalld_entry_for_its_own_only_from_a_list_it_read(
    listing: &str,
    want: &str,
) {
    // Undo deletes the trusted entry when the install recorded it as absent.
    // A list that could not be read proves nothing, so the install stops
    // before its first write.
    let body = r#"
L=$1
readlink() { echo "$CPVM_SCRIPT"; }; chown() { :; }; sysctl() { echo 1; }; render_wrapper() { echo wrapper; }
firewalld_saved_trusted() {
  case "$L" in fails) return 1 ;; ours) printf '%s\n' "docker0 $VETH_HOST" docker0 ;; *) printf '%s\n' docker0 docker0 ;; esac
}
install_step() { echo "before=$L_FIREWALLD_BEFORE"; }; PKG_MANAGER=apt
if (desktop_persist_first) 2>/dev/null; then :; else echo "refused wrote=$([ -e "$DESKTOP_DIR" ] && echo yes || echo no)"; fi
"#;
    assert_eq!(
        desktop(body, &[listing])
            .env("CPVM_SCRIPT", &script_path())
            .ok()
            .trim(),
        want
    );
}

cases!(a_desktop_install_takes_the_firewalld_entry_for_its_own_only_from_a_list_it_read {
    fails_refused_wrote_no("fails", "refused wrote=no");
    ours_before_true("ours", "before=true");
    other_before_false("other", "before=false");
});

#[test]
fn a_desktop_folder_an_install_stopped_in_is_readable_under_any_umask() {
    // The install stops right after it made the folder (chown failed). Under a
    // umask of 077 the folder must still read as 0755, or Desktop cannot see
    // what is in it.
    let body = r#"
readlink() { echo "$CPVM_SCRIPT"; }; chown() { return 1; }; sysctl() { echo 1; }; render_wrapper() { echo wrapper; }
firewalld_saved_trusted() { echo docker0; }; install_step() { :; }; PKG_MANAGER=apt
umask 077
set +e
(set -e; desktop_persist_first) 2>/dev/null
stat -c %a "$DESKTOP_DIR"
"#;
    assert_eq!(
        desktop(body, &[])
            .env("CPVM_SCRIPT", &script_path())
            .ok()
            .words(),
        ["755"]
    );
}

fn a_run_not_from_this_scripts_file_never_names_another_file_to_run_as_root(step: &str) {
    // Piped in, or run from a string, $0 is "bash", and readlink -f resolves
    // it against the working folder, where anyone can leave a file named bash
    // (carrying this script's marker, too). The message for a blocking folder
    // must not offer it as "sudo bash ./bash remove", and the install refuses
    // before preflight, whose message that is.
    let body = r#"
STEP=$1; cd "$T"; printf '#!/bin/bash\nreadonly CPVM_VERSION=1\nid\n' >"$T/bash"
BASH_ARGV0=bash
load_conf() { return 1; }; preflight() { echo PREFLIGHT; }
if [ "$STEP" = blocking-folder ]; then
  mkdir -p "$DESKTOP_DIR"; DESKTOP=0
  msg=$( (install_absent) 2>&1 || true)
else
  msg=$( (cmd_install --ui http://192.168.1.5:8080) 2>&1 || true)
fi
grep -q 'or run: ' <<<"$msg" && echo "OFFERED $(sed -n 's/.*or run: //p' <<<"$msg" | sed "s|$T/|T/|")"
grep -q "no command to undo it is left" <<<"$msg" && echo NONE
grep -q "not from a pipe" <<<"$msg" && echo REFUSED
grep -q PREFLIGHT <<<"$msg" && echo PREFLIGHT
true
"#;
    let out = desktop(body, &[step]).ok().split_lines();
    assert_eq!(
        out,
        match step {
            "blocking-folder" => lines!["NONE"],
            "install" => lines!["REFUSED"],
            _ => unreachable!(),
        },
        "{out:?}"
    );
}

cases!(a_run_not_from_this_scripts_file_never_names_another_file_to_run_as_root {
    blocking_folder("blocking-folder");
    install("install");
});

fn firewalld_trusted_reads_as_absent_only_from_a_daemon_known_to_be_stopped(
    state: &str,
    want: &str,
) {
    let body = r#"
STATE_RC=$1
has() { case $1 in firewall-cmd) [ "$STATE_RC" != none ] ;; firewall-offline-cmd) true ;; *) command -v "$1" >/dev/null ;; esac; }
# 252-up: firewall-cmd says "not running", but systemd says the daemon runs.
systemctl() { [ "$STATE_RC" = 252-up ] && [ "$1" = is-active ]; }
firewall-cmd() { if [ "$1" = --state ]; then return "${STATE_RC%-up}"; fi; echo read; }
firewall-offline-cmd() { echo offline; }
if out=$(firewalld_saved_trusted); then sort -u <<<"$out" | head -1; else echo unreadable; fi
"#;
    let got = desktop(body, &[state]).ok().trim().to_string();
    assert_eq!(
        got,
        if state != "none" { want } else { "offline" },
        "{got:?}"
    );
}

cases!(firewalld_trusted_reads_as_absent_only_from_a_daemon_known_to_be_stopped {
    state_0_read("0", "read");
    state_252_offline("252", "offline");
    state_252_up_unreadable("252-up", "unreadable");
    state_1_unreadable("1", "unreadable");
    none_want_empty("none", "");
});

fn a_firewalld_list_names_the_veth_only_by_its_whole_name(listing: &str, want: &str) {
    let out = desktop(r#"fw_lists_veth "$1" && echo yes || echo no"#, &[listing]).ok();
    assert_eq!(out.trim(), want);
}

cases!(a_firewalld_list_names_the_veth_only_by_its_whole_name {
    cpvm_host_yes("cpvm-host", "yes");
    docker0_cpvm_host_backup_no("docker0 cpvm-host-backup", "no");
    docker0_cpvm_host_yes("docker0\ncpvm-host", "yes");
    listing_empty_no("", "no");
});

#[test]
fn install_starts_the_guard_timer_only_once_the_watcher_counts_events() {
    // The timer's first pass, started before the watcher's count, cannot
    // connect the guest, and the watcher's own start of a pass queues nothing
    // while it runs: the guest then waited a minute for the next pass, past
    // install's 60 s wait for the fence (seen on a real KVM kernel).
    let body = r#"
CALLS=$(mktemp)
rm -f "$RUN_DIR/net.events"
is_unraid() { return 1; }
systemctl() {
  echo "systemctl $* count=[$(net_events_read)]" >>"$CALLS"
  if [ "$2" = cashpilot-vm-netwatch.service ]; then echo "ab 0" >"$RUN_DIR/net.events"; fi
}
svc_start; cat "$CALLS"
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        [
            "systemctl start cashpilot-vm-net.service count=[]",
            "systemctl start cashpilot-vm-netwatch.service count=[]",
            "systemctl start cashpilot-vm-guard.timer count=[ab 0]",
            "systemctl start cashpilot-vm.service count=[ab 0]"
        ]
    );
}

#[test]
fn a_saved_path_with_an_escape_json_str_never_writes_is_no_path() {
    let good = r#"{"uplink": "e\"t\\h\n", "gateway": "192.168.1.1", "main_default": null, "addrs": ["192.168.1.10"]}"#;
    json(good);
    let paths = [
        good,
        r#"{"uplink": "eth\q", "gateway": "", "main_default": null, "addrs": []}"#,
        r#"{"uplink": "eth\u0041", "gateway": "", "main_default": null, "addrs": []}"#,
        "{\"uplink\": \"eth\u{1}\", \"gateway\": \"\", \"main_default\": null, \"addrs\": []}",
    ];
    let body = r#"for l in "$@"; do path_json_ok "$l" && echo yes || echo no; done"#;
    assert_eq!(run(body, &paths).split_lines(), ["yes", "no", "no", "no"]);
}

fn install_publish_transition_failures_never_publish_conf(fail: &str) {
    // Finding 4915722609 + transition primitive: failure at any step of
    // install_publish leaves $CONF unpublished and cleans up staged files.
    let body = r#"
FAIL=$1
DESKTOP=0
mkdir -p "$CONF_DIR" "$STATE"
self_file() { echo "$CPVM_SCRIPT"; }
write_conf() { echo "CPVM_HOME=$STATE"; }
case "$FAIL" in
  bin-is-dir) mkdir "$BIN" ;;
  stage-conf-fails) mkdir "$CONF" ;;
  put-command-fails) put_command() { return 1; } ;;
  commit-conf-fails) mv() { return 1; } ;;
esac
rc=0; (state_transition _install_publish_prepare _install_publish_commit "" _install_publish_rollback) 2>/dev/null || rc=$?
echo "rc=$rc"
[ -f "$CONF" ] && echo "CONF=file" || echo "CONF=absent"
echo "STAGE_LEFT=$(find "$CONF_DIR" -name '*.new' 2>/dev/null | wc -l | tr -d ' ')"
"#;
    let out = desktop(body, &[fail])
        .env("CPVM_SCRIPT", &script_path())
        .ok()
        .split_lines();
    assert_eq!(out, ["rc=1", "CONF=absent", "STAGE_LEFT=0"], "{out:?}");
}

cases!(install_publish_transition_failures_never_publish_conf {
    bin_is_dir("bin-is-dir");
    stage_conf_fails("stage-conf-fails");
    put_command_fails("put-command-fails");
    commit_conf_fails("commit-conf-fails");
});

fn install_failed_deletes_seed_img_when_guest_stop_returns_nonzero(mode: &str, stop_rc: i64) {
    // Outside-diff Major (~4529) + r7 item 4: install_failed runs under set -e
    // and must delete seed.img (which holds the plaintext fleet key) FIRST,
    // before calling guest_stop, even when guest_stop returns 1 or 2, on both
    // Unraid and systemd fallback paths.
    let body = r#"
set -e
MODE=$1; S_RC=$2
mkdir -p "$STATE"
mkdir -p "$RUN_DIR.seed"
echo "plaintext-fleet-key" >"$RUN_DIR.seed/seed.img"
desired_set_locked() { return 0; }
if [ "$MODE" = unraid ]; then
  is_unraid() { return 0; }
else
  is_unraid() { return 1; }
  systemctl() { return 1; }
fi
guest_stop() {
  [ -e "$RUN_DIR.seed/seed.img" ] && echo "SEED_AT_STOP=present" >>"$T/order" || echo "SEED_AT_STOP=deleted" >>"$T/order"
  return "$S_RC"
}
set +e
(set -e; install_failed) >"$T/out" 2>"$T/err"
rc=$?
set -e
echo "rc=$rc"
[ -e "$RUN_DIR.seed/seed.img" ] && echo "SEED=kept" || echo "SEED=deleted"
cat "$T/order"
cat "$T/out"
cat "$T/err"
"#;
    let out = desktop(body, &[mode, &stop_rc.to_string()])
        .ok()
        .split_lines();
    assert_eq!(out[0], "rc=0", "{out:?}");
    assert_eq!(out[1], "SEED=deleted", "{out:?}");
    assert_eq!(out[2], "SEED_AT_STOP=deleted", "{out:?}");
    let combined = out[3..].join("\n");
    assert!(!combined.contains("The guest is stopped"), "{combined:?}");
    assert!(
        combined.contains(&format!("exit {stop_rc}")),
        "{combined:?}"
    );
    assert!(combined.contains("first-boot disk"), "{combined:?}");
    assert!(combined.contains("deleted"), "{combined:?}");
}

cases!(install_failed_deletes_seed_img_when_guest_stop_returns_nonzero {
    unraid_stop_rc_1("unraid", 1);
    systemd_fallback_stop_rc_1("systemd-fallback", 1);
    unraid_stop_rc_2("unraid", 2);
    systemd_fallback_stop_rc_2("systemd-fallback", 2);
});

#[test]
fn r11_desktop_start_revalidates_install_under_lock_without_recreating_run_dir() {
    // Finding 4925312178 (Minor): `main start` must acquire the shared
    // non-blocking install lock BEFORE loading Desktop config, so Undo cannot
    // race between load_conf and desktop_start. When Undo holds the lock, Start
    // refuses non-blocking; when $CONF was removed, Start exits 1 with "not
    // installed" and does not recreate $RUN_DIR.
    let body = r#"
rm -rf "$RUN_DIR" "$CONF"
mkdir -p "$(dirname "$CONF")"
printf 'CPVM_HOME=%s\nDESKTOP=1\n' "$T/state" >"$CONF"
# 1. Verify load_conf runs while $RUN_DIR.install.lock is already held shared.
rc_load=0
bash -c '
  set -euo pipefail
  source "$1"
  RUN_DIR=$2; CONF=$3; STATE=$4; STATUS_DIR=$5; DESKTOP_DIR=$6
  need_root() { :; }
  load_conf() {
    flock -n "$RUN_DIR.install.lock" true && echo "LOCK_IN_LOAD_CONF=free" || echo "LOCK_IN_LOAD_CONF=held"
    return 1
  }
  main start
' bash "$SCRIPT" "$RUN_DIR" "$CONF" "$STATE" "$STATUS_DIR" "$DESKTOP_DIR" >"$T/out1" 2>"$T/err1" || rc_load=$?
cat "$T/out1"
echo "rc_load=$rc_load"
grep -q "not installed" "$T/err1" && echo "NOT_INST_MSG=yes" || echo "NOT_INST_MSG=no"
[ -e "$RUN_DIR" ] && echo "RUN_DIR_AFTER_LOAD=yes" || echo "RUN_DIR_AFTER_LOAD=no"
flock -n "$RUN_DIR.install.lock" true && echo "LOCK_AFTER_LOAD=free" || echo "LOCK_AFTER_LOAD=held"
# 2. While Undo holds install.lock exclusively, main start refuses non-blocking
# before calling load_conf and without recreating $RUN_DIR.
exec 7>"$RUN_DIR.install.lock"
flock -x 7
rc_busy=0
bash -c '
  set -euo pipefail
  source "$1"
  RUN_DIR=$2; CONF=$3; STATE=$4; STATUS_DIR=$5; DESKTOP_DIR=$6
  need_root() { :; }
  load_conf() { echo "LOAD_CONF_CALLED=yes"; return 0; }
  main start
' bash "$SCRIPT" "$RUN_DIR" "$CONF" "$STATE" "$STATUS_DIR" "$DESKTOP_DIR" >"$T/out2" 2>"$T/err2" || rc_busy=$?
exec 7>&-
echo "rc_busy=$rc_busy"
grep -q "an install or a remove is still running" "$T/err2" && echo "BUSY_MSG=yes" || echo "BUSY_MSG=no"
[ -s "$T/out2" ] && echo "LOAD_CONF_CALLED=yes" || echo "LOAD_CONF_CALLED=no"
[ -e "$RUN_DIR" ] && echo "RUN_DIR_AFTER_BUSY=yes" || echo "RUN_DIR_AFTER_BUSY=no"
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "LOCK_IN_LOAD_CONF=held",
            "rc_load=1",
            "NOT_INST_MSG=yes",
            "RUN_DIR_AFTER_LOAD=no",
            "LOCK_AFTER_LOAD=free",
            "rc_busy=1",
            "BUSY_MSG=yes",
            "LOAD_CONF_CALLED=no",
            "RUN_DIR_AFTER_BUSY=no"
        ],
        "{out:?}"
    );
}

#[test]
fn the_wrapper_takes_no_guest_folder_from_its_caller() {
    let wrapper = desktop("render_wrapper", &[]).ok();
    assert!(wrapper.split_lines().has("unset CPVM_HOME"));
    assert!(wrapper.find("unset CPVM_HOME").unwrap() < wrapper.find("exec ").unwrap());
}
