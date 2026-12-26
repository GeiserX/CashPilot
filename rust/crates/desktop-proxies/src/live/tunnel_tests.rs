use super::{
    engine,
    fake::{Fake, Reply},
    gate, tunnel,
    tunnel::{Make, Role},
};
use crate::{bindings::Values, ledger::Definition};
use cashpilot_docker_engine::FENCE_NETWORK;
use serde_json::json;
use std::time::Duration;

fn tailnet(login_server: &str) -> Definition {
    Definition {
        kind: "tailscale".into(),
        auth_key: ["key", "a"].join("-"),
        exit_node: "node-a".into(),
        login_server: login_server.into(),
        ..Default::default()
    }
}
fn proxy(kind: &str, port: i64, username: &str, password: &str) -> Definition {
    Definition {
        kind: kind.into(),
        host: " 192.0.2.7 ".into(),
        port,
        username: username.into(),
        password: password.into(),
        ..Default::default()
    }
}
fn role(name: &str) -> Role<'_> {
    Role {
        name,
        service: "sample",
        proxy: Some(7),
    }
}

/// Written by Go's own `json.Marshal` and `sha256.Sum256` over the files that Go hands in.
#[tokio::test]
async fn the_digest_is_the_one_that_go_writes() {
    let server = "https://hs.example/?a=1&b=<2>\u{2028}\u{2029}";
    let cases = [
        (
            tailnet(""),
            "6decb84761ee87f43ac0a7538192ff74531564d179c321368fc4f4e6ad8a3a59",
        ),
        (
            tailnet(server),
            "09babc6c9c2ec2d217766fc6597a47eaf1b004fbddf178c3026a4ac6415557a1",
        ),
        (
            proxy("socks5", 1080, "", ""),
            "69244e70b506e1478bf22f0b8e2d1332f98cfd87909addd9305d6c97291549ff",
        ),
        (
            proxy("http", 8080, "us er", "a&<b>/ñ"),
            "cb7555ec3d93ea5babe8c495bc48bd6b2c0dcad918c94798936eeab6e3343661",
        ),
        (
            Definition {
                auth_key: ["key", "\t\"\\\u{1}\u{8}\u{c}\u{7f}"].concat(),
                exit_node: "ñ".into(),
                ..tailnet("")
            },
            "eb616b13f862340dc4e0f47f3f29b49ef8a0ae013d415875b43b51fb09f2b0ba",
        ),
    ];
    for (d, want) in cases {
        // Neither the own address nor the one of the proxy is part of it.
        for own in ["", "203.0.113.1"] {
            let files = tunnel::files(&d, own, "sample-p7").await.unwrap();
            assert_eq!(files["settings"], want, "{}", d.kind);
            assert_eq!(files["own_ip"], own);
        }
    }
    let files = tunnel::files(&tailnet(""), "", "My_Name.1-p7").await;
    assert_eq!(files.unwrap()["hostname"], "cashpilot-my-name-1-p7");
}

#[test]
fn a_rewrite_leaves_nothing_of_the_old_settings() {
    let files = Values::from([("kind".into(), "http".into())]);
    let all = cashpilot_desktop_native::tar::read_all(&tunnel::rewrite(&files)).unwrap();
    assert_eq!(all.len(), 12);
    for f in all {
        assert_eq!(f.data.is_empty(), f.name != "kind", "{}", f.name);
        assert_eq!((f.mode, f.uid, f.gid), (0o400, 0, 0));
    }
}

#[test]
fn a_tunnel_is_closed_by_how_it_is_made() {
    let long = format!("cashpilot-tunnel-{}-p7-next", "s".repeat(60));
    let body = tunnel::body(&role(&long), "local:1", "").unwrap();
    let host = &body["HostConfig"];
    assert_eq!(
        host["Mounts"],
        json!([{"Type":"volume","Target":"/run/cashpilot-secret"}])
    );
    assert!(body["Volumes"].is_null());
    let sysctls = &host["Sysctls"];
    assert_eq!(sysctls["net.ipv6.conf.all.disable_ipv6"], "1");
    assert_eq!(sysctls["net.ipv6.conf.default.disable_ipv6"], "1");
    assert_eq!(sysctls["net.ipv4.conf.all.route_localnet"], "1");
    assert_eq!(host["RestartPolicy"]["Name"], "no");
    assert_eq!(host["CapDrop"], json!(["ALL"]));
    assert_eq!(host["CapAdd"], json!(["NET_ADMIN"]));
    assert_eq!(host["Privileged"], false);
    assert_eq!(host["NetworkMode"], "bridge");
    assert!(host["Dns"].is_null());
    assert_eq!(body["Labels"]["cashpilot.proxy"], "7");
    let want = format!("tunnel-{}", "s".repeat(56));
    assert_eq!(body["Hostname"], want);
    let short = tunnel::body(&role("cashpilot-tunnel-sample-p7-next"), "local:1", "");
    assert_eq!(short.unwrap()["Hostname"], "tunnel-sample-p7");

    let fenced = tunnel::body(&role("cashpilot-a"), "local:1", FENCE_NETWORK).unwrap();
    assert_eq!(fenced["HostConfig"]["NetworkMode"], FENCE_NETWORK);
    assert_eq!(fenced["HostConfig"]["Dns"], json!(["1.1.1.1", "9.9.9.9"]));
    assert!(tunnel::body(&role("cashpilot-a"), "local:1", "host").is_err());

    let mut inner = fenced;
    tunnel::isolate(&mut inner, "ab12");
    let host = &inner["HostConfig"];
    assert_eq!(host["NetworkMode"], "cashpilot-tunnel-gate-ab12");
    assert_eq!(host["Dns"], json!(["1.1.1.1"]));
    assert_eq!(host["Devices"], json!([]));
    assert_eq!(inner["Labels"]["cashpilot.gate"], "ab12");
}

