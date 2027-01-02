//! Go parity tests for `cashpilot-desktop-activity` (D04–D09).
//!
//! Vectors ported from Go `internal/activity/activity_test.go`, `ipgeo_test.go`,
//! `activity_app.go`, and `activity_sampler.go`.

use axum::{Router, http::StatusCode, routing::get};
use cashpilot_desktop_activity::{
    ActivityDest, ActivityRunner, ActivitySample, ActivityService, Deltas, Dest, ERR_DOWNLOAD_BUSY,
    FakeActivityEngine, HELPER_IMAGE, IPGEO_FILE_NAME, IPGEO_LOCK_NAME, IPGEO_MAX_BAD,
    IPGEO_MAX_LINE, InspectedContainer, IpGeo, MAX_DELTA_SECONDS, PROBE_KIND, PROBE_LABEL,
    ProbeRef, ProbeSpec, RuntimeSpec, SPIKE_MIN_HOURS, SPIKE_OPENS_FLOOR, Sample, WORKER_LABEL,
    Window, activity_alerts, activity_raw, alert_findings, build_sample, joinable_runtimes,
    parse_probe, plan, probe_config, probe_name, record_activity, should_sweep, spike,
};
use cashpilot_desktop_app::{
    DesktopApp, Engines, FakeCatalogProvider, FakeContainerRuntime, FakeFirewall, FakeKeychain,
    FakeLanFence, FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar,
    FakeUpstreamProvider, RecordingEventSink, StartupOptions,
};
use cashpilot_desktop_usage::{UsageHour, record_usage};
use flate2::{Compression, write::GzEncoder};
use fs2::FileExt;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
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
        assert_eq!(cfg.entrypoint, ["/app/cashpilot-worker", "activity-probe"]);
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
    let other_unknown = |state: &str| ProbeRef {
        labels: other_running.labels.clone(),
        state: state.to_owned(),
        ..ProbeRef::default()
    };
    for state in ["exited", "dead", "created"] {
        assert!(!should_sweep(&other_unknown(state), "me", now), "{state}");
        assert!(should_sweep(&other_unknown(state), "other", now), "{state}");
    }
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

/// Windows does not replace a table that something reads. Then the build says so, and the table
/// from before stays. The next build replaces it.
#[test]
fn ipgeo_build_during_a_read_never_loses_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let g = IpGeo::new(dir.path(), "http://unused");
    let old = g.build(ipgeo_table(1200).as_bytes()).unwrap();
    let reader = rusqlite::Connection::open(g.path()).unwrap();
    let count = "SELECT COUNT(*) FROM ranges";
    let read: i64 = reader.query_row(count, [], |r| r.get(0)).unwrap();
    assert_eq!(read, old as i64);

    let built = g.build(ipgeo_table(1300).as_bytes());
    assert_eq!(built.is_err(), cfg!(windows), "{built:?}");
    let now = built.unwrap_or(old);
    assert_eq!(g.status().rows, Some(now as i64));
    assert!(!dir.path().join(format!("{IPGEO_FILE_NAME}.tmp")).exists());

    drop(reader);
    let new = g.build(ipgeo_table(1300).as_bytes()).unwrap();
    assert_eq!(g.status().rows, Some(new as i64));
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

    let now_unix = 1_790_000_100;
    let svc = Arc::new(
        ActivityService::with_geo_url(
            app.clone(),
            dir.path(),
            engine.clone(),
            format!("http://{addr}/ipgeo.tsv.gz"),
        )
        .with_clock(Arc::new(move || now_unix)),
    );

    // D08: RefreshActivityNetworks downloads and populates ipgeo.sqlite
    let after_refresh = svc.refresh_activity_networks().await.unwrap();
    assert!(after_refresh.networks.present);
    assert_eq!(after_refresh.networks.rows, Some(1202));
    assert!(after_refresh.networks_enabled);

    // D06: Enable activity
    let enabled_view = svc.set_activity_enabled(true).await.unwrap();
    assert!(enabled_view.enabled);

    // D09: Run a sampler round
    let runner = ActivityRunner::new(engine.clone(), svc.worker_id(), Arc::new(Deltas::new()));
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
    let off_view = svc.set_activity_enabled(false).await.unwrap();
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

