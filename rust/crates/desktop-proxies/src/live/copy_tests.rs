use super::{
    LiveHost, LiveProxies, copy,
    fake::{Fake, Reply, World},
    gate, read,
    tunnel::{self, Role},
};
use crate::{
    bindings::{Copy, Counters, LiveCopy, ProxyError, ProxyProvider, Start},
    ledger::{Definition, Traffic},
    probe::{LEFTOVER, SeenTests},
};
use cashpilot_desktop_app::{BoxFuture, SlugLocker};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

impl LiveHost for Fake {
    fn own_ip(&self) -> BoxFuture<'_, String> {
        Box::pin(async { "203.0.113.1".into() })
    }
}

const EARNER: &str = "cashpilot-sample-p7";
const TUNNEL: &str = "cashpilot-tunnel-sample-p7";
const TAG: &str = "ab12";

fn definition() -> Definition {
    Definition {
        kind: "http".into(),
        host: "192.0.2.7".into(),
        port: 8080,
        username: "north".into(),
        password: ["blue", "sky"].concat(),
        ..Default::default()
    }
}

struct Scene {
    fake: Arc<Fake>,
    live: LiveProxies,
}
impl Scene {
    /// A copy as a deploy leaves it, which runs.
    async fn new(isolated: bool) -> Self {
        let fake = Arc::new(Fake::new());
        let role = Role {
            name: TUNNEL,
            service: "sample",
            proxy: Some(7),
        };
        let mut body = tunnel::body(&role, "local:1", "").unwrap();
        if isolated {
            tunnel::isolate(&mut body, TAG);
        }
        let files = tunnel::files(&definition(), "", "sample-p7").await;
        {
            let mut w = fake.world();
            if isolated {
                let name = gate::name(TAG);
                let mine = |gate: &str| json!({"cashpilot.managed":"true","cashpilot.runtime":"existing-docker","cashpilot.gate-of":gate});
                let net = json!({"Id":name,"Name":name,"Labels":mine(TAG),"Internal":true});
                w.networks.insert(name.clone(), net);
                w.add(&name, json!({"Labels":mine(TAG)}));
                w.run(&name);
            }
            let id = w.add(TUNNEL, body.clone());
            w.get(TUNNEL).files = files.unwrap();
            w.run(TUNNEL);
            let mut labels = body["Labels"].clone();
            labels.as_object_mut().unwrap().remove("cashpilot.role");
            labels.as_object_mut().unwrap().remove("cashpilot.gate");
            let mode = format!("container:{id}");
            let earner = json!({"Labels":labels,"HostConfig":{"NetworkMode":mode,"RestartPolicy":{"Name":"no"}}});
            w.add(EARNER, earner);
            w.run(EARNER);
        }
        let live = LiveProxies::new(fake.clone());
        Self { fake, live }
    }
    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.fake.world()
    }
    /// The same copy on more proxies.
    fn more(&self, ids: std::ops::Range<i64>) {
        let mut w = self.world();
        for id in ids {
            let mut tunnel = String::new();
            for (name, of) in [
                (TUNNEL, "cashpilot-tunnel-sample"),
                (EARNER, "cashpilot-sample"),
            ] {
                let mut body = w.find(name).unwrap().body.clone();
                body["Labels"]["cashpilot.proxy"] = json!(id.to_string());
                if name == EARNER {
                    body["HostConfig"]["NetworkMode"] = json!(format!("container:{tunnel}"));
                }
                tunnel = w.add(&format!("{of}-p{id}"), body);
                w.run(&format!("{of}-p{id}"));
            }
        }
    }
    fn down(&self) {
        let mut w = self.world();
        w.end(EARNER, 0);
        w.end(TUNNEL, 0);
    }
    async fn start(&self, unless_tripped: bool, d: &Definition) -> Result<String, ProxyError> {
        let (held, _guard) = SlugLocker::new().try_lock("sample").unwrap();
        let start = Start {
            copy: at(&held),
            definition: d,
            own_ip: "203.0.113.1",
            unless_tripped,
            clean: &|text| text.replace("north", "***"),
            counted: &|t| self.count(t),
        };
        self.live.start(start).await
    }
    async fn stop(&self) -> Result<bool, ProxyError> {
        let (held, _guard) = SlugLocker::new().try_lock("sample").unwrap();
        self.live.stop(at(&held)).await
    }
    async fn remove(&self) -> Result<(), ProxyError> {
        let (held, _guard) = SlugLocker::new().try_lock("sample").unwrap();
        self.live.remove(at(&held)).await
    }
    async fn repair(&self, down: bool) -> Result<(), ProxyError> {
        let (held, _guard) = SlugLocker::new().try_lock("sample").unwrap();
        self.live.repair(at(&held), down, &|t| self.count(t)).await
    }
    fn count(&self, t: Traffic) {
        let sum = t.rx.zip(t.tx).map(|(rx, tx)| rx + tx);
        self.world().log.push(format!("count {sum:?}"));
    }
    async fn status(&self) -> LiveCopy {
        let mut all = self.live.status(true).await.unwrap();
        assert_eq!(all.len(), 1);
        all.remove(0)
    }
    fn log(&self) -> Vec<String> {
        let name = |l: String| l.replace(TUNNEL, "tunnel").replace(EARNER, "earner");
        let name = |l: String| name(l).replace(&gate::name(TAG), "gate");
        self.fake.take_log().into_iter().map(name).collect()
    }
}
fn at(held: &cashpilot_desktop_app::HeldSlug) -> Copy<'_> {
    Copy {
        held,
        id: 7,
        stop_timeout_secs: 30,
    }
}
fn text(e: ProxyError) -> String {
    e.message().to_owned()
}

