//! Payloads from tests/test_notify.py and tests/test_device_id_masking.py.
//! Gate and retry behavior from tests/test_notify_prefs.py,
//! tests/test_alert_pipeline_truth.py and tests/test_worker_offline_alerts.py.
use cashpilot_notifications::{
    Alert, Channel, Channels, DeviceMasks, LocalTime, Payload, Preferences, PushDecision,
    RowAction, mask_device_id,
};
use serde_json::{Value, json};

const ALL: Channels = Channels {
    ntfy: true,
    webhook: true,
    telegram: true,
};

fn alert(kind: &str) -> Alert<'_> {
    Alert {
        title: "Title",
        message: "Body",
        kind,
        subject: "sample",
    }
}

fn catalog(slug: Option<&str>) -> DeviceMasks {
    let services = [
        json!({"slug":"sample","device_link":{
            "id_env":"NODE","url":"https://sample.invalid/r/${NODE}",
            "id_shape":"node-[0-9a-f]{12}","id_shape_unique":true
        }}),
        json!({"slug":"bare","device_link":{"id_shape":"[0-9a-f]{64}"}}),
    ];
    DeviceMasks::from_catalog(&services, slug)
}

#[test]
fn channel_selection_is_opt_in_and_telegram_needs_both_settings() {
    let configured =
        |names: &[&str]| Channels::from_lookup(|name| names.contains(&name).then_some(" present "));
    assert!(!configured(&[]).is_enabled());
    assert!(!Channels::from_lookup(|_| Some(" \t\n")).is_enabled());
    assert_eq!(
        configured(&["CASHPILOT_NTFY_URL"]).targets(),
        [Channel::Ntfy]
    );
    assert_eq!(
        configured(&["CASHPILOT_WEBHOOK_URL"]).targets(),
        [Channel::Webhook]
    );
    let bot = "CASHPILOT_TELEGRAM_BOT_TOKEN";
    let chat = "CASHPILOT_TELEGRAM_CHAT_ID";
    assert!(!configured(&[bot]).is_enabled());
    assert!(!configured(&[chat]).is_enabled());
    assert_eq!(configured(&[bot, chat]).targets(), [Channel::Telegram]);
    assert_eq!(Channels::from_lookup(|_| Some("present")), ALL);
    assert_eq!(
        ALL.targets(),
        [Channel::Ntfy, Channel::Webhook, Channel::Telegram]
    );
}

#[test]
fn redaction_preserves_context_and_limits_characters_after_masking() {
    let masks = catalog(None);
    for name in [
        "token",
        "API_KEY",
        "api-key",
        "apiKey",
        "key",
        "secret",
        "password",
        "passwd",
        "pwd",
        "auth",
        "session",
        "sess",
        "cookie",
        "sig",
        "signature",
    ] {
        assert_eq!(
            masks.redact(&format!("failed ?{name}=sample&page=2")),
            format!("failed ?{name}=<redacted>&page=2")
        );
    }
    for prefix in ["Bearer ", "BASIC\t"] {
        assert_eq!(
            masks.redact(&format!("{prefix}demo._-+/= end")),
            format!("{prefix}<redacted> end")
        );
    }
    for quoted in ["b'sample'", "\"a\nb\"", "b'one\\'two'"] {
        assert_eq!(
            masks.redact(&format!("Illegal header value {quoted} end")),
            "Illegal header value <redacted> end"
        );
    }
    let message = "Session expired — refresh session cookie in Settings";
    assert_eq!(masks.redact(message), message);
    let limit = "☁".repeat(400);
    assert_eq!(masks.redact(&limit), limit);
    assert_eq!(masks.redact(&"☁".repeat(5000)), format!("{limit}..."));
    let prefix = "a".repeat(390);
    assert_eq!(
        masks.redact(&format!("{prefix} node-123456789abc")),
        format!("{prefix} ...9abc")
    );
}

#[test]
fn catalog_and_known_ids_mask_only_the_relevant_text() {
    assert_eq!(mask_device_id("abcd1234"), "...");
    assert_eq!(mask_device_id(""), "...");
    assert_eq!(mask_device_id(" 123456789 "), "...6789");
    let masks = catalog(None);
    let digest = "a".repeat(64);
    assert_eq!(masks.redact(&digest), digest);
    assert_eq!(catalog(Some("bare")).redact(&digest), "...aaaa");
    assert_eq!(
        masks.redact("xnode-123456789abc node-123456789abc0"),
        "xnode-123456789abc node-123456789abc0"
    );
    assert_eq!(
        masks.redact("NODE-123456789ABC,node-123456789abc"),
        "...9ABC,...9abc"
    );
    assert_eq!(
        masks.mask_device_ids(
            "short custom-device-0123456789",
            &["custom-device-0123", "custom-device-0123456789", "short"]
        ),
        "short ...6789"
    );
    let bad = json!({"device_link":{"id_shape_unique":true,"id_shape":"["}});
    assert_eq!(
        DeviceMasks::from_catalog([&bad], None).redact("device LONG-NODE-00001234 down"),
        "device ...1234 down"
    );
}