#[tokio::test]
async fn m1_hung_engine_is_bounded_by_round_and_sweep_timeouts() {
    // M1: Go `round.go:42,67` — a hung daemon during ensure_image or probes must not stall
    // the sampler or prevent hourly purge.
    let engine = Arc::new(FakeActivityEngine::new());
    engine.set_earners(vec![earner("c1", "cashpilot-honeygain", "bridge")]);
    engine.set_hang_ensure_image(true);

    let runner = ActivityRunner::new(
        engine.clone(),
        "desktop-test".to_owned(),
        Arc::new(Deltas::new()),
    )
    .with_timeouts(Duration::from_millis(60), Duration::from_millis(60));
    // Go goes on under its expired context (`round.go:67,85`): the pull failed.
    let res = runner.round(CancellationToken::new(), 1_790_000_100).await;
    assert_eq!(res.unwrap().worker_status, "no_image");

    // Hung sweep is also bounded by sweep_timeout
    let engine2 = Arc::new(FakeActivityEngine::new());
    engine2.set_hang_probes(true);
    let runner2 = ActivityRunner::new(engine2, "desktop-test".to_owned(), Arc::new(Deltas::new()))
        .with_timeouts(Duration::from_millis(60), Duration::from_millis(60));
    let left = runner2
        .sweep(CancellationToken::new(), SystemTime::now())
        .await;
    assert!(left.is_empty());
}

#[test]
fn networks_enabled_follows_the_download_url() {
    // Go reports true (`activity_app.go:167`) because its URL is a constant; an empty
    // configured URL disables the download (`IpGeo::download` answers "disabled").
    let (app, _events, dir) = build_app();
    let engine = Arc::new(FakeActivityEngine::new());
    let off = ActivityService::with_geo_url(app.clone(), dir.path(), engine.clone(), "");
    assert!(
        !off.get_activity_at(1, 1_790_000_100)
            .unwrap()
            .networks_enabled
    );
    let on = ActivityService::with_geo_url(app, dir.path(), engine, "http://unused");
    assert!(
        on.get_activity_at(1, 1_790_000_100)
            .unwrap()
            .networks_enabled
    );
}

#[tokio::test]
async fn sweep_timeout_keeps_known_failed_removals() {
    // Go `round.go:39-58`: the sweep runs on under the expired context, so a failed
    // removal (a), the stalled one (b) and the one never tried (c) all come back.
    let engine = Arc::new(FakeActivityEngine::new());
    let mine = |id: &str| ProbeRef {
        id: id.to_owned(),
        name: format!("probe-{id}"),
        labels: BTreeMap::from([
            (PROBE_LABEL.to_owned(), PROBE_KIND.to_owned()),
            (WORKER_LABEL.to_owned(), "desktop-test".to_owned()),
        ]),
        state: "exited".to_owned(),
        ..ProbeRef::default()
    };
    engine.set_probes(vec![mine("a"), mine("b"), mine("c")]);
    engine.set_fail_remove("a");
    engine.set_hang_remove("b");
    let runner = ActivityRunner::new(
        engine.clone(),
        "desktop-test".to_owned(),
        Arc::new(Deltas::new()),
    )
    .with_timeouts(Duration::from_millis(500), Duration::from_millis(60));
    let left = runner
        .sweep(CancellationToken::new(), SystemTime::now())
        .await;
    assert_eq!(left, vec!["probe-a", "probe-b", "probe-c"]);
    assert!(engine.removed_ids().is_empty());
}

/// The other app can crash and leave its helper. While Activity is off here, it goes as soon as it
/// may, and after that nobody looks again.
#[tokio::test]
async fn a_helper_of_another_folder_is_looked_at_until_it_is_gone() {
    let now = SystemTime::now();
    let other = |id: &str, state: &str, since| ProbeRef {
        id: id.to_owned(),
        name: format!("probe-{id}"),
        labels: BTreeMap::from([
            (PROBE_LABEL.to_owned(), PROBE_KIND.to_owned()),
            (WORKER_LABEL.to_owned(), "another".to_owned()),
        ]),
        state: state.to_owned(),
        since,
    };
    let old = Some(now - Duration::from_secs(60));
    for (state, since) in [("running", None), ("exited", Some(now)), ("exited", None)] {
        let engine = Arc::new(FakeActivityEngine::new());
        let deltas = Arc::new(Deltas::new());
        let runner = ActivityRunner::new(engine.clone(), "desktop-test".to_owned(), deltas);
        let look = async |probes| {
            engine.set_probes(probes);
            runner.sweep_once(CancellationToken::new()).await;
            engine.removed_ids()
        };
        let none = [""; 0];
        assert_eq!(look(vec![other("a", state, since)]).await, none, "{state}");
        let ended = look(vec![other("a", "exited", old)]).await;
        assert_eq!(ended, ["a"], "{state} {since:?}");
        let later = look(vec![other("b", "exited", old)]).await;
        assert_eq!(later, ["a"], "nothing was left");
    }
}

