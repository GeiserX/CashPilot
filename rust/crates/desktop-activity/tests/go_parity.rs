//! Go parity tests for `cashpilot-desktop-activity` (D04–D09).
//!
//! Vectors ported from Go `internal/activity/activity_test.go`, `ipgeo_test.go`,
//! `activity_app.go`, and `activity_sampler.go`.

use axum::{Router, routing::get};
use cashpilot_desktop_activity::{
    ActivityRunner, ActivityService, Deltas, Dest, FakeActivityEngine, HELPER_IMAGE,
    IPGEO_FILE_NAME, IPGEO_MAX_BAD, IPGEO_MAX_LINE, InspectedContainer, IpGeo, MAX_DELTA_SECONDS,
    PROBE_KIND, PROBE_LABEL, ProbeRef, ProbeSpec, RuntimeSpec, SPIKE_MIN_HOURS, SPIKE_OPENS_FLOOR,
    Sample, WORKER_LABEL, Window, alert_findings, build_sample, joinable_runtimes, parse_probe,
    plan, probe_config, probe_name, should_sweep, spike,
};
use cashpilot_desktop_app::{
    DesktopApp, Engines, FakeCatalogProvider, FakeContainerRuntime, FakeFirewall, FakeKeychain,
    FakeLanFence, FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar,
    FakeUpstreamProvider, RecordingEventSink, StartupOptions,
};
use flate2::{Compression, write::GzEncoder};
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

fn earner(id: &str, name: &str, mode: &str) -> InspectedContainer {
    let mut labels = BTreeMap::new();
    labels.insert("cashpilot.managed".to_owned(), "true".to_owned());
    InspectedContainer {
        id: id.to_owned(),
        name: name.to_owned(),
        network_mode: mode.to_owned(),
        labels,
        ..InspectedContainer::default()
    }
}

fn probe_json_text(extra: &str) -> Vec<u8> {
    format!(
        r#"{{"v":1,"netns":"net:[1]","classified":true,{extra}"snmp_end":{{"tcp":{{"ActiveOpens":10,"PassiveOpens":2,"AttemptFails":1,"EstabResets":0,"CurrEstab":3}},"udp":{{"InDatagrams":5,"OutDatagrams":6}}}},"summary":{{"est_max":3,"syn_sent_max":0,"udp_bound":1,"listen_ports":[443,443,99999],"remotes_total":3,"truncated":false,"out":[["tcp","::ffff:1.2.3.4",25,"public",2,{{"est":1,"bogus":4}}],["tcp","1.2.3.4",80,"martian",1,{{}}],["icmp","1.1.1.1",1,"public",1,{{}}]],"in":[["192.168.1.5",443,"lan",1],["nope",1,"lan",1]]}}}}"#
    )
    .into_bytes()
}

fn ipgeo_table(rows: usize) -> String {
    let mut b = String::new();
    b.push_str("1.0.0.0\t1.0.0.255\t13335\tUS\tCLOUDFLARENET\n");
    b.push_str("2.0.0.0\t2.0.0.255\t0\tNone\tNot routed\n");
    b.push_str("2001:db8::\t2001:db8::ffff\t64500\tUnknown\tDOC\n");
    for i in 0..rows {
        b.push_str(&format!(
            "10.{}.{}.0\t10.{}.{}.255\t{}\tDE\tNET{}\n",
            i / 256,
            i % 256,
            i / 256,
            i % 256,
            65000 + (i % 100),
            i
        ));
    }
    b
}

fn build_app() -> (Arc<DesktopApp>, Arc<RecordingEventSink>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let events = Arc::new(RecordingEventSink::new());
    let engines = Engines {
        runtime: Arc::new(FakeContainerRuntime::default()),
        lan_fence: Arc::new(FakeLanFence::default()),
        keychain: Arc::new(FakeKeychain::default()),
        registrar: Arc::new(FakeServiceRegistrar::default()),
        firewall: Arc::new(FakeFirewall::default()),
        pairing: Arc::new(FakePairingEnroller::default()),
        catalog: Arc::new(FakeCatalogProvider::default()),
        scheduler: Arc::new(FakeSchedulerProvider::default()),
        upstream: Arc::new(FakeUpstreamProvider::default()),
    };
    let app = Arc::new(DesktopApp::new(engines, events.clone()));
    let mut opts = StartupOptions::new(dir.path());
    opts.allow_mint_master_key = true;
    app.startup(opts).unwrap();
    (app, events, dir)
}

