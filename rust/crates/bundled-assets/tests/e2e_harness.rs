use std::{
    fs,
    path::{Path, PathBuf},
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[test]
fn e2e_provider_proof_harness_is_well_formed_safe_and_marks_part3_pending() {
    let root = repo_root();
    let e2e_path = root.join("rust/packaging/docker/e2e-provider-proof.sh");
    let smoke_path = root.join("rust/packaging/docker/smoke.sh");
    let helper_path = root.join("rust/packaging/docker/verify-server-assets.sh");
    let e2e = fs::read_to_string(&e2e_path).unwrap();
    let smoke = fs::read_to_string(&smoke_path).unwrap();
    let helper = fs::read_to_string(&helper_path).unwrap();

    for (name, content) in [
        ("e2e-provider-proof.sh", &e2e),
        ("smoke.sh", &smoke),
        ("verify-server-assets.sh", &helper),
    ] {
        assert!(
            !content.contains("docker volume prune") && !content.contains("docker system prune"),
            "{name} must never run docker volume/system prune"
        );
    }

    // Asset verification must live in one shared helper sourced by both scripts.
    for expected in [
        "/app/services/_ratings.yml",
        "/app/app/themes.json",
        "/app/app/i18n/en.json",
        "/app/app/static/favicon.svg",
        "/app/web/dist-csr/index.html",
        "/app/web/dist-hydrate/index.html",
        "unset CARGO_MANIFEST_DIR",
    ] {
        assert!(
            helper.contains(expected),
            "verify-server-assets.sh missing required check: {expected}"
        );
        assert!(
            !e2e.contains(expected),
            "e2e-provider-proof.sh must not duplicate asset check {expected}"
        );
        assert!(
            !smoke.contains(expected),
            "smoke.sh must not duplicate asset check {expected}"
        );
    }
    assert!(smoke.contains("verify-server-assets.sh") && smoke.contains("verify_server_assets "));
    assert!(e2e.contains("verify-server-assets.sh") && e2e.contains("verify_server_assets "));

    // Blocker 1 safety invariants on a shared Docker daemon.
    assert!(
        !e2e.contains("$$"),
        "e2e-provider-proof.sh must derive run_id from mktemp -d, never $$"
    );
    assert!(
        !e2e.contains("--name "),
        "e2e-provider-proof.sh must use --cidfile and --label, never --name"
    );
    for expected in [
        "mktemp -d",
        "--cidfile",
        "--label \"$run_label\"",
        "volume inspect",
        "vol_created=1",
        "net_created=1",
        "if [[ $net_created -eq 1 ]]",
        "if [[ $vol_created -eq 1 ]]",
        "policy.digest",
        "PHASE1_OK",
        "PENDING_PART3",
        "E2E_REQUIRE_PART3",
        "1|true)",
    ] {
        assert!(
            e2e.contains(expected),
            "e2e-provider-proof.sh missing required safety check/marker: {expected}"
        );
    }

    #[cfg(unix)]
    {
        for script in [&e2e_path, &smoke_path, &helper_path] {
            let status = std::process::Command::new("bash")
                .arg("-n")
                .arg(script)
                .status()
                .expect("run bash -n");
            assert!(status.success(), "bash -n failed for {}", script.display());
        }

        // E2E_REQUIRE_PART3 must fail closed (exit 2) on invalid values.
        for bad in ["", "yes", "2", "TRUE", "ture"] {
            let output = std::process::Command::new("bash")
                .arg(&e2e_path)
                .env("E2E_REQUIRE_PART3", bad)
                .output()
                .expect("run e2e-provider-proof.sh with bad E2E_REQUIRE_PART3");
            assert_eq!(
                output.status.code(),
                Some(2),
                "expected exit 2 for E2E_REQUIRE_PART3={bad:?}, got {:?}",
                output.status.code()
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("invalid E2E_REQUIRE_PART3"),
                "expected invalid E2E_REQUIRE_PART3 message for {bad:?}, got: {stderr}"
            );
        }
    }
}