#[tokio::test]
async fn a_start_brings_up_the_tunnel_then_the_earner() {
    let s = Scene::new(false).await;
    s.down();
    let id = s.start(true, &definition()).await.unwrap();
    assert_eq!(id, s.world().find(TUNNEL).unwrap().id);
    assert_eq!(s.log(), ["hand tunnel", "start tunnel", "start earner"]);
    assert_eq!(
        s.world().find(TUNNEL).unwrap().files["own_ip"],
        "203.0.113.1"
    );
    // The fence is asked for before the tunnel starts and once it runs.
    assert!(s.fake.fence_asked.load(SeqCst) >= 3);
    // On the same settings nothing is stopped.
    s.start(true, &definition()).await.unwrap();
    assert_eq!(s.log(), ["restart earner"]);
    // Other ones replace all that the tunnel had.
    let other = Definition {
        username: String::new(),
        password: String::new(),
        ..definition()
    };
    s.start(true, &other).await.unwrap();
    assert_eq!(
        s.log(),
        [
            "stop earner",
            "count Some(0)",
            "stop tunnel",
            "hand tunnel",
            "start tunnel",
            "start earner"
        ]
    );
    assert_eq!(s.world().find(TUNNEL).unwrap().files["proxy_auth"], "");
    // A fence that cannot be applied lets nothing start.
    s.down();
    *s.fake.fence.lock().unwrap() = Err("no fence".into());
    let e = text(s.start(true, &definition()).await.unwrap_err());
    assert!(e.contains("no fence"), "{e}");
    assert_eq!(s.log(), ["hand tunnel"]);
}

/// The login of such a copy is a file in the container, so it must stay the same container.
#[tokio::test]
async fn a_copy_with_its_login_in_a_file_stops_and_starts_as_it_is() {
    let s = Scene::new(false).await;
    let before = {
        let mut w = s.world();
        let earner = w.get(EARNER);
        earner.body["Entrypoint"] = json!(["/run/cashpilot-secret/cashpilot-env"]);
        earner.body["Cmd"] = json!(["/app/run", "-pass", "${LOGIN}"]);
        earner.body["Labels"]["cashpilot.secret-env"] = json!("LOGIN");
        earner.body["Labels"]["cashpilot.secret-env-entrypoint"] = json!("1");
        (earner.id.clone(), earner.body.clone())
    };
    assert!(s.stop().await.unwrap());
    assert_eq!(s.log(), ["stop tunnel", "stop earner"]);
    s.start(true, &definition()).await.unwrap();
    assert_eq!(s.log(), ["hand tunnel", "start tunnel", "start earner"]);
    let w = s.world();
    let earner = w.find(EARNER).unwrap();
    assert_eq!((earner.id.clone(), earner.body.clone()), before);
}

#[tokio::test]
async fn an_isolated_copy_starts_on_a_new_gate() {
    let s = Scene::new(true).await;
    s.world().end(&gate::name(TAG), 1);
    s.start(true, &definition()).await.unwrap();
    assert_eq!(
        s.log(),
        [
            "stop earner",
            "count Some(0)",
            "stop tunnel",
            "hand tunnel",
            "stop gate",
            "delete gate and volumes",
            "create gate",
            "connect gate",
            "hand gate",
            "start gate",
            "hand tunnel",
            "start tunnel",
            "start earner"
        ]
    );
    assert!(
        s.world()
            .find(TUNNEL)
            .unwrap()
            .files
            .contains_key("gate_ip")
    );
}

/// Docker's network of an earner is that of the tunnel it was made with. A name says nothing.
#[tokio::test]
async fn an_earner_outside_its_tunnel_never_starts() {
    for mode in ["bridge", "container:ffff", &format!("container:{TUNNEL}")] {
        for up in [false, true] {
            let s = Scene::new(false).await;
            s.world().get(EARNER).body["HostConfig"]["NetworkMode"] = json!(mode);
            if !up {
                s.down();
            }
            let c = s.status().await;
            assert_eq!((c.needs, &*c.problem), (up, read::APART), "{mode}");
            let e = text(s.start(false, &definition()).await.unwrap_err());
            assert!(e.contains("Deploy it again"), "{e}");
            let stopped = if up { vec!["stop earner"] } else { vec![] };
            assert_eq!(s.log(), stopped, "{mode}");
            if up {
                s.world().run(EARNER);
                let e = text(s.repair(false).await.unwrap_err());
                assert_eq!(
                    (&*e, s.log()),
                    (read::APART, stopped.iter().map(|s| s.to_string()).collect())
                );
            }
        }
    }
}

/// The earner's network can change between the first look and its start.
#[tokio::test]
async fn the_network_is_read_again_right_before_the_earner_starts() {
    let s = Scene::new(false).await;
    s.down();
    s.fake.rule(|w, line| {
        if line.ends_with("/start")
            && line.starts_with("POST /containers")
            && w.find(TUNNEL).unwrap().status == "exited"
        {
            w.get(EARNER).body["HostConfig"]["NetworkMode"] = json!("bridge");
        }
        None
    });
    assert!(s.start(false, &definition()).await.is_err());
    assert_eq!(s.log(), ["hand tunnel", "start tunnel", "stop tunnel"]);
}

/// A tunnel that starts again, or a gate that ends, just while the earner starts.
#[tokio::test]
async fn an_earner_is_stopped_when_its_tunnel_changed_during_the_start() {
    for what in ["again", "gate", "proof", "cut"] {
        let s = Scene::new(true).await;
        s.world().end(EARNER, 0);
        let earner = s.world().find(EARNER).unwrap().id.clone();
        s.fake.rule(move |w, line| {
            if line != format!("POST /containers/{earner}/start") {
                return None;
            }
            match what {
                "again" => w.run(TUNNEL),
                "gate" => w.end(&gate::name(TAG), 1),
                "proof" => w.get(TUNNEL).ready.clear(),
                // It runs, and nobody hears of it. The tunnel is gone by then.
                _ => {
                    w.end(TUNNEL, 0);
                    w.run(EARNER);
                    return Some(Reply::Cut);
                }
            }
            None
        });
        assert!(s.repair(false).await.is_err(), "{what}");
        assert_eq!(s.log().last().unwrap(), "stop earner", "{what}");
        assert_eq!(s.world().find(EARNER).unwrap().status, "exited");
    }
}