#[test]
fn plan_host_cgroup_none_sandboxed_and_missing_owner() {
    let host = earner("h1", "cashpilot-mysterium", "host");
    let side = earner("s1", "side", "container:h1");
    let bridge = earner("b1", "cashpilot-honeygain", "bridge");
    let all = vec![host.clone(), side.clone(), bridge.clone()];
    let j = joinable_runtimes(&BTreeMap::new());
    let (groups, fixed) = plan(
        &all,
        |id| all.iter().find(|c| c.id == id || c.name == id).cloned(),
        &j,
    );
    assert!(fixed.is_empty());
    assert_eq!(groups["h1"].kind, "cgroup");
    assert_eq!(groups["s1"].kind, "cgroup");
    assert_eq!(groups["b1"].kind, "netns");

    let none = earner("n1", "n", "none");
    let mut gv = earner("g1", "g", "bridge");
    gv.runtime = "runsc".to_owned();
    let lost = earner("l1", "l", "container:gone");
    let (groups2, fixed2) = plan(&[none, gv, lost], |_| None, &j);
    assert!(groups2.is_empty());
    let got: BTreeMap<String, String> = fixed2
        .into_iter()
        .map(|s| (s.container, format!("{}/{}", s.status, s.reason)))
        .collect();
    assert_eq!(got["n"], "no_network/");
    assert_eq!(got["g"], "sandboxed/");
    assert_eq!(got["l"], "probe_failed/owner_missing");
}

#[test]
fn joinable_runtimes_and_probe_config_and_sweep_rules() {
    let mut specs = BTreeMap::new();
    specs.insert(
        "nvidia".to_owned(),
        RuntimeSpec {
            path: "/usr/bin/nvidia-container-runtime".to_owned(),
            args: vec![],
        },
    );
    specs.insert(
        "runsc".to_owned(),
        RuntimeSpec {
            path: "runsc".to_owned(),
            args: vec![],
        },
    );
    specs.insert(
        "runsc-hostnet".to_owned(),
        RuntimeSpec {
            path: "/usr/local/bin/runsc".to_owned(),
            args: vec!["--network=host".to_owned()],
        },
    );
    let j = joinable_runtimes(&specs);
    assert!(j.contains("nvidia"));
    assert!(!j.contains("runsc"));
    assert!(j.contains("runsc-hostnet"));
    assert!(j.contains("runc"));

    let owner = "a".repeat(64);
    for kind in ["netns", "cgroup"] {
        let cfg = probe_config(&ProbeSpec {
            name: "x".to_owned(),
            owner_id: owner.clone(),
            kind: kind.to_owned(),
            worker: "desktop-1".to_owned(),
            context: Default::default(),
        })
        .unwrap();
        assert_eq!(cfg.user, "65534:65534");
        assert!(!cfg.privileged);
        assert!(cfg.readonly_rootfs);
        assert_eq!(cfg.cap_drop, vec!["ALL"]);
        assert_eq!(cfg.security_opt, vec!["no-new-privileges:true"]);
        assert_eq!(cfg.pids_limit, 32);
        assert_eq!(cfg.memory_bytes, 48 << 20);
        assert_eq!(cfg.tmpfs["/data"], "size=64k");
        assert_eq!(cfg.log_driver, "json-file");
        assert_eq!(cfg.image, HELPER_IMAGE);
        assert!(cfg.image.contains("@sha256:"));
        assert_eq!(cfg.labels[PROBE_LABEL], PROBE_KIND);
        assert_eq!(cfg.labels[WORKER_LABEL], "desktop-1");
        if kind == "netns" {
            assert_eq!(cfg.network_mode, format!("container:{owner}"));
            assert!(cfg.cgroupns_mode.is_empty());
        } else {
            assert_eq!(cfg.network_mode, "host");
            assert_eq!(cfg.cgroupns_mode, "host");
            assert!(cfg.env.iter().any(|e| e == "PROBE_MODE=cgroup"));
            assert!(
                cfg.env
                    .iter()
                    .any(|e| e == &format!("PROBE_CONTAINER={owner}"))
            );
        }
    }

    let now = SystemTime::now();
    let mine = ProbeRef {
        labels: BTreeMap::from([
            (PROBE_LABEL.to_owned(), PROBE_KIND.to_owned()),
            (WORKER_LABEL.to_owned(), "me".to_owned()),
        ]),
        state: "running".to_owned(),
        ..ProbeRef::default()
    };
    let other_running = ProbeRef {
        labels: BTreeMap::from([
            (PROBE_LABEL.to_owned(), PROBE_KIND.to_owned()),
            (WORKER_LABEL.to_owned(), "other".to_owned()),
        ]),
        state: "running".to_owned(),
        ..ProbeRef::default()
    };
    let other_stale = ProbeRef {
        labels: other_running.labels.clone(),
        state: "exited".to_owned(),
        since: Some(now - Duration::from_secs(35)),
        ..ProbeRef::default()
    };
    let other_fresh = ProbeRef {
        labels: other_running.labels.clone(),
        state: "exited".to_owned(),
        since: Some(now - Duration::from_secs(2)),
        ..ProbeRef::default()
    };
    assert!(should_sweep(&mine, "me", now));
    assert!(!should_sweep(&other_running, "me", now));
    assert!(should_sweep(&other_stale, "me", now));
    assert!(!should_sweep(&other_fresh, "me", now));
    assert_ne!(
        probe_name("desktop-aaa", "x"),
        probe_name("desktop-bbb", "x")
    );
}

