//! E07–E08 vectors from Go `reminders_app_test.go` at `9aeb83bc`: Grass's
//! Stage 2 claim closes on 22 Jan 2027 and warns 60 days ahead.

use cashpilot_desktop_earnings::testing::{Harness, started};
use cashpilot_desktop_earnings::{
    Cashout, EarningsApp, EarningsCatalog, EarningsDeps, FakeCollectorRegistry,
    LiveEarningsCatalog, RemindersView, ServiceMeta,
};
use cashpilot_desktop_obligations::{Rule, When};
use chrono::TimeZone;
use std::collections::BTreeMap;
use std::sync::Arc;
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
        signup_url: "https://app.grass.io/register".into(),
        referral_code: "a-code".into(),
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
    // Only a node with an account has rewards to claim.
    assert!(h.earnings.get_reminders().unwrap().items.is_empty());
    let account = NODE.map(|(key, value)| (key.to_owned(), value.to_owned()));
    h.desktop
        .save_credentials("mysterium", &account.into())
        .unwrap();
    let view = h.earnings.get_reminders().unwrap();
    assert_eq!(view.items.len(), 1);
    let item = &view.items[0];
    assert_eq!(
        (item.rule.as_str(), item.stage.as_str()),
        ("claim-monthly-rewards-pool", "d30")
    );
}

/// The texts follow the language of the window. What was done stays done.
#[test]
fn a_reminder_speaks_the_language_of_the_window() {
    let services = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let shared = cashpilot_catalog::Catalog::load(services).unwrap();
    let live = Arc::new(LiveEarningsCatalog::new(shared.into(), None));
    let dir = TempDir::new().unwrap();
    let h = started(dir.path(), vec![], local_ms(2026, 12, 5), &[], &[]);
    let deps = EarningsDeps {
        catalog: Arc::clone(&live) as Arc<_>,
        exchange: Arc::clone(h.earnings.exchange()),
        collectors: Arc::new(FakeCollectorRegistry::default()),
        checker: None,
        clock: Arc::clone(&h.clock) as Arc<_>,
    };
    let earnings = EarningsApp::new(Arc::clone(&h.desktop), deps);
    let account = NODE.map(|(key, value)| (key.to_owned(), value.to_owned()));
    h.desktop
        .save_credentials("mysterium", &account.into())
        .unwrap();
    let one = |language: &str| {
        h.desktop.set_language(language, &[]).unwrap();
        let mut items = earnings.get_reminders().unwrap().items;
        assert_eq!(items.len(), 1, "{language}");
        items.remove(0)
    };
    let (english, spanish, again) = (one("en"), one("es"), one("en"));
    assert_eq!(english.title, "Claim last month's MystNodes rewards");
    assert_eq!(
        spanish.title,
        "Reclama las recompensas de MystNodes del mes pasado"
    );
    assert!(
        spanish
            .loss
            .starts_with("Las recompensas que no se reclamen")
    );
    assert!(spanish.how.starts_with("Abre la página Rewards"));
    assert_eq!(again.title, english.title);
    assert_eq!(
        (&spanish.slug, &spanish.rule, &spanish.occurrence),
        (&english.slug, &english.rule, &english.occurrence)
    );

    // The note of a cash-out is a reminder's text too.
    let notes = |locale: &str| {
        let services = live.list_in(locale);
        let found = services.into_iter().find(|s| s.slug == "mysterium");
        found.unwrap().cashout.notes
    };
    assert_ne!(notes("es"), notes("en"));
    assert_eq!(notes("en"), live.get("mysterium").unwrap().cashout.notes);

    h.desktop.set_language("es", &[]).unwrap();
    earnings
        .reminder_action("mysterium", &spanish.rule, "done", &spanish.occurrence, 0)
        .unwrap();
    h.desktop.set_language("en", &[]).unwrap();
    assert!(earnings.get_reminders().unwrap().items.is_empty());
}

/// A service with a monthly claim that is open on the pinned day.
fn monthly(slug: &str, group: &str, account_fields: &[&str]) -> ServiceMeta {
    ServiceMeta {
        slug: slug.into(),
        name: slug.into(),
        referral_account_group: group.into(),
        referral_account_fields: account_fields.iter().map(|s| (*s).to_owned()).collect(),
        obligations: vec![Rule {
            id: "claim-monthly".into(),
            action: "claim".into(),
            title: "Claim".into(),
            url: "https://app.grass.io/monthly".into(),
            when: When {
                every: "month".into(),
                on: 1,
                due_days: 30,
                ..Default::default()
            },
            warn_days: vec![30, 7],
            ..grass().obligations.remove(0)
        }],
        ..grass()
    }
}

