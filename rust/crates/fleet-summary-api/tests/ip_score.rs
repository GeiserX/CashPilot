//! What one public address is worth to the services that pay for home connections.

use cashpilot_fleet_summary_api::egress::{quality, score};
use serde_json::{Value, json};

const NOW: i64 = 1_798_027_200;
const ISP: &str = "EXAMPLE-ISP Telecom";

/// An address of the network `name`, checked against every list and found on those in `hits`.
fn seen(name: &str, hits: &[&str]) -> Value {
    let mut listed = json!({});
    for list in [
        "dc", "dc_asn", "vpn", "vpn_asn", "tor", "drop", "drop_asn", "ipsum",
    ] {
        listed[list] = json!(hits.contains(&list));
    }
    json!({"asn": {"number": 64499, "name": name, "country": "ES"}, "in": listed, "answers": []})
}

fn local(name: &str, hits: &[&str]) -> Value {
    score("8.8.8.8", &seen(name, hits), "unknown", "local", NOW)
}

/// A good answer from a minute ago.
fn answer(id: &str, data: Value) -> Value {
    json!({"id": id, "ok": true, "at": NOW - 60, "data": data})
}

fn online(answers: Vec<Value>) -> Value {
    let mut obs = seen(ISP, &[]);
    obs["answers"] = json!(answers);
    score("8.8.8.8", &obs, "unknown", "online", NOW)
}

