//! The Mysterium node behind the fence: what the guard stops, what it never starts, what a Stop
//! leaves on record, and what a failed redeploy does with the old node.

use super::*;

const NODE: &str = "cashpilot-mysterium";
const MINE: &str = "0x1111111111111111111111111111111111111111";
const OTHER: &str = "0x2222222222222222222222222222222222222222";
/// Docker's answer when another program holds a port the node publishes.
const PORT_TAKEN: &str = "failed to bind host port 0.0.0.0:56033/udp: address already in use";

fn says(id: &str) -> (i64, String) {
    (0, format!(r#"{{"id":"{id}"}}"#))
}

async fn fenced(node: Value) -> Harness {
    let mut m = base_mock();
    m.containers.push(node);
    Harness::new(m, |s| s.isolation_env = "on".into()).await
}

impl Harness {
    fn did(&self, what: &str) -> bool {
        self.log().iter().any(|l| l.starts_with(what))
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A folder where the worker keeps a file can be neither read nor written as one.
    fn block(&self, file: &str) {
        std::fs::create_dir(self.dir.path().join(file)).unwrap();
    }

    fn container(&self, name: &str) -> Option<Value> {
        let m = self.mock.lock().unwrap();
        m.containers.iter().find(|c| cname(c) == name).cloned()
    }

    fn stopped_on_record(&self) -> String {
        std::fs::read_to_string(self.dir.path().join(".fence_gated_stopped")).unwrap_or_default()
    }
}

// --- the guard: identity -----------------------------------------------------

const IDENTITY_FILE: &str = ".fence_gated_identity/cashpilot-mysterium";

async fn node_that_is(id: &str) -> Harness {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    m.exec_outputs.insert("old-myst".into(), says(id));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    h.write(IDENTITY_FILE, MINE);
    h
}

#[tokio::test]
async fn a_node_that_came_back_as_another_node_is_stopped_and_stays_stopped() {
    let h = node_that_is(OTHER).await;
    let held = lan_fence::guard(&h.state).await;
    assert!(h.did("stop cashpilot-mysterium"));
    assert!(
        held[NODE].contains(OTHER) && held[NODE].contains(MINE),
        "{held:?}"
    );
    let held = lan_fence::guard(&h.state).await;
    assert!(held.contains_key(NODE), "{held:?}");
    assert!(!h.did("start cashpilot-mysterium"), "{:?}", h.log());
}

#[tokio::test]
async fn a_node_that_came_back_as_itself_runs_and_its_record_goes() {
    let h = node_that_is(MINE).await;
    assert!(lan_fence::guard(&h.state).await.is_empty());
    assert!(!h.did("stop cashpilot-mysterium"));
    assert!(!h.dir.path().join(IDENTITY_FILE).exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_hold_the_disk_did_not_take_still_keeps_the_node_stopped() {
    use std::os::unix::fs::PermissionsExt;
    // Root can write a file of any mode.
    if rustix::process::geteuid().is_root() {
        return;
    }
    let h = node_that_is(OTHER).await;
    let read_only = std::fs::Permissions::from_mode(0o444);
    std::fs::set_permissions(h.dir.path().join(IDENTITY_FILE), read_only).unwrap();
    lan_fence::guard(&h.state).await;
    assert!(h.did("stop cashpilot-mysterium"));
    let on_disk = std::fs::read_to_string(h.dir.path().join(IDENTITY_FILE)).unwrap();
    assert_eq!(on_disk, MINE, "the disk took the hold");
    let held = lan_fence::guard(&h.state).await;
    assert!(held[NODE].contains(OTHER), "{held:?}");
    assert!(!h.did("start cashpilot-mysterium"), "{:?}", h.log());
}

// --- the guard: shape --------------------------------------------------------

#[tokio::test]
async fn a_running_node_the_fence_does_not_fully_cover_is_stopped() {
    let mut more_rights = old_mysterium(true);
    more_rights["HostConfig"]["CapAdd"] = json!(["NET_ADMIN", "SETUID", "SETGID", "SYS_ADMIN"]);
    let mut two_networks = old_mysterium(true);
    two_networks["NetworkSettings"]["Networks"]["bridge"] = json!({ "NetworkID": "b" });
    for (node, why) in [(more_rights, "SYS_ADMIN"), (two_networks, "bridge")] {
        let h = fenced(node).await;
        let held = lan_fence::guard(&h.state).await;
        assert!(h.did("stop cashpilot-mysterium"), "{why}: {held:?}");
        assert!(held[NODE].contains(why), "{held:?}");
    }

    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    let h = Harness::new(m, |s| s.container_network = Some("my-net".into())).await;
    let held = lan_fence::guard(&h.state).await;
    assert!(h.did("stop cashpilot-mysterium"), "{held:?}");
    assert!(held[NODE].contains("my-net"), "{held:?}");
}

#[tokio::test]
async fn a_stopped_node_is_started_only_when_it_is_whole() {
    let h = fenced(old_mysterium(false)).await;
    assert!(lan_fence::guard(&h.state).await.is_empty());
    assert!(h.did("start cashpilot-mysterium"), "the control");

    let mut no_network = old_mysterium(false);
    no_network["NetworkSettings"]["Networks"] = json!({});
    let mut no_udp = old_mysterium(false);
    no_udp["Config"]["Env"] = json!([]);
    no_udp["HostConfig"]["PortBindings"] =
        json!({ "4449/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "4449" }] });
    let mut one_port_less = old_mysterium(false);
    let ports = one_port_less["HostConfig"]["PortBindings"]
        .as_object_mut()
        .unwrap();
    ports.remove("23001/udp");
    for (node, why) in [
        (no_network, "not attached to cashpilot-isolated"),
        (no_udp, "none of its UDP ports"),
        (one_port_less, "UDP 23001"),
    ] {
        let h = fenced(node).await;
        let held = lan_fence::guard(&h.state).await;
        assert!(held[NODE].contains(why), "{why}: {held:?}");
        assert!(!h.did("start cashpilot-mysterium"), "{why}");
    }
}

#[tokio::test]
async fn the_guard_never_starts_the_node_a_deploy_moved_aside() {
    let mut aside = old_mysterium(false);
    aside["Name"] = json!("/cashpilot-mysterium-replaced");
    let h = fenced(aside).await;
    lan_fence::guard(&h.state).await;
    assert!(!h.did("start cashpilot-mysterium"), "{:?}", h.log());
}

// --- the guard: records it cannot read ---------------------------------------

const FAILED: &str = ".fence_gated_failed";
const RESTORES: &str = ".restore_unfinished";

#[tokio::test]
async fn a_record_the_worker_cannot_read_starts_no_node_and_stops_none() {
    for record in [FAILED, RESTORES] {
        let h = fenced(old_mysterium(false)).await;
        h.block(record);
        let held = lan_fence::guard(&h.state).await;
        assert!(held[NODE].contains("could not read its record"), "{held:?}");
        assert!(!h.did("start cashpilot-mysterium"), "{record}");

        let h = fenced(old_mysterium(true)).await;
        h.block(record);
        let held = lan_fence::guard(&h.state).await;
        assert!(held.is_empty(), "{record}: {held:?}");
        assert!(!h.did("stop cashpilot-mysterium"), "{record}");
    }
}

#[tokio::test]
async fn the_record_it_can_read_still_stops_its_node() {
    for (unreadable, readable, name, code) in [
        (
            FAILED,
            RESTORES,
            "mysterium",
            "reason.held.restore_unfinished",
        ),
        (RESTORES, FAILED, NODE, "reason.held.failed_deploy"),
    ] {
        let h = fenced(old_mysterium(true)).await;
        h.block(unreadable);
        h.write(readable, &format!("{name}\n"));
        lan_fence::guard(&h.state).await;
        assert!(h.did("stop cashpilot-mysterium"), "{code}");
        let iso = h.state.isolation.lock().unwrap();
        assert_eq!(iso.guard_reasons[NODE]["code"], code);
    }
}

// --- the guard: a start that went wrong --------------------------------------

#[tokio::test]
async fn a_start_it_cannot_read_back_is_stopped_and_tried_again_later() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(false));
    m.faults = vec!["unreadable once started"];
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let held = lan_fence::guard(&h.state).await;
    assert!(held[NODE].contains("could not be read back"), "{held:?}");
    assert!(h.did("stop cashpilot-mysterium"));
    assert!(lan_fence::deploy_failed(&h.state).unwrap().is_empty());

    h.mock.lock().unwrap().faults.clear();
    h.mock.lock().unwrap().inspect_500.clear();
    h.mock.lock().unwrap().log.clear();
    assert!(lan_fence::guard(&h.state).await.is_empty());
    assert!(h.did("start cashpilot-mysterium"));
}

#[tokio::test]
async fn a_node_that_comes_up_with_no_address_is_stopped_and_not_started_again() {
    let mut node = old_mysterium(false);
    node["NetworkSettings"]["Networks"]["cashpilot-isolated"]["IPAddress"] = json!("");
    let mut m = base_mock();
    m.containers.push(node);
    m.start_no_ip = true;
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let held = lan_fence::guard(&h.state).await;
    assert!(held[NODE].contains("no address"), "{held:?}");
    assert!(h.did("stop cashpilot-mysterium"));
    assert!(lan_fence::deploy_failed(&h.state).unwrap().contains(NODE));
    h.mock.lock().unwrap().log.clear();
    lan_fence::guard(&h.state).await;
    assert!(!h.did("start cashpilot-mysterium"), "{:?}", h.log());
}

// --- Stop --------------------------------------------------------------------

const STOP: &str = "/api/containers/mysterium/stop";

#[tokio::test]
async fn a_stop_is_on_record_before_docker_stops_the_node() {
    let h = fenced(old_mysterium(true)).await;
    h.mock.lock().unwrap().stopped_record = Some(h.dir.path().join(".fence_gated_stopped"));

    // A guard pass that runs now must finish first, or it could start the node again after it.
    let pass = h.state.gated_lock.lock().await;
    let waited = tokio::time::timeout(
        Duration::from_millis(150),
        post_api(&h.state, STOP, json!({})),
    )
    .await;
    assert!(waited.is_err(), "it did not wait for the guard");
    assert_eq!(h.stopped_on_record(), "");
    drop(pass);

    let (status, body) = post_api(&h.state, STOP, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        h.log(),
        ["stop cashpilot-mysterium", "on record: cashpilot-mysterium"]
    );
}

#[tokio::test]
async fn a_stop_that_cannot_be_recorded_fails_and_says_so() {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    m.containers.push(earner_container(false, "bridge"));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    h.block(".fence_gated_stopped");
    let (status, body) = post_api(&h.state, STOP, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("was not stopped"), "{body}");
    assert!(!h.did("stop "), "{:?}", h.log());

    // No guard starts an ordinary earner, so its Stop needs no record.
    let stop = "/api/containers/honeygain/stop";
    let (status, body) = post_api(&h.state, stop, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(h.log(), ["stop cashpilot-honeygain"]);
}

// --- a node of 2.0.6, on the host's network ----------------------------------

fn node_of_2_0_6(running: bool) -> Value {
    let mut node = old_mysterium(running);
    node["HostConfig"]["NetworkMode"] = json!("host");
    node["HostConfig"]["RestartPolicy"] = json!({ "Name": "unless-stopped" });
    node["HostConfig"]["PortBindings"] = json!({});
    node["NetworkSettings"]["Networks"] = json!({ "host": { "NetworkID": "h" } });
    node
}

#[tokio::test]
async fn the_guard_only_reports_a_node_from_before_the_fence() {
    for (running, fence_ok) in [(true, true), (true, false), (false, true)] {
        let mut m = base_mock();
        m.containers.push(node_of_2_0_6(running));
        m.fence_ok = fence_ok;
        let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
        let held = lan_fence::guard(&h.state).await;
        assert!(held.is_empty(), "{held:?}");
        assert!(h.log().is_empty(), "{:?}", h.log());
        let status = lan_fence::status_json(&h.state);
        assert_eq!(status["unfenced"][0]["name"], NODE, "{status}");
        assert_eq!(status["unfenced"][0]["slug"], "mysterium", "{status}");
    }
    let h = fenced(old_mysterium(true)).await;
    lan_fence::guard(&h.state).await;
    let status = lan_fence::status_json(&h.state);
    assert_eq!(status["unfenced"], json!([]), "a fenced node");
}

#[tokio::test]
async fn a_node_from_before_the_fence_starts_stops_and_restarts_as_it_did() {
    let legacy = |node: Value| async move {
        let mut m = base_mock();
        m.networks.clear();
        m.containers
            .extend([node, earner_container(false, "bridge")]);
        let h = Harness::new(m, |_| {}).await;
        assert_eq!(lan_fence::resolve_mode(&h.state).await.unwrap(), "legacy");
        h
    };
    let h = legacy(node_of_2_0_6(false)).await;
    for action in ["start", "restart", "stop"] {
        let path = format!("/api/containers/mysterium/{action}");
        let (status, body) = post_api(&h.state, &path, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{action}: {body}");
        assert!(h.did(&format!("{action} cashpilot-mysterium")), "{action}");
    }
    assert_eq!(h.stopped_on_record(), "", "no guard would start it again");

    // The control: a node made for the fence does not run without one.
    let mut fenced_node = old_mysterium(false);
    fenced_node["HostConfig"]["NetworkMode"] = json!("bridge");
    fenced_node["NetworkSettings"]["Networks"] = json!({ "bridge": { "NetworkID": "b" } });
    let h = legacy(fenced_node).await;
    for action in ["start", "restart"] {
        let path = format!("/api/containers/mysterium/{action}");
        let (status, body) = post_api(&h.state, &path, json!({})).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{action}: {body}");
    }
    assert!(h.log().is_empty(), "{:?}", h.log());
}

// --- a redeploy that goes wrong ----------------------------------------------

/// A redeploy over the running node, with one fault in Docker.
async fn redeploy(change: impl FnOnce(&mut MockDocker)) -> (Harness, StatusCode, Value) {
    let mut m = base_mock();
    m.containers.push(old_mysterium(true));
    m.exec_outputs.insert("old-myst".into(), says(MINE));
    change(&mut m);
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    let (status, body) = post_api(&h.state, MYST_DEPLOY, replace_mysterium_body()).await;
    (h, status, body)
}

#[tokio::test]
async fn a_redeploy_is_refused_before_the_stop_when_another_service_holds_the_aside_name() {
    let (h, status, body) = redeploy(|m| {
        let mut other = earner_container(false, "bridge");
        other["Name"] = json!("/cashpilot-mysterium-replaced");
        m.containers.push(other);
    })
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("belongs to honeygain"), "{body}");
    assert!(!h.did("stop "), "{:?}", h.log());
    assert_eq!(
        h.container("cashpilot-mysterium-replaced").unwrap()["Id"],
        "e1"
    );
}

#[tokio::test]
async fn a_name_another_deploy_took_is_left_to_it() {
    let (h, status, body) = redeploy(|m| m.faults = vec!["another deploy takes the name"]).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.to_string()
            .contains("Another deploy took the name meanwhile"),
        "{body}"
    );
    assert_eq!(h.container(NODE).unwrap()["Id"], "other-deploy");
    let old = h.container("cashpilot-mysterium-replaced").unwrap();
    assert_eq!(old["Id"], "old-myst");
    assert_eq!(old["State"]["Running"], false);
}

#[tokio::test]
async fn a_rename_that_timed_out_but_happened_gives_the_old_node_its_name_back() {
    let (h, status, body) = redeploy(|m| m.faults = vec!["renames but times out"]).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("is running again"), "{body}");
    let old = h.container(NODE).unwrap();
    assert_eq!(old["Id"], "old-myst");
    assert_eq!(old["State"]["Running"], true);
    assert!(!h.did("create cashpilot-mysterium"), "{:?}", h.log());
}

#[tokio::test]
async fn a_stop_docker_reports_as_failed_does_not_end_the_redeploy_when_the_node_did_stop() {
    let (h, status, body) = redeploy(|m| m.faults = vec!["stops but says it did not"]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let new = h.container(NODE).unwrap();
    assert_ne!(new["Id"], "old-myst");
    assert_eq!(new["State"]["Running"], true);
}

#[tokio::test]
async fn the_node_runs_under_runc_on_a_worker_set_to_gvisor() {
    let h = Harness::new(base_mock(), |s| {
        s.isolation_env = "on".into();
        s.container_runtime = Some("runsc".into());
    })
    .await;
    let (status, body) = post_api(&h.state, MYST_DEPLOY, mysterium_deploy_body()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let node = h.container(NODE).unwrap();
    assert_eq!(node["HostConfig"]["Runtime"], "runc", "{node}");
}

#[tokio::test]
async fn a_port_taken_in_linuxs_own_range_says_why_and_what_to_set() {
    let refused = |path: &'static str, body: Value, error: String| async move {
        let mut m = base_mock();
        m.start_error = error;
        let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
        let (status, body) = post_api(&h.state, path, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        body["detail"].to_string()
    };
    let why = refused(MYST_DEPLOY, mysterium_deploy_body(), PORT_TAKEN.into()).await;
    assert!(
        why.contains("32768-60999") && why.contains("Set UDP_PORTS to a range below 32768"),
        "{why}"
    );

    // A service with no range setting cannot be told to change one.
    let honeygain = json!({ "image": "honeygain/honeygain:latest" });
    let path = "/api/containers/honeygain/deploy";
    let why = refused(path, honeygain, PORT_TAKEN.into()).await;
    assert!(why.contains("32768-60999"), "{why}");
    assert!(
        why.contains("on a port below 32768") && !why.contains("UDP_PORTS"),
        "{why}"
    );

    let low = PORT_TAKEN.replace("56033", "23005");
    let why = refused(MYST_DEPLOY, mysterium_deploy_body(), low).await;
    assert!(
        why.contains("23005") && !why.contains("32768"),
        "a port below the range needs no hint: {why}"
    );
}