/// The app of the cases below: Grass, Honeygain, a node that runs before it has an
/// account, and two services on one account.
struct Case {
    h: Harness,
    _dir: TempDir,
}

impl Case {
    fn new() -> Self {
        let services = vec![
            grass(),
            monthly("honeygain", "", &[]),
            monthly("mysterium", "", &["email", "password"]),
            monthly("coin-a", "pool", &[]),
            monthly("coin-b", "pool", &[]),
        ];
        let dir = TempDir::new().unwrap();
        let h = started(dir.path(), services, warn_day_ms(), &[], &[]);
        Self { h, _dir: dir }
    }

    fn sql(&self, sql: &str) -> &Self {
        let done = self.h.desktop.with_store_mut(|s| {
            s.write(|tx| {
                tx.execute_batch(sql)?;
                Ok(())
            })
        });
        done.unwrap().unwrap();
        self
    }

    fn deploy(&self, slug: &str) -> &Self {
        self.sql(&format!(
            "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
             VALUES('{slug}', 'c1', '{slug}', 'img', 'running', 'existing-docker', '', '')"
        ))
    }

    fn balance(&self, slug: &str, balance: f64) -> &Self {
        self.sql(&format!(
            "INSERT INTO earnings(platform, balance, currency, created_at) \
             VALUES ('{slug}', {balance}, 'USD', '2026-12-01 08:00:00')"
        ))
    }

    fn remove(&self, slug: &str) -> &Self {
        self.sql(&format!(
            "DELETE FROM deployments WHERE slug = '{slug}'; \
             INSERT INTO removed_services(slug) VALUES ('{slug}')"
        ))
    }

    fn save(&self, slug: &str, values: &[(&str, &str)]) -> &Self {
        let pair = |(k, v): &(&str, &str)| ((*k).to_owned(), (*v).to_owned());
        let values: BTreeMap<_, _> = values.iter().map(pair).collect();
        self.h.desktop.save_credentials(slug, &values).unwrap();
        self
    }

    fn break_credentials(&self, slug: &str) -> &Self {
        self.sql(&format!(
            "UPDATE credentials SET value = 'not readable' WHERE slug = '{slug}'"
        ))
    }

    /// The services with a reminder, each with whether it has its link. A monthly claim
    /// can come for two months on one day.
    #[track_caller]
    fn shows(&self, want: &[(&str, bool)]) -> &Self {
        let view = self.h.earnings.get_reminders().unwrap();
        assert!(!view.unknown);
        let items = view.items.iter();
        let mut got: Vec<_> = items.map(|i| (&*i.slug, !i.url.is_empty())).collect();
        got.sort_unstable();
        got.dedup();
        assert_eq!(got, want);
        self
    }

    #[track_caller]
    fn could_not_check(&self) {
        assert!(self.h.earnings.get_reminders().is_err());
        let unknown = RemindersView {
            unknown: true,
            ..Default::default()
        };
        assert_eq!(self.h.earnings.reminders(), unknown);
    }
}

const NODE: [(&str, &str); 2] = [
    ("MYSTNODES_EMAIL", "a@example.test"),
    ("MYSTNODES_PASSWORD", "x"),
];
const HONEYGAIN: [(&str, &str); 2] = [
    ("HONEYGAIN_EMAIL", "a@example.test"),
    ("HONEYGAIN_PASSWORD", "x"),
];

#[test]
fn a_reminder_of_a_removed_provider_has_no_link() {
    let app = Case::new();
    app.deploy("grass").shows(&[("grass", true)]);
    app.balance("grass", 4.0).shows(&[("grass", true)]);
    app.remove("grass").shows(&[("grass", false)]);
    // Removed and nothing left: no reminder.
    app.sql("DELETE FROM earnings").shows(&[]);
}

#[test]
fn a_provider_without_a_referral_link_keeps_its_link() {
    let app = Case::new();
    app.h.catalog.insert(ServiceMeta {
        referral_code: String::new(),
        ..grass()
    });
    app.balance("grass", 4.0).remove("grass");
    app.shows(&[("grass", true)]);
}

#[test]
fn reminders_need_a_complete_credential_set_of_a_service_that_was_not_removed() {
    let app = Case::new();
    app.save("grass", &[("GRASS_ACCESS_TOKEN", "   ")])
        .shows(&[]);
    app.save("grass", &[("GRASS_ACCESS_TOKEN", "x")]);
    app.shows(&[("grass", true)]);
    app.balance("grass", 0.0).remove("grass").shows(&[]);
}

