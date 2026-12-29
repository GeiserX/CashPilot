//! Every product variable named in a shipped file is a schema key, a
//! `<secret>_FILE` form, a prefix, or a listed exclusion. Every exclusion is
//! still in use. A new or renamed variable therefore fails here until the
//! schema knows it.
use cashpilot_config::schema;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// Files that name variables to owners or to the processes that read them.
fn scanned() -> Vec<PathBuf> {
    let root = root();
    let mut files = Vec::new();
    for entry in fs::read_dir(&root).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let top = (name.starts_with("docker-compose") && name.ends_with(".yml"))
            || name.starts_with("Dockerfile")
            || ["entrypoint.sh", "README.md", "UPGRADING.md"].contains(&name.as_str());
        if top && path.is_file() {
            files.push(path);
        }
    }
    for dir in ["unraid", "contrib", "docs", "rust/packaging"] {
        walk(&root.join(dir), &mut files);
    }
    for script in ["scripts/cashpilot-vm", "scripts/cashpilot-gvisor"] {
        files.push(root.join(script));
    }
    files
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        panic!("{} is missing", dir.display())
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_none_or(|ext| {
            !["png", "jpg", "jpeg", "gif", "svg", "ico", "webp", "json"]
                .contains(&ext.to_str().unwrap_or_default())
        }) {
            out.push(path);
        }
    }
}

/// Each name and the files it appears in.
fn names() -> BTreeMap<String, BTreeSet<String>> {
    let pattern = Regex::new(r"\bCASHPILOT(?:CLUB)?_[A-Z0-9_]*").unwrap();
    let root = root();
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for path in scanned() {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let shown = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .display()
            .to_string();
        for hit in pattern.find_iter(&text) {
            found
                .entry(hit.as_str().to_owned())
                .or_default()
                .insert(shown.clone());
        }
    }
    found
}

fn known(name: &str) -> bool {
    // A prefix such as CASHPILOT_ONCHAIN_URL_ names a family of keys.
    let family = name.ends_with('_') && schema::keys().iter().any(|key| key.name.starts_with(name));
    family || schema::lookup(name).is_some() || schema::exclusions().any(|n| n == name)
}

#[test]
fn every_variable_in_a_shipped_file_is_in_the_schema() {
    let found = names();
    assert!(
        found.len() > 50,
        "the scan found only {} names",
        found.len()
    );
    let unknown: Vec<_> = found
        .iter()
        .filter(|(name, _)| !known(name))
        .map(|(name, files)| format!("{name} in {files:?}"))
        .collect();
    assert!(
        unknown.is_empty(),
        "names missing from rust/crates/config/src/schema.rs (or lint-exclusions.txt):\n{}",
        unknown.join("\n")
    );
}

#[test]
fn every_exclusion_is_still_used() {
    let found = names();
    let stale: Vec<_> = schema::exclusions()
        .filter(|name| !found.contains_key(*name))
        .collect();
    assert!(stale.is_empty(), "remove stale lint exclusions: {stale:?}");
    for name in schema::exclusions() {
        assert!(
            schema::lookup(name).is_none(),
            "{name} is both a key and an exclusion"
        );
    }
}

