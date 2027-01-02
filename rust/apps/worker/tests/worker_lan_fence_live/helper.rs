//! The fence helper over an older table: which drops and openings stay, and which go.

use super::*;

const OWN: (&str, &str) = ("FENCE_EGRESS", "81.61.1.9");

fn apply(dir: &Path, env: &[(&str, &str)]) -> Vec<String> {
    let out = run_fence_helper(dir, "apply", env, Some(ROUTE_FIXTURE), false);
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["matches"], true, "{out}");
    let counters = out["counters"].as_object().unwrap();
    counters
        .keys()
        .filter(|name| name.starts_with("egress-") || name.starts_with("tunnel-"))
        .cloned()
        .collect()
}

#[test]
fn an_exit_that_is_gone_loses_its_drop_only_when_the_list_is_complete() {
    let tmp = tempfile::tempdir().unwrap();
    let both = ["egress-81.61.1.9", "egress-88.1.2.3"];
    let with_other = [OWN, ("FENCE_EXITS", "88.1.2.3")];
    assert_eq!(apply(tmp.path(), &with_other), both);
    let unsure = [OWN, ("FENCE_EXITS_COMPLETE", "0")];
    assert_eq!(apply(tmp.path(), &unsure), both);
    assert_eq!(apply(tmp.path(), &[OWN]), ["egress-81.61.1.9"]);
}

#[test]
fn a_worker_that_does_not_know_its_own_ip_keeps_the_drop_it_had() {
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(apply(tmp.path(), &[OWN]), ["egress-81.61.1.9"]);
    assert_eq!(apply(tmp.path(), &[]), ["egress-81.61.1.9"]);
}

#[test]
fn a_tunnel_that_is_gone_loses_its_opening() {
    let tmp = tempfile::tempdir().unwrap();
    let with_tunnel = [OWN, ("FENCE_TUNNELS", "172.18.0.5:udp")];
    assert_eq!(
        apply(tmp.path(), &with_tunnel),
        ["egress-81.61.1.9", "tunnel-172.18.0.5-81.61.1.9-udp"]
    );
    assert_eq!(apply(tmp.path(), &[OWN]), ["egress-81.61.1.9"]);
}

#[test]
fn a_tunnel_entry_that_is_not_right_opens_nothing() {
    for entry in [
        "10.9.9.9:udp",
        "172.18.0.6:icmp:81.61.1.9:1080",
        "172.18.0.6:tcp:81.61.1.9:0",
        "172.18.0.6:tcp:81.61.1.9:99999",
        "172.18.0.6:tcp:proxy.example.com:1080",
        "172.18.0.6:tcp",
        "172.18.0.6",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let env = [OWN, ("FENCE_TUNNELS", entry)];
        assert_eq!(apply(tmp.path(), &env), ["egress-81.61.1.9"], "{entry}");
    }
}
