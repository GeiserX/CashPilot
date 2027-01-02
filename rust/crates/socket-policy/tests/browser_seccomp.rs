//! The browser's system call profile against Docker's default. The file in `vectors/` is
//! `vendor/github.com/moby/profiles/seccomp/default.json` of moby `docker-v29.10.2`, unchanged
//! (Apache-2.0).

use cashpilot_socket_policy::BROWSER_SECCOMP_PROFILE;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const DOCKER: &str = include_str!("vectors/moby-docker-v29.10.2-seccomp.json");

/// Chrome's own sandbox needs these, and Docker allows them only with a capability.
const WIDER: [&str; 5] = ["chroot", "clone", "clone3", "setns", "unshare"];

/// Docker allows these for a container without capabilities. Chrome runs without them.
const LEFT_OUT: [&str; 29] = [
    "arm_fadvise64_64",
    "arm_sync_file_range",
    "breakpoint",
    "cacheflush",
    "futex_requeue",
    "futex_wait",
    "futex_wake",
    "getxattrat",
    "listmount",
    "listxattrat",
    "mseal",
    "name_to_handle_at",
    "personality",
    "pkey_alloc",
    "pkey_free",
    "pkey_mprotect",
    "process_mrelease",
    "process_vm_readv",
    "process_vm_writev",
    "ptrace",
    "removexattrat",
    "riscv_hwprobe",
    "set_tls",
    "setxattrat",
    "statmount",
    "sync_file_range2",
    "uretprobe",
    // Docker's limited rules for these two. The rules of `WIDER` are in their place.
    "clone",
    "clone3",
];

/// One rule for each name, without comments and empty fields.
fn rules(profile: &Value) -> BTreeSet<(String, String)> {
    let mut all = BTreeSet::new();
    for rule in profile["syscalls"].as_array().unwrap() {
        let mut rest = rule.as_object().unwrap().clone();
        let names = rest.remove("names").unwrap();
        rest.remove("comment");
        rest.retain(|_, value| !value.is_null() && *value != json!([]) && *value != json!({}));
        for name in names.as_array().unwrap() {
            all.insert((name.as_str().unwrap().to_owned(), json!(rest).to_string()));
        }
    }
    all
}

/// Docker takes the rule on amd64 or arm64 for a container without capabilities.
fn applies(rule: &str) -> bool {
    let rule: Value = serde_json::from_str(rule).unwrap();
    let includes = &rule["includes"];
    includes["caps"].is_null()
        && includes["arches"].as_array().is_none_or(|arches| {
            arches
                .iter()
                .any(|arch| *arch == "amd64" || *arch == "arm64")
        })
}

#[test]
fn the_browser_profile_is_dockers_default_and_five_calls() {
    let ours: Value = serde_json::from_str(BROWSER_SECCOMP_PROFILE).unwrap();
    let docker: Value = serde_json::from_str(DOCKER).unwrap();
    for field in ["defaultAction", "defaultErrnoRet"] {
        assert_eq!(ours[field], docker[field], "{field}");
    }
    let other: Vec<_> = ours
        .as_object()
        .unwrap()
        .keys()
        .filter(|key| docker.get(key).is_none())
        .collect();
    assert!(other.is_empty(), "{other:?}");
    let arches = docker["archMap"].as_array().unwrap();
    for arch in ours["archMap"].as_array().unwrap() {
        assert!(arches.contains(arch), "{arch}");
    }

    let (ours, docker) = (rules(&ours), rules(&docker));
    let wider: Vec<_> = ours.difference(&docker).collect();
    let names: Vec<_> = wider.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, WIDER, "wider than Docker: {wider:?}");

    let left_out: BTreeSet<_> = docker
        .difference(&ours)
        .filter(|(_, rule)| applies(rule))
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(left_out, BTreeSet::from(LEFT_OUT));
}
