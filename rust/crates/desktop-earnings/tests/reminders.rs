//! E07–E08 vectors from Go `reminders_app_test.go` at `9aeb83bc`: Grass's
//! Stage 2 claim closes on 22 Jan 2027 and warns 60 days ahead.

use cashpilot_desktop_earnings::testing::{Harness, started};
use cashpilot_desktop_earnings::{Cashout, EarningsCatalog, LiveEarningsCatalog, ServiceMeta};
use cashpilot_desktop_obligations::{Rule, When};
use chrono::TimeZone;
use tempfile::TempDir;

/// 10:00 local time on the given day. Reminders count calendar days in local
/// time, so the clock is pinned in local time as Go does with `time.Local`
/// (`reminders_app_test.go:26`, `:312`).
fn local_ms(y: i32, m: u32, d: u32) -> i64 {
    chrono::Local
        .with_ymd_and_hms(y, m, d, 10, 0, 0)
        .single()
        .expect("unambiguous local time")
        .timestamp_millis()
}

/// 2026-12-01 10:00 local, inside the 60-day warning.
fn warn_day_ms() -> i64 {
    local_ms(2026, 12, 1)
}

/// 2027-01-21 10:00 local, the safe day.
fn safe_day_ms() -> i64 {
    local_ms(2027, 1, 21)
}

fn grass() -> ServiceMeta {
    ServiceMeta {
        slug: "grass".into(),
        name: "Grass".into(),
        status: "active".into(),
        website: "https://www.grass.io".into(),
        cashout: Cashout {
            dashboard_url: "https://app.grass.io/dashboard".into(),
            ..Default::default()
        },
        obligations: vec![Rule {
            id: "claim-stage2-usdc".into(),
            action: "claim".into(),
            title: "Claim your Grass Stage 2 USDC".into(),
            loss: "Grass keeps every Stage 2 allocation not claimed by 22 Jan 2027.".into(),
            how: "Sign in on your Grass dashboard.".into(),
            url: "https://app.grass.io/dashboard".into(),
            when: When {
                date: "2027-01-22".into(),
                ..Default::default()
            },
            warn_days: vec![60, 30, 7, 1],
            source: "https://x.com/grassfdn/status/2072440279244656685".into(),
            checked: "2026-11-24".into(),
        }],
        ..Default::default()
    }
}

fn app(dir: &TempDir, deployed: bool) -> Harness {
    let h = started(dir.path(), vec![grass()], warn_day_ms(), &[], &[]);
    if deployed {
        h.desktop
            .with_store_mut(|s| {
                s.write(|tx| {
                    tx.execute(
                        "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
                         VALUES('grass', 'c1', 'cashpilot-grass', 'img', 'running', 'existing-docker', \
                         '2026-11-30 10:00:00', '2026-11-30 10:00:00')",
                        [],
                    )?;
                    Ok(())
                })
                .unwrap()
            })
            .unwrap();
    }
    h
}

#[test]
fn reminders_show_for_a_deployed_service() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir, true);
    let view = h.earnings.get_reminders().unwrap();
    assert!(!view.joined && !view.unknown);
    assert_eq!(view.items.len(), 1);
    let it = &view.items[0];
    assert_eq!(
        (
            it.slug.as_str(),
            it.rule.as_str(),
            it.due.as_str(),
            it.closes.as_str()
        ),
        ("grass", "claim-stage2-usdc", "2027-01-21", "2027-01-22")
    );
    assert_eq!(
        (it.stage.as_str(), it.url.as_str()),
        ("d60", "https://app.grass.io/dashboard")
    );
    assert_eq!(it.days_left, Some(51));
    // Go JSON of the panel.
    let v = serde_json::to_value(&view).unwrap();
    for key in ["joined", "serverUrl", "unknown", "items", "muted"] {
        assert!(v.get(key).is_some(), "Go JSON key {key}");
    }
}

#[test]
fn reminders_only_for_services_set_up() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir, false);
    assert!(h.earnings.get_reminders().unwrap().items.is_empty());
}

#[test]
fn reminder_done_hides_it_and_sticks() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir, true);
    let view = h
        .earnings
        .reminder_action("grass", "claim-stage2-usdc", "done", "2027-01-22", 0)
        .unwrap();
    assert!(view.items.is_empty());
    h.clock.set_ms(safe_day_ms());
    assert!(h.earnings.get_reminders().unwrap().items.is_empty());
    assert!(
        h.earnings
            .reminder_action("grass", "claim-stage2-usdc", "explode", "", 0)
            .is_err()
    );
}

#[test]
fn reminder_mute_lists_the_service_as_muted() {
    let dir = TempDir::new().unwrap();
    let h = app(&dir, true);
    let view = h
        .earnings
        .reminder_action("grass", "claim-stage2-usdc", "mute", "", 0)
        .unwrap();
    assert!(view.items.is_empty());
    assert_eq!(view.muted.len(), 1);
    assert_eq!(view.muted[0].rule, "claim-stage2-usdc");
    let view = h
        .earnings
        .reminder_action("grass", "claim-stage2-usdc", "unmute", "", 0)
        .unwrap();
    assert_eq!(view.items.len(), 1);
}

/// The monthly Mysterium claim as `services/` ships it: open from the 1st, 30 days long.
#[test]
fn the_shipped_mysterium_rule_reminds_every_month() {
    let services = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let shared = cashpilot_catalog::Catalog::load(services).unwrap();
    let live = LiveEarningsCatalog::new(shared.into(), None);
    let dir = TempDir::new().unwrap();
    let h = started(
        dir.path(),
        vec![live.get("mysterium").unwrap()],
        local_ms(2026, 12, 5),
        &[],
        &[],
    );
    h.desktop
        .with_store_mut(|s| {
            s.write(|tx| {
                tx.execute(
                    "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
                     VALUES('mysterium', 'c1', 'cashpilot-mysterium', 'img', 'running', 'existing-docker', \
                     '2026-10-30 10:00:00', '2026-10-30 10:00:00')",
                    [],
                )?;
                Ok(())
            })
            .unwrap()
        })
        .unwrap();
    let view = h.earnings.get_reminders().unwrap();
    assert_eq!(view.items.len(), 1);
    let item = &view.items[0];
    assert_eq!(
        (item.rule.as_str(), item.stage.as_str()),
        ("claim-monthly-rewards-pool", "d30")
    );
}
