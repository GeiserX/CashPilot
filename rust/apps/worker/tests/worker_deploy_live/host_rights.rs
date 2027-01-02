//! What a deploy may reach on the host: the GPU the catalogue grants, and the folders and
//! runtimes the Docker socket proxy lets through.

use super::*;
use cashpilot_catalog::Catalog;
use cashpilot_worker::gpu::{GpuGrant, HostGpus, VendorInfo, docker_kwargs, failure_hint};

const MINER: &str = "kryptex-ergo";
const NO_DRIVER: &str = r#"could not select device driver "nvidia" with capabilities: [[gpu]]"#;

struct TestBox {
    docker: Arc<Mutex<FakeDockerState>>,
    router: Router,
    dir: tempfile::TempDir,
    _server: tokio::task::JoinHandle<()>,
}

/// A worker on a machine with one NVIDIA card. `old` runs already.
async fn worker(old: Option<&str>, configure: impl FnOnce(&mut WorkerState)) -> TestBox {
    let dir = tempfile::tempdir().unwrap();
    let mut fake = FakeDockerState::new();
    fake.images.insert(
        miner_image(),
        json!({"Id": "sha256:miner", "Config": {"Entrypoint": ["/miner"], "Cmd": []}}),
    );
    if let Some(slug) = old {
        fake.add_container(
            "old",
            &format!("cashpilot-{slug}"),
            slug,
            "running",
            json!([]),
        );
    }
    let docker = Arc::new(Mutex::new(fake));
    let (client, server) = spawn_fake_docker(docker.clone()).await;
    let mut state = Arc::try_unwrap(make_worker_state(client, dir.path()))
        .ok()
        .unwrap();
    state.gpu_sysfs_root = dir.path().join("sys");
    state.gpu_osrelease_path = dir.path().join("osrelease");
    std::fs::write(&state.gpu_osrelease_path, "6.12.54-Unraid\n").unwrap();
    card(dir.path(), "0x10de");
    configure(&mut state);
    TestBox {
        router: build_worker_router_with_state(Arc::new(state)),
        docker,
        dir,
        _server: server,
    }
}

/// The machine's only display card is of this vendor, with one render node.
fn card(dir: &std::path::Path, vendor: &str) {
    for (folder, file, text) in [
        ("sys/bus/pci/devices/0000_01_00.0", "class", "0x030000"),
        ("sys/bus/pci/devices/0000_01_00.0", "vendor", vendor),
        ("sys/class/drm/renderD128/device", "vendor", vendor),
    ] {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
        std::fs::write(dir.join(folder).join(file), format!("{text}\n")).unwrap();
    }
}

fn miner_image() -> String {
    let catalog = cashpilot_worker::state::bundled_catalog();
    let image = &catalog.get(MINER).unwrap().data()["docker"]["image"];
    image.as_str().unwrap().to_owned()
}

impl TestBox {
    async fn deploy(&self, slug: &str, body: Value) -> (StatusCode, String) {
        let path = format!("/api/containers/{slug}/deploy-checked");
        let (status, body) = post_deploy(&self.router, &path, body).await;
        let text = body["detail"].as_str().map(str::to_owned);
        (status, text.unwrap_or_else(|| body.to_string()))
    }

    fn created(&self, slug: &str) -> Value {
        self.docker.lock().unwrap().create_bodies[&format!("cashpilot-{slug}")].clone()
    }

    /// Nothing was pulled, created, stopped, renamed or removed.
    fn untouched(&self) -> bool {
        let fake = self.docker.lock().unwrap();
        fake.calls.iter().all(|(method, _)| method == "GET")
    }
}

fn stamped(created: &Value) -> bool {
    let env = created["Env"].as_array().unwrap();
    env.contains(&json!("NVIDIA_VISIBLE_DEVICES=void"))
}

fn grant(vendor: &str, all: bool, rocm: bool) -> GpuGrant {
    GpuGrant {
        vendor: vendor.into(),
        count_all: all,
        rocm,
    }
}