#[tokio::test]
async fn an_earner_that_is_down_or_older_than_its_tunnels_run_is_started() {
    let s = Scene::new(false).await;
    let c = s.status().await;
    assert!(!c.needs && c.app_starts && c.runs());
    assert_eq!(
        (c.traffic.rx, &*c.traffic.exit_ip),
        (Some(0), "203.0.113.7")
    );
    s.world().run(TUNNEL);
    assert!(s.status().await.needs);
    // Not for one that is to be down.
    s.repair(true).await.unwrap();
    assert_eq!(s.log(), [""; 0]);
    s.repair(false).await.unwrap();
    assert_eq!(s.log(), ["restart earner"]);
    assert!(!s.status().await.needs);
    s.repair(false).await.unwrap();
    s.world().end(EARNER, 0);
    s.repair(true).await.unwrap();
    assert_eq!(s.log(), [""; 0]);
    s.repair(false).await.unwrap();
    assert_eq!(s.log(), ["start earner"]);
    // As texts these two are the other way round.
    let ran = |tunnel: &str, earner: &str| {
        let mut w = s.world();
        w.get(TUNNEL).started_at = format!("2026-01-01T00:00:00{tunnel}");
        w.get(EARNER).started_at = format!("2026-01-01T00:00:00{earner}");
    };
    ran(".1Z", ".12Z");
    assert!(!s.status().await.needs);
    ran(".12Z", ".1Z");
    assert!(s.status().await.needs);
    // Without its proof nothing starts behind it.
    s.world().get(TUNNEL).ready.clear();
    assert!(!s.status().await.needs);
    s.repair(false).await.unwrap();
    assert_eq!(s.log(), [""; 0]);
}

#[tokio::test]
async fn a_tunnel_without_its_gate_is_stopped_with_its_earner() {
    for (exit, tripped) in [(1, false), (86, true)] {
        let s = Scene::new(true).await;
        s.world().end(&gate::name(TAG), exit);
        let c = s.status().await;
        assert_eq!((c.needs, c.tripped), (true, tripped));
        s.repair(tripped).await.unwrap();
        assert_eq!(
            s.log(),
            ["stop earner", "count Some(0)", "stop tunnel", "stop gate"]
        );
        let c = s.status().await;
        assert_eq!(
            (c.needs, c.tripped, &*c.tunnel_status),
            (false, tripped, "exited")
        );
        let started = s.start(true, &definition()).await;
        assert_eq!(matches!(started, Err(ProxyError::Tripped(_))), tripped);
        assert_eq!(s.log().contains(&"start earner".into()), !tripped);
        // Only the user starts it after that.
        s.start(false, &definition()).await.unwrap();
    }
}

#[tokio::test]
async fn what_cannot_be_read_starts_nothing_and_is_no_trip() {
    let s = Scene::new(true).await;
    s.down();
    s.world().end(&gate::name(TAG), 86);
    s.fake.rule(|_, line| {
        let gate = line.starts_with("GET /containers/cashpilot-tunnel-gate");
        gate.then(|| Reply::Json(500, json!({})))
    });
    let c = s.status().await;
    assert!(!c.tripped && !c.app_starts && !c.needs && !c.problem.is_empty());
    let e = s.start(true, &definition()).await.unwrap_err();
    assert!(matches!(e, ProxyError::Failed(_)));
    assert!(s.repair(true).await.is_err());
    assert_eq!(s.log(), [""; 0]);
    // The same for its tunnel, which the listing alone shows.
    let s = Scene::new(false).await;
    let id = s.world().find(TUNNEL).unwrap().id.clone();
    s.fake
        .rule(move |_, line| line.contains(&id).then(|| Reply::Json(500, json!({}))));
    let c = s.status().await;
    assert_eq!(&*c.tunnel_status, "running");
    assert!(!c.app_starts && !c.needs && c.traffic.rx.is_none() && !c.problem.is_empty());
}

/// Docker starts a tunnel of an earlier version by itself, also one that was stopped by the
/// watchdog in it.
#[tokio::test]
async fn a_tunnel_of_an_earlier_version_loses_its_policy_in_place() {
    for down in [false, true] {
        let s = Scene::new(false).await;
        let policy = json!({"Name":"unless-stopped"});
        s.world().get(TUNNEL).body["HostConfig"]["RestartPolicy"] = policy.clone();
        s.world().get(TUNNEL).bytes = Some((5, 6));
        let c = s.status().await;
        assert!(c.needs && !c.app_starts && c.runs());
        s.repair(down).await.unwrap();
        assert_eq!(s.log(), ["policy tunnel no"]);
        let c = s.status().await;
        assert!(!c.needs && c.app_starts && c.runs());
        assert_eq!(c.traffic.rx, Some(5));
        // It does not hold up what the copy needs besides.
        s.world().get(TUNNEL).body["HostConfig"]["RestartPolicy"] = policy;
        s.world().end(EARNER, 0);
        s.fake.rule(|_, line| {
            line.ends_with("/update")
                .then(|| Reply::Json(500, json!({})))
        });
        assert!(text(s.repair(down).await.unwrap_err()).contains("by itself"));
        assert_eq!(s.log(), if down { vec![] } else { vec!["start earner"] });
    }
}