#[test]
fn all_payloads_redact_before_formatting_and_escape_once() {
    let raw = Alert {
        title: "Device node-123456789abc\r\nstatus",
        message: "Open http://www.sample.invalid/r/node-123456789abc (token=sample \"☁\"\n\\)",
        ..alert("collector")
    };
    let plan = Preferences::default().plan(raw, None, None, ALL, &catalog(None));
    let title = "Device ...9abc\r\nstatus";
    let body = "Open <link in CashPilotClub> (token=<redacted> \"☁\"\n\\)";
    assert_eq!(
        plan.payloads(),
        &[
            Payload::Ntfy {
                title: "Device ...9abc  status".into(),
                body: body.as_bytes().to_vec()
            },
            Payload::Webhook(
                json!({"title":title,"message":body,"kind":"collector","subject":"sample"})
            ),
            Payload::Telegram(json!({"text":format!("{title}\n\n{body}")})),
        ]
    );
    for payload in plan.payloads() {
        if let Payload::Webhook(value) | Payload::Telegram(value) = payload {
            let encoded = serde_json::to_string(value).unwrap();
            assert!(!encoded.contains('\n'));
            assert_eq!(serde_json::from_str::<Value>(&encoded).unwrap(), *value);
        }
    }
}

#[test]
fn inert_partial_and_total_delivery_failures_have_different_retry_rules() {
    let prefs = Preferences::default();
    let masks = catalog(None);
    let inert = prefs.plan(alert("worker"), None, None, Channels::default(), &masks);
    assert!(inert.payloads().is_empty());
    assert_eq!(inert.row_action(0), RowAction::Keep);
    assert!(!inert.release_worker_floor(0));
    let worker = prefs.plan(alert("worker"), None, None, ALL, &masks);
    assert_eq!(worker.row_action(0), RowAction::KeepPending);
    assert!(worker.release_worker_floor(0));
    assert!(worker.should_retry(0, true));
    assert!(!worker.should_retry(0, false));
    for delivered in [1, 3] {
        assert_eq!(worker.row_action(delivered), RowAction::Keep);
        assert!(!worker.release_worker_floor(delivered));
    }
    let collector = prefs.plan(alert("collector"), None, None, ALL, &masks);
    assert_eq!(collector.row_action(0), RowAction::Release);
    assert!(collector.should_retry(0, true));
    assert!(!collector.should_retry(0, false));
    for kind in ["activity_mail", "activity_lan"] {
        let activity = prefs.plan(alert(kind), None, None, ALL, &masks);
        assert_eq!(activity.row_action(0), RowAction::KeepPending);
        assert_eq!(activity.row_action(1), RowAction::Keep);
    }
    let locked = prefs.plan(alert("account_disabled"), None, None, ALL, &masks);
    assert_eq!(locked.row_action(0), RowAction::KeepPending);
    assert_eq!(locked.row_action(1), RowAction::Keep);
    assert!(locked.should_retry(0, false));
    let claim = prefs.plan(alert("claim"), LocalTime::new(1, 12, 0), None, ALL, &masks);
    assert!(claim.should_retry(0, false));
    assert!(!claim.should_retry(1, false));
}

#[test]
fn suppressed_worker_keeps_row_but_waiting_reminders_release_it() {
    let prefs = Preferences::normalize(&json!({"kinds":{"fleet":{"push":false}}})).unwrap();
    let masks = catalog(None);
    let worker = prefs.plan(alert("worker"), None, None, ALL, &masks);
    assert!(worker.payloads().is_empty());
    assert_eq!(worker.decision(), PushDecision::Suppress);
    assert_eq!(worker.row_action(0), RowAction::Keep);
    assert!(worker.release_worker_floor(0));
    for kind in ["reminder", "claim", "obligation"] {
        let held = prefs.plan(alert(kind), LocalTime::new(1, 2, 0), None, ALL, &masks);
        assert!(held.payloads().is_empty());
        assert_eq!(held.row_action(0), RowAction::Release);
        let ready = prefs.plan(alert(kind), LocalTime::new(1, 9, 0), None, ALL, &masks);
        assert_eq!(ready.payloads().len(), 3);
    }
}

#[test]
fn standalone_shapes_choose_complete_alternatives_and_share_delimiters() {
    let service = json!({"device_link":{
        "id_shape_unique":true,"id_shape":"node-[0-9a-f]{12}|node-[0-9a-f]{16}"
    }});
    let masks = DeviceMasks::from_catalog([&service], None);
    assert_eq!(
        masks.redact("device node-123456789abcdef0 down"),
        "device ...def0 down"
    );
    assert_eq!(
        masks.redact("NODE-123456789ABC,node-123456789abcdef0,node-111111111111"),
        "...9ABC,...def0,...1111"
    );
    assert_eq!(
        masks.redact("xnode-123456789abc node-123456789abcdef0g"),
        "xnode-123456789abc node-123456789abcdef0g"
    );
    let short = json!({"device_link":{"id_shape_unique":true,"id_shape":"node-[0-9]{4}"}});
    assert_eq!(
        DeviceMasks::from_catalog([&short], None).redact("NODE-4567/NODE-1234"),
        "...4567/...1234"
    );
}
