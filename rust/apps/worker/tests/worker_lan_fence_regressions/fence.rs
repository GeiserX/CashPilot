//! The fence itself: who starts again after Docker lost the network, which exits it drops, the
//! network it makes, the helper of another process, and the worker's mode.

use super::*;
use cashpilot_lan_fence::FenceExits;

/// What Docker writes on an earner whose network is gone after a restart of Docker.
const GONE: &str = "failed to set up container networking: network 0cf2f7961ba2 not found";

/// A stopped earner that still points at the network Docker lost.
fn orphan(id: &str, slug: &str, error: &str) -> Value {
    let mut c = earner_container(false, "cashpilot-isolated");
    c["Id"] = json!(id);
    c["Name"] = json!(format!("/cashpilot-{slug}"));
    c["Config"]["Labels"]["cashpilot.service"] = json!(slug);
    c["State"] = json!({ "Status": "exited", "Running": false, "Error": error });
    c["NetworkSettings"]["Networks"]["cashpilot-isolated"]["NetworkID"] = json!("old-net");
    c
}

fn tunnel(slug: &str) -> Value {
    let mut c = orphan("t3", "tunnel-p3", GONE);
    let labels = &mut c["Config"]["Labels"];
    labels["cashpilot.service"] = json!(slug);
    labels["cashpilot.role"] = json!("tunnel");
    labels["cashpilot.proxy"] = json!("3");
    c
}

/// Whether one apply of the fence moved the container to the new network, and whether it
/// started it.
async fn moved_and_started(
    c: Value,
    configure: impl FnOnce(&mut WorkerState),
    before: impl FnOnce(&Harness),
) -> (bool, bool) {
    let id = c["Id"].as_str().unwrap().to_owned();
    let mut m = base_mock();
    m.containers.push(c);
    let h = Harness::new(m, |s| {
        s.isolation_env = "on".into();
        configure(s);
    })
    .await;
    before(&h);
    lan_fence::apply_fence(&h.state).await.unwrap();
    let log = h.log();
    let started = format!(" {id}");
    (
        log.contains(&format!("net-connect net-1 {id}")),
        log.iter()
            .any(|l| l.starts_with("start ") && l.ends_with(&started)),
    )
}

fn route_through_a_proxy(h: &Harness, slug: &str) {
    cashpilot_worker::guards::route_mark(h.dir.path(), slug, 5).unwrap();
}

#[tokio::test]
async fn an_earner_that_must_not_use_the_homes_ip_is_moved_to_the_new_network_but_not_started() {
    let plain = || orphan("e1", "honeygain", GONE);
    let any = |_: &mut WorkerState| {};
    let proxied_only = |s: &mut WorkerState| s.proxied_only = true;
    let nothing = |_: &Harness| {};

    // The control: nothing forbids this one its own IP.
    assert_eq!(moved_and_started(plain(), any, nothing).await, (true, true));

    let routed = |h: &Harness| route_through_a_proxy(h, "honeygain");
    assert_eq!(
        moved_and_started(plain(), any, routed).await,
        (true, false),
        "a service that runs through a proxy"
    );
    assert_eq!(
        moved_and_started(plain(), proxied_only, nothing).await,
        (true, false),
        "a worker that runs proxied earners only"
    );

    let mut labels_only = tunnel("honeygain");
    labels_only["Name"] = json!("/cashpilot-honeygain");
    assert_eq!(
        moved_and_started(labels_only, proxied_only, nothing).await,
        (true, false),
        "a direct earner with a tunnel's labels"
    );
    let mut name_only = tunnel("tunnel-p3");
    name_only["Config"]["Labels"]["cashpilot.version"] = json!("1");
    assert_eq!(
        moved_and_started(name_only, proxied_only, nothing).await,
        (true, false),
        "a direct earner under a tunnel's name"
    );
}