fn short(got: &Value) -> (&str, &str, Vec<&str>) {
    (
        got["verdict"].as_str().unwrap(),
        got["ip_type"].as_str().unwrap(),
        got["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_str().unwrap())
            .collect(),
    )
}

#[test]
fn a_home_line_is_good_only_when_somebody_says_so() {
    let guess = local(ISP, &[]);
    assert_eq!(
        short(&guess),
        ("fair", "residential", vec!["residential_asn"])
    );
    assert_eq!(guess["score"], 63);
    assert_eq!(guess["state"], "local_only");
    assert_eq!(
        guess["flags"],
        json!({"hosting": false, "vpn": false, "proxy": null, "tor": false, "abuse": false})
    );
    assert_eq!(
        guess["asn"],
        json!({"number": 64499, "name": ISP, "country": "ES"})
    );

    let told = score("8.8.8.8", &seen(ISP, &[]), "residential", "local", NOW);
    assert_eq!(
        short(&told),
        ("good", "residential", vec!["worker_says_residential"])
    );
    assert!(told["score"].as_i64().unwrap() >= 70);
    // The owner's word also beats a network name that only sounds like a server host.
    let cloud = seen("EXAMPLE CLOUD HOSTING GMBH", &[]);
    let told = score("8.8.8.8", &cloud, "residential", "local", NOW);
    assert_eq!(told["verdict"], "good");

    for (kind, wanted) in [
        ("residential", ("good", "residential", vec!["residential"])),
        ("mobile", ("good", "mobile", vec!["mobile"])),
        ("business", ("fair", "business", vec!["business"])),
    ] {
        let got = online(vec![answer("proxycheck", json!({"type": kind}))]);
        assert_eq!(short(&got), wanted);
        assert_eq!(got["state"], "fresh");
    }
    let business = online(vec![answer("proxycheck", json!({"type": "business"}))]);
    assert_eq!(business["score"], 62);
}

#[test]
fn a_listed_address_is_poor_and_says_why() {
    for (hits, reason, number) in [
        (&["dc"][..], "hosting_list", Some(27)),
        (&["dc_asn"][..], "hosting_list", Some(27)),
        (&["vpn"][..], "vpn", Some(29)),
        (&["vpn_asn"][..], "vpn", Some(29)),
        (&["ipsum"][..], "ipsum_listed", Some(27)),
        (&["tor"][..], "tor_exit", None),
        (&["drop"][..], "drop_listed", None),
        (&["drop_asn"][..], "drop_listed", None),
    ] {
        let got = local(ISP, hits);
        let (verdict, kind, reasons) = short(&got);
        assert_eq!(verdict, "poor", "{hits:?}");
        assert!(reasons.contains(&reason), "{hits:?}: {reasons:?}");
        assert!(got["score"].as_i64().unwrap() <= 39, "{hits:?}");
        if let Some(number) = number {
            assert_eq!(got["score"], number, "{hits:?}");
        }
        // An exit used by strangers is never called a home line next to that finding.
        if matches!(reason, "vpn" | "tor_exit") {
            assert_ne!(kind, "residential", "{hits:?}");
            let told = score("8.8.8.8", &seen(ISP, hits), "residential", "local", NOW);
            assert_eq!(told["verdict"], "poor", "{hits:?}");
            assert_ne!(told["ip_type"], "residential", "{hits:?}");
        }
    }
    for list in ["drop", "ipsum"] {
        assert_eq!(local(ISP, &[list])["flags"]["abuse"], true, "{list}");
    }
    // More findings never make a better number.
    let number = |hits: &[&str]| local(ISP, hits)["score"].as_i64().unwrap();
    assert!(number(&["tor", "dc"]) < number(&["tor"]));
    assert!(number(&["tor"]) < number(&["dc"]));
}

#[test]
fn a_rented_server_is_poor_but_a_name_alone_is_only_a_guess() {
    let server = score("8.8.8.8", &seen(ISP, &[]), "hosting", "local", NOW);
    assert_eq!(
        short(&server),
        ("poor", "hosting", vec!["worker_says_hosting"])
    );
    assert_eq!(server["flags"]["hosting"], true);

    for name in [
        "EXAMPLE CLOUD HOSTING GMBH",
        "EXAMPLE-DATACENTER-AS",
        "Example Data Centre",
    ] {
        let guess = local(name, &[]);
        assert_eq!(
            short(&guess),
            ("fair", "hosting", vec!["hosting_guess"]),
            "{name}"
        );
        assert_eq!(guess["score"], 59, "{name}");
        assert_eq!(guess["flags"]["hosting"], Value::Null, "{name}");
    }
    assert_eq!(local("CLOUDNETHOMEISP", &[])["ip_type"], "residential");
}

#[test]
fn what_a_service_reports_moves_the_verdict() {
    for (data, verdict, low, high) in [
        (json!({"vpn": true}), "poor", 0, 39),
        (json!({"proxy": true}), "poor", 0, 39),
        (json!({"tor": true}), "poor", 0, 39),
        (json!({"abuser": true}), "poor", 0, 39),
        (json!({"hosting": true}), "poor", 0, 39),
        (json!({"abuse_score": 60}), "poor", 0, 39),
        (
            json!({"abuse_score": 30, "type": "residential"}),
            "fair",
            40,
            69,
        ),
        (json!({"risk": 80, "type": "residential"}), "poor", 0, 39),
        (json!({"risk": 40, "type": "residential"}), "fair", 40, 69),
        (json!({"risk": 10, "type": "residential"}), "good", 70, 100),
    ] {
        let got = online(vec![answer("abuseipdb", data.clone())]);
        assert_eq!(got["verdict"], verdict, "{data}");
        let number = got["score"].as_i64().unwrap();
        assert!((low..=high).contains(&number), "{data}: {number}");
    }

    // One source that saw a VPN wins over one that did not.
    let got = online(vec![
        answer("proxycheck", json!({"vpn": false, "type": "residential"})),
        answer("ipapi_is", json!({"vpn": true})),
    ]);
    assert_eq!(got["flags"]["vpn"], true);
    assert_eq!(got["verdict"], "poor");

    let got = online(vec![answer("abuseipdb", json!({"abuse_score": 30}))]);
    assert_eq!(got["flags"]["abuse"], true);
    assert!(short(&got).2.contains(&"abuse_reported"));
    // High risk is a reason of its own. It does not claim a report of abuse.
    let got = online(vec![answer("proxycheck", json!({"risk": 80}))]);
    assert!(short(&got).2.contains(&"high_risk"));
    assert_ne!(got["flags"]["abuse"], true);
    // A Tor exit at home is no server: the flag for that stays as the lists say.
    let got = online(vec![answer("abuseipdb", json!({"tor": true}))]);
    assert_eq!(got["flags"]["tor"], true);
    assert_eq!(got["flags"]["hosting"], false);
}

#[test]
fn an_answer_counts_by_its_source_and_its_age() {
    let home = json!({"type": "residential"});
    let mut old = answer("proxycheck", home.clone());
    old["at"] = json!(NOW - 5 * 86_400);
    let got = online(vec![old]);
    assert_eq!(short(&got), ("good", "residential", vec!["residential"]));
    assert_eq!(got["state"], "local_only", "an old answer is not fresh");
    assert!(got["checked_at"].is_string());

    let mut turned_off = answer("ipapi_is", json!({"vpn": true}));
    turned_off["enabled"] = json!(false);
    for ignored in [turned_off, answer("somebody_else", json!({"vpn": true}))] {
        let got = online(vec![ignored.clone()]);
        assert_eq!(got["flags"]["vpn"], false, "{ignored}");
        assert!(!got["sources"].to_string().contains("ipapi_is"), "{got}");
        assert!(!got["sources"].to_string().contains("somebody"), "{got}");
    }

    let got = online(vec![
        json!({"id": "proxycheck", "ok": false, "at": 1, "data": null}),
    ]);
    assert_eq!(got["state"], "local_only");
    assert_eq!(got["verdict"], "fair");

    // Answers stored while the online checks were on do not count in local mode.
    let mut obs = seen(ISP, &[]);
    obs["answers"] = json!([answer("ipapi_is", json!({"vpn": true}))]);
    let got = score("8.8.8.8", &obs, "unknown", "local", NOW);
    assert_eq!(got["verdict"], "fair");

    obs["queued"] = json!(true);
    let got = score("8.8.8.8", &obs, "unknown", "online", NOW);
    assert_eq!(got["state"], "pending");
}

#[test]
fn nothing_known_is_unknown_and_never_clean() {
    let got = score("8.8.8.8", &json!({}), "unknown", "local", NOW);
    assert_eq!(short(&got), ("unknown", "unknown", vec!["no_data"]));
    assert_eq!(got["score"], Value::Null);

    // Only the Tor list is here: the other flags are not checked, and do not read as "no".
    let got = score(
        "8.8.8.8",
        &json!({"in": {"tor": false}}),
        "unknown",
        "local",
        NOW,
    );
    assert_eq!(
        got["flags"],
        json!({"hosting": null, "vpn": null, "proxy": null, "tor": false, "abuse": null})
    );

    let got = score("8.8.8.8", &seen(ISP, &["dc"]), "hosting", "off", NOW);
    assert_eq!(short(&got), ("unknown", "unknown", vec![]));
    assert_eq!(got["state"], "off");
    assert_eq!(got["score"], Value::Null);
}

#[test]
fn the_older_quality_field_follows_the_score() {
    assert_eq!(
        quality(&local(ISP, &["dc"]), "unknown"),
        json!({
            "ip_type": "hosting", "quality": "poor", "is_residential": false, "is_hosting": true,
            "is_proxy": false, "source": "local", "checked": true
        })
    );
    assert_eq!(
        quality(&local(ISP, &["vpn"]), "unknown")["ip_type"],
        "proxy"
    );
    assert_eq!(quality(&local(ISP, &[]), "unknown")["quality"], "caution");
}