const NEXT: &str = "cashpilot-tunnel-sample-p7-next";
async fn make(fake: &Fake, isolated: bool) -> Result<String, tunnel::Failed> {
    let network = fake.fence.lock().unwrap().clone().unwrap();
    let definition = proxy("http", 8080, "north", &["blue", "sky"].concat());
    let want = Make {
        role: role(NEXT),
        definition: &definition,
        own_ip: "203.0.113.1",
        network: &network,
        isolated,
    };
    let clean = |text: &str| text.to_owned();
    let made = tunnel::make(fake, fake.session().await, want, &clean).await;
    made.map(|(id, exit)| {
        assert_eq!(exit.exit_ip, "203.0.113.7");
        id
    })
}

#[tokio::test]
async fn an_isolated_tunnel_starts_behind_a_gate_that_proved_its_exit() {
    let fake = Fake::new();
    *fake.fence.lock().unwrap() = Ok(FENCE_NETWORK.into());
    let id = make(&fake, true).await.unwrap();
    let mut w = fake.world();
    let tag = w.find(&id).unwrap().body["Labels"]["cashpilot.gate"].clone();
    let gate = gate::name(tag.as_str().unwrap());
    assert_eq!(
        w.log,
        [
            format!("network {gate}"),
            format!("create {NEXT}"),
            format!("hand {NEXT}"),
            format!("create {gate}"),
            format!("connect {gate}"),
            format!("hand {gate}"),
            format!("start {gate}"),
            format!("hand {NEXT}"),
            format!("start {NEXT}"),
        ]
    );
    let net = &w.networks[&gate];
    assert_eq!(
        (&net["Driver"], &net["Internal"]),
        (&json!("macvlan"), &json!(true))
    );
    assert_eq!(net["EnableIPv6"], false);
    assert!(net["Options"].is_null(), "it has no parent");
    let inner = w.get(NEXT).files.clone();
    assert_eq!(inner["role"], "inner");
    assert_eq!(inner["gate_ip"], "172.30.0.2");
    assert!(!inner.contains_key("gate"));
    let outer = w.get(&gate);
    assert_eq!(outer.files["gate"], "1");
    assert!(!outer.files.contains_key("role"));
    assert_eq!(outer.files["settings"], inner["settings"]);
    let host = &outer.body["HostConfig"];
    assert_eq!(host["Sysctls"]["net.ipv4.ip_forward"], "1");
    assert_eq!(host["NetworkMode"], FENCE_NETWORK);
    // No request that Docker keeps has the login.
    for b in &w.boxes {
        assert!(!b.body.to_string().contains("north"));
    }
}

#[tokio::test]
async fn podman_gets_no_gate_and_nothing_is_made() {
    for version in [
        json!({"Components":[{"Name":"Podman Engine"}]}),
        json!({"Platform":{"Name":"podman"}}),
    ] {
        let fake = Fake::new();
        fake.world().version = version;
        let failed = make(&fake, true).await.unwrap_err();
        assert!(failed.gone, "{}", failed.text);
        assert!(fake.take_log().is_empty());
        // One without a gate is fine there.
        make(&fake, false).await.unwrap();
    }
}

/// Whatever fails, nothing of the attempt is left, and it says so only when that is sure.
#[tokio::test]
async fn an_attempt_that_fails_leaves_nothing() {
    for (at, gone) in [
        ("POST /networks/create", true),
        ("POST /containers/create?name=cashpilot-tunnel-gate", true),
        ("POST /networks/cashpilot", true),
        ("PUT /containers", true),
        ("/start", true),
    ] {
        let fake = Fake::new();
        fake.rule(move |_, line| line.contains(at).then(|| Reply::Json(400, json!({}))));
        let failed = make(&fake, true).await.unwrap_err();
        assert_eq!(failed.gone, gone, "{at}: {}", failed.text);
        let w = fake.world();
        assert!(w.boxes.is_empty(), "{at}: {:?}", w.names());
        assert!(w.networks.is_empty(), "{at}");
        // The login goes with the volume.
        let kept = |l: &&String| l.starts_with("delete cash") && !l.ends_with(" and volumes");
        assert_eq!(w.log.iter().find(kept), None);
    }
    // An answer that is lost, and one that cannot be removed.
    for (at, status) in [("POST /containers/create", 0), ("DELETE /containers", 500)] {
        let fake = Fake::new();
        fake.rule(move |_, line| {
            if line.contains("/start") {
                return Some(Reply::Json(500, json!({})));
            }
            line.contains(at).then(|| match status {
                0 => Reply::Cut,
                _ => Reply::Json(status, json!({})),
            })
        });
        assert!(!make(&fake, false).await.unwrap_err().gone, "{at}");
    }
}