fn host(vendors: &[(&str, &[u32])], kfd: bool) -> HostGpus {
    let vendors = vendors.iter().map(|(vendor, nodes)| {
        let info = VendorInfo {
            pci: 1,
            render_nodes: nodes
                .iter()
                .map(|n| format!("/dev/dri/renderD{n}"))
                .collect(),
        };
        (vendor.to_string(), info)
    });
    HostGpus {
        conclusive: true,
        vendors: vendors.collect(),
        kfd,
        ..Default::default()
    }
}

#[test]
fn an_nvidia_grant_asks_docker_for_one_card_or_for_all() {
    let unknown = HostGpus::default();
    for (all, count) in [(false, 1), (true, -1)] {
        // A read that says nothing (WSL) does not stop it: Docker answers at the start.
        for machine in [&host(&[("nvidia", &[])], false), &unknown] {
            let got = docker_kwargs(Some(&grant("nvidia", all, false)), machine).unwrap();
            assert_eq!(
                got.device_requests,
                [json!({"Driver": "nvidia", "Count": count, "DeviceIDs": [],
                    "Capabilities": [["gpu"]], "Options": {}})]
            );
            assert!(got.devices.is_empty());
        }
    }
    let none = docker_kwargs(None, &host(&[("nvidia", &[])], false)).unwrap();
    assert!(none.device_requests.is_empty() && none.devices.is_empty());
}

/// Another vendor's node, or one past renderD135, never reaches the container.
#[test]
fn an_amd_or_intel_grant_gets_its_own_render_nodes_only() {
    let mixed = host(&[("intel", &[128, 130]), ("amd", &[129, 135, 136])], true);
    for (wanted, nodes) in [
        (grant("amd", false, false), &["/dev/dri/renderD129"][..]),
        (
            grant("amd", true, false),
            &["/dev/dri/renderD129", "/dev/dri/renderD135"][..],
        ),
        (
            grant("amd", false, true),
            &["/dev/dri/renderD129", "/dev/kfd"][..],
        ),
        (grant("intel", false, false), &["/dev/dri/renderD128"][..]),
    ] {
        let got = docker_kwargs(Some(&wanted), &mixed).unwrap();
        let nodes: Vec<String> = nodes.iter().map(|n| format!("{n}:{n}:rwm")).collect();
        assert_eq!(got.devices, nodes, "{wanted:?}");
        assert!(got.device_requests.is_empty());
    }
}

#[test]
fn a_gpu_the_machine_cannot_give_is_refused_with_the_reason() {
    let wsl = HostGpus {
        reason: Some("this is WSL".into()),
        ..Default::default()
    };
    for (wanted, machine, says) in [
        (
            grant("amd", false, false),
            host(&[("intel", &[128])], false),
            "no AMD GPU CashPilotClub can pass in (it sees: Intel)",
        ),
        (
            grant("nvidia", false, false),
            host(&[], false),
            "(it sees: no GPU)",
        ),
        (
            grant("intel", false, false),
            host(&[("intel", &[136])], false),
            "renderD128 to renderD135",
        ),
        (
            grant("amd", false, true),
            host(&[("amd", &[128])], false),
            "has no /dev/kfd",
        ),
        (grant("intel", false, false), wsl, "this is WSL"),
    ] {
        let why = docker_kwargs(Some(&wanted), &machine).unwrap_err();
        assert!(why.contains(says), "expected {says:?}: {why}");
    }
}

#[test]
fn each_gpu_error_docker_gives_gets_its_remedy() {
    let gone = |node: &str| {
        format!(
            "error gathering device information while adding custom device \"{node}\": \
             no such file or directory"
        )
    };
    for (error, says) in [
        (NO_DRIVER.to_owned(), "NVIDIA Container Toolkit"),
        (
            "failed to discover GPU vendor from CDI: no known GPU vendor found".into(),
            "nvidia-ctk runtime configure",
        ),
        (gone("/dev/dri/renderD128"), "render node is gone"),
        (gone("/dev/kfd"), "ROCm driver"),
    ] {
        assert!(failure_hint(&error).contains(says), "{error}");
    }
    for other in ["port is already allocated".to_owned(), gone("/dev/ttyUSB0")] {
        assert_eq!(failure_hint(&other), "");
    }
}

