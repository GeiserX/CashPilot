//! Synthetic cases from tests/test_notify_prefs.py at c3c833f4.
use cashpilot_notifications::{
    Channels, GROUPS, LocalTime, Preferences, PushDecision::*, group_of,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn at(day: u8, hour: u8, minute: u8) -> LocalTime {
    LocalTime::new(day, hour, minute).unwrap()
}

fn quiet(q: Value) -> Preferences {
    Preferences::normalize(&json!({"quiet": q})).unwrap()
}

#[test]
fn defaults_allow_all_alerts_and_hold_only_waiting_kinds_overnight() {
    let prefs = Preferences::default();
    assert!(prefs.badge_off_kinds().is_empty());
    for hour in 0..24 {
        let local = Some(at(2, hour, 0));
        for kind in ["obligation", "reminder", "claim"] {
            assert!(prefs.needs_clock(kind));
            assert_eq!(
                prefs.decision(kind, local, Some(true)),
                if (9..21).contains(&hour) { Send } else { Defer }
            );
        }
        for kind in [
            "collector",
            "payout",
            "worker",
            "activity_mail",
            "image_update",
            "unknown",
        ] {
            assert!(!prefs.needs_clock(kind));
            assert_eq!(prefs.decision(kind, local, None), Send);
        }
    }
}

#[test]
fn quiet_time_includes_start_excludes_end_and_uses_day_of_start() {
    let prefs = quiet(json!({"days":[4,6]}));
    for (day, hour, minute, expected) in [
        (4, 20, 59, false),
        (4, 21, 0, true),
        (5, 8, 59, true),
        (5, 9, 0, false),
        (5, 22, 0, false),
        (4, 8, 0, false),
        (4, 12, 0, false),
        (0, 8, 59, true),
    ] {
        assert_eq!(prefs.in_quiet_hours(at(day, hour, minute)), expected);
    }
    let daytime = quiet(json!({"from":"13:00","to":"15:30","days":[6]}));
    assert!(daytime.in_quiet_hours(at(6, 13, 0)));
    assert!(!daytime.in_quiet_hours(at(6, 15, 30)));
    assert!(!daytime.in_quiet_hours(at(5, 14, 0)));
    assert!(!quiet(json!({"days":[]})).in_quiet_hours(at(0, 23, 0)));
    let off = quiet(json!({"on":false}));
    assert!(!off.needs_clock("claim"));
    assert_eq!(off.decision("claim", Some(at(0, 3, 0)), None), Send);
    assert!(LocalTime::new(7, 0, 0).is_none());
    assert!(LocalTime::new(0, 24, 0).is_none());
    assert!(LocalTime::new(0, 0, 60).is_none());
}

#[test]
fn urgency_uses_kind_defaults_and_explicit_overrides_except_for_waiting_kinds() {
    let urgent = quiet(json!({"let_through":"urgent"}));
    let none = quiet(json!({"let_through":"none"}));
    let night = Some(at(1, 2, 0));
    for kind in [
        "account_disabled",
        "container",
        "missing",
        "worker",
        "docker",
        "proxied",
    ] {
        assert_eq!(urgent.decision(kind, night, None), Send);
        assert_eq!(urgent.decision(kind, night, Some(false)), Suppress);
        assert_eq!(none.decision(kind, night, Some(true)), Suppress);
    }
    for kind in ["flatline", "unknown", "collector"] {
        assert!(urgent.needs_clock(kind));
        assert_eq!(urgent.decision(kind, night, None), Suppress);
        assert_eq!(urgent.decision(kind, night, Some(true)), Send);
        assert_eq!(none.decision(kind, Some(at(1, 12, 0)), None), Send);
        assert_eq!(none.decision(kind, None, None), Send);
    }
    assert_eq!(urgent.decision("obligation", night, Some(true)), Defer);
}

#[test]
fn all_snapshot_kinds_belong_to_exactly_one_group() {
    let expected = [
        "obligation",
        "reminder",
        "claim",
        "payout",
        "collector",
        "notice",
        "account_disabled",
        "retention",
        "flatline",
        "stall",
        "container",
        "missing",
        "proxied",
        "proxy_cap",
        "docker",
        "worker",
        "image_update",
        "activity_mail",
        "activity_lan",
        "activity_spike",
    ];
    let mut found = BTreeSet::new();
    for group in GROUPS {
        for &kind in group.kinds {
            assert!(found.insert(kind));
            assert_eq!(group_of(kind).unwrap().id, group.id);
        }
    }
    assert_eq!(found, BTreeSet::from(expected));
    assert!(group_of("future").is_none());
}

#[test]
fn partial_save_keeps_defaults_and_push_is_independent_of_badge() {
    let prefs = Preferences::normalize(&json!({
        "version": 99, "extra":1, "kinds":{
            "reminders":{"badge":false, "push":false}, "fleet":{"badge":false},
            "collection":null, "payouts":{"push":false}, "future":false
        }, "quiet":{"days":[6,0,6]}
    }))
    .unwrap();
    let value = serde_json::to_value(&prefs).unwrap();
    assert_eq!(value["version"], 1);
    assert_eq!(value["quiet"]["days"], json!([0, 6]));
    assert_eq!(
        value["kinds"]["payouts"],
        json!({"push":false,"badge":true})
    );
    assert_eq!(
        value["kinds"]["collection"],
        json!({"push":true,"badge":true})
    );
    assert!(value["kinds"].get("future").is_none());
    assert_eq!(prefs.decision("payout", None, Some(true)), Suppress);
    assert_eq!(prefs.decision("worker", None, None), Send);
    assert_eq!(prefs.decision("claim", Some(at(0, 12, 0)), None), Suppress);
    assert_eq!(
        prefs.badge_off_kinds(),
        [
            "claim",
            "container",
            "docker",
            "image_update",
            "missing",
            "obligation",
            "proxied",
            "proxy_cap",
            "reminder",
            "worker"
        ]
    );
    assert_eq!(Preferences::load(Some(&value.to_string())), prefs);
}

#[test]
fn invalid_saves_are_rejected_and_unreadable_storage_uses_defaults() {
    for bad in [
        json!([]),
        json!({"kinds":[]}),
        json!({"kinds":{"fleet":1}}),
        json!({"kinds":{"payouts":{"push":"yes"}}}),
        json!({"kinds":{"activity":{"badge":null}}}),
        json!({"quiet":null}),
        json!({"quiet":{"from":"9:00"}}),
        json!({"quiet":{"to":"24:00"}}),
        json!({"quiet":{"from":"23:60"}}),
        json!({"quiet":{"from":"10:00","to":"10:00"}}),
        json!({"quiet":{"days":[7]}}),
        json!({"quiet":{"days":[-1]}}),
        json!({"quiet":{"days":[true]}}),
        json!({"quiet":{"days":[1.0]}}),
        json!({"quiet":{"let_through":"some"}}),
        json!({"quiet":{"on":1}}),
    ] {
        assert!(Preferences::normalize(&bad).is_err(), "{bad}");
        assert_eq!(
            Preferences::load(Some(&bad.to_string())),
            Preferences::default()
        );
    }
    for stored in [None, Some(""), Some("{not json")] {
        assert_eq!(Preferences::load(stored), Preferences::default());
    }
}

#[test]
fn view_has_translated_groups_channel_names_and_local_quiet_status() {
    let prefs = Preferences::default();
    let channels = Channels {
        ntfy: true,
        ..Default::default()
    };
    let view = prefs.view(
        channels,
        Some((at(1, 22, 0), "Europe/Madrid")),
        str::to_owned,
    );
    assert_eq!(view["channels"], json!(["ntfy"]));
    assert_eq!(view["timezone"], "Europe/Madrid");
    assert_eq!(view["quiet_now"], true);
    assert_eq!(view["settings"], json!(prefs));
    let groups = view["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 6);
    for (i, id) in [
        "reminders",
        "payouts",
        "collection",
        "slowed",
        "fleet",
        "activity",
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            groups[i],
            json!({"id":id,"bell":true,
            "family": if i < 2 {"money"} else {"problems"},
            "label":format!("settings.notify.kind.{id}"), "example":format!("settings.notify.ex.{id}")})
        );
    }
    let fallback = prefs.view(channels, None, str::to_owned);
    assert_eq!(fallback["timezone"], "UTC");
    assert_eq!(fallback["quiet_now"], false);
}

#[test]
fn cr1_quiet_hours_equal_parsed_endpoints_with_newline_treated_as_overnight() {
    let prefs = Preferences::normalize(&json!({
        "quiet": {
            "on": true,
            "from": "21:00\n",
            "to": "21:00",
            "days": [4]
        }
    }))
    .expect("distinct strings with final newline pass validation");
    // Friday 22:00 is in the evening part of Friday's overnight window.
    assert!(prefs.in_quiet_hours(LocalTime::new(4, 22, 0).unwrap()));
    // Saturday 08:00 is in the morning part belonging to Friday.
    assert!(prefs.in_quiet_hours(LocalTime::new(5, 8, 0).unwrap()));
    // Saturday 22:00 is not in Friday's window.
    assert!(!prefs.in_quiet_hours(LocalTime::new(5, 22, 0).unwrap()));
}
