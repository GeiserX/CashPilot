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
}

/// The window, its build script and every workflow that packs it use one folder. A
/// workflow that fills another one would pack an old or an empty window.
#[test]
fn every_desktop_build_embeds_the_folder_of_the_screens() {
    let root = repo_root();
    // Git writes CRLF on Windows.
    let read = |path: &str| {
        let text = fs::read_to_string(root.join(path)).unwrap();
        text.replace('\r', "")
    };
    let tauri_conf: Value =
        serde_json::from_str(&read("rust/apps/desktop/tauri.conf.json")).unwrap();
    assert_eq!(tauri_conf["build"]["frontendDist"], "frontend/dist");
    assert!(
        read("rust/apps/desktop/build.rs").contains("cargo:rerun-if-changed=frontend/dist\""),
        "build.rs must build again when the screens change"
    );

    for name in ["rust-desktop.yml", "desktop-build.yml"] {
        let workflow = read(&format!(".github/workflows/{name}"));
        let has = |wanted: &str| workflow.lines().any(|line| line.trim() == wanted);
        for wanted in [
            "npm run build",
            "path: rust/apps/desktop/frontend/dist/",
            "path: rust/apps/desktop/frontend/dist",
        ] {
            assert!(has(wanted), "{name}: {wanted}");
        }
    }
    let workflow = read(".github/workflows/rust.yml");
    let (_, job) = workflow.split_once("\n  desktop:\n").unwrap();
    let screens = job.find("npm run build").expect("rust.yml: the screens");
    let window = job.find("-p cashpilot-desktop --features gui").unwrap();
    assert!(
        screens < window,
        "rust.yml builds the screens before the window"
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