/// A stop that was cut off by the end of the app leaves an earner or a gate.
#[tokio::test]
async fn what_is_left_of_a_copy_that_is_down_is_stopped() {
    let s = Scene::new(true).await;
    s.world().end(TUNNEL, 0);
    let c = s.status().await;
    assert_eq!(
        (c.needs, &*c.status, &*c.tunnel_status),
        (true, "exited", "exited")
    );
    s.repair(false).await.unwrap();
    assert_eq!(s.log(), [""; 0], "a start does it all");
    s.repair(true).await.unwrap();
    assert_eq!(s.log(), ["stop gate", "stop earner"]);
    assert!(!s.status().await.needs);
}

#[tokio::test]
async fn a_stop_takes_the_tunnel_first_and_says_whether_it_ran() {
    let s = Scene::new(true).await;
    assert!(s.stop().await.unwrap());
    assert_eq!(s.log(), ["stop tunnel", "stop gate", "stop earner"]);
    assert!(!s.stop().await.unwrap());
    assert_eq!(
        s.world()
            .asked
            .iter()
            .filter(|l| l.contains("/stop?t=30"))
            .count(),
        1
    );
    // Its gate runs on although the tunnel is down.
    s.world().run(&gate::name(TAG));
    s.log();
    s.stop().await.unwrap();
    assert_eq!(s.log(), ["stop gate"]);
    s.world().boxes.clear();
    assert!(matches!(s.stop().await, Err(ProxyError::Missing(_))));
}

#[tokio::test]
async fn a_removal_keeps_the_data_and_takes_the_login() {
    let s = Scene::new(true).await;
    s.remove().await.unwrap();
    assert_eq!(
        s.log(),
        [
            "stop earner",
            "delete earner",
            "stop tunnel",
            "delete tunnel and volumes",
            "stop gate",
            "delete gate and volumes",
            "delete network gate"
        ]
    );
    s.remove().await.unwrap();
    // No tunnel goes while its earner stays.
    let s = Scene::new(false).await;
    s.fake
        .rule(|_, line| line.contains("v=0").then(|| Reply::Json(500, json!({}))));
    assert!(s.remove().await.is_err());
    assert_eq!(s.world().names(), [TUNNEL, EARNER]);
}

/// The names of a copy can belong to something that is not ours.
#[tokio::test]
async fn what_is_not_ours_is_never_touched() {
    for (label, value) in [
        ("cashpilot.managed", ""),
        ("cashpilot.runtime", "other"),
        ("cashpilot.service", "other"),
        ("cashpilot.proxy", "8"),
    ] {
        let s = Scene::new(false).await;
        for name in [EARNER, TUNNEL] {
            s.world().get(name).body["Labels"][label] = json!(value);
        }
        assert!(matches!(s.stop().await, Err(ProxyError::Missing(_))));
        assert!(matches!(
            s.start(false, &definition()).await,
            Err(ProxyError::Missing(_))
        ));
        s.remove().await.unwrap();
        s.repair(true).await.unwrap();
        assert_eq!(s.log(), [""; 0], "{label}");
    }
}

/// Docker 29 does not start a tunnel again that has its volume in the short form.
#[tokio::test]
async fn an_old_tunnel_that_does_not_start_again_is_to_be_deployed() {
    for old in [false, true] {
        let s = Scene::new(false).await;
        s.down();
        if old {
            s.world().get(TUNNEL).body["Volumes"] = json!({"/run/cashpilot-secret":{}});
        }
        s.fake.rule(|_, line| {
            line.ends_with("/start")
                .then(|| Reply::Json(500, json!({})))
        });
        let e = text(s.start(true, &definition()).await.unwrap_err());
        assert_eq!(e.contains("Deploy the copy again"), old, "{e}");
    }
}

/// A log is cut, and a login that is cut is not found any more. So it goes out before that.
#[tokio::test]
async fn a_log_goes_through_the_cleaner_before_it_is_cut() {
    let s = Scene::new(false).await;
    s.down();
    s.fake.rule(|w, line| {
        if line.contains("/logs?") {
            return Some(Reply::Json(
                200,
                json!(format!("as north {}", "x".repeat(294))),
            ));
        }
        if line.ends_with("/start") && line.starts_with("POST /containers") {
            let id = line.split('/').nth(2).unwrap().to_owned();
            w.run(&id);
            w.end(&id, 1);
            return Some(Reply::Json(204, json!({})));
        }
        None
    });
    let e = text(s.start(true, &definition()).await.unwrap_err());
    assert!(e.contains("xxx") && !e.contains("orth"), "{e}");
}

#[tokio::test]
async fn one_copy_that_hangs_does_not_hide_the_others() {
    let s = Scene::new(false).await;
    s.more(8..13);
    {
        let mut w = s.world();
        // Neither part of a copy nor of this app.
        let body = w.find(TUNNEL).unwrap().body.clone();
        w.add(&format!("{TUNNEL}-next"), body);
        let hangs = w.find(TUNNEL).unwrap().id.clone();
        w.rule = Some(Box::new(move |_, line| {
            line.contains(&hangs).then_some(Reply::Silent)
        }));
    }
    let began = std::time::Instant::now();
    let all = s.live.status(true).await.unwrap();
    assert!(began.elapsed() < Duration::from_secs(12));
    let shown = |c: &LiveCopy| (c.id, c.traffic.rx, c.app_starts, c.problem.is_empty());
    assert_eq!(shown(&all[0]), (7, None, false, false));
    assert_eq!((all.len(), &*all[0].tunnel_status), (6, "running"));
    for (c, id) in all[1..].iter().zip(8..) {
        assert_eq!(shown(c), (id, Some(0), true, true));
    }
    s.fake.rule(|_, _| Some(Reply::Json(500, json!({}))));
    assert!(s.live.status(true).await.is_err());
}

