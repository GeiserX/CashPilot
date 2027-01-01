//! Runs the entrypoint of the server and worker images with stand-ins for `id`, `fix-owner` and
//! `setpriv`. It starts as root, so a mistake here runs the app as root or gives away files.
//! What `fix-owner` itself does is tested in rust/crates/socket-policy/src/fix_owner.rs.
use crate::shell::{Lab, Ran};
use cashpilot_tools_docs::read;

const SCRIPT: &str = "rust/packaging/docker/entrypoint.sh";
const PROXY: (&str, &str) = ("DOCKER_HOST", "unix:///run/cashpilot-docker/docker.sock");

/// The script starts `app serve`, with `id` as the user id that it finds.
fn start(script: &str, id: &str, env: &[(&str, &str)]) -> (Lab, Ran) {
    let lab = Lab::new();
    let tool = |name: &str, body: &str| lab.tool(name, &format!("#!/bin/sh\n{body}\n"));
    tool("id", id);
    tool("fix-owner", r#"echo "$*" >> "$CALLS""#);
    tool(
        "setpriv",
        r#"echo "setpriv $*, HOME $HOME, umask $(umask)" >> "$CALLS""#,
    );
    tool("app", r#"echo "app $*, umask $(umask)" >> "$CALLS""#);
    lab.file("entrypoint.sh", script);
    let (calls, fix_owner) = (lab.text("calls"), lab.text("bin/fix-owner"));
    let own = [
        ("CALLS", calls.as_str()),
        ("CP_FIX_OWNER_BIN", &fix_owner),
        PROXY,
    ];
    let ran = lab.run(
        "sh",
        "sh ./entrypoint.sh app serve",
        "",
        &[&own[..], env].concat(),
    );
    (lab, ran)
}

const REPAIR_DATA: &str = "fix-owner --recursive --chmod-root 0700 /data 1000 0";
const REPAIR_FLEET: &str = "fix-owner /fleet 1000 0";
/// Group 1000 may use the socket of the proxy. Without it the worker does not reach Docker.
const DROP_ROOT: &str =
    "setpriv --no-new-privs --reuid=1000 --regid=0 --groups=0,1000 -- app serve, HOME ";

#[test]
fn an_unknown_user_never_starts_the_app() {
    let script = read(SCRIPT);
    for id in ["exit 1", "echo ''", "echo notanumber"] {
        let (lab, ran) = start(&script, id, &[]);
        assert!(!ran.ok(), "{id}");
        assert_eq!(lab.lines("calls"), [""; 0], "{id}");
    }
    let unchecked = script.replacen("''|*[!0-9]*)", "never)", 1);
    assert_ne!(unchecked, script);
    let (lab, _) = start(&unchecked, "echo notanumber", &[]);
    assert_eq!(
        lab.lines("calls"),
        ["app serve, umask 0077"],
        "the test sees it"
    );
}

#[test]
fn root_gives_the_data_to_the_app_and_then_drops_its_rights() {
    for env in [&[][..], &[("CASHPILOT_DATA_DIR", "/data")]] {
        let (lab, ran) = start(&read(SCRIPT), "echo 0", env);
        assert!(ran.ok(), "{}", ran.err);
        assert!(!ran.err.contains("is custom"), "{}", ran.err);
        let dropped = format!("{DROP_ROOT}/data, umask 0077");
        assert_eq!(lab.lines("calls"), [REPAIR_DATA, REPAIR_FLEET, &dropped]);
    }
}

/// A folder that the owner chose can hold anything, `/etc` too, so its files stay as they are.
#[test]
fn the_files_in_a_custom_folder_keep_their_owner() {
    let script = read(SCRIPT);
    let fleet = ("CASHPILOT_FLEET_DIR", "/mnt/fleet");
    for folder in ["/mnt/user", "//", "/etc", "/data/../etc", "data"] {
        let env = [("CASHPILOT_DATA_DIR", folder), fleet];
        let (lab, ran) = start(&script, "echo 0", &env);
        assert!(ran.ok(), "{}", ran.err);
        for (name, value) in env {
            let said = format!("{name}={value} is custom; ownership not changed");
            assert!(ran.err.contains(&said), "{}", ran.err);
        }
        assert_eq!(
            lab.lines("calls"),
            [format!("{DROP_ROOT}{folder}, umask 0077")]
        );
    }
    let careless = script.replacen(r#"[ "$DATA_DIR" = "/data" ]"#, "true", 1);
    assert_ne!(careless, script);
    let (lab, _) = start(&careless, "echo 0", &[("CASHPILOT_DATA_DIR", "/etc")]);
    assert!(
        lab.lines("calls").contains(&REPAIR_DATA.to_owned()),
        "the test sees it"
    );
}

#[test]
fn one_custom_folder_does_not_stop_the_repair_of_the_other() {
    for (name, repaired) in [
        ("CASHPILOT_DATA_DIR", REPAIR_FLEET),
        ("CASHPILOT_FLEET_DIR", REPAIR_DATA),
    ] {
        let (lab, ran) = start(&read(SCRIPT), "echo 0", &[(name, "/mnt/own")]);
        assert!(ran.ok(), "{}", ran.err);
        assert_eq!(ran.err.matches("is custom").count(), 1, "{}", ran.err);
        let calls = lab.lines("calls");
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0], repaired);
    }
}

/// Started with `--user`, it has no rights to drop, and new files must still be private.
#[test]
fn another_user_starts_the_app_at_once() {
    let (lab, ran) = start(&read(SCRIPT), "echo 1000", &[]);
    assert!(ran.ok(), "{}", ran.err);
    assert_eq!(lab.lines("calls"), ["app serve, umask 0077"]);
}

/// `verify` in the proxy succeeds before the proxy listens, so smoke.sh waits for the digest.
#[test]
fn the_smoke_test_waits_for_the_digest_of_the_socket_proxy() {
    let smoke = read("rust/packaging/docker/smoke.sh");
    let (_, probe) = smoke.split_once("proxy_ready=0").expect("the wait");
    let (probe, _) = probe.split_once("written_digest=").expect("its end");
    let docker = r#"set -eu
proxy_cid=proxy proxy_vol=volume polls=0
sleep() { :; }
docker_local() {
    case "$*" in
        "exec proxy test -s /run/cashpilot-docker/policy.digest")
            polls=$((polls + 1))
            [[ $publish == yes && $polls -ge 2 ]] ;;
        "exec proxy test -S /run/cashpilot-docker/docker.sock") return 0 ;;
        "exec proxy /usr/local/bin/cashpilot-socket-proxy verify") return 0 ;;
        "logs proxy") echo "proxy startup log" ;;
        "rm -f proxy") echo "removed after $polls polls" >&3 ;;
        "volume rm -f volume") return 0 ;;
        *) exit 99 ;;
    esac
}
exec 3>&1
proxy_ready=0"#;
    let run = |publish| {
        Lab::new().run(
            "bash",
            &format!("{docker}{probe}"),
            "",
            &[("publish", publish)],
        )
    };
    let ran = run("yes");
    assert!(ran.ok(), "{}", ran.err);
    assert!(ran.out.contains("removed after 2 polls"), "{}", ran.out);
    let ran = run("no");
    assert_eq!(ran.code, Some(1));
    for said in ["proxy startup log", "policy.digest"] {
        assert!(ran.err.contains(said), "{}", ran.err);
    }
}