#[test]
fn an_online_worker_counts_and_its_node_only_with_an_account() {
    let app = Case::new();
    let worker = |status: &str| {
        let seen = chrono::DateTime::from_timestamp_millis(warn_day_ms()).unwrap();
        app.sql(&format!(
            "DELETE FROM fleet_devices; \
             INSERT INTO fleet_devices(name, kind, status, services, last_seen, created_at, updated_at) \
             VALUES ('garage', 'worker', '{status}', '[\"grass\",\"mysterium\"]', '{}', '', '')",
            seen.to_rfc3339()
        ));
    };
    worker("offline");
    app.shows(&[]);
    worker("online");
    app.shows(&[("grass", true)]);
    app.save("mysterium", &NODE);
    app.shows(&[("grass", true), ("mysterium", true)]);
}

#[test]
fn a_balance_keeps_the_reminder_of_a_node_without_its_account() {
    let app = Case::new();
    app.deploy("mysterium").shows(&[]);
    app.balance("mysterium", 5.0).save("mysterium", &NODE[1..]);
    app.shows(&[("mysterium", false)]);
}

#[test]
fn services_on_one_account_do_not_remind_for_each_other() {
    let app = Case::new();
    app.deploy("coin-a").shows(&[("coin-a", true)]);
    app.balance("coin-b", 2.0);
    app.shows(&[("coin-a", true), ("coin-b", true)]);
    app.remove("coin-b");
    app.shows(&[("coin-a", true), ("coin-b", false)]);
}

#[test]
fn credentials_of_a_removed_service_that_cannot_be_read_stop_no_reminder() {
    let app = Case::new();
    app.deploy("grass").save("honeygain", &HONEYGAIN);
    app.save("mysterium", &NODE).balance("mysterium", 3.0);
    for slug in ["honeygain", "mysterium"] {
        app.break_credentials(slug).remove(slug);
    }
    app.shows(&[("grass", true), ("mysterium", false)]);
    let done = app
        .h
        .earnings
        .reminder_action("grass", "claim-stage2-usdc", "done", "", 0);
    assert!(done.unwrap().items.iter().all(|i| i.slug == "mysterium"));
    // One that is not removed is a failure that shows.
    let app = Case::new();
    app.deploy("grass").save("honeygain", &HONEYGAIN);
    app.break_credentials("honeygain").could_not_check();
}

/// The answer to an action that was saved is never an error, even when the panel cannot be
/// read again after it.
#[test]
fn a_saved_action_does_not_look_like_a_failed_one() {
    let app = Case::new();
    app.deploy("grass").save("honeygain", &HONEYGAIN);
    // The save itself makes the next read fail.
    app.sql(
        "CREATE TRIGGER broken AFTER INSERT ON obligation_state BEGIN \
         UPDATE credentials SET value = 'not readable' WHERE slug = 'honeygain'; END",
    );
    let act = |action| {
        let earnings = &app.h.earnings;
        earnings.reminder_action("grass", "claim-stage2-usdc", action, "", 0)
    };
    let view = act("done").unwrap();
    assert!(view.unknown && view.items.is_empty());
    app.could_not_check();
    // An action that is not saved still fails.
    assert!(act("done").is_err());
    app.sql("DELETE FROM credentials").shows(&[]);
}

#[test]
fn a_read_that_fails_is_never_an_all_clear() {
    for table in [
        "deployments",
        "fleet_devices",
        "earnings",
        "credentials",
        "removed_services",
    ] {
        let app = Case::new();
        app.deploy("grass").shows(&[("grass", true)]);
        app.sql(&format!("DROP TABLE {table}")).could_not_check();
    }
}

/// The links of the screens and the reminders come from one read.
#[tokio::test]
async fn the_state_of_the_window_has_the_same_answer() {
    let app = Case::new();
    app.deploy("coin-a").balance("grass", 4.0).remove("grass");
    let state = app.h.earnings.get_app_state().await.unwrap();
    assert_eq!(state.in_use, ["coin-a", "coin-b"]);
    assert!(state.in_use_unknown.is_empty() && !state.in_use_all_unknown);
    app.sql("DROP TABLE removed_services");
    let state = app.h.earnings.get_app_state().await.unwrap();
    assert_eq!(state.in_use, ["coin-a"]);
    assert_eq!(state.in_use_unknown, ["coin-b", "grass"]);
    let reminders = serde_json::to_value(&state.reminders).unwrap();
    assert_eq!(reminders["unknown"], true);
}