/// Together they would take longer than whoever asks waits, and then nobody is counted.
#[tokio::test]
async fn many_copies_that_hang_do_not_cost_the_listing() {
    let s = Scene::new(false).await;
    s.more(8..28);
    let slow = |b: &&super::fake::Box_| {
        let id = b.body["Labels"]["cashpilot.proxy"].as_str().unwrap();
        id.parse::<i64>().unwrap() >= 10
    };
    let ids = |w: &World| w.boxes.iter().filter(slow).map(|b| b.id.clone()).collect();
    let hangs: Vec<_> = ids(&s.world());
    s.fake.rule(move |_, line| {
        hangs
            .iter()
            .any(|id| line.contains(id))
            .then_some(Reply::Silent)
    });
    let began = std::time::Instant::now();
    let all = s.live.status(true).await.unwrap();
    // One after the other the slow ones take 15 seconds.
    assert!(began.elapsed() < Duration::from_secs(11));
    assert_eq!(all.len(), 21);
    for c in &all {
        let read = c.id < 10;
        assert_eq!(c.traffic.rx, read.then_some(0), "{}", c.id);
        assert_eq!(c.counters == Counters::Read, read, "{}", c.id);
        assert_eq!(c.problem.is_empty(), read, "{}", c.id);
        assert_eq!(c.tunnel_status, "running", "{}", c.id);
    }
}

/// How many copies are asked for at the same time.
#[tokio::test]
async fn copies_are_read_side_by_side() {
    let s = Scene::new(false).await;
    for id in 8..14 {
        let mut body = s.world().find(EARNER).unwrap().body.clone();
        body["Labels"]["cashpilot.proxy"] = json!(id.to_string());
        s.world().add(&format!("cashpilot-sample-p{id}"), body);
    }
    let opened = Arc::new(AtomicUsize::new(0));
    let count = opened.clone();
    s.fake.rule(move |_, line| {
        if line.contains("_ping") || line.contains("/info") {
            count.fetch_add(1, SeqCst);
        }
        None
    });
    s.fake.session().await;
    let one = opened.swap(0, SeqCst);
    assert_eq!(s.live.status(false).await.unwrap().len(), 7);
    // One for the listing, which goes on with the copies, and three beside it. The one of the
    // copy with a tunnel is replaced after its proof.
    assert!(
        (4 * one..=5 * one).contains(&opened.load(SeqCst)),
        "{one} {opened:?}"
    );
}

fn aged(seen: &mut SeenTests) {
    let old = tokio::time::Instant::now() - LEFTOVER;
    seen.values_mut().for_each(|at| *at = old);
}

/// A tunnel that a deploy never put in place holds a login.
#[tokio::test]
async fn a_leftover_of_a_deploy_goes_once_it_is_old_and_unused() {
    let s = Scene::new(false).await;
    let next = format!("{TUNNEL}-next");
    let mut body = s.world().find(TUNNEL).unwrap().body.clone();
    tunnel::isolate(&mut body, "cd34");
    let id = s.world().add(&next, body);
    let session = s.fake.session().await;
    let mut seen = SeenTests::new();
    assert_eq!(copy::leftovers(&session, &mut seen).await.unwrap(), []);
    aged(&mut seen);
    let found = copy::leftovers(&session, &mut seen).await.unwrap();
    assert_eq!(found, [("sample".to_owned(), 7)]);
    let (held, _guard) = SlugLocker::new().try_lock("sample").unwrap();
    // An earner that points to it says that the deploy got that far.
    let mode = s.world().find(EARNER).unwrap().body["HostConfig"]["NetworkMode"].clone();
    let points = |mode: Value| s.world().get(EARNER).body["HostConfig"]["NetworkMode"] = mode;
    points(json!(format!("container:{id}")));
    s.live.clear(at(&held)).await.unwrap();
    assert_eq!(s.log(), [""; 0]);
    points(mode);
    s.live.clear(at(&held)).await.unwrap();
    assert_eq!(
        s.log(),
        ["stop tunnel-next", "delete tunnel-next and volumes"]
    );
    assert_eq!(s.world().names(), [TUNNEL, EARNER]);
    s.live.clear(at(&held)).await.unwrap();
}

#[tokio::test]
async fn a_gate_without_its_tunnel_goes_once_it_is_old() {
    let s = Scene::new(true).await;
    {
        let mut w = s.world();
        // One that only has its network, one of somebody else, and one with another name.
        for (tag, label, runtime) in [
            ("cd34", "cd34", "existing-docker"),
            ("ef56", "ef56", "other"),
            ("0a0b", "0a0c", "existing-docker"),
        ] {
            let name = gate::name(tag);
            let labels = json!({"cashpilot.managed":"true","cashpilot.runtime":runtime,"cashpilot.gate-of":label});
            w.networks
                .insert(name.clone(), json!({"Id":name,"Name":name,"Labels":labels}));
        }
    }
    let session = s.fake.session().await;
    let mut seen = SeenTests::new();
    copy::sweep_gates(&session, &mut seen).await.unwrap();
    aged(&mut seen);
    assert_eq!(s.log(), [""; 0]);
    copy::sweep_gates(&session, &mut seen).await.unwrap();
    assert_eq!(s.log(), [format!("delete network {}", gate::name("cd34"))]);
    // The one with a tunnel goes after its tunnel did, as late as any other.
    s.world().boxes.retain(|b| b.name != TUNNEL);
    copy::sweep_gates(&session, &mut seen).await.unwrap();
    assert_eq!(s.log(), [""; 0]);
    aged(&mut seen);
    copy::sweep_gates(&session, &mut seen).await.unwrap();
    assert_eq!(
        s.log(),
        [
            "stop gate",
            "delete gate and volumes",
            "delete network gate"
        ]
    );
}

