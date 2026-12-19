//! Fixed vectors produced by running Go CashPilot-Desktop `25918aa` over the real catalog
//! at the repo root. To regenerate them, copy `tests/vectors/gen/zz_b19e_r3_vectors_test.go`
//! into a CashPilot-Desktop `25918aa` checkout as
//! `internal/zzvectors/zz_b19e_r3_vectors_test.go` and run there
//! `CP_REPO=<this repo> CP_OUT=<this crate>/tests/vectors go test ./internal/zzvectors/ -run TestB19eR3Vectors -count=1`.
//! No expected value here is computed by the Rust code under test.
//!
//! The named cases and the arch images read a fixed copy of the service files Go read
//! (`tests/vectors/catalog`), so they keep running when the live catalog changes. The
//! whole-catalog sweep reads the live catalog and skips rows for changed files.
//!
//! The generator reads the live catalog for every row, the named cases included, and
//! records each file's `source_sha256`. So a regeneration also refreshes the fixed copy
//! from the same catalog: for each service under `tests/vectors/catalog/<category>/`,
//! copy `services/<category>/<slug>.yml` over it, and copy `services/_ratings.yml` to
//! `tests/vectors/catalog/_ratings.yml`. `fixture_catalog` then finds the hashes the new
//! vectors carry, and fails on any file that was not refreshed.

use cashpilot_desktop_fleet::catalog_spec::image_for_arch;
use cashpilot_desktop_fleet::{
    LeadServiceMeta, SpecInput, arch_family, build_deploy_spec, command_timeout, decode_object,
    deploy_timeout, device_name, parse_axeos, parse_cgminer, parse_join, parse_targets, py_iso,
    sanitize_row, sanitize_snapshot_bytes, validate_image,
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::time::Duration;

fn vector(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The real catalog from the repo root.
fn catalog() -> cashpilot_catalog::Catalog {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let catalog = cashpilot_catalog::Catalog::load(&root).unwrap();
    assert!(
        catalog.services().len() >= 50,
        "not the real catalog: {} services",
        catalog.services().len()
    );
    catalog
}

/// The copy of the service files Go read for the named cases. Each file must still be
/// the one Go saw: its hash equals the `source_sha256` of every vector row for it.
fn fixture_catalog() -> cashpilot_catalog::Catalog {
    use sha2::{Digest, Sha256};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/catalog");
    let catalog = cashpilot_catalog::Catalog::load(&root).unwrap();
    let cases = vector("go_deploy_spec_cases.json");
    let mut checked = 0;
    // `_ratings.yml` sits beside the category folders: the loader grades with it.
    for category in std::fs::read_dir(&root).unwrap() {
        let category = category.unwrap().path();
        if !category.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(category).unwrap() {
            let path = file.unwrap().path();
            let slug = path.file_stem().unwrap().to_str().unwrap().to_owned();
            let text = std::fs::read_to_string(&path)
                .unwrap()
                .replace("\r\n", "\n");
            let hash = hex::encode(Sha256::digest(text));
            for row in cases.as_array().unwrap() {
                if row["slug"] == slug.as_str() {
                    assert_eq!(
                        row["source_sha256"],
                        hash.as_str(),
                        "{slug}: not the file Go read"
                    );
                }
            }
            assert!(catalog.get(&slug).is_some(), "{slug} did not load");
            checked += 1;
        }
    }
    assert_eq!(checked, 12, "the fixture catalog lost a file");
    catalog
}

/// SHA-256 of `services/<category>/<slug>.yml` with LF line ends, as the generator
/// records it. A Windows checkout may turn the file's line ends into CRLF.
fn source_hash(slug: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    for entry in std::fs::read_dir(&root).ok()? {
        let file = entry.ok()?.path().join(format!("{slug}.yml"));
        if let Ok(raw) = std::fs::read(&file) {
            let text = String::from_utf8(raw).ok()?.replace("\r\n", "\n");
            return Some(hex::encode(Sha256::digest(text)));
        }
    }
    None
}

/// The rows whose service file is unchanged since Go made them. A catalog edit (a new
/// service, an image bump) leaves its rows out instead of failing the workspace tests.
/// Most rows must still be checked, so the sweep cannot quietly shrink to nothing:
/// when more than a quarter are stale, regenerate the vectors with the generator.
fn fresh_rows<'a>(rows: &'a [Value], what: &str) -> Vec<&'a Value> {
    let (fresh, stale): (Vec<&Value>, Vec<&Value>) = rows.iter().partition(|row| {
        source_hash(row["slug"].as_str().unwrap()).as_deref() == row["source_sha256"].as_str()
    });
    assert!(
        stale.len() * 4 <= rows.len(),
        "{what}: {} of {} rows are for service files changed since the vectors were made; \
         regenerate them as the header of this file says (CP_REPO and CP_OUT)",
        stale.len(),
        rows.len()
    );
    fresh
}

