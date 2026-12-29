use super::*;
use serde_json::json;

#[test]
fn go_score_rules_and_nullable_flags() {
    for (name, hint, lists, verdict, points, kind, reasons) in [
        ("HOME", "", "", "fair", 63, "residential", "residential_asn"),
        (
            "Cloud",
            "residential",
            "",
            "good",
            100,
            "residential",
            "worker_says_residential",
        ),
        (
            "A_DATA-CENTRE",
            "",
            "",
            "fair",
            59,
            "hosting",
            "hosting_guess",
        ),
        (
            "Home",
            "residential",
            "tor",
            "poor",
            23,
            "hosting",
            "tor_exit",
        ),
        (
            "Cloud",
            "",
            "vpn_asn",
            "poor",
            22,
            "hosting",
            "vpn hosting_guess",
        ),
        (
            "Home",
            "",
            "drop_asn",
            "poor",
            23,
            "residential",
            "residential_asn drop_listed",
        ),
        (
            "Home",
            "",
            "dc_asn ipsum",
            "poor",
            20,
            "hosting",
            "hosting_list ipsum_listed",
        ),
        (
            "Home",
            "",
            "tor vpn dc drop ipsum",
            "poor",
            0,
            "hosting",
            "tor_exit vpn hosting_list drop_listed ipsum_listed",
        ),
    ] {
        let local = Local {
            asn: Some(Asn {
                number: 64500,
                name: name.into(),
                country: "DE".into(),
            }),
            lists: lists.split_whitespace().map(|s| (s, true)).collect(),
        };
        let s = score("203.0.113.7", local, hint, "");
        assert_eq!(
            (s.verdict, s.score, s.ip_type, s.reasons.join(" ")),
            (verdict, Some(points), kind, reasons.into())
        );
        assert!(s.scored());
    }
    let s = score("203.0.113.7", Local::default(), "", "local");
    assert_eq!(
        serde_json::to_value(s).unwrap(),
        json!({"ip":"203.0.113.7","verdict":"unknown","score":null,"ipType":"unknown","asn":null,"state":"local_only","mode":"local","reasons":["no_data"],"flags":{"vpn":null,"tor":null,"hosting":null,"proxy":null,"abuse":null}})
    );
}

#[test]
fn go_list_files_merge_ranges_and_keep_good_copy() {
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::new(dir.path().into(), |ips| {
        assert_eq!(ips, ["203.0.113.7", "2001:db8::2"]);
        BTreeMap::from([(
            ips[0].clone(),
            Asn {
                number: 64500,
                name: "Home".into(),
                country: "DE".into(),
            },
        )])
    });
    let mut dc = LISTS[0];
    dc.min = 2;
    dc.build(&e.path(dc),&["203.0.113.0/25\n203.0.113.128/25\n::ffff:203.0.113.7\n2001:db8::1\n2001:db8::2\n::/16\n::ffff:0.0.0.0/96\n0.0.0.0/0".into()]).unwrap();
    assert_eq!(e.status()[0].rows, Some(2));
    // Each list has enough good rows, so only the named limit can refuse it.
    let with = |rest: String| format!("192.0.2.0/25\n203.0.113.0/25\n{rest}");
    for (list, why) in [
        (
            with("bad\n".repeat(1001)),
            "too many lines that are not list entries",
        ),
        (
            with("x".repeat(2049)),
            "a list line is longer than any real one",
        ),
        ("203.0.113.7".into(), "dc: 1 rows, fewer than any real list"),
        (
            with("\n".repeat(MAX_BYTES)),
            "the list is larger than any real one",
        ),
    ] {
        assert_eq!(dc.build(&e.path(dc), &[list]), Err(why.into()));
    }
    let limit = dir.path().join("limit.db");
    for list in [with("bad\n".repeat(1000)), with("x".repeat(2048))] {
        assert_eq!(dc.build(&limit, &[list]), Ok(()));
    }
    let mut drop = LISTS[6];
    drop.min = 1;
    drop.build(
        &e.path(drop),
        &[r#"{"asn":64500}
{"asn":"64501"}
{"asn":1e3}
{"metadata":true}"#
            .into()],
    )
    .unwrap();
    assert_eq!(e.status()[6].rows, Some(1));
    let s = e.scores(
        &[
            "203.0.113.7".into(),
            "2001:db8::2".into(),
            "127.0.0.1".into(),
        ],
        "local",
    );
    assert_eq!(s["203.0.113.7"].reasons, ["hosting_list", "drop_listed"]);
    assert_eq!(s["2001:db8::2"].flags.abuse, Some(false));
    assert_eq!(s["2001:db8::2"].flags.hosting, Some(true));
    assert_eq!(s["127.0.0.1"].state, "not_public");
    assert_eq!(
        e.due(),
        ["dc_asn", "vpn", "vpn_asn", "tor", "drop", "ipsum"]
    );
    assert_eq!(e.this_line("203.0.113.7", " OFF ").unwrap().state, "off");
    assert!(e.this_line("", "local").is_none());
}