/// Whatever its tunnel, its gate and their answers say.
#[tokio::test]
async fn an_earner_outside_its_tunnel_is_stopped_whatever_the_rest_says() {
    let gate = gate::name(TAG);
    for what in [
        "tunnel down",
        "no tunnel",
        "other container",
        "gate down",
        "gate tripped",
        "gate unreadable",
        "gate unreadable, other container",
        "tunnel unreadable",
        "stopped by its owner",
    ] {
        let s = Scene::new(true).await;
        let id = s.world().find(TUNNEL).unwrap().id.clone();
        s.world().get(EARNER).body["HostConfig"]["NetworkMode"] = json!("bridge");
        match what {
            "tunnel down" | "stopped by its owner" => s.world().end(TUNNEL, 0),
            "no tunnel" => s.world().boxes.retain(|b| b.name != TUNNEL),
            "other container" => {
                let mut w = s.world();
                let other = w.add("other", json!({}));
                w.boxes.retain(|b| b.name != TUNNEL);
                let mode = json!(format!("container:{other}"));
                w.get(EARNER).body["HostConfig"]["NetworkMode"] = mode;
            }
            "gate down" => s.world().end(&gate, 1),
            "gate tripped" => s.world().end(&gate, 86),
            _ => {
                if what.ends_with("other container") {
                    let mut w = s.world();
                    let mode = json!(format!("container:{}", w.add("other", json!({}))));
                    w.get(EARNER).body["HostConfig"]["NetworkMode"] = mode;
                }
                let names = if what.starts_with("gate") {
                    [gate.clone(), gate.clone()]
                } else {
                    [id, TUNNEL.into()]
                };
                s.fake.rule(move |_, line| {
                    let of = names
                        .iter()
                        .any(|n| line.contains(&format!("/containers/{n}/")));
                    of.then(|| Reply::Json(500, json!({})))
                });
            }
        }
        let c = s.status().await;
        assert!(c.outside && c.needs, "{what}");
        assert_eq!(
            (&*c.status, &*c.problem),
            ("running", read::APART),
            "{what}"
        );
        let e = text(s.repair(what == "stopped by its owner").await.unwrap_err());
        assert_eq!(
            (&*e, s.log()),
            (read::APART, vec!["stop earner".to_owned()]),
            "{what}"
        );
        let c = s.status().await;
        assert!(!c.outside, "{what}");
    }
}

/// The rest of the copy can hang for longer than the copy has.
#[tokio::test]
async fn an_earner_outside_is_seen_also_when_the_rest_hangs() {
    let s = Scene::new(true).await;
    let id = s.world().find(TUNNEL).unwrap().id.clone();
    // The tunnel was made anew, and the earner has the network of another container.
    let other = s.world().add("other", json!({}));
    for (mode, hangs) in [
        ("bridge".to_owned(), id),
        (format!("container:{other}"), gate::name(TAG)),
    ] {
        s.world().get(EARNER).body["HostConfig"]["NetworkMode"] = json!(mode);
        s.fake
            .rule(move |_, line| line.contains(&hangs).then_some(Reply::Silent));
        let c = s.status().await;
        assert!(c.outside && c.needs, "{mode}");
        assert_eq!(c.problem, read::APART);
    }
}

/// The network of a container that is gone leads nowhere. The tunnel can also have another
/// name for a while.
#[tokio::test]
async fn an_earner_without_any_way_out_is_left_alone() {
    for what in ["gone", "renamed"] {
        let s = Scene::new(false).await;
        if what == "gone" {
            s.world().boxes.retain(|b| b.name != TUNNEL);
        } else {
            s.world().get(TUNNEL).name = format!("{TUNNEL}-next");
        }
        assert!(!s.status().await.outside, "{what}");
        s.repair(false).await.unwrap();
        assert_eq!(s.log(), [""; 0], "{what}");
    }
}

/// Nothing is known then, so nothing is done, but it is told.
#[tokio::test]
async fn an_earner_whose_network_is_not_said_is_neither_started_nor_stopped() {
    for (mode, gone) in [
        (json!(null), false),
        (json!(""), false),
        (json!("container:aa"), true),
    ] {
        let s = Scene::new(false).await;
        s.world().get(EARNER).body["HostConfig"]["NetworkMode"] = mode;
        if gone {
            s.world().boxes.retain(|b| b.name != TUNNEL);
            s.fake.rule(|_, line| {
                line.contains("/containers/aa/")
                    .then(|| Reply::Json(500, json!({})))
            });
        }
        let c = s.status().await;
        assert!(!c.outside && !c.app_starts && c.needs);
        assert!(
            c.problem.contains("does not say which network"),
            "{}",
            c.problem
        );
        let e = text(s.repair(false).await.unwrap_err());
        assert_eq!(e, c.problem);
        if !gone {
            assert_eq!(text(s.start(false, &definition()).await.unwrap_err()), e);
        }
        assert_eq!(s.log(), [""; 0]);
        // One that is down has nothing to tell in each pass.
        s.world().end(EARNER, 0);
        assert!(!s.status().await.needs);
    }
}