#[test]
fn parse_probe_deltas_alerts_and_spikes_match_go_vectors() {
    let r = parse_probe(&probe_json_text("")).unwrap();
    assert_eq!(r.out.len(), 1);
    assert_eq!(r.out[0].ip, "1.2.3.4");
    assert_eq!(r.out[0].states.get("est"), Some(&1));
    assert_eq!(r.out[0].states.get("bogus"), None);
    assert_eq!(r.inbound.len(), 1);
    assert_eq!(r.inbound[0].ip, "192.168.1.5");
    assert_eq!(r.listen_ports, vec![443]);
    assert_eq!(r.counters.unwrap()[0], 10);
    assert_eq!(r.counters.unwrap()[5], 6);
    assert!(parse_probe(br#"{"v":1,"summary":{}}"#).is_err());
    assert!(parse_probe(b"not json").is_err());

    // Deltas
    let d = Deltas::new();
    let mut s = Sample::default();
    d.apply("o", "net:[1]", Some([10, 1, 0, 0, 5, 5]), 100.0, &mut s);
    assert_eq!(s.opens, None);
    let mut s2 = Sample::default();
    d.apply("o", "net:[1]", Some([15, 2, 1, 0, 7, -1]), 400.0, &mut s2);
    assert_eq!(s2.opens, Some(5));
    assert_eq!(s2.udp_in, Some(2));
    assert_eq!(s2.udp_out, None);
    let mut s3 = Sample::default();
    d.apply("o", "net:[2]", Some([15, 2, 1, 0, 7, -1]), 500.0, &mut s3);
    assert_eq!(s3.opens, None);
    let mut s4 = Sample::default();
    d.apply(
        "o",
        "net:[2]",
        Some([20, 2, 1, 0, 7, -1]),
        500.0 + MAX_DELTA_SECONDS + 1.0,
        &mut s4,
    );
    assert_eq!(s4.opens, None);

    // Host cgroup attribution rules
    let g = cashpilot_desktop_activity::Group {
        owner: earner("h", "myst", "host"),
        members: vec!["myst".to_owned()],
        mode: "host".to_owned(),
        kind: "cgroup".to_owned(),
        owner_earner: true,
    };
    let ok_cg = parse_probe(&probe_json_text(r#""attribution":"cgroup","#)).unwrap();
    let sample_ok = build_sample("myst", &g, ok_cg, &Deltas::new(), 1000.0);
    assert_eq!(sample_ok.status, "ok");
    assert_eq!(sample_ok.reason, "host_cgroup");
    assert_eq!(sample_ok.opens, None);

    let bad_cg = parse_probe(&probe_json_text(
        r#""attribution":"cgroup","reason":"cgroup_v1","#,
    ))
    .unwrap();
    let sample_bad = build_sample("myst", &g, bad_cg, &Deltas::new(), 1200.0);
    assert_eq!(sample_bad.status, "host_network");
    assert_eq!(sample_bad.reason, "cgroup_v1");
    assert!(sample_bad.out.is_empty());

    // Alerts never contain IP addresses
    let w = Window {
        samples: vec![Sample {
            container: "x".to_owned(),
            out: vec![
                Dest {
                    proto: "tcp".to_owned(),
                    ip: "1.2.3.4".to_owned(),
                    port: 25,
                    class: "public".to_owned(),
                    seen: 1,
                    states: BTreeMap::from([("closed".to_owned(), 1)]),
                },
                Dest {
                    proto: "tcp".to_owned(),
                    ip: "192.168.1.1".to_owned(),
                    port: 80,
                    class: "lan".to_owned(),
                    seen: 1,
                    states: BTreeMap::from([("syn_sent".to_owned(), 1)]),
                },
            ],
            ..Sample::default()
        }],
        ..Window::default()
    };
    let findings = alert_findings(&w, "en");
    assert_eq!(findings.len(), 2);
    assert_eq!(findings[0].kind, "activity_mail");
    assert_eq!(findings[1].kind, "activity_lan");
    assert_eq!(findings[1].detail, "lan");
    assert!(findings[1].message.contains("pending"));
    for f in &findings {
        assert!(!f.message.contains("1.2.3.4"));
        assert!(!f.message.contains("192.168"));
    }

    // Spike detector
    let mut hist = vec![Some(1.0); SPIKE_MIN_HOURS - 1];
    assert!(!spike(&hist, Some(3000.0), SPIKE_OPENS_FLOOR));
    hist.push(None);
    hist.push(Some(1.0));
    assert!(spike(&hist, Some(3000.0), SPIKE_OPENS_FLOOR));
}

#[test]
fn ipgeo_build_lookup_and_refuses_bad_tables() {
    let dir = tempfile::tempdir().unwrap();
    let g = IpGeo::new(dir.path(), "http://unused");
    let n = g.build(ipgeo_table(1200).as_bytes()).unwrap();
    assert_eq!(n, 1202);

    let ips: Vec<String> = [
        "1.0.0.0",
        "1.0.0.255",
        "1.0.1.0",
        "2.0.0.5",
        "2001:db8::1",
        "::ffff:1.0.0.7",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let got = g.lookup(&ips);
    assert_eq!(got["1.0.0.0"].asn, "AS13335 CLOUDFLARENET");
    assert_eq!(got["1.0.0.0"].cc, "US");
    assert_eq!(got["1.0.0.255"].cc, "US");
    assert_eq!(got["::ffff:1.0.0.7"].cc, "US");
    assert!(!got.contains_key("1.0.1.0"));
    assert!(!got.contains_key("2.0.0.5"));
    assert_eq!(got["2001:db8::1"].asn, "AS64500 DOC");
    assert_eq!(got["2001:db8::1"].cc, "");

    let st = g.status();
    assert!(st.present);
    assert_eq!(st.rows, Some(1202));

    let bad_dir = tempfile::tempdir().unwrap();
    let g2 = IpGeo::new(bad_dir.path(), "http://unused");
    assert!(g2.build(ipgeo_table(10).as_bytes()).is_err());
    let long_line = format!("{}\n", "x".repeat(IPGEO_MAX_LINE + 10));
    assert!(g2.build(long_line.as_bytes()).is_err());
    let junk = "junk\n".repeat(IPGEO_MAX_BAD + 1);
    assert!(g2.build(junk.as_bytes()).is_err());
    assert!(!bad_dir.path().join(IPGEO_FILE_NAME).exists());
}

#[tokio::test]
async fn activity_bindings_and_sampler_and_refresh_end_to_end() {
    // Serve a gzipped ipgeo table on a local mock HTTP server (reads full request before replying).
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(ipgeo_table(1200).as_bytes()).unwrap();
    let gz_bytes = Arc::new(gz.finish().unwrap());

    let bytes_for_route = gz_bytes.clone();
    let router = Router::new().route(
        "/ipgeo.tsv.gz",
        get(move || {
            let body = bytes_for_route.clone();
            async move { (*body).clone() }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let (app, _events, dir) = build_app();
    let engine = Arc::new(FakeActivityEngine::new());
    engine.set_earners(vec![earner("c1", "cashpilot-honeygain", "bridge")]);
    engine.set_probe_output("c1", probe_json_text(""), false, None);

    let svc = Arc::new(ActivityService::with_geo_url(
        app.clone(),
        dir.path(),
        engine.clone(),
        format!("http://{addr}/ipgeo.tsv.gz"),
    ));

    // D08: RefreshActivityNetworks downloads and populates ipgeo.sqlite
    let after_refresh = svc.refresh_activity_networks().await.unwrap();
    assert!(after_refresh.networks.present);
    assert_eq!(after_refresh.networks.rows, Some(1202));

    // D06: Enable activity
    let enabled_view = svc.set_activity_enabled(true).unwrap();
    assert!(enabled_view.enabled);

    // D09: Run a sampler round
    let runner = ActivityRunner::new(engine.clone(), svc.worker_id(), Arc::new(Deltas::new()));
    let now_unix = 1_790_000_100;
    svc.activity_tick(&runner, CancellationToken::new(), now_unix)
        .await;

    // D04: GetActivity returns container, alerts, and exact Go JSON camelCase keys
    let view = svc.get_activity_at(1, now_unix).unwrap();
    assert!(view.enabled);
    assert_eq!(view.days, 1);
    assert_eq!(view.raw_hours, 24);
    assert_eq!(view.containers.len(), 1);
    assert_eq!(view.containers[0].container, "cashpilot-honeygain");
    assert_eq!(view.containers[0].alerts, 1); // mail port 25 alert
    assert_eq!(view.alerts.len(), 1);
    let json_val = serde_json::to_value(&view).unwrap();
    for key in [
        "enabled",
        "days",
        "rawHours",
        "lastWindow",
        "round",
        "networks",
        "networksEnabled",
        "containers",
        "alerts",
    ] {
        assert!(
            json_val.get(key).is_some(),
            "missing ActivityView key {key}"
        );
    }

    // D05: GetActivityDetail returns ports, classes, and raw rows
    let detail = svc
        .get_activity_detail_at("cashpilot-honeygain", 1, now_unix)
        .unwrap();
    assert_eq!(detail.container, "cashpilot-honeygain");
    assert_eq!(detail.raw.len(), 2); // 1 out + 1 in
    assert_eq!(detail.raw_hours, 24);

    // D06: Turning activity off immediately deletes raw addresses
    let off_view = svc.set_activity_enabled(false).unwrap();
    assert!(!off_view.enabled);
    let detail_off = svc
        .get_activity_detail_at("cashpilot-honeygain", 1, now_unix)
        .unwrap();
    assert!(detail_off.raw.is_empty());

    // D07: DeleteActivityData clears all samples, dimensions, and alerts
    let wiped = svc.delete_activity_data().unwrap();
    assert!(wiped.containers.is_empty());
    assert!(wiped.alerts.is_empty());

    server.abort();
}
