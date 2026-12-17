//! Fixed vectors produced by running Go CashPilot-Desktop `25918aa` over the real catalog
//! at the repo root (`tests/vectors/gen/zz_b19e_r3_vectors_test.go`, run with
//! `CP_REPO=<repo> go test ./internal/zzvectors/`). No expected value here is computed
//! by the Rust code under test.

use cashpilot_desktop_fleet::catalog_spec::image_for_arch;
use cashpilot_desktop_fleet::{
    LeadServiceMeta, SpecInput, arch_family, build_deploy_spec, command_timeout, decode_object,
    deploy_timeout, device_name, parse_axeos, parse_cgminer, parse_targets, py_iso, sanitize_row,
    sanitize_snapshot_bytes, validate_image,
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
    let catalog = catalog();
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

/// M-C: every service in the real catalog, with nothing typed (x86_64) and with every
/// declared key typed "v" (aarch64), plus Go's `KeepsIdentity`, `PerDeviceKeys`,
/// stop timeout and fence flag for it.
#[test]
fn mc_build_deploy_spec_matches_go_over_the_whole_catalog() {
    let catalog = catalog();
    let grants: BTreeMap<String, Value> =
        serde_json::from_value(vector("go_gpu_grants.json")).unwrap();
    let rows = vector("go_deploy_spec_sweep.json");
    let rows = rows.as_array().unwrap();
    assert_eq!(
        rows.len(),
        catalog.services().len(),
        "Go saw the same catalog"
    );
    let features = vec!["fence_gated".to_owned()];
    for row in rows {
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
}

/// M-B: Go `runtime.ArchFamily` and `ImageForArch` over the real traffmonetizer entry
/// (`internal/runtime/arch.go`).
#[test]
fn mb_arch_family_and_image_match_go() {
    let svc = LeadServiceMeta::from_catalog(catalog().get("traffmonetizer").unwrap());
    for row in vector("go_arch.json").as_array().unwrap() {
        let machine = row["Machine"].as_str().unwrap();
        assert_eq!(arch_family(machine), row["Family"], "{machine:?}");
        assert_eq!(image_for_arch(&svc, machine), row["Image"], "{machine:?}");
    }
}

/// M-C: Go `services.ValidateImage`.
#[test]
fn mc_validate_image_matches_go() {
    for row in vector("go_validate_image.json").as_array().unwrap() {
        let image = row["Image"].as_str().unwrap();
        assert_eq!(
            validate_image(image).is_ok(),
            row["OK"].as_bool().unwrap(),
            "{image:?}"
        );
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
    // The generating host was darwin/arm64 to Go, macos/aarch64 to Rust.
    assert_eq!(go_os("macos"), want["host"]["GOOS"]);
    assert_eq!(go_arch("aarch64"), want["host"]["GOARCH"]);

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