/// Neither a gate with the login nor a tunnel without its proof runs on after a failure.
#[tokio::test]
async fn a_start_that_fails_stops_what_it_began() {
    for what in ["fence", "start", "gate", "earner"] {
        let s = Scene::new(true).await;
        s.down();
        s.world().end(&gate::name(TAG), 0);
        let tunnel = s.world().find(TUNNEL).unwrap().id.clone();
        let earner = s.world().find(EARNER).unwrap().id.clone();
        let fake = Arc::downgrade(&s.fake);
        s.fake.rule(move |w, line| {
            let starts = |id: &str| line == format!("POST /containers/{id}/start");
            match what {
                "fence"
                    if line.starts_with(&format!("PUT /containers/{tunnel}/"))
                        && w.names().contains(&&*gate::name(TAG))
                        && w.find(&gate::name(TAG)).unwrap().status == "running" =>
                {
                    // Its gate runs by now.
                    *fake.upgrade().unwrap().fence.lock().unwrap() = Err("no fence".into());
                    None
                }
                // It runs all the same.
                "start" if starts(&tunnel) => {
                    w.run(TUNNEL);
                    Some(Reply::Json(500, json!({})))
                }
                "gate" if starts(&tunnel) => {
                    w.end(&gate::name(TAG), 86);
                    None
                }
                "earner" if starts(&earner) => Some(Reply::Json(500, json!({}))),
                _ => None,
            }
        });
        let e = text(s.start(true, &definition()).await.unwrap_err());
        // The first error is the one that is shown.
        let want = match what {
            "fence" => "no fence",
            "gate" => "within 45 s",
            _ => "HTTP 500",
        };
        assert!(e.contains(want), "{what}: {e}");
        let state = |name: &str| s.world().find(name).unwrap().status.clone();
        assert_eq!(
            [TUNNEL, &gate::name(TAG)].map(state),
            ["exited"; 2],
            "{what}"
        );
        let left = s.status().await;
        assert_eq!(
            (left.needs, left.tripped),
            (false, what == "gate"),
            "{what}"
        );
    }
}

/// A tunnel that ran before the start goes on, and so does its gate.
#[tokio::test]
async fn a_start_that_fails_leaves_a_tunnel_that_ran_before() {
    let s = Scene::new(true).await;
    s.world().end(EARNER, 0);
    let earner = s.world().find(EARNER).unwrap().id.clone();
    s.fake.rule(move |_, line| {
        (line == format!("POST /containers/{earner}/start")).then(|| Reply::Json(500, json!({})))
    });
    assert!(s.start(true, &definition()).await.is_err());
    assert_eq!(s.log(), [""; 0]);
    assert_eq!(s.world().find(TUNNEL).unwrap().status, "running");
}

/// The same when nobody waits for the start any more. The next one begins after that.
#[tokio::test]
async fn a_start_that_is_cut_off_stops_what_it_began() {
    let s = Scene::new(true).await;
    s.down();
    s.world().end(&gate::name(TAG), 0);
    let tunnel = s.world().find(TUNNEL).unwrap().id.clone();
    let starting = tunnel.clone();
    s.fake.rule(move |w, line| {
        if line == format!("POST /containers/{starting}/start") {
            w.run(TUNNEL);
            w.get(TUNNEL).ready.clear();
            return Some(Reply::Json(204, json!({})));
        }
        if line.starts_with(&format!("POST /containers/{starting}/stop")) {
            w.log.push("stop tunnel".into());
            w.end(TUNNEL, 0);
            return Some(Reply::Late(Duration::from_millis(700), 204, json!({})));
        }
        None
    });
    let d = definition();
    let cut = tokio::time::timeout(Duration::from_secs(4), s.start(true, &d));
    assert!(cut.await.is_err());
    // Neither the gate of the next start nor its tunnel is stopped by what is still undone.
    let runs =
        || [TUNNEL, &gate::name(TAG)].map(|n| s.world().find(n).unwrap().status == "running");
    assert_eq!(runs(), [true; 2]);
    s.log();
    assert!(s.repair(false).await.is_ok());
    assert_eq!(s.log(), ["stop tunnel", "stop gate"]);
    assert_eq!(runs(), [false; 2]);
    // An error whose clean-up is cut off is the same.
    let stopping = Arc::new(tokio::sync::Notify::new());
    let asked = stopping.clone();
    s.fake.rule(move |_, line| {
        if line == format!("POST /containers/{tunnel}/start") {
            return Some(Reply::Json(500, json!({})));
        }
        line.contains(&format!("{tunnel}/stop")).then(|| {
            asked.notify_one();
            Reply::Late(Duration::from_millis(700), 304, json!({}))
        })
    });
    tokio::select! {
        _ = s.start(true, &d) => panic!("the start did not wait for its clean-up"),
        _ = stopping.notified() => {}
    }
    assert_eq!(runs(), [false, true]);
    s.repair(false).await.unwrap();
    assert_eq!(runs(), [false; 2]);
}

/// The isolation is switched after the gate of a tunnel was made for the network before.
#[tokio::test]
async fn a_start_ends_when_the_isolation_is_changed_meanwhile() {
    for at in ["hand", "start"] {
        let s = Scene::new(true).await;
        s.down();
        s.world().end(&gate::name(TAG), 0);
        let tunnel = s.world().find(TUNNEL).unwrap().id.clone();
        let fake = Arc::downgrade(&s.fake);
        s.fake.rule(move |w, line| {
            let gate = w
                .find(&gate::name(TAG))
                .is_some_and(|g| g.status == "running");
            let what = if at == "hand" { "/archive" } else { "/start" };
            if gate && line.contains(&format!("{tunnel}{what}")) {
                *fake.upgrade().unwrap().fence.lock().unwrap() = Ok("cashpilot-isolated".into());
            }
            None
        });
        let e = text(s.start(true, &definition()).await.unwrap_err());
        assert!(e.contains(tunnel::CHANGED), "{at}: {e}");
        let log = s.log();
        assert_eq!(log.contains(&"start tunnel".into()), at == "start");
        assert!(!log.contains(&"start earner".into()));
        assert_eq!(log[log.len() - 2..], ["stop tunnel", "stop gate"], "{at}");
    }
}