#[tokio::test]
async fn round_timeout_waits_for_its_probe_tasks() {
    // Go `round.go:153`: the round waits for every probe goroutine (`wg.Wait()`)
    // before it returns and releases the round lock, so no old probe still runs.
    let engine = Arc::new(FakeActivityEngine::new());
    engine.set_earners(vec![earner("c1", "cashpilot-honeygain", "bridge")]);
    engine.set_hang_run_probe(true);
    let runner = ActivityRunner::new(
        engine.clone(),
        "desktop-test".to_owned(),
        Arc::new(Deltas::new()),
    )
    .with_timeouts(Duration::from_millis(80), Duration::from_millis(2000));
    let res = runner.round(CancellationToken::new(), 1_790_000_100).await;
    let window = res.unwrap();
    assert_eq!(window.samples[0].status, "probe_failed");
    assert_eq!(
        engine.probes_finished(),
        1,
        "the probe task finished before round returned"
    );
}

#[test]
fn m1_minor_parse_probe_rejects_wrongly_typed_fields() {
    // m1: Go `payload.go:83-87` rejects wrongly typed fields as `bad_output`.
    for bad in [
        r#"{"v":1,"classified":true,"attribution":5,"summary":{}}"#,
        r#"{"v":1,"classified":true,"summary":{"est_max":"x"}}"#,
        r#"{"v":1,"classified":true,"summary":{"truncated":"yes"}}"#,
        r#"{"v":1,"classified":true,"summary":{"out":{}}}"#,
    ] {
        assert_eq!(
            parse_probe(bad.as_bytes()).unwrap_err(),
            "bad_output",
            "expected bad_output for {bad}"
        );
    }
    // Non-integer tcp snmp value yields counters = None (never feeds Deltas).
    let bad_snmp = r#"{"v":1,"classified":true,"snmp_end":{"tcp":{"ActiveOpens":"bad","PassiveOpens":0,"AttemptFails":0,"EstabResets":0}},"summary":{}}"#;
    let parsed = parse_probe(bad_snmp.as_bytes()).unwrap();
    assert_eq!(parsed.counters, None);
}

#[test]
fn m4_minor_ipgeo_crlf_line_at_exact_4096_and_max_rows() {
    // m4: Go `bufio.ReadLine` strips `\r\n` before checking the 4096-byte line cap.
    let dir = tempfile::tempdir().unwrap();
    let g = IpGeo::new(dir.path(), "http://unused");
    let prefix = "1.0.0.0\t1.0.0.255\t13335\tUS\t";
    let pad = "A".repeat(IPGEO_MAX_LINE - prefix.len());
    let mut tsv = format!("{prefix}{pad}\r\n");
    tsv.push_str(&ipgeo_table(1200));
    let n = g.build(tsv.as_bytes()).unwrap();
    assert_eq!(n, 1203);

    // MAX_ROWS cap rejects oversized tables
    let dir2 = tempfile::tempdir().unwrap();
    let g2 = IpGeo::new(dir2.path(), "http://unused");
    assert!(
        g2.build_with_limits(ipgeo_table(50).as_bytes(), 1, 10)
            .is_err()
    );
}

