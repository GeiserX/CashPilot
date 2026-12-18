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
    let e2e = fs::read_to_string(&e2e_path).unwrap();
    let smoke = fs::read_to_string(&smoke_path).unwrap();

    for (name, content) in [("e2e-provider-proof.sh", &e2e), ("smoke.sh", &smoke)] {
        assert!(
            !content.contains("docker volume prune") && !content.contains("docker system prune"),
            "{name} must never run docker volume/system prune"
        );
    }

    for expected in [
        "/app/services/_ratings.yml",
        "/app/app/themes.json",
        "/app/app/i18n/en.json",
        "/app/app/static/favicon.svg",
        "/app/web/dist-csr/index.html",
        "/app/web/dist-hydrate/index.html",
        "unset CARGO_MANIFEST_DIR",
        "policy.digest",
        "PHASE1_OK",
        "PENDING_PART3",
        "E2E_REQUIRE_PART3",
    ] {
        assert!(
            e2e.contains(expected),
            "e2e-provider-proof.sh missing required check/marker: {expected}"
        );
    }

    #[cfg(unix)]
    {
        for script in [&e2e_path, &smoke_path] {
            let status = std::process::Command::new("bash")
                .arg("-n")
                .arg(script)
                .status()
                .expect("run bash -n");
            assert!(status.success(), "bash -n failed for {}", script.display());
        }
    }
}