/// The names of a gate and its network can belong to something that is not ours.
#[tokio::test]
async fn only_a_gate_of_this_app_is_touched() {
    let name = gate::name(TAG);
    for (label, value) in [("cashpilot.managed", ""), ("cashpilot.runtime", "other")] {
        let s = Scene::new(true).await;
        s.world().get(&name).body["Labels"][label] = json!(value);
        s.world().networks.get_mut(&name).unwrap()["Labels"][label] = json!(value);
        let session = s.fake.session().await;
        assert_eq!(gate::state(&session, TAG).await, Ok(gate::State::Missing));
        gate::stop(&session, TAG, 2).await.unwrap();
        gate::remove(&session, TAG).await.unwrap();
        assert_eq!(s.log(), [""; 0], "{label}");
        // Neither is used for a new gate.
        s.down();
        let e = s.start(false, &definition()).await;
        assert!(text(e.unwrap_err()).contains(&name), "{label}");
        s.world().boxes.retain(|b| b.name != name);
        let e = s.start(false, &definition()).await;
        assert!(text(e.unwrap_err()).contains(&name), "{label}");
        let made = |l: &String| l.starts_with("create") || l.starts_with("delete");
        assert!(!s.log().iter().any(made));
        // The clean-up leaves it too.
        s.world().boxes.retain(|b| b.name != TUNNEL);
        let mut seen = SeenTests::new();
        copy::sweep_gates(&session, &mut seen).await.unwrap();
        assert!(seen.is_empty(), "{label}");
    }
}

/// A tag comes from a label, and a label can say anything.
#[tokio::test]
async fn a_tag_of_another_form_gets_into_no_path() {
    for tag in ["x/../../info?a=", "ab12/json?", "é", "ab 12"] {
        let s = Scene::new(true).await;
        s.world().get(TUNNEL).body["Labels"]["cashpilot.gate"] = json!(tag);
        let session = s.fake.session().await;
        s.world().asked.clear();
        assert_eq!(gate::state(&session, tag).await, Ok(gate::State::Missing));
        gate::stop(&session, tag, 2).await.unwrap();
        gate::remove(&session, tag).await.unwrap();
        assert_eq!(s.world().asked, [""; 0], "{tag}");
        s.down();
        let e = text(s.start(false, &definition()).await.unwrap_err());
        assert!(e.contains("invalid gate tag"), "{e}");
        assert!(!s.world().asked.iter().any(|l| l.contains(tag)));
    }
}

/// Read right before the stop, and never for longer than the stop can wait.
#[tokio::test]
async fn the_use_of_a_tunnel_is_said_before_it_is_stopped() {
    let s = Scene::new(false).await;
    s.world().get(TUNNEL).bytes = Some((100, 60));
    let (held, _guard) = SlugLocker::new().try_lock("sample").unwrap();
    let t = s.live.traffic(at(&held)).await.unwrap();
    assert_eq!((t.rx, t.tx), (Some(100), Some(60)));
    assert_eq!(t.tunnel_id, s.world().find(TUNNEL).unwrap().id);
    assert_eq!(t.started_at, s.world().find(TUNNEL).unwrap().started_at);
    s.fake
        .rule(|_, line| line.contains("/stats").then_some(Reply::Silent));
    let other = Definition {
        port: 8081,
        ..definition()
    };
    let began = std::time::Instant::now();
    s.start(true, &other).await.unwrap();
    assert!(began.elapsed() < Duration::from_secs(12));
    assert_eq!(s.log()[..3], ["stop earner", "count None", "stop tunnel"]);
    // Nothing for a copy that is not there.
    s.world().boxes.clear();
    let t = s.live.traffic(at(&held)).await.unwrap();
    assert!(t.tunnel_id.is_empty() && t.rx.is_none());
}

/// Only an answer about the same run says that there are no counters.
#[tokio::test]
async fn no_answer_and_no_counters_are_told_apart() {
    let s = Scene::new(false).await;
    assert_eq!(s.status().await.counters, Counters::Read);
    assert!(!s.live.no_counters());
    s.fake
        .rule(|_, line| line.contains("/stats").then(|| Reply::Json(500, json!({}))));
    assert_eq!(s.status().await.counters, Counters::NoAnswer);
    // It started again meanwhile, so the answer can be about either run.
    for bytes in [None, Some((5, 5))] {
        s.world().get(TUNNEL).bytes = bytes;
        s.fake.rule(|w, line| {
            if line.contains("/stats") {
                w.run(TUNNEL);
            }
            None
        });
        let c = s.status().await;
        assert_eq!((c.counters, c.traffic.rx), (Counters::NoAnswer, None));
    }
    assert!(!s.live.no_counters());
    s.world().rule = None;
    s.world().get(TUNNEL).bytes = None;
    assert_eq!(s.status().await.counters, Counters::None);
    assert!(s.live.no_counters());
    // It is about this engine only.
    s.world().engine = "ANOTHER-ENGINE".into();
    s.live.status(false).await.unwrap();
    assert!(!s.live.no_counters());
    s.world().engine = "FAKE-ENGINE".into();
    s.live.status(false).await.unwrap();
    assert!(s.live.no_counters());
    s.world().get(TUNNEL).bytes = Some((1, 1));
    assert_eq!(s.status().await.counters, Counters::Read);
    assert!(!s.live.no_counters());
}

/// The test of a proxy finds it out before any copy has a limit.
#[tokio::test]
async fn a_proxy_test_finds_out_whether_there_are_counters() {
    for counts in [true, false] {
        let s = Scene::new(false).await;
        s.world().counts = counts;
        let d = definition();
        let test = s.live.test_proxy(&d, "203.0.113.1", &|text| text.into());
        assert_eq!(test.await.unwrap().exit_ip, "203.0.113.7");
        assert_eq!(s.live.no_counters(), !counts);
        assert_eq!(s.world().names(), [TUNNEL, EARNER]);
    }
}
