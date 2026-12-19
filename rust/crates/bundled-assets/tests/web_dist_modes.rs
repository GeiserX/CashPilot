use serde_json::Value;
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
fn web_build_script_uses_distinct_dist_directory_per_mode() {
    let root = repo_root();
    let script = fs::read_to_string(root.join("rust/apps/web/build.sh")).unwrap();
    assert!(
        script.contains("csr) out=apps/web/dist-csr ;;"),
        "csr mode must write to apps/web/dist-csr"
    );
    assert!(
        script.contains("hydrate) out=apps/web/dist-hydrate ;;"),
        "hydrate mode must write to apps/web/dist-hydrate"
    );
    assert!(
        script.contains("desktop) out=apps/web/dist-desktop ;;"),
        "desktop mode must write to apps/web/dist-desktop"
    );
    assert!(
        !script.contains("csr|desktop)"),
        "csr and desktop modes must never share one dist directory"
    );

    let tauri_conf: Value = serde_json::from_str(
        &fs::read_to_string(root.join("rust/apps/desktop/tauri.conf.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(tauri_conf["build"]["frontendDist"], "../web/dist-desktop");

    let desktop_build = fs::read_to_string(root.join("rust/apps/desktop/build.rs")).unwrap();
    assert!(
        desktop_build.contains("cargo:rerun-if-changed=../web/dist-desktop"),
        "desktop build.rs must track ../web/dist-desktop"
    );

    let desktop_workflow =
        fs::read_to_string(root.join(".github/workflows/rust-desktop.yml")).unwrap();
    assert!(
        desktop_workflow
            .lines()
            .any(|line| line.trim() == "path: rust/apps/web/dist-desktop/")
    );
    assert!(
        desktop_workflow
            .lines()
            .any(|line| line.trim() == "path: rust/apps/web/dist-desktop")
    );
}

#[test]
fn server_dockerfile_packages_all_runtime_assets_and_web_dists() {
    let root = repo_root();
    let dockerfile = fs::read_to_string(root.join("rust/packaging/docker/Dockerfile")).unwrap();
    for expected in [
        "COPY services /app/services",
        "COPY app/i18n /app/app/i18n",
        "COPY app/themes.json /app/app/themes.json",
        "COPY app/static /app/app/static",
        "COPY web/dist-csr /app/web/dist-csr",
        "COPY web/dist-hydrate /app/web/dist-hydrate",
    ] {
        assert!(
            dockerfile.contains(expected),
            "server Dockerfile missing expected asset copy: {expected}"
        );
    }
}