#[tokio::test]
async fn a_fence_gated_or_stopped_earner_is_moved_to_the_new_network_but_not_started() {
    let any = |_: &mut WorkerState| {};
    let mut node = old_mysterium(false);
    node["State"]["Error"] = json!(GONE);
    node["NetworkSettings"]["Networks"]["cashpilot-isolated"]["NetworkID"] = json!("old-net");
    assert_eq!(
        moved_and_started(node, any, |_| {}).await,
        (true, false),
        "the guard starts a fence-gated node, once the fence reads complete"
    );
    let by_hand = orphan("e1", "honeygain", "");
    assert_eq!(
        moved_and_started(by_hand, any, |_| {}).await,
        (true, false),
        "the owner stopped this one"
    );
}

#[tokio::test]
async fn a_real_tunnel_starts_again_whatever_the_route_rules_say() {
    let proxied_only = |s: &mut WorkerState| s.proxied_only = true;
    assert_eq!(
        moved_and_started(tunnel("proxy-tunnel"), proxied_only, |_| {}).await,
        (true, true)
    );
    // The tunnel of an old pair has the slug of its copy, which can have another route now.
    let routed = |h: &Harness| route_through_a_proxy(h, "honeygain");
    assert_eq!(
        moved_and_started(tunnel("honeygain"), |_| {}, routed).await,
        (true, true)
    );
}

#[tokio::test]
async fn an_earner_that_did_not_lose_its_network_is_not_touched() {
    for (network, status) in [("net-1", "exited"), ("", "created"), ("old-net", "running")] {
        let mut c = orphan("e1", "honeygain", GONE);
        c["State"]["Status"] = json!(status);
        c["State"]["Running"] = json!(status == "running");
        c["NetworkSettings"]["Networks"]["cashpilot-isolated"]["NetworkID"] = json!(network);
        let mut m = base_mock();
        m.containers.push(c);
        let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
        lan_fence::apply_fence(&h.state).await.unwrap();
        let log = h.log();
        assert!(
            !log.iter()
                .any(|l| l.starts_with("net-") || l.starts_with("start cashpilot-honeygain")),
            "{network} {status}: {log:?}"
        );
    }
}

#[tokio::test]
async fn one_earner_docker_cannot_move_does_not_keep_the_next_one_down() {
    let mut m = base_mock();
    m.containers
        .push(orphan("refused-by-docker", "earnapp", GONE));
    m.containers.push(orphan("e2", "honeygain", GONE));
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    lan_fence::apply_fence(&h.state).await.unwrap();
    let log = h.log();
    let refused = log.iter().position(|l| l.ends_with(" refused-by-docker"));
    let next = log.iter().position(|l| l == "start cashpilot-honeygain e2");
    assert!(refused.is_some() && refused < next, "{log:?}");
    assert!(
        !log.iter().any(|l| l.starts_with("start cashpilot-earnapp")),
        "{log:?}"
    );
}

#[tokio::test]
async fn no_earner_moves_before_the_fence_is_written() {
    let mut m = base_mock();
    m.containers.push(orphan("e1", "honeygain", GONE));
    m.apply_ok = Some(false);
    let h = Harness::new(m, |s| s.isolation_env = "on".into()).await;
    assert!(lan_fence::apply_fence(&h.state).await.is_err());
    let log = h.log();
    assert!(
        !log.iter()
            .any(|l| l.starts_with("net-") || l.starts_with("start cashpilot-honeygain")),
        "{log:?}"
    );

    h.mock.lock().unwrap().apply_ok = Some(true);
    lan_fence::apply_fence(&h.state).await.unwrap();
    let log = h.log();
    let written = log.iter().rposition(|l| l == "delete cashpilot-fence");
    let moved = log.iter().position(|l| l == "net-connect net-1 e1");
    assert!(written.is_some() && written < moved, "{log:?}");
}

async fn exits(setting: &str, own: Option<&str>, fleet: Option<&[&str]>) -> FenceExits {
    let h = Harness::new(base_mock(), |s| s.fence.fence_exits_env = setting.into()).await;
    lan_fence::set_egress_ip(&h.state, own);
    *h.state.fence.fleet_exits.lock().unwrap() =
        fleet.map(|f| f.iter().map(|ip| (*ip).to_owned()).collect());
    lan_fence::exit_env(&h.state).await
}