#[tokio::test]
async fn only_the_miner_that_has_the_grant_is_created_with_the_gpu() {
    let b = worker(None, |_| {}).await;
    let (status, text) = b.deploy(MINER, json!({"image": miner_image()})).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let miner = b.created(MINER);
    let request = &miner["HostConfig"]["DeviceRequests"][0];
    assert_eq!(
        (&request["Driver"], &request["Count"]),
        (&json!("nvidia"), &json!(1))
    );
    assert!(!stamped(&miner));

    for slug in ["honeygain", "custom-kryptex-ergo"] {
        let image = json!({"image": "honeygain/honeygain:latest"});
        let (status, text) = b.deploy(slug, image).await;
        assert_eq!(status, StatusCode::OK, "{slug}: {text}");
        let created = b.created(slug);
        assert!(created["HostConfig"]["DeviceRequests"].is_null(), "{slug}");
        assert!(stamped(&created), "{slug}");
    }
}

#[tokio::test]
async fn a_second_copy_or_another_image_gets_no_gpu() {
    let b = worker(Some(MINER), |_| {}).await;
    for (body, code, says) in [
        (
            json!({"image": miner_image(), "instance": 2}),
            StatusCode::BAD_REQUEST,
            "can run only one copy",
        ),
        (
            json!({"image": "example/other:1"}),
            StatusCode::FORBIDDEN,
            "only the image this worker's catalog pins",
        ),
    ] {
        let (status, text) = b.deploy(MINER, body).await;
        assert_eq!(status, code, "{text}");
        assert!(text.contains(says), "{text}");
    }
    assert!(b.untouched());
}

#[tokio::test]
async fn a_proxied_copy_gets_no_gpu_and_no_host_device() {
    let b = worker(None, |_| {}).await;
    for (slug, earner, says) in [
        (
            MINER,
            json!({"image": miner_image()}),
            "A proxied copy gets no GPU",
        ),
        (
            "honeygain",
            json!({"image": "honeygain/honeygain:latest", "devices": ["/dev/ttyUSB0:/dev/ttyUSB0:rw"]}),
            "A proxied copy gets no host devices but /dev/net/tun",
        ),
    ] {
        let body = json!({"earner": earner, "acknowledged": ["account_risk", "tun_device"],
            "proxy": {"kind": "socks5", "host": "1.2.3.4", "port": 1080}});
        let path = format!("/api/proxied/{slug}/7/deploy");
        let (status, body) = post_deploy(&b.router, &path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["detail"], says);
    }
    assert!(b.untouched());
}