// A positive control: the check flags a name it does not know.
#[test]
fn the_lint_rejects_an_unknown_name() {
    assert!(!known("CASHPILOT_NOT_A_SETTING"));
    assert!(!known("CASHPILOT_NOPE_"));
    assert!(known("CASHPILOT_ONCHAIN_URL_"));
    assert!(known("CASHPILOT_SECRET_KEY_FILE"));
    assert!(!known("CASHPILOT_COLLECT_INTERVAL_FILE"));
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// CARRIED.md q8: scripts/cashpilot-vm hash pin matches docker-compose.worker.yml.
/// (README.md pins the published GitHub release asset and is updated by pin-install-readme.py
/// at release time, not against main's working compose file — F1.)
#[test]
fn compose_hash_pins_match_shipped_files() {
    let root = root();

    let vm = fs::read_to_string(root.join("scripts/cashpilot-vm")).unwrap();
    let worker = fs::read_to_string(root.join("docker-compose.worker.yml")).unwrap();
    check_vm_pin(&vm, &worker);
}

#[test]
fn compose_hash_pins_survive_crlf_checkout() {
    let vm = format!(
        "readonly COMPOSE_SHA256={}\r\n",
        sha256_hex(b"services: {}\n")
    );
    check_vm_pin(&vm, "services: {}\r\n");
}

fn check_vm_pin(vm: &str, worker: &str) {
    // Release assets use LF even when Git checks the repository out with CRLF.
    let vm = vm.replace("\r\n", "\n");
    let worker = worker.replace("\r\n", "\n");
    let vm_re = Regex::new(r"(?m)^readonly COMPOSE_SHA256=([0-9a-f]{64})$").unwrap();
    let vm_pin = vm_re
        .captures(&vm)
        .expect("scripts/cashpilot-vm must carry a readonly COMPOSE_SHA256=<64-hex> line")[1]
        .to_owned();
    let worker_hash = sha256_hex(worker.as_bytes());
    assert_eq!(
        vm_pin, worker_hash,
        "scripts/cashpilot-vm COMPOSE_SHA256 does not match docker-compose.worker.yml"
    );
}

/// Compose tracks a patch series. Store templates use the exact installer release.
#[test]
fn install_images_follow_the_readme_release() {
    let root = root();
    let readme = fs::read_to_string(root.join("README.md")).unwrap();
    let release = Regex::new(r"(?m)^release=v(([0-9]+\.[0-9]+)\.[0-9]+)\r?$").unwrap();
    let pins = release.captures(&readme).expect("README installer release");
    let exact = &pins[1];
    let series = &pins[2];
    let image = Regex::new(r"drumsergio/cashpilot(?:-worker|-socket-proxy)?:([^\s<]+)").unwrap();
    for (file, expected, count) in [
        ("docker-compose.yml", series, 3),
        ("docker-compose.worker.yml", series, 2),
        ("unraid/cashpilot.xml", exact, 1),
        ("unraid/cashpilot-worker.xml", exact, 1),
        ("unraid/cashpilot-socket-proxy.xml", exact, 1),
        (
            "contrib/app-stores/casaos/CashPilot/docker-compose.yml",
            exact,
            3,
        ),
        (
            "contrib/app-stores/runtipi/cashpilot/docker-compose.yml",
            exact,
            3,
        ),
    ] {
        let text = fs::read_to_string(root.join(file)).unwrap();
        let tags: Vec<_> = image
            .captures_iter(&text)
            .map(|hit| hit.get(1).unwrap().as_str())
            .collect();
        assert_eq!(tags, vec![expected; count], "{file}");
    }
}

/// §1.9: CasaOS interpolates compose files twice, so `${...}` must never appear.
#[test]
fn casaos_template_has_no_parameter_expansion() {
    let text =
        fs::read_to_string(root().join("contrib/app-stores/casaos/CashPilot/docker-compose.yml"))
            .unwrap();
    assert!(
        !text.contains("${"),
        "CasaOS compose template must not contain ${{...}} parameter expansions"
    );
}

/// CARRIED.md q8: Umbrel's PROXY_AUTH_WHITELIST covers every worker-key box route.
#[test]
fn umbrel_route_whitelist_matches_worker_box_routes() {
    let reference = fs::read_to_string(root().join("rust/compat/install/reference.yml")).unwrap();
    let re = Regex::new(r#"PROXY_AUTH_WHITELIST:\s*['"]?([^'"}\n]+)"#).unwrap();
    let caps = re
        .captures(&reference)
        .expect("rust/compat/install/reference.yml must record Umbrel PROXY_AUTH_WHITELIST");
    let raw = caps[1].trim();
    let routes: BTreeSet<&str> = raw.split(',').map(str::trim).collect();
    let expected: BTreeSet<&str> = [
        "/api/workers/heartbeat",
        "/api/workers/earnings-import",
        "/api/workers/retire",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        routes, expected,
        "Umbrel PROXY_AUTH_WHITELIST drifted from worker-key box routes"
    );
}