#[test]
fn ipgeo_rejects_a_table_cut_off_by_the_unpack_cap() {
    use std::io::Read;
    // Go caps the unpacked table with `io.LimitReader(zr, ipgeoMaxTable+1)`
    // (`ipgeo.go:232`) but counts only the bytes left after `readLine` drops line
    // breaks (`ipgeo.go:297-298`, `357-371`). Blank lines can use up the cap unseen,
    // so the cut-off reads as a clean end of file. Hitting the cap must fail and
    // keep the existing table.
    let dir = tempfile::tempdir().unwrap();
    let g = IpGeo::new(dir.path(), "http://unused");
    assert_eq!(g.build(ipgeo_table(1200).as_bytes()).unwrap(), 1202);

    let rows = ipgeo_table(1100);
    let max_table = rows.len() as u64 + 100;
    let mut padded = rows.clone();
    padded.push_str(&"\n".repeat(1000));
    padded.push_str("9.0.0.0\t9.0.0.255\t64999\tDE\tLATE\n");
    // The download path hands the builder a reader already limited to cap + 1.
    let err = g
        .build_with_table_limit(
            padded.as_bytes().take(max_table + 1),
            1000,
            3_000_000,
            max_table,
        )
        .unwrap_err();
    assert!(err.contains("unpacks to more"), "got {err}");
    assert_eq!(g.status().rows, Some(1202));

    // A table that ends within the cap, exactly at it, still builds.
    let mut whole = rows;
    whole.push_str("\n\n9.0.0.0\t9.0.0.255\t64999\tDE\tLATE\n");
    let exact = whole.len() as u64;
    assert_eq!(
        g.build_with_table_limit(whole.as_bytes().take(exact + 1), 1000, 3_000_000, exact)
            .unwrap(),
        1103
    );
    assert_eq!(g.status().rows, Some(1103));
}