fn string_map(v: &Value) -> BTreeMap<String, String> {
    if v.is_null() {
        return BTreeMap::new();
    }
    serde_json::from_value(v.clone()).unwrap()
}

fn strings(v: &Value) -> Vec<String> {
    if v.is_null() {
        return Vec::new();
    }
    serde_json::from_value(v.clone()).unwrap()
}

/// M-A/M-B/M-C: Go `BuildDeploySpec` (`internal/workerapi/client_spec.go`) for 29 named
/// cases: arch images, prefilled device names, stored-only and typed-wins credentials,
/// declared-only env, invalid values, retired, no image, wallet seed, fence-gated ports,
/// UDP caps, serial devices, GPU grants, resources, ports and moved mounts.
#[test]
fn mc_build_deploy_spec_matches_go_cases() {
    let catalog = fixture_catalog();
    let cases = vector("go_deploy_spec_cases.json");
    let cases = cases.as_array().unwrap();
    assert_eq!(cases.len(), 29);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let svc =
            LeadServiceMeta::from_catalog(catalog.get(case["slug"].as_str().unwrap()).unwrap());
        let typed = string_map(&case["typed"]);
        let stored = string_map(&case["stored"]);
        let features = strings(&case["features"]);
        let grants: Option<BTreeMap<String, Value>> = if case["gpu_grants"].is_null() {
            None
        } else {
            Some(serde_json::from_value(case["gpu_grants"].clone()).unwrap())
        };
        let got = build_deploy_spec(
            &svc,
            &SpecInput {
                typed: &typed,
                stored: &stored,
                local_hostname: case["local_hostname"].as_str().unwrap(),
                device_name: case["device_name"].as_str().unwrap(),
                worker_arch: case["worker_arch"].as_str().unwrap(),
                worker_features: &features,
                worker_gpu_grants: grants.as_ref(),
                custom_image: case["custom_image"].as_str().unwrap(),
            },
        );
        let want_err = case["error"].as_str().unwrap();
        match got {
            Ok(spec) => {
                assert!(want_err.is_empty(), "{name}: Go refused with {want_err:?}");
                assert_eq!(serde_json::to_value(&spec).unwrap(), case["spec"], "{name}");
            }
            Err(err) => assert_eq!(err, want_err, "{name}"),
        }
    }
}