#[tokio::test]
async fn the_fence_drops_the_owners_other_lines_and_never_its_own_twice() {
    let setting =
        "88.1.2.3, 81.61.1.9, 192.168.1.1, 100.64.1.1, 2001:db8::1, 88.1.2.3, not a name!,,";
    let found = exits(setting, Some("81.61.1.9"), Some(&["84.2.2.2", "88.1.2.3"])).await;
    assert_eq!(found.own, "81.61.1.9");
    assert_eq!(found.others, ["84.2.2.2", "88.1.2.3"]);
    assert!(found.complete);

    // With nothing set and no other worker the list is complete, and empty.
    let found = exits("", None, Some(&[])).await;
    assert_eq!(found.own, "");
    assert!(found.others.is_empty());
    assert!(found.complete);
}

#[tokio::test]
async fn the_list_of_exits_is_incomplete_while_a_part_of_it_is_unknown() {
    let found = exits("88.1.2.3", None, None).await;
    assert_eq!(found.others, ["88.1.2.3"]);
    assert!(
        !found.complete,
        "the dashboard did not name the fleet's exits yet"
    );

    let found = exits("88.1.2.3,home.cashpilot.invalid", None, Some(&[])).await;
    assert_eq!(found.others, ["88.1.2.3"]);
    assert!(!found.complete, "one name did not resolve");
}

#[tokio::test]
async fn a_lookup_that_found_no_public_ip_keeps_the_last_one() {
    let h = Harness::new(base_mock(), |_| {}).await;
    let own = || h.state.fence.egress_ip.lock().unwrap().clone();
    assert!(lan_fence::set_egress_ip(&h.state, Some("81.61.1.9")));
    for nothing_new in [
        None,
        Some(""),
        Some("192.168.1.50"),
        Some("100.64.1.1"),
        Some("81.61.1.9"),
    ] {
        assert!(
            !lan_fence::set_egress_ip(&h.state, nothing_new),
            "{nothing_new:?}"
        );
        assert_eq!(own().as_deref(), Some("81.61.1.9"), "{nothing_new:?}");
    }
    assert!(lan_fence::set_egress_ip(&h.state, Some("88.1.2.3")));
    assert_eq!(own().as_deref(), Some("88.1.2.3"));
}

fn unlabeled_network(in_use: bool) -> Value {
    let mut net = managed_network();
    net["Id"] = json!("foreign");
    net["Labels"] = json!({});
    if in_use {
        net["Containers"] = json!({ "abc": {} });
    }
    net
}

#[tokio::test]
async fn an_empty_network_under_our_name_is_replaced_by_one_the_fence_holds() {
    let mut m = base_mock();
    m.networks = vec![unlabeled_network(false)];
    let h = Harness::new(m, |_| {}).await;
    let net = lan_fence::ensure_network(&h.state).await.unwrap();
    assert_eq!(h.log(), ["net-delete foreign", "net-create"]);
    assert_ne!(net["Id"], "foreign");
    assert_eq!(net["Name"], "cashpilot-isolated");
    assert_eq!(net["Driver"], "bridge");
    assert_eq!(net["EnableIPv6"], false);
    assert_eq!(net["Options"], managed_network()["Options"]);
    assert_eq!(net["Labels"], managed_network()["Labels"]);
}

#[tokio::test]
async fn a_network_under_our_name_that_containers_use_is_left_alone() {
    let mut m = base_mock();
    m.networks = vec![unlabeled_network(true)];
    let h = Harness::new(m, |_| {}).await;
    let err = lan_fence::ensure_network(&h.state).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("CASHPILOT_CONTAINER_NETWORK=cashpilot-isolated"),
        "{err}"
    );
    assert!(h.log().is_empty(), "{:?}", h.log());
}

#[tokio::test]
async fn our_network_on_another_interface_or_with_dockers_masquerade_is_refused() {
    for (option, value) in [
        ("com.docker.network.bridge.name", "br-other"),
        ("com.docker.network.bridge.enable_ip_masquerade", "true"),
    ] {
        let mut m = base_mock();
        m.networks[0]["Options"][option] = json!(value);
        let h = Harness::new(m, |_| {}).await;
        let err = lan_fence::ensure_network(&h.state).await.unwrap_err();
        assert!(err.to_string().contains(option), "{err}");
        assert!(h.log().is_empty(), "{option}: {:?}", h.log());
    }
}