/// Docker made it and its answer was lost. Only the tunnel of this attempt goes, and as one
/// can still come, it does not say that there is none.
#[tokio::test]
async fn a_tunnel_whose_create_was_not_answered_goes_too() {
    for before in [false, true] {
        let fake = Fake::new();
        if before {
            let body = tunnel::body(&role(NEXT), "local:1", "").unwrap();
            fake.world().add(NEXT, body);
        }
        fake.rule(|_, line| {
            line.starts_with("POST /containers/create")
                .then_some(Reply::Lost)
        });
        assert!(!make(&fake, false).await.unwrap_err().gone);
        assert_eq!(fake.world().boxes.len(), usize::from(before));
    }
}

/// A caller that stops waiting leaves nothing either.
#[tokio::test]
async fn an_attempt_that_is_dropped_leaves_nothing() {
    for cleaning in [false, true] {
        let fake = Fake::new();
        fake.world().exit.clear();
        if cleaning {
            // It failed by itself, and the caller goes during the clean-up.
            fake.rule(|_, line| {
                if line.contains("/stop") {
                    return Some(Reply::Late(Duration::from_secs(3), 304, json!({})));
                }
                line.contains("/start").then(|| Reply::Json(500, json!({})))
            });
        }
        let dropped = tokio::time::timeout(Duration::from_millis(1500), make(&fake, false));
        assert!(dropped.await.is_err());
        assert_eq!(fake.world().boxes.len(), 1);
        let gone = async {
            while !fake.world().boxes.is_empty() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        };
        let gone = tokio::time::timeout(Duration::from_secs(6), gone).await;
        assert!(gone.is_ok(), "the tunnel stays: {cleaning}");
    }
}

/// The ready file of an isolated tunnel stays when its gate goes down.
#[tokio::test]
async fn a_ready_tunnel_whose_gate_went_down_is_not_ready() {
    let fake = Fake::new();
    fake.rule(|w, line| {
        let inner = w.find(NEXT).map(|b| b.id.clone());
        if inner.is_some_and(|id| line == format!("POST /containers/{id}/start")) {
            let gate = w.names().into_iter().find(|n| n.contains("-gate-"));
            let gate = gate.unwrap().to_owned();
            w.end(&gate, 1);
        }
        None
    });
    assert!(make(&fake, true).await.unwrap_err().gone);
}

#[tokio::test]
async fn the_state_of_a_gate_is_read_or_an_error() {
    let fake = Fake::new();
    let session = fake.session().await;
    let state = async || gate::state(&session, "ab12").await;
    assert_eq!(state().await, Ok(gate::State::Missing));
    let name = gate::name("ab12");
    let labels = json!({"Labels":{"cashpilot.managed":"true","cashpilot.runtime":"existing-docker","cashpilot.gate-of":"ab12"}});
    fake.world().add(&name, labels);
    assert_eq!(state().await, Ok(gate::State::Down));
    fake.world().run(&name);
    assert_eq!(state().await, Ok(gate::State::Runs));
    fake.world().end(&name, 86);
    assert_eq!(state().await, Ok(gate::State::Tripped));
    fake.world().end(&name, 1);
    assert_eq!(state().await, Ok(gate::State::Down));
    fake.world().get(&name).body = json!({"Labels":{}});
    assert_eq!(state().await, Ok(gate::State::Missing));
    gate::remove(&session, "ab12").await.unwrap();
    assert!(fake.world().find(&name).is_some(), "it is someone else's");
    fake.rule(|_, _| Some(Reply::Json(500, json!({}))));
    assert!(state().await.is_err());
}

#[tokio::test]
async fn a_stop_that_finds_nothing_to_stop_is_done() {
    let fake = Fake::new();
    let session = fake.session().await;
    let id = fake.world().add("a", json!({}));
    engine::stop(&session, &id, 1).await.unwrap();
    engine::stop(&session, "ffff", 1).await.unwrap();
    engine::delete(&session, "ffff", true).await.unwrap();
    fake.rule(|_, _| Some(Reply::Json(500, json!({}))));
    assert!(engine::stop(&session, &id, 1).await.is_err());
}