/// M-C: every service in the real catalog whose file is unchanged since Go saw it
/// ([`fresh_rows`]), with nothing typed (x86_64) and with every
/// declared key typed "v" (aarch64), plus Go's `KeepsIdentity`, `PerDeviceKeys`,
/// stop timeout and fence flag for it.
#[test]
fn mc_build_deploy_spec_matches_go_over_the_whole_catalog() {
    let catalog = catalog();
    let grants: BTreeMap<String, Value> =
        serde_json::from_value(vector("go_gpu_grants.json")).unwrap();
    let rows = vector("go_deploy_spec_sweep.json");
    let rows = rows.as_array().unwrap();
    let features = vec!["fence_gated".to_owned()];
    for row in fresh_rows(rows, "go_deploy_spec_sweep.json") {
        let slug = row["slug"].as_str().unwrap();
        let svc = LeadServiceMeta::from_catalog(catalog.get(slug).unwrap());
        assert_eq!(svc.keeps_identity(), row["keeps_identity"], "{slug}");
        assert_eq!(
            svc.per_device_keys(),
            strings(&row["per_device_keys"]),
            "{slug}"
        );
        assert_eq!(
            svc.stop_timeout,
            row["stop_timeout"].as_i64().unwrap(),
            "{slug}"
        );
        assert_eq!(svc.fence_gated, row["fence_gated"], "{slug}");
        let typed: BTreeMap<String, String> = svc
            .env_vars
            .iter()
            .map(|v| (v.key.clone(), "v".to_owned()))
            .collect();
        for (label, typed, arch) in [
            ("empty", BTreeMap::new(), "x86_64"),
            ("filled", typed, "aarch64"),
        ] {
            let got = build_deploy_spec(
                &svc,
                &SpecInput {
                    typed: &typed,
                    stored: &BTreeMap::new(),
                    local_hostname: "lead-host",
                    device_name: row["device_name"].as_str().unwrap(),
                    worker_arch: arch,
                    worker_features: &features,
                    worker_gpu_grants: Some(&grants),
                    custom_image: "",
                },
            );
            let want_err = row[format!("{label}_error")].as_str().unwrap();
            match got {
                Ok(spec) => {
                    assert!(want_err.is_empty(), "{slug} {label}: Go said {want_err:?}");
                    assert_eq!(
                        serde_json::to_value(&spec).unwrap(),
                        row[format!("{label}_spec")],
                        "{slug} {label}"
                    );
                }
                Err(err) => assert_eq!(err, want_err, "{slug} {label}"),
            }
        }
    }
}

/// m-a: Go `DeviceName` replaces each run of unsafe characters with one dash
/// (`client_spec.go:419-436`).
#[test]
fn ma_device_name_matches_go() {
    for row in vector("go_device_names.json").as_array().unwrap() {
        assert_eq!(
            device_name(
                row["Prefix"].as_str().unwrap(),
                row["ClientID"].as_str().unwrap(),
                row["WorkerID"].as_i64().unwrap()
            ),
            row["Name"].as_str().unwrap(),
            "{row}"
        );
    }
    // Go `strings.ToLower("İstanbul")` is "istanbul" (checked with Go 1.26), so the
    // prefix keeps its first letter instead of a dash.
    assert_eq!(
        device_name("İstanbul", "client-abc", 42),
        device_name("istanbul", "client-abc", 42)
    );
    assert!(device_name("İstanbul", "", 42).starts_with("istanbul-"));
}

/// M-B: Go `runtime.ArchFamily` and `ImageForArch` over the traffmonetizer entry Go
/// read (`internal/runtime/arch.go`).
#[test]
fn mb_arch_family_and_image_match_go() {
    let svc = LeadServiceMeta::from_catalog(fixture_catalog().get("traffmonetizer").unwrap());
    for row in vector("go_arch.json").as_array().unwrap() {
        let machine = row["Machine"].as_str().unwrap();
        assert_eq!(arch_family(machine), row["Family"], "{machine:?}");
        assert_eq!(image_for_arch(&svc, machine), row["Image"], "{machine:?}");
    }
}

/// M-C: Go `services.ValidateImage`, including the registry-port, tag-and-digest rows
/// from `zz_b19e_r6_vectors_test.go`.
#[test]
fn mc_validate_image_matches_go() {
    let mut rows = vector("go_validate_image.json").as_array().unwrap().clone();
    rows.extend(
        vector("go_validate_image_r6.json")
            .as_array()
            .unwrap()
            .clone(),
    );
    for row in &rows {
        let image = row["Image"].as_str().unwrap();
        assert_eq!(
            validate_image(image).is_ok(),
            row["OK"].as_bool().unwrap(),
            "{image:?}"
        );
    }
}

/// Go `upstream.ParseJoin` with a URL field (`join.go:119-136`, `zz_b19e_r6_vectors_test.go`):
/// the address kept keeps the host's case and an explicit default port, so the desktop
/// app's check of the published pairing sees the address it asked for.
#[test]
fn join_address_matches_go() {
    for row in vector("go_join_urls.json").as_array().unwrap() {
        let input = row["in"].as_str().unwrap();
        let got = parse_join("", input, "k");
        assert_eq!(
            got.is_ok(),
            row["ok"].as_bool().unwrap(),
            "{input:?}: {got:?}"
        );
        if let Ok(target) = got {
            assert_eq!(target.url, row["url"].as_str().unwrap(), "{input:?}");
        }
    }
}