const LONG_AGO: &str = "2020-01-01T00:00:00Z";

/// A `cashpilot-fence` container this process did not make.
fn others_helper(status: &str, at: &str) -> Value {
    json!({
        "Id": "others-helper",
        "Name": "/cashpilot-fence",
        "Created": at,
        "State": { "Status": status, "Running": status == "running", "FinishedAt": at },
        "Config": { "Labels": { "cashpilot.probe": "fence" } },
        "HostConfig": { "NetworkMode": "host" },
        "NetworkSettings": { "Networks": {} }
    })
}

fn has_others_helper(h: &Harness) -> bool {
    let m = h.mock.lock().unwrap();
    m.containers.iter().any(|c| c["Id"] == "others-helper")
}

#[tokio::test]
async fn the_helper_of_another_process_is_waited_for() {
    for status in ["running", "created", "exited"] {
        let now = chrono::Utc::now().to_rfc3339();
        let mut m = base_mock();
        m.containers.push(others_helper(status, &now));
        let h = Harness::new(m, |s| s.fence.helper_poll = Duration::from_millis(5)).await;
        let mut apply = Box::pin(lan_fence::apply_fence(&h.state));
        let waited = tokio::time::timeout(Duration::from_millis(200), &mut apply).await;
        assert!(waited.is_err(), "{status}: it did not wait");
        assert!(has_others_helper(&h), "{status}: it was removed in use");
        assert!(h.log().is_empty(), "{status}: {:?}", h.log());

        h.mock.lock().unwrap().containers[1] = others_helper("exited", LONG_AGO);
        apply.await.unwrap();
        assert!(!has_others_helper(&h), "{status}");
    }
}

#[tokio::test]
async fn an_old_helper_is_removed_and_a_strangers_container_is_not() {
    let mut m = base_mock();
    m.containers.push(others_helper("exited", LONG_AGO));
    let h = Harness::new(m, |_| {}).await;
    lan_fence::apply_fence(&h.state).await.unwrap();
    assert!(!has_others_helper(&h));
    assert_eq!(
        h.log()[..2],
        ["delete cashpilot-fence", "create cashpilot-fence"]
    );

    let mut stranger = others_helper("exited", LONG_AGO);
    stranger["Config"]["Labels"] = json!({});
    let mut m = base_mock();
    m.containers.push(stranger);
    let h = Harness::new(m, |_| {}).await;
    assert!(lan_fence::apply_fence(&h.state).await.is_err());
    assert!(has_others_helper(&h));
    assert!(h.log().is_empty(), "{:?}", h.log());
}

#[tokio::test]
async fn a_helper_name_taken_at_the_last_moment_is_tried_once_more() {
    let mut m = base_mock();
    m.faults = vec!["helper name taken"];
    let h = Harness::new(m, |_| {}).await;
    lan_fence::apply_fence(&h.state).await.unwrap();

    let mut m = base_mock();
    m.faults = vec!["helper name taken"; 3];
    let h = Harness::new(m, |_| {}).await;
    assert!(lan_fence::apply_fence(&h.state).await.is_err());
    assert_eq!(
        h.mock.lock().unwrap().faults.len(),
        1,
        "two tries, not more"
    );
}

