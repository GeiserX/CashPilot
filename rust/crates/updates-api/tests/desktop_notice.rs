//! Ledger L33: the server announces the lockstep 4.0 release to Desktop installs that
//! cannot learn it themselves (Desktop 2.3.0 has no release check).
use cashpilot_updates_api::release::{desktop_card, desktop_latest};
use serde_json::{Value, json};

#[test]
fn a_2_3_0_desktop_hears_about_4_0() {
    let card = desktop_card(&json!("2.3.0"), &json!("v4.0.0"));
    assert_eq!(card["current"], "2.3.0");
    assert_eq!(card["latest"], "v4.0.0");
    assert_eq!(card["update_available"], true);
    assert_eq!(
        card["download_url"],
        "https://github.com/GeiserX/CashPilot/releases/tag/v4.0.0"
    );
    let notice = card["notice"].as_str().unwrap();
    assert!(
        notice.contains("Desktop 2.3.0 runs on this computer"),
        "{notice}"
    );
    assert!(notice.contains("Desktop 4.0.0 is out"), "{notice}");
    assert!(notice.contains("does not update itself"), "{notice}");
}

#[test]
fn no_notice_before_lockstep_or_when_current() {
    // A 3.x server release carries no Desktop files: no reference, as in Python.
    for latest in [
        json!("v3.9.0"),
        Value::Null,
        json!("4.0.0"),
        json!("v4.0.0-rc1"),
    ] {
        let card = desktop_card(&json!("2.3.0"), &latest);
        assert_eq!(card["latest"], Value::Null, "{latest}");
        assert_eq!(card["update_available"], false);
        assert_eq!(card["notice"], Value::Null);
        assert_eq!(card["download_url"], Value::Null);
    }
    for reported in [json!("4.0.0"), json!("v4.1.0"), json!("dev"), Value::Null] {
        let card = desktop_card(&reported, &json!("v4.0.0"));
        assert_eq!(card["update_available"], false, "{reported}");
        assert_eq!(card["notice"], Value::Null);
    }
    assert_eq!(desktop_latest(&json!("v4.2.1")), Some("v4.2.1"));
    assert_eq!(desktop_latest(&json!("v3.9.9")), None);
}

#[test]
fn a_4_0_desktop_hears_about_4_1() {
    let card = desktop_card(&json!("4.0.0"), &json!("v4.1.0"));
    assert_eq!(card["update_available"], true);
    assert_eq!(
        card["download_url"],
        "https://github.com/GeiserX/CashPilot/releases/tag/v4.1.0"
    );
}
