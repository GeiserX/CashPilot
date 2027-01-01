//! November 2026 log samples. Exercise the exact worker filter and server
//! verdict together so a recovered copy cannot keep an old warning.
use super::compile_log_filter;
use cashpilot_catalog::Catalog;
use cashpilot_server_jobs::jobs::windowed_signals::{is_windowed, window_filter, windowed_hit};
use serde_json::{Value, json};
use std::sync::LazyLock;

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let c = Catalog::load(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../services")).unwrap();
    assert_eq!(c.diagnostics(), []);
    c
});
fn signal(slug: &str, needle: &str) -> &'static Value {
    let signals = CATALOG.get(slug).unwrap().data()["docker"]["health_signals"]
        .as_array()
        .unwrap();
    let mut matching = signals
        .iter()
        .filter(|s| s["pattern"].as_str().unwrap().contains(needle));
    let hit = matching.next().unwrap_or_else(|| panic!("{slug} {needle}"));
    assert!(matching.next().is_none(), "{slug} {needle}");
    hit
}
fn hit(s: &Value, logs: &str) -> bool {
    assert!(is_windowed(s));
    let filter = compile_log_filter(&window_filter(s), s["window_hours"].as_f64().unwrap())
        .unwrap()
        .unwrap();
    let kept = logs
        .lines()
        .filter(|l| filter.is_match(l))
        .collect::<Vec<_>>()
        .join("\n");
    windowed_hit(&kept, s)
}

#[test]
fn windowed_signals_are_failures_and_compile_on_the_worker() {
    let valid = |s: &Value| {
        s.get("state").is_none_or(|v| v == "failing")
            && matches!(
                compile_log_filter(&window_filter(s), s["window_hours"].as_f64().unwrap()),
                Ok(Some(_))
            )
    };
    let mut count = 0;
    for svc in CATALOG.services() {
        if let Some(signals) = svc.data()["docker"]["health_signals"].as_array() {
            for s in signals.iter().filter(|s| is_windowed(s)) {
                assert!(valid(s), "{} {}", svc.slug(), s["pattern"]);
                count += 1
            }
        }
    }
    assert!(count >= 6);
    let mut bad = signal("iproyal", "ip_used").clone();
    bad["state"] = json!("account_disabled");
    assert!(!valid(&bad));
}

#[test]
fn running_but_not_earning_and_recovery() {
    let running = "level=info msg=\"Status: PacketStream is running\"";
    for (slug, needle, line, n, recovery) in [
        (
            "packetstream",
            "Non-residential",
            "level=info msg=\"Status: Error: Non-residential IPs are currently unsupported\"",
            24,
            running,
        ),
        (
            "packetstream",
            "1 client per IP",
            "level=info msg=\"Status: Error: PacketStream allows packeting from 1 client per IP address.\"",
            24,
            running,
        ),
        (
            "proxybase",
            "retrying",
            "[connection] [INFO] Failed to connect to \n203.0.113.7:2931, retrying in 5 seconds.",
            240,
            "[packet_handler] [INFO] Balance: $0.0103",
        ),
        (
            "earnapp",
            "Handshake",
            "✔ EarnApp is active (making money in the background)\nError: Handshake timeout",
            35,
            "",
        ),
    ] {
        let s = signal(slug, needle);
        let broken = format!("{line}\n").repeat(n);
        assert!(hit(s, &broken), "{slug} {needle}");
        let healthy = if recovery.is_empty() {
            format!("{line}\n").repeat(2)
        } else {
            format!("{broken}{recovery}")
        };
        assert!(!hit(s, &healthy), "{slug} recovery");
        let mut bad = s.clone();
        bad["pattern"] = json!("unrelated");
        assert!(!hit(&bad, &broken));
    }
}

#[test]
fn pawns_ip_conflict_needs_five_refusals_and_clears_on_sharing() {
    let s = signal("iproyal", "ip_used");
    let refused = r#"{"name":"not_running","parameters":{"error":"ip_used","message":"getting free port failed (ip has alive peer)"}}"#;
    let sharing = r#"{"name":"running"}"#;
    let blocked = format!("{refused}\n").repeat(24);
    assert!(hit(s, &blocked));
    assert!(hit(s, &format!("{refused}\n").repeat(5)));
    assert!(!hit(s, &format!("{refused}\n").repeat(4)));
    for logs in [
        "",
        sharing,
        &format!("{blocked}{sharing}"),
        r#"{"name":"balance_ready"}"#,
    ] {
        assert!(!hit(s, logs))
    }
    assert_ne!(s["state"], "account_disabled");
    for phrase in [
        "another live device on this IP address",
        "Stop any other Pawns app on this IP",
        "ask Pawns support to release it",
    ] {
        assert!(s["means"].as_str().unwrap().contains(phrase), "{phrase}");
    }
    let fatal = signal("iproyal", "user is disabled");
    assert_eq!(fatal["state"], "account_disabled");
    let re = compile_log_filter(fatal["pattern"].as_str().unwrap(), 1.0)
        .unwrap()
        .unwrap();
    assert!(!re.is_match(&blocked) && re.is_match("user is disabled"));
    let mut bad = s.clone();
    bad["unless"] = json!("running");
    assert!(!hit(&bad, &blocked));
}

#[test]
fn proxyrack_waits_for_the_client_without_restarting_the_container() {
    let s = signal("proxyrack", "client stopped");
    assert_ne!(s["restart"], true);
    assert!(
        s["means"]
            .as_str()
            .unwrap()
            .contains("nothing to fix on your side")
    );
    let script = CATALOG.get("proxyrack").unwrap().data()["docker"]["entrypoint"][2]
        .as_str()
        .unwrap();
    for line in [
        "[CashPilotClub] ProxyRack's update server cannot be reached, and ProxyRack's client cannot start without it. Trying again in 5 minutes.",
        "[CashPilotClub] ProxyRack's client stopped. Starting it again in 5 minutes.",
    ] {
        assert!(script.contains(line));
        for msg in [line.to_owned(), line.replace("CashPilotClub", "CashPilot")] {
            assert!(hit(s, &msg));
            let recovered =
                format!("{msg}\nINFO\tdialer_listener/dialer_listener.go:56\tconnected to server");
            assert!(!hit(s, &recovered));
            let mut bad = s.clone();
            bad["unless"] = json!("unrelated");
            assert!(hit(&bad, &recovered));
        }
    }
}