/// M-D: Go `DeployTimeout` and `CommandTimeout` (`internal/workerapi/client.go:477-506`).
#[test]
fn md_timeouts_match_go() {
    for row in vector("go_timeouts.json").as_array().unwrap() {
        let stop = row["Stop"].as_i64().unwrap();
        let fence = row["Fence"].as_bool().unwrap();
        let secs = |v: &Value| Duration::from_secs_f64(v.as_f64().unwrap());
        assert_eq!(deploy_timeout(stop), secs(&row["DeploySecs"]), "{row}");
        for (cmd, want) in row["Command"].as_object().unwrap() {
            assert_eq!(command_timeout(cmd, stop, fence), secs(want), "{cmd} {row}");
        }
    }
}

/// M-E: Go `miners.ParseTargets` (`internal/miners/targets.go`).
#[test]
fn me_parse_targets_matches_go() {
    for row in vector("go_miner_targets.json").as_array().unwrap() {
        let (targets, errs) = parse_targets(row["Input"].as_str().unwrap());
        let want: Vec<Value> = row["Targets"].as_array().cloned().unwrap_or_default();
        let got: Vec<Value> = targets
            .iter()
            .map(|t| {
                serde_json::json!({"URL": t.url, "Protocol": t.protocol, "Host": t.host, "Port": t.port})
            })
            .collect();
        assert_eq!(got, want, "{row}");
        assert_eq!(errs, strings(&row["Errors"]), "{row}");
    }
}

fn same_numbers(got: &Value, want: &Value) -> bool {
    match (got, want) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|w| same_numbers(v, w)))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_numbers(x, y))
        }
        _ => got == want,
    }
}

/// M-E: Go `ParseAxeOS`/`ParseCGMiner` and `SanitizeRow` of the figures they give
/// (`internal/miners/parse.go`). The sanitized row's JSON is compared byte for byte.
#[test]
fn me_parse_and_sanitize_row_match_go() {
    for case in vector("go_miner_parse.json").as_array().unwrap() {
        let name = case["Name"].as_str().unwrap();
        let input = decode_object(case["Input"].to_string().as_bytes()).unwrap();
        let pools = (!case["Pools"].is_null())
            .then(|| decode_object(case["Pools"].to_string().as_bytes()).unwrap());
        let (proto, figures) = if name.starts_with("axeos") {
            ("axeos", parse_axeos(&input))
        } else {
            ("cgminer", parse_cgminer(&input, pools.as_ref()))
        };
        assert!(
            same_numbers(&Value::Object(figures.clone()), &case["Figures"]),
            "{name}: figures {figures:?} != {}",
            case["Figures"]
        );
        let mut row = Map::new();
        row.insert("target".into(), format!("{proto}://192.168.1.50").into());
        row.insert("protocol".into(), proto.into());
        row.insert("ok".into(), true.into());
        row.insert("read_at".into(), "2026-12-17T10:00:00+00:00".into());
        row.extend(figures);
        let device = sanitize_row(&row).unwrap();
        assert_eq!(
            serde_json::to_string(&device).unwrap(),
            serde_json::to_string(&case["Row"]).unwrap(),
            "{name}"
        );
    }
}

/// M-E: Go `SanitizeSnapshot` over raw heartbeat bytes, including the 626b6290 Rust
/// shape (dropped to no devices), bounds, failed rows, BOM and trailing garbage.
#[test]
fn me_sanitize_snapshot_matches_go() {
    for case in vector("go_miner_snapshots.json").as_array().unwrap() {
        let name = case["Name"].as_str().unwrap();
        let got = sanitize_snapshot_bytes(case["Input"].as_str().unwrap().as_bytes());
        match &case["Output"] {
            Value::Null => assert!(got.is_none(), "{name}: {got:?}"),
            want => assert_eq!(
                serde_json::to_string(&got.unwrap()).unwrap(),
                serde_json::to_string(want).unwrap(),
                "{name}"
            ),
        }
    }
}

/// M-E: Go `pyISO`, Python's `isoformat` of a UTC time.
#[test]
fn me_py_iso_matches_go() {
    for row in vector("go_miner_time.json").as_array().unwrap() {
        let t = chrono::DateTime::from_timestamp(
            row["Unix"].as_i64().unwrap(),
            row["Nanos"].as_u64().unwrap() as u32,
        )
        .unwrap();
        assert_eq!(py_iso(t), row["Out"].as_str().unwrap());
    }
}