#[tokio::test]
async fn m3_m12_ipgeo_rejects_non_200_and_busy_lock() {
    // m3: Go `ipgeo.go:205` requires exact HTTP 200 (206 Partial Content must be refused).
    let router = Router::new().route(
        "/partial",
        get(|| async { (StatusCode::PARTIAL_CONTENT, "x") }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let g = IpGeo::new(dir.path(), format!("http://{addr}/partial"));
    let err = g.download().await.unwrap_err();
    assert!(err.contains("HTTP 206"), "got {err}");

    // Busy cross-process lock file returns ERR_DOWNLOAD_BUSY.
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.path().join(IPGEO_LOCK_NAME))
        .unwrap();
    lock_file.lock_exclusive().unwrap();
    let busy_err = g.download().await.unwrap_err();
    assert_eq!(busy_err, ERR_DOWNLOAD_BUSY);
    let _ = lock_file.unlock();

    server.abort();
}

#[tokio::test]
async fn m2_m12_post_round_timestamp_generation_gate_retry_delete_spikes_and_sampler() {
    let (app, _events, dir) = build_app();
    let engine = Arc::new(FakeActivityEngine::new());
    engine.set_earners(vec![earner("c1", "cashpilot-honeygain", "bridge")]);
    engine.set_probe_output("c1", probe_json_text(""), false, None);

    // m2: clock advances past tick time before round completes
    let clock = Arc::new(AtomicI64::new(1_790_000_250));
    let clock_c = clock.clone();
    let svc = Arc::new(
        ActivityService::with_geo_url(app.clone(), dir.path(), engine.clone(), "")
            .with_clock(Arc::new(move || clock_c.load(Ordering::SeqCst))),
    );
    svc.set_activity_enabled(true).await.unwrap();

    let runner = ActivityRunner::new(engine.clone(), svc.worker_id(), Arc::new(Deltas::new()));
    let gen0 = svc.activity_gen();
    svc.run_activity_round(&runner, CancellationToken::new(), 1_790_000_100, gen0)
        .await;
    let view = svc.get_activity_at(1, 1_790_000_250).unwrap();
    assert_eq!(view.round.at, 1_790_000_250);
    assert_eq!(view.alerts[0].created_at, 1_790_000_250);

    // m12: generation gate drops writes started before a concurrent delete
    let stale_gen = svc.activity_gen();
    svc.delete_activity_data().unwrap();
    let w = Window {
        window_end: 1_790_000_300,
        worker_status: "ok".to_owned(),
        leftover_probes: vec![],
        samples: vec![Sample {
            container: "cashpilot-honeygain".to_owned(),
            status: "ok".to_owned(),
            ..Sample::default()
        }],
    };
    svc.store_activity_round(&w, 1_790_000_300, stale_gen);
    assert!(
        svc.get_activity_at(1, 1_790_000_300)
            .unwrap()
            .containers
            .is_empty()
    );

    // m12: retry_activity_delete clears lingering raw rows on next tick when off
    svc.set_activity_enabled(false).await.unwrap();
    app.with_store_mut(|store| {
        record_activity(
            store,
            1_790_000_300,
            &[ActivitySample {
                container: "cashpilot-honeygain".to_owned(),
                window_end: 1_790_000_300,
                status: "ok".to_owned(),
                dests: vec![ActivityDest {
                    dir: "out".to_owned(),
                    proto: "tcp".to_owned(),
                    ip: "1.2.3.4".to_owned(),
                    port: 443,
                    class: "public".to_owned(),
                    asn: String::new(),
                    cc: String::new(),
                    seen: 1,
                }],
                ..ActivitySample::default()
            }],
            1_790_000_300,
            None::<fn() -> bool>,
        )
    })
    .unwrap()
    .unwrap();
    svc.mark_delete_pending();
    svc.activity_tick(&runner, CancellationToken::new(), 1_790_000_300)
        .await;
    let raw_after = app
        .with_store(|s| activity_raw(s, "cashpilot-honeygain", 1_790_000_300))
        .unwrap()
        .unwrap();
    assert!(raw_after.is_empty());

    // m12: activity_spikes raises bytes + opens spike alerts on real DB rows
    let now_spike = 1_790_300_000 / 3600 * 3600 + 60;
    let last_hour = now_spike / 3600 * 3600 - 3600;
    app.with_store_mut(|store| {
        let mut usage_rows = Vec::new();
        for i in 1..=75i64 {
            usage_rows.push(UsageHour {
                container: "cashpilot-spike".to_owned(),
                hour: last_hour - i * 3600,
                slug: "honeygain".to_owned(),
                beats: 12,
                rx_bytes: Some(1000),
                tx_bytes: Some(1000),
                net_seconds: 3600.0,
                ..UsageHour::default()
            });
        }
        // Last full hour: 2 GiB (> 1 GiB floor and > 10x median 2000)
        usage_rows.push(UsageHour {
            container: "cashpilot-spike".to_owned(),
            hour: last_hour,
            slug: "honeygain".to_owned(),
            beats: 12,
            rx_bytes: Some(2 * (1 << 30)),
            tx_bytes: Some(0),
            net_seconds: 3600.0,
            ..UsageHour::default()
        });
        record_usage(store, |_| (usage_rows.clone(), BTreeMap::new()))?;

        // 75 baseline hours of 10 opens + last full hour of 5000 opens
        for i in 1..=75i64 {
            let we = last_hour - i * 3600 + 300;
            record_activity(
                store,
                we,
                &[ActivitySample {
                    container: "cashpilot-spike".to_owned(),
                    window_end: we,
                    status: "ok".to_owned(),
                    opens: Some(10),
                    ..ActivitySample::default()
                }],
                we,
                None::<fn() -> bool>,
            )?;
        }
        let we_last = last_hour + 300;
        record_activity(
            store,
            we_last,
            &[ActivitySample {
                container: "cashpilot-spike".to_owned(),
                window_end: we_last,
                status: "ok".to_owned(),
                opens: Some(5000),
                ..ActivitySample::default()
            }],
            we_last,
            None::<fn() -> bool>,
        )?;
        Ok::<_, cashpilot_store_desktop::Error>(())
    })
    .unwrap()
    .unwrap();

    svc.activity_spikes(now_spike, svc.activity_gen());
    let spike_alerts = app
        .with_store(|s| activity_alerts(s, now_spike - 60))
        .unwrap()
        .unwrap();
    assert_eq!(spike_alerts.len(), 2);
    assert!(
        spike_alerts
            .iter()
            .any(|a| a.subject == "cashpilot-spike:bytes")
    );
    assert!(
        spike_alerts
            .iter()
            .any(|a| a.subject == "cashpilot-spike:opens")
    );
}

#[tokio::test]
async fn activity_setting_survives_unreadable_config() {
    // Go keeps the in-memory config when config.json is missing or unreadable
    // (`internal/config/config.go:400-404`, `442-453`); a clean read still applies.
    let (app, _events, dir) = build_app();
    let svc =
        ActivityService::with_geo_url(app, dir.path(), Arc::new(FakeActivityEngine::new()), "");
    svc.set_activity_enabled(true).await.unwrap();
    assert!(svc.activity_on());
    let cfg_path = dir.path().join("config.json");
    let good = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(good.contains("\"activityEnabled\": true"), "{good}");

    std::fs::write(&cfg_path, "{not json").unwrap();
    assert!(svc.activity_on());
    std::fs::remove_file(&cfg_path).unwrap();
    assert!(svc.activity_on());

    let off = good.replace("\"activityEnabled\": true", "\"activityEnabled\": false");
    std::fs::write(&cfg_path, off).unwrap();
    assert!(!svc.activity_on());
}

#[tokio::test]
async fn set_activity_enabled_updates_settings_state() {
    // Go `activity_app.go:226` saves through `cfg.Update`, which also changes the live
    // config every reader shares, Settings included.
    let (app, _events, dir) = build_app();
    let svc = ActivityService::with_geo_url(
        app.clone(),
        dir.path(),
        Arc::new(FakeActivityEngine::new()),
        "",
    );
    assert!(!app.get_settings_state().unwrap().config.activity_enabled);
    svc.set_activity_enabled(true).await.unwrap();
    assert!(app.get_settings_state().unwrap().config.activity_enabled);
    svc.set_activity_enabled(false).await.unwrap();
    assert!(!app.get_settings_state().unwrap().config.activity_enabled);
}

#[tokio::test]
async fn ipgeo_download_does_not_share_a_fixed_temp_path() {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(ipgeo_table(1200).as_bytes()).unwrap();
    let gz_bytes = Arc::new(gz.finish().unwrap());
    let router = Router::new().route(
        "/ipgeo.tsv.gz",
        get(move || {
            let body = gz_bytes.clone();
            async move { (*body).clone() }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // Stands in for the old fixed path still held by a dropped earlier attempt.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("ipgeo.tsv.gz.tmp")).unwrap();
    let g = IpGeo::new(dir.path(), format!("http://{addr}/ipgeo.tsv.gz"));
    assert_eq!(g.download().await, Ok(1202));

    let left: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("ipgeo.tsv.gz.") && n.ends_with(".tmp"))
        .filter(|n| n != "ipgeo.tsv.gz.tmp")
        .collect();
    assert!(left.is_empty(), "{left:?}");

    server.abort();
}

#[tokio::test]
async fn ipgeo_download_removes_gzip_left_by_a_dropped_attempt() {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(ipgeo_table(1200).as_bytes()).unwrap();
    let gz_bytes = Arc::new(gz.finish().unwrap());
    let router = Router::new().route(
        "/ipgeo.tsv.gz",
        get(move || {
            let body = gz_bytes.clone();
            async move { (*body).clone() }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // Partial gzips left by attempts dropped in earlier runs, plus the legacy name.
    let dir = tempfile::tempdir().unwrap();
    for stray in [
        "ipgeo.tsv.gz.4242.0.tmp",
        "ipgeo.tsv.gz.7.3.tmp",
        "ipgeo.tsv.gz.tmp",
    ] {
        std::fs::write(dir.path().join(stray), b"partial").unwrap();
    }
    std::fs::write(dir.path().join("unrelated.tmp"), b"keep").unwrap();
    // Names no download writes stay: only the legacy name and <digits>.<digits> go.
    let kept = [
        "ipgeo.tsv.gz..1.tmp",
        "ipgeo.tsv.gz.1.2.3.tmp",
        "ipgeo.tsv.gz.1.tmp",
        "ipgeo.tsv.gz.1.x.tmp",
        "ipgeo.tsv.gz.backup.tmp",
    ];
    for name in kept {
        std::fs::write(dir.path().join(name), b"keep").unwrap();
    }
    let g = IpGeo::new(dir.path(), format!("http://{addr}/ipgeo.tsv.gz"));
    assert_eq!(g.download().await, Ok(1202));

    let mut left: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("ipgeo.tsv.gz") && n.ends_with(".tmp"))
        .collect();
    left.sort();
    assert_eq!(left, kept, "{left:?}");
    assert!(dir.path().join("unrelated.tmp").exists());

    server.abort();
}

/// Whatever becomes of the rounds, an address goes after a day.
#[tokio::test]
async fn old_addresses_go_when_it_is_off_without_docker_and_when_a_round_fails() {
    for case in ["off", "no docker", "no image", "failed probe"] {
        let (app, _events, dir) = build_app();
        let engine = Arc::new(FakeActivityEngine::new());
        engine.set_earners(vec![earner("c1", "cashpilot-honeygain", "bridge")]);
        engine.set_fail_earners(case == "no docker");
        engine.set_fail_image(case == "no image");
        let svc = ActivityService::with_geo_url(app.clone(), dir.path(), engine, "");
        svc.set_activity_enabled(case != "off").await.unwrap();
        let runner = svc.runner();
        let now = 1_790_000_100;
        svc.begin(&runner, CancellationToken::new(), now).await;
        // It gets old while the app runs.
        app.with_store_mut(|store| {
            let at = now + 60;
            let new =
                "INSERT INTO activity_dest_raw (container, window_end, dir, proto, ip, port, class)
                 VALUES ('gone', ?1, 'out', 'tcp', '203.0.113.71', 443, 'public')";
            store.write(|tx| Ok(tx.execute(new, [at])?)).unwrap();
        })
        .unwrap();
        let later = now + 90_000;
        svc.activity_tick(&runner, CancellationToken::new(), later)
            .await;
        let left = app
            .with_store(|s| {
                let all = "SELECT COUNT(*) FROM activity_dest_raw";
                let count = s.connection().query_row(all, [], |r| r.get::<_, i64>(0));
                count.unwrap()
            })
            .unwrap();
        assert_eq!(left, 0, "{case}");
    }
}

/// The names of the networks are not downloaded any more when the user switches Activity off while
/// a round runs.
#[tokio::test]
async fn switching_it_off_during_a_round_downloads_nothing() {
    for switched_off in [false, true] {
        let asked = Arc::new(AtomicI64::new(0));
        let count = Arc::clone(&asked);
        let table = move || async move {
            count.fetch_add(1, Ordering::SeqCst);
            StatusCode::NOT_FOUND
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/table", listener.local_addr().unwrap());
        let router = Router::new().route("/table", get(table));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let (app, _events, dir) = build_app();
        let engine = Arc::new(FakeActivityEngine::new());
        engine.set_earners(vec![earner("c1", "cashpilot-honeygain", "bridge")]);
        engine.set_hang_run_probe(true);
        // Switched on without a download, which would hide the one of the round.
        let quiet = ActivityService::with_geo_url(app.clone(), dir.path(), engine.clone(), "");
        quiet.set_activity_enabled(true).await.unwrap();
        let svc = ActivityService::with_geo_url(app, dir.path(), engine, url);
        let runner = svc.runner();
        let runner = runner.with_timeouts(Duration::from_millis(500), Duration::from_secs(2));
        let round = svc.activity_tick(&runner, CancellationToken::new(), 1_790_000_100);
        let switch = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            svc.set_activity_enabled(!switched_off).await.unwrap()
        };
        tokio::join!(round, switch);
        assert!(svc.get_activity(1).unwrap().round.at > 0, "it was on");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let asked = asked.load(Ordering::SeqCst);
        assert_eq!(asked, i64::from(!switched_off), "{switched_off}");
        server.abort();
    }
}

/// The database refuses the delete for a while. The switch is off for the app and the page, the
/// user reads why, and the next round or the next start deletes.
#[tokio::test]
async fn a_delete_that_fails_at_the_switch_off_is_told_and_done_later() {
    for next_start in [false, true] {
        let (app, _events, dir) = build_app();
        let sql = |text: &str| {
            app.with_store(|s| s.connection().execute_batch(text).unwrap())
                .unwrap();
        };
        let left = || {
            app.with_store(|s| {
                let all = "SELECT COUNT(*) FROM activity_dest_raw";
                let count = s.connection().query_row(all, [], |r| r.get::<_, i64>(0));
                count.unwrap()
            })
            .unwrap()
        };
        let engine = Arc::new(FakeActivityEngine::new());
        let new = || ActivityService::with_geo_url(app.clone(), dir.path(), engine.clone(), "");
        let svc = new();
        svc.set_activity_enabled(true).await.unwrap();
        let now = 1_790_000_100;
        sql(&format!(
            "INSERT INTO activity_dest_raw (container, window_end, dir, proto, ip, port, class)
             VALUES ('c', {now}, 'out', 'tcp', '203.0.113.71', 443, 'public');
             CREATE TRIGGER held BEFORE DELETE ON activity_dest_raw
             BEGIN SELECT RAISE(ABORT, 'held by the test'); END;"
        ));
        let error = svc.set_activity_enabled(false).await.unwrap_err();
        assert!(error.contains("held by the test"), "{error}");
        assert!(!error.contains("203.0.113.71"), "{error}");
        assert!(!app.live_config().unwrap().activity_enabled);
        assert!(!svc.get_activity(1).unwrap().enabled);
        assert_eq!(left(), 1);

        sql("DROP TRIGGER held");
        let cancel = CancellationToken::new();
        if next_start {
            let svc = new();
            svc.begin(&svc.runner(), cancel, now).await;
        } else {
            svc.activity_tick(&svc.runner(), cancel, now).await;
        }
        assert_eq!(left(), 0, "{next_start}");
    }
}

/// The delete at the switch-off failed, and the user switches it on before the next try. It stays
/// off until the old addresses are gone, also after a restart, which knows nothing of the failure.
#[tokio::test]
async fn it_goes_on_only_after_the_old_addresses_are_gone() {
    for restarted in [false, true] {
        let (app, _events, dir) = build_app();
        let sql = |text: &str| {
            app.with_store(|s| s.connection().execute_batch(text).unwrap())
                .unwrap();
        };
        let left = || {
            app.with_store(|s| {
                let all = "SELECT COUNT(*) FROM activity_dest_raw";
                let count = s.connection().query_row(all, [], |r| r.get::<_, i64>(0));
                count.unwrap()
            })
            .unwrap()
        };
        let engine = Arc::new(FakeActivityEngine::new());
        let new = || ActivityService::with_geo_url(app.clone(), dir.path(), engine.clone(), "");
        let mut svc = new();
        svc.set_activity_enabled(true).await.unwrap();
        sql(
            "INSERT INTO activity_dest_raw (container, window_end, dir, proto, ip, port, class)
             VALUES ('c', 1790000100, 'out', 'tcp', '203.0.113.71', 443, 'public');
             CREATE TRIGGER held BEFORE DELETE ON activity_dest_raw
             BEGIN SELECT RAISE(ABORT, 'held by the test'); END;",
        );
        svc.set_activity_enabled(false).await.unwrap_err();
        if restarted {
            svc = new();
        }

        let error = svc.set_activity_enabled(true).await.unwrap_err();
        assert!(error.contains("held by the test"), "{error}");
        assert!(!error.contains("203.0.113.71"), "{error}");
        assert!(!svc.get_activity(1).unwrap().enabled, "{restarted}");
        assert!(!app.live_config().unwrap().activity_enabled);
        assert_eq!(left(), 1);

        sql("DROP TRIGGER held");
        // What a round measured before the switch is not kept.
        let before = svc.activity_gen();
        assert!(svc.set_activity_enabled(true).await.unwrap().enabled);
        assert_eq!(left(), 0, "{restarted}");
        assert_ne!(svc.activity_gen(), before);

        // It is on already: this deletes nothing.
        sql(
            "INSERT INTO activity_dest_raw (container, window_end, dir, proto, ip, port, class)
             VALUES ('c', 1790000400, 'out', 'tcp', '198.51.100.1', 443, 'public')",
        );
        svc.set_activity_enabled(true).await.unwrap();
        assert_eq!(left(), 1, "{restarted}");
    }
}

/// The start deletes what is old, and the first round after it still looks for a spike, once in
/// each hour.
#[tokio::test]
async fn the_first_round_after_the_start_looks_for_spikes() {
    let (app, _events, dir) = build_app();
    let engine = Arc::new(FakeActivityEngine::new());
    let svc = ActivityService::with_geo_url(app.clone(), dir.path(), engine, "");
    svc.set_activity_enabled(true).await.unwrap();
    let now = 1_790_300_000 / 3600 * 3600 + 60;
    let last = now / 3600 * 3600 - 3600;
    let mut rows = Vec::new();
    for back in 0..=75i64 {
        rows.push(UsageHour {
            container: "cashpilot-spike".to_owned(),
            hour: last - back * 3600,
            slug: "honeygain".to_owned(),
            beats: 12,
            rx_bytes: Some(if back == 0 { 2 * (1 << 30) } else { 1000 }),
            tx_bytes: Some(1000),
            net_seconds: 3600.0,
            ..UsageHour::default()
        });
    }
    app.with_store_mut(|store| record_usage(store, |_| (rows.clone(), BTreeMap::new())))
        .unwrap()
        .unwrap();
    let alerts = || {
        app.with_store(|s| activity_alerts(s, now - 60).unwrap().len())
            .unwrap()
    };
    let runner = svc.runner();
    let cancel = CancellationToken::new();
    svc.begin(&runner, cancel.clone(), now).await;
    assert_eq!(alerts(), 0);
    svc.activity_tick(&runner, cancel.clone(), now + 300).await;
    assert_eq!(alerts(), 1);

    let forget = "DELETE FROM activity_alerts";
    app.with_store(|s| s.connection().execute_batch(forget).unwrap())
        .unwrap();
    svc.activity_tick(&runner, cancel, now + 600).await;
    assert_eq!(alerts(), 0, "twice in one hour");
}