#[cfg_attr(
    not(target_os = "linux"),
    ignore = "the cards are read from Linux files"
)]
#[tokio::test]
async fn a_machine_without_the_card_is_refused_before_the_pull() {
    let b = worker(Some(MINER), |_| {}).await;
    card(b.dir.path(), "0x8086");
    let (status, text) = b
        .deploy(
            MINER,
            json!({"image": miner_image(), "expected_container": "old"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(text.contains("no NVIDIA GPU"), "{text}");
    assert!(text.contains("it sees: Intel"), "{text}");
    assert!(text.contains("Nothing was deployed"), "{text}");
    assert!(b.untouched());
}

/// The catalogue has no Intel service yet, so this one is the miner with another vendor.
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "the cards are read from Linux files"
)]
#[tokio::test]
async fn an_intel_grant_adds_its_render_node_to_the_container() {
    let changed: Vec<(std::path::PathBuf, Vec<u8>)> = cashpilot_bundled_assets::service_entries()
        .map(|(path, bytes)| {
            let mut text = String::from_utf8(bytes.to_vec()).unwrap();
            if path.ends_with("kryptex-ergo.yml") {
                text = text.replace("vendor: nvidia", "vendor: intel");
            }
            (path.into(), text.into_bytes())
        })
        .collect();
    let entries = changed
        .iter()
        .map(|(path, bytes)| (path.clone(), bytes.as_slice()));
    let catalog = Catalog::load_entries(entries, cashpilot_bundled_assets::ratings_yml()).unwrap();
    let b = worker(None, |state| state.catalog = Arc::new(catalog)).await;
    card(b.dir.path(), "0x8086");
    let (status, text) = b.deploy(MINER, json!({"image": miner_image()})).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let created = b.created(MINER);
    assert_eq!(
        created["HostConfig"]["Devices"],
        json!([{"PathOnHost": "/dev/dri/renderD128", "PathInContainer": "/dev/dri/renderD128",
            "CgroupPermissions": "rwm"}])
    );
    assert!(created["HostConfig"]["DeviceRequests"].is_null());
    assert!(stamped(&created), "it holds no NVIDIA card");
}

#[tokio::test]
async fn a_miner_docker_cannot_start_says_how_to_fix_it_and_the_old_one_runs_again() {
    let b = worker(Some(MINER), |_| {}).await;
    let fault = (409, NO_DRIVER.to_owned());
    b.docker
        .lock()
        .unwrap()
        .faults
        .insert("start".into(), fault);
    let (status, text) = b
        .deploy(
            MINER,
            json!({"image": miner_image(), "expected_container": "old"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(text.contains("NVIDIA Container Toolkit"), "{text}");
    let fake = b.docker.lock().unwrap();
    assert_eq!(fake.containers["old"]["State"]["Status"], "running");
}

#[tokio::test]
async fn what_the_socket_proxy_refuses_is_passed_on_with_its_reason() {
    let refused = "request denied by sockguard policy: bind mount source \"/srv/x\" is not listed";
    for (code, message, status, says) in [
        (
            403,
            refused,
            StatusCode::FORBIDDEN,
            &[
                "The Docker socket proxy refused this",
                "/srv/x",
                "CASHPILOT_PROXY_BIND_MOUNTS",
            ][..],
        ),
        // Docker's own refusals keep their own words.
        (
            403,
            "forbidden by an authz plugin",
            StatusCode::CONFLICT,
            &["Docker refused the container", "authz plugin"][..],
        ),
    ] {
        let b = worker(Some("honeygain"), |_| {}).await;
        let fault = (code, message.to_owned());
        b.docker
            .lock()
            .unwrap()
            .faults
            .insert("create_container".into(), fault);
        let body = json!({"image": "honeygain/honeygain:latest", "expected_container": "old"});
        let (got, text) = b.deploy("honeygain", body).await;
        assert_eq!(got, status, "{text}");
        for part in says {
            assert!(text.contains(part), "expected {part:?}: {text}");
        }
        let fake = b.docker.lock().unwrap();
        assert_eq!(fake.containers["old"]["State"]["Status"], "running");
    }
}

async fn behind_the_proxy(listed: &str, source: &str) -> (TestBox, StatusCode, String) {
    let b = worker(Some("honeygain"), |state| {
        state.docker_proxied = true;
        state.proxy_bind_mounts_env = listed.into();
    })
    .await;
    let (status, text) = b
        .deploy(
            "honeygain",
            json!({"image": "honeygain/honeygain:latest", "expected_container": "old",
                "volumes": {source: {"bind": "/d", "mode": "rw"}}}),
        )
        .await;
    (b, status, text)
}

/// The kernel follows `link/..` through the link, and the proxy compares the text as written.
#[tokio::test]
async fn behind_the_proxy_only_a_listed_path_as_written_is_bound() {
    let listed = "/storage/storj,/storage/data/";
    for source in ["/storage/storj", "/storage/storj/", "/storage/data"] {
        let (_, status, text) = behind_the_proxy(listed, source).await;
        assert_eq!(status, StatusCode::OK, "{source}: {text}");
    }
    for (source, says) in [
        ("/storage/storj/link/..", "Write it as /storage/storj"),
        ("/storage/storj/../storj", "Write it as /storage/storj"),
        ("/storage/data/x/../../data", "Write it as /storage/data"),
        ("//storage/storj", "Write it as /storage/storj"),
        ("/storage/./storj", "Write it as /storage/storj"),
        ("/storage//storj", "Write it as /storage/storj"),
        ("/storage/storjx", "add /storage/storjx to"),
        ("/storage/storj/a/b", "take /storage/storj out"),
    ] {
        let (b, status, text) = behind_the_proxy(listed, source).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{source}: {text}");
        assert!(text.contains(says), "{source}: {text}");
        assert!(b.untouched(), "{source}");
    }
}

/// A container with the outer folder could put a link where the inner one is.
#[tokio::test]
async fn a_listed_folder_with_another_listed_one_inside_is_not_bound() {
    let listed = "/storage/storj,/storage/storj/data,/storage/other";
    for source in ["/storage/storj", "/storage/storj/data"] {
        let (b, status, text) = behind_the_proxy(listed, source).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{source}: {text}");
        assert!(
            text.contains("/storage/storj and /storage/storj/data are both"),
            "{text}"
        );
        assert!(b.untouched());
    }
    let (_, status, text) = behind_the_proxy(listed, "/storage/other").await;
    assert_eq!(status, StatusCode::OK, "{text}");
}

#[tokio::test]
async fn an_entry_that_is_padded_relative_or_untidy_opens_nothing() {
    for listed in [
        " /storage/storj",
        "/storage/storj ",
        "storage/storj",
        "/storage/x/../storj",
    ] {
        let (b, status, text) = behind_the_proxy(listed, "/storage/storj").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{listed:?}: {text}");
        assert!(b.untouched());
    }
}

#[tokio::test]
async fn a_runtime_the_proxy_does_not_allow_leaves_the_service_running() {
    for runtime in ["crun", "nvidia", "io.containerd.runc.v2"] {
        let b = worker(Some("honeygain"), |state| {
            state.docker_proxied = true;
            state.container_runtime = Some(runtime.into());
        })
        .await;
        let body = json!({"image": "honeygain/honeygain:latest", "expected_container": "old"});
        let (status, text) = b.deploy("honeygain", body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{text}");
        assert!(text.contains(runtime), "{text}");
        assert!(
            text.contains("the Docker socket proxy allows only"),
            "{text}"
        );
        assert!(b.untouched());
    }
    let shared = cashpilot_socket_policy::ALLOWED_RUNTIMES;
    assert_eq!(cashpilot_worker::layers::PROXY_ALLOWED_RUNTIMES, shared);
}

#[tokio::test]
async fn a_runtime_choice_that_does_not_exist_is_refused() {
    let b = worker(Some("honeygain"), |_| {}).await;
    let body = json!({"image": "honeygain/honeygain:latest", "runtime_choice": "kata"});
    let (status, text) = b.deploy("honeygain", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(
        text.contains("kata") && text.contains("runc, gvisor"),
        "{text}"
    );
    assert!(b.untouched());
}

/// A worker moved to the proxy that can still open the raw socket is not confined by it.
#[cfg(unix)]
#[tokio::test]
async fn a_raw_socket_beside_the_proxy_is_reported_when_the_worker_can_write_to_it() {
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("docker.sock");
    let socket = UnixListener::bind(&path).unwrap();
    let root = std::os::unix::net::UnixStream::connect(&path).is_ok() && {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::os::unix::net::UnixStream::connect(&path).is_ok()
    };
    let plain = dir.path().join("plain");
    std::fs::write(&plain, "").unwrap();
    for (proxied, place, mode, says) in [
        (true, &path, 0o600, "proxy_and_socket"),
        // A connection needs the right to write, not to read.
        (true, &path, 0o200, "proxy_and_socket"),
        // Home Assistant always has the socket there, for a group the worker is not in.
        (
            true,
            &path,
            0o000,
            if root { "proxy_and_socket" } else { "proxy" },
        ),
        (true, &plain, 0o600, "proxy"),
        (true, &dir.path().join("absent"), 0, "proxy"),
        (false, &path, 0o600, "socket"),
    ] {
        if place.exists() {
            std::fs::set_permissions(place, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let b = worker(None, |state| {
            state.docker_proxied = proxied;
            state.raw_socket = place.clone();
        })
        .await;
        let request = Request::get("/api/update/info")
            .header(header::AUTHORIZATION, "Bearer worker-own-key-test")
            .body(Body::empty())
            .unwrap();
        let answer = b.router.clone().oneshot(request).await.unwrap();
        let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .unwrap();
        let info: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(info["docker_access"], says, "{place:?} {mode:o}");
    }
    drop(socket);
}
