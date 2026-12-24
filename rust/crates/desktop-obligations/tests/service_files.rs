//! The obligations block as the service files write it.

use cashpilot_desktop_obligations::{Rule, When};
use serde_json::json;

fn block() -> serde_json::Value {
    json!({
        "id": "claim-monthly",
        "action": "claim",
        "title": "Claim the monthly rewards",
        "loss": "Unclaimed rewards go back to the pool.",
        "when": {"every": "month", "on": 1, "due_days": 30},
        "warn_days": [30, 7],
        "source": "https://example.com/rules",
        "checked": "2026-12-01"
    })
}

#[test]
fn reads_the_names_of_the_service_files() {
    let rule: Rule = serde_json::from_value(block()).unwrap();
    assert_eq!(rule.warn_days, [30, 7]);
    assert_eq!(
        rule.when,
        When {
            every: "month".into(),
            on: 1,
            due_days: 30,
            ..Default::default()
        }
    );
    // The window reads the same rule under its own names.
    let shown = serde_json::to_value(&rule).unwrap();
    assert_eq!(shown["warnDays"], json!([30, 7]));
    assert_eq!(shown["when"]["dueDays"], 30);
    assert_eq!(serde_json::from_value::<Rule>(shown).unwrap(), rule);
}

/// A newer service file may hold names that this version does not know.
#[test]
fn an_unknown_name_is_ignored_and_the_rule_stays() {
    let mut newer = block();
    newer["grace_days"] = json!(3);
    newer["when"]["until"] = json!("2027-01-01");
    assert_eq!(
        serde_json::from_value::<Rule>(newer).unwrap(),
        serde_json::from_value::<Rule>(block()).unwrap()
    );
}