#[tokio::test]
async fn turning_isolation_on_against_a_setting_says_what_to_change() {
    let h = Harness::new(base_mock(), |s| s.isolation_env = "off".into()).await;
    let (status, body) = post_api(&h.state, "/api/isolation", json!({"enable": true})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let why = body["detail"].as_str().unwrap();
    assert!(why.contains("CASHPILOT_ISOLATION=off"), "{why}");
    assert!(why.contains("Remove that setting"), "{why}");

    let h = Harness::new(base_mock(), |s| s.container_network = Some("my-net".into())).await;
    let (status, body) = post_api(&h.state, "/api/isolation", json!({"enable": true})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let why = body["detail"].as_str().unwrap();
    assert!(why.contains("CASHPILOT_CONTAINER_NETWORK=my-net"), "{why}");
    assert!(why.contains("Remove that setting"), "{why}");
    assert!(h.log().is_empty(), "{:?}", h.log());
    assert!(!h.dir.path().join(".isolation_on").exists());
}

fn earner(slug: &str, mode: &str, networks: &[&str], status: &str) -> Value {
    let mut c = earner_container(false, mode);
    c["Id"] = json!(format!("id-{slug}"));
    c["Name"] = json!(format!("/cashpilot-{slug}"));
    c["Config"]["Labels"]["cashpilot.service"] = json!(slug);
    c["State"] = json!({ "Status": status, "Running": status == "running" });
    c["NetworkSettings"]["Networks"] = networks
        .iter()
        .map(|n| ((*n).to_owned(), json!({ "NetworkID": format!("id-{n}") })))
        .collect::<serde_json::Map<_, _>>()
        .into();
    c
}

#[tokio::test]
async fn on_the_owners_network_the_earners_still_on_ours_keep_their_internet() {
    let operator = |s: &mut WorkerState| s.container_network = Some("my-net".into());
    let mut m = base_mock();
    m.networks[0]["Containers"] = json!({ "abc": { "Name": "cashpilot-honeygain" } });
    let h = Harness::new(m, operator).await;
    let status = lan_fence::reconcile(&h.state).await;
    assert_eq!(status["mode"], "operator");
    assert_eq!(status["fence"]["state"], "reduced", "{status}");
    let env = h.mock.lock().unwrap().last_helper_env.clone();
    assert!(env.contains(&"FENCE_FILTER=0".to_owned()), "{env:?}");

    let h = Harness::new(base_mock(), operator).await;
    let status = lan_fence::reconcile(&h.state).await;
    assert_eq!(status["fence"]["state"], "n/a", "{status}");
    assert!(h.log().is_empty(), "nobody uses our network: {:?}", h.log());
}

#[tokio::test]
async fn an_earner_moved_by_hand_is_named_as_outside_the_owners_network() {
    let mut m = base_mock();
    m.containers.extend([
        // Docker puts this one back on the default bridge when it is made again.
        earner("proxyrack", "bridge", &["my-net"], "running"),
        earner("honeygain", "my-net", &["my-net"], "running"),
        earner("earnapp", "bridge", &["bridge"], "running"),
        earner("repocket", "container:abc", &[], "running"),
    ]);
    let h = Harness::new(m, |s| s.container_network = Some("my-net".into())).await;
    let status = lan_fence::reconcile(&h.state).await;
    assert_eq!(status["network"], "my-net");
    assert_eq!(status["earners_outside"], json!(["earnapp", "proxyrack"]));
}

#[tokio::test]
async fn running_restarting_and_stopped_earners_outside_the_fence_are_listed_apart() {
    for mode in ["legacy", "on"] {
        let mut m = base_mock();
        if mode == "legacy" {
            m.networks.clear();
        }
        m.containers.extend([
            earner("earnapp", "bridge", &["bridge"], "running"),
            earner("honeygain", "bridge", &["bridge"], "restarting"),
            earner("storj", "bridge", &["bridge"], "exited"),
        ]);
        let h = Harness::new(m, |_| {}).await;
        let status = lan_fence::reconcile(&h.state).await;
        assert_eq!(status["mode"], mode);
        assert_eq!(status["earners_outside"], json!(["earnapp"]), "{mode}");
        assert_eq!(
            status["earners_outside_restarting"],
            json!(["honeygain"]),
            "{mode}"
        );
        assert_eq!(
            status["earners_outside_stopped"],
            json!(["storj"]),
            "{mode}"
        );
    }
}

#[tokio::test]
async fn only_turning_isolation_off_forgets_that_it_was_on() {
    let on_record = |h: &Harness| h.dir.path().join(".isolation_on").exists();
    let h = Harness::new(base_mock(), |s| s.isolation_env = "off".into()).await;
    std::fs::write(h.dir.path().join(".isolation_on"), "on\n").unwrap();
    assert_eq!(lan_fence::resolve_mode(&h.state).await.unwrap(), "off");
    assert!(!on_record(&h));

    let h = Harness::new(base_mock(), |s| s.container_network = Some("my-net".into())).await;
    std::fs::write(h.dir.path().join(".isolation_on"), "on\n").unwrap();
    assert_eq!(lan_fence::resolve_mode(&h.state).await.unwrap(), "operator");
    assert!(on_record(&h));
}

#[tokio::test]
async fn a_data_folder_that_cannot_be_written_still_gives_a_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let blocker = tmp.path().join("a-file");
    std::fs::write(&blocker, "").unwrap();
    let h = Harness::new(base_mock(), |s| s.data_dir = blocker.join("data")).await;
    assert_eq!(lan_fence::resolve_mode(&h.state).await.unwrap(), "on");

    let mut m = base_mock();
    m.networks.clear();
    m.containers.push(earner_container(false, "bridge"));
    let h = Harness::new(m, |s| s.data_dir = blocker.join("data")).await;
    assert_eq!(lan_fence::resolve_mode(&h.state).await.unwrap(), "legacy");
}

#[tokio::test]
async fn a_started_tunnel_gets_its_opening_only_where_the_fence_is_on() {
    let running_tunnel = || {
        let mut t = tunnel("proxy-tunnel");
        t["State"] = json!({ "Status": "running", "Running": true });
        t["NetworkSettings"]["Networks"]["cashpilot-isolated"]["NetworkID"] = json!("net-1");
        t
    };
    let mut m = base_mock();
    m.containers.push(running_tunnel());
    let h = Harness::new(m, |_| {}).await;
    assert_eq!(lan_fence::reconcile(&h.state).await["mode"], "on");
    h.mock.lock().unwrap().log.clear();
    lan_fence::tunnel_started(&h.state).await;
    assert!(h.log().contains(&"create cashpilot-fence".to_owned()));

    // A fence that cannot be written is on the status page; the tunnel stays up.
    h.mock.lock().unwrap().apply_ok = Some(false);
    h.mock.lock().unwrap().log.clear();
    lan_fence::tunnel_started(&h.state).await;
    assert_eq!(lan_fence::status_json(&h.state)["fence"]["state"], "failed");
    assert!(
        !h.log().iter().any(|l| l.contains("cashpilot-tunnel-p3")),
        "{:?}",
        h.log()
    );

    let mut m = base_mock();
    m.networks.clear();
    m.containers.push(earner_container(false, "bridge"));
    let h = Harness::new(m, |_| {}).await;
    assert_eq!(lan_fence::reconcile(&h.state).await["mode"], "legacy");
    lan_fence::tunnel_started(&h.state).await;
    assert!(h.log().is_empty(), "{:?}", h.log());
}

#[test]
fn the_isolation_check_names_a_missing_and_an_incomplete_table() {
    use cashpilot_lan_fence::FenceResult;
    use cashpilot_worker::isolation_check::judge_fence;
    let targets = [json!({
        "label": "rfc1918-10", "range": "10.0.0.0/8", "host": "10.0.0.1", "port": 9,
        "reachable": false,
    })];
    let table = |present: bool, matches: bool, hits: i64| FenceResult {
        present,
        matches,
        counters: [("rfc1918-10".to_owned(), hits)].into(),
        ..Default::default()
    };
    let before = table(true, true, 0);
    for (after, kinds) in [
        (table(true, true, 1), vec![]),
        // Every range it tried was caught, and still one rule is not there.
        (table(true, false, 1), vec!["fence_incomplete"]),
        (table(false, false, 1), vec!["fence_missing"]),
    ] {
        let (fence, findings) = judge_fence(&targets, Some(&before), Some(&after));
        assert_eq!(fence["ranges"][0]["proven"], true);
        let found: Vec<&str> = findings
            .iter()
            .map(|f| f["kind"].as_str().unwrap())
            .collect();
        assert_eq!(found, kinds);
        assert!(findings.iter().all(|f| f["exposure"] == true));
    }
}