/// m-e: the heartbeat body matches Go `upstream.Payload` byte for byte, minimal and full
/// (`internal/upstream/upstream.go:50-153`): `url`, counters, `proxied` and `gpu_grants`
/// are sent as Go sends them, and `os`/`arch` use Go's names.
#[test]
fn me_heartbeat_payload_matches_go() {
    use cashpilot_desktop_fleet::{
        HeartbeatContainer, HeartbeatPayload, HeartbeatProxied, HeartbeatSystemInfo, MinerSnapshot,
        go_arch, go_os,
    };
    let want = vector("go_heartbeat.json");
    let minimal = HeartbeatPayload {
        name: "my-mac".into(),
        client_id: "cid-1".into(),
        system_info: HeartbeatSystemInfo {
            os: go_os("macos").into(),
            arch: go_arch("aarch64").into(),
            hostname: "my-mac".into(),
            device_type: "desktop".into(),
            ..HeartbeatSystemInfo::default()
        },
        ..HeartbeatPayload::default()
    };
    assert_eq!(
        serde_json::to_string(&minimal).unwrap(),
        serde_json::to_string(&want["minimal"]).unwrap()
    );

    let full = HeartbeatPayload {
        name: "my-mac".into(),
        url: "http://192.168.1.5:8086".into(),
        client_id: "cid-1".into(),
        containers: vec![
            HeartbeatContainer {
                slug: "honeygain".into(),
                status: "running".into(),
                container_id: "aaaaaaaaaaaa".into(),
                instance: 1,
                cpu_percent: Some(1.5),
                net_rx_bytes: Some(4200),
                ..HeartbeatContainer::default()
            },
            HeartbeatContainer {
                slug: "earnapp".into(),
                instance: 2,
                ..HeartbeatContainer::default()
            },
        ],
        system_info: HeartbeatSystemInfo {
            os: go_os("windows").into(),
            arch: go_arch("x86_64").into(),
            hostname: "my-mac".into(),
            device_type: "desktop".into(),
            version: "2.4.0".into(),
            egress_ip: "1.1.1.1".into(),
            proxied: Some(vec![HeartbeatProxied {
                slug: "repocket".into(),
                name: "Repocket".into(),
                status: "running".into(),
                net_tx_bytes: Some(4200),
                exit_ip: "2.2.2.2".into(),
                ..HeartbeatProxied::default()
            }]),
            containers_listed: Some(true),
            gpu_grants: Some(
                serde_json::json!({"salad": {"vendor": "nvidia", "count": 1, "rocm": false}}),
            ),
            earner_secrets: Some("env".into()),
            features: vec!["miner_read".into()],
            miners: Some(
                serde_json::to_value(MinerSnapshot {
                    read_at: Some("2026-12-17T10:00:00+00:00".into()),
                    ..MinerSnapshot::default()
                })
                .unwrap(),
            ),
        },
        ..HeartbeatPayload::default()
    };
    assert_eq!(
        serde_json::to_string(&full).unwrap(),
        serde_json::to_string(&want["full"]).unwrap()
    );
}

/// N-1: the `/api/health` body check decides as Go's `otherProcessServes` does
/// (worker_api.go:309-316, `zz_b19e_r4_vectors_test.go`): the first JSON value of at
/// most 4096 bytes, `encoding/json`'s key and type rules, and a constant-time compare.
#[test]
fn n1_health_body_check_matches_go() {
    use base64::Engine;
    let v = vector("go_r4_limits.json");
    let want = v["want"].as_str().unwrap();
    let cases = v["health"].as_array().unwrap();
    assert!(cases.len() >= 20);
    for case in cases {
        let body = base64::engine::general_purpose::STANDARD
            .decode(case["body_b64"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            cashpilot_desktop_fleet::health_body_matches(&body, want),
            case["accepted"].as_bool().unwrap(),
            "{}",
            case["name"]
        );
    }
    assert_eq!(cashpilot_desktop_fleet::HEALTH_PROBE_MAX_BODY, 4096);
}