#[tokio::test]
async fn go_refresh_cancellation_and_busy() {
    let dir = tempfile::tempdir().unwrap();
    let mut e = Engine::new(dir.path().into(), |_| panic!());
    e.download = |_| Box::pin(async { Err("downloaded".into()) });
    let plain = fetch("http://example.invalid/").await;
    assert_eq!(plain, Err("a list URL must use https".into()));
    let cancel = CancellationToken::new();
    cancel.cancel();
    let due = e.due();
    let canceled = due.iter().map(|id| (id.clone(), "context canceled".into()));
    assert_eq!(e.refresh(&cancel, &due).await, (canceled.collect(), None));
    assert_eq!(due.len(), 8);
    let _lock = e.refreshing.lock().await;
    assert_eq!(e.refresh(&cancel, &due).await.1.as_deref(), Some(ERR_BUSY));
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[tokio::test]
async fn go_refresh_isolates_failed_lists_and_retries_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = Engine::new(dir.path().into(), |_| BTreeMap::new());
    engine.download = |url| {
        Box::pin(async move {
            if url.ends_with("/ipv6.txt") {
                return Err("download: HTTP 503".into());
            }
            if url.ends_with("/ASN.txt") {
                return Ok("AS64501\nAS64502\nAS64503\nAS64504\nAS64505".into());
            }
            Ok("203.0.113.7".into())
        })
    };
    let cancel = CancellationToken::new();
    let ids = ["vpn".to_owned(), "vpn_asn".to_owned(), "unknown".to_owned()];
    let (errors, whole) = engine.refresh(&cancel, &ids).await;
    assert_eq!(whole, None);
    assert_eq!(
        errors,
        BTreeMap::from([("vpn".into(), "download: HTTP 503".into())])
    );
    assert_eq!(engine.status()[3].rows, Some(5));
    assert!(engine.due().contains(&ids[0]));
    assert!(!engine.due().contains(&ids[1]));
    let path = engine.path(LISTS[3]);
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(86401))
        .unwrap();
    drop(file);
    assert!(engine.due().contains(&ids[1]));
    engine.download = |_| Box::pin(async { Ok("AS1".into()) });
    assert!(
        engine
            .refresh(&cancel, &ids[1..])
            .await
            .0
            .contains_key("vpn_asn")
    );
    assert_eq!(engine.status()[3].rows, Some(5));
}

/// The proxy screens read these names, and a list that was not downloaded is null, never
/// false. The setting counts from the next read on.
#[test]
fn the_exit_scorer_gives_what_the_proxy_screens_read() {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::new(dir.path().into(), |ips| {
        let asn = Asn {
            number: 64500,
            name: "Home".into(),
            country: "DE".into(),
        };
        BTreeMap::from([(ips[0].clone(), asn)])
    });
    let mut tor = *LISTS.iter().find(|s| s.id == "tor").unwrap();
    tor.min = 1;
    tor.build(&engine.path(tor), &["203.0.113.7".into()])
        .unwrap();
    let setting = Arc::new(std::sync::Mutex::new("local".to_owned()));
    let read = Arc::clone(&setting);
    let score = exit_scorer(Arc::new(engine), move || read.lock().unwrap().clone());
    let ips = ["203.0.113.7".to_owned()];
    let got = score(&ips);
    assert_eq!(
        got["203.0.113.7"],
        json!({
            "ip": "203.0.113.7",
            "verdict": "poor",
            "score": 23,
            "ipType": "hosting",
            "flags": {"hosting": null, "vpn": null, "proxy": null, "tor": true, "abuse": null},
            "asn": {"number": 64500, "name": "Home", "country": "DE"},
            "reasons": ["tor_exit"],
            "mode": "local",
            "state": "local_only",
        })
    );
    *setting.lock().unwrap() = "off".into();
    assert_eq!(score(&ips)["203.0.113.7"]["state"], "off");
}
