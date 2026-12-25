//! The cases of the older app's `eligibility_test.go` (`056620b`) that decide links,
//! on a started app, its database and the shipped catalog.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::{
    DesktopApp, Engines, FakeKeychain, RecordingEventSink, StartupOptions,
};
use cashpilot_desktop_earnings::in_use::{Facts, InUse, read};
use cashpilot_desktop_earnings::{EarningsCatalog, LiveEarningsCatalog};
use tempfile::TempDir;

struct App {
    app: DesktopApp,
    _dir: TempDir,
}

static CATALOG: LazyLock<LiveEarningsCatalog> = LazyLock::new(|| {
    let services = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../services");
    LiveEarningsCatalog::new(Arc::new(Catalog::load(services).unwrap()), None)
});

const NOW: i64 = 1_797_400_000_000;

impl App {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let engines = Engines {
            keychain: Arc::new(FakeKeychain::default()),
            ..Engines::product()
        };
        let app = DesktopApp::new(engines, Arc::new(RecordingEventSink::new()));
        app.startup(StartupOptions::new(dir.path())).unwrap();
        Self { app, _dir: dir }
    }

    fn sql(&self, sql: &str) -> &Self {
        let done = self.app.with_store_mut(|store| {
            store.write(|tx| {
                tx.execute_batch(sql)?;
                Ok(())
            })
        });
        done.unwrap().unwrap();
        self
    }

    fn deploy(&self, slug: &str) -> &Self {
        self.sql(&format!(
            "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at)
             VALUES ('{slug}', 'c1', 'cashpilot-{slug}', 'img', 'running', 'docker', '', '')"
        ))
    }

    fn balance(&self, slug: &str, balance: f64, age_ms: i64) -> &Self {
        let at = chrono::DateTime::from_timestamp_millis(NOW - age_ms).unwrap();
        self.sql(&format!(
            "INSERT INTO earnings(platform, balance, currency, created_at)
             VALUES ('{slug}', {balance}, 'USD', '{}')",
            at.format("%Y-%m-%d %H:%M:%S")
        ))
    }

    fn device(&self, status: &str, seen_ago_ms: i64) -> &Self {
        let seen = chrono::DateTime::from_timestamp_millis(NOW - seen_ago_ms).unwrap();
        self.sql(&format!(
            "DELETE FROM fleet_devices;
             INSERT INTO fleet_devices(name, kind, status, services, last_seen, created_at, updated_at)
             VALUES ('garage', 'worker', '{status}', '[\"honeygain\"]', '{}', '', '')",
            seen.to_rfc3339()
        ))
    }

    fn remove(&self, slug: &str) -> &Self {
        self.sql(&format!(
            "INSERT INTO removed_services(slug) VALUES ('{slug}')"
        ))
    }

    fn save(&self, slug: &str, values: &[(&str, &str)]) -> &Self {
        let values: BTreeMap<_, _> = values
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        self.app.save_credentials(slug, &values).unwrap();
        self
    }

    fn break_credentials(&self, slug: &str) -> &Self {
        self.sql(&format!(
            "UPDATE credentials SET value = 'not readable' WHERE slug = '{slug}'"
        ))
    }

    fn read(&self) -> InUse {
        read(&self.app, &*CATALOG, NOW)
    }

    #[track_caller]
    fn is(&self, slug: &str, want: &str) -> &Self {
        assert_eq!(state(&self.read(), slug), want, "{slug}");
        self
    }
}

fn state(answer: &InUse, slug: &str) -> &'static str {
    if answer.in_use.contains(slug) {
        "in use"
    } else if answer.all_unknown || answer.unknown.contains(slug) {
        "unknown"
    } else {
        "not in use"
    }
}

const HONEYGAIN: [(&str, &str); 2] = [
    ("HONEYGAIN_EMAIL", "a@example.test"),
    ("HONEYGAIN_PASSWORD", "x"),
];

#[test]
fn nothing_is_in_use_on_a_new_computer() {
    assert_eq!(App::new().read(), InUse::default());
}

#[test]
fn a_removal_beats_a_balance_and_the_credentials() {
    let app = App::new();
    app.balance("honeygain", 2.5, 0).is("honeygain", "in use");
    app.save("honeygain", &HONEYGAIN).remove("honeygain");
    app.is("honeygain", "not in use");
    app.deploy("honeygain").is("honeygain", "in use");
}

#[test]
fn only_the_latest_balance_counts() {
    let app = App::new();
    app.balance("honeygain", 2.5, 3 * 86_400_000);
    app.is("honeygain", "in use");
    app.balance("honeygain", 0.0, 0)
        .is("honeygain", "not in use");
}

#[test]
fn a_read_that_fails_is_unknown() {
    let app = App::new();
    app.save("honeygain", &HONEYGAIN).is("honeygain", "in use");
    app.sql("DROP TABLE removed_services");
    app.is("honeygain", "unknown").is("earnapp", "not in use");
    for table in ["deployments", "fleet_devices", "earnings", "credentials"] {
        let app = App::new();
        app.deploy("kryptex-xmr").is("kryptex-xmr", "in use");
        app.sql(&format!("DROP TABLE {table}"));
        let answer = app.read();
        assert!(answer.all_unknown && answer.in_use.is_empty(), "{table}");
        app.is("kryptex-xmr", "unknown").is("earnapp", "unknown");
    }
}

#[test]
fn credentials_that_cannot_be_read_are_unknown_unless_the_service_is_removed() {
    let app = App::new();
    app.save("honeygain", &HONEYGAIN);
    app.break_credentials("honeygain")
        .is("honeygain", "unknown");
    app.remove("honeygain").is("honeygain", "not in use");
}

#[test]
fn no_saved_value_is_in_the_answer() {
    let app = App::new();
    app.save("honeygain", &HONEYGAIN);
    app.save("mysterium", &[("MYSTNODES_EMAIL", "a@example.test")]);
    app.is("honeygain", "in use").deploy("mysterium");
    let known = app.read();
    app.break_credentials("honeygain")
        .is("honeygain", "unknown");
    // Every text of the answer is the name of a service.
    for answer in [known, app.read()] {
        for slug in answer.in_use.iter().chain(&answer.unknown) {
            assert!(CATALOG.get(slug).is_some(), "{slug}");
        }
    }
}

#[test]
fn only_a_complete_set_of_credentials_counts() {
    let app = App::new();
    app.save("honeygain", &HONEYGAIN[..1]);
    app.is("honeygain", "not in use");
    app.save(
        "honeygain",
        &[("HONEYGAIN_EMAIL", " "), ("HONEYGAIN_PASSWORD", "")],
    );
    app.is("honeygain", "not in use");
    app.save("honeygain", &HONEYGAIN).is("honeygain", "in use");
}

#[test]
fn services_on_one_account_are_in_use_together() {
    let app = App::new();
    app.deploy("kryptex-xmr");
    for slug in ["kryptex-xmr", "kryptex-etc", "kryptex-ravencoin"] {
        app.is(slug, "in use");
    }
    app.is("kryptex-quai", "not in use");
    app.is("honeygain", "not in use");
    // Without the list of removals, the ones that do not run are not sure.
    app.sql("DROP TABLE removed_services");
    app.is("kryptex-xmr", "in use").is("kryptex-etc", "unknown");
}

#[test]
fn a_removed_member_of_a_group_stays_out() {
    let app = App::new();
    app.balance("kryptex-xelis", 0.001, 0);
    app.balance("kryptex-etc", 0.002, 0).remove("kryptex-xelis");
    app.is("kryptex-xelis", "not in use");
    app.is("kryptex-etc", "in use");
    app.is("kryptex-ravencoin", "in use");
    // The reminders ask for a balance. An account alone is none.
    assert_eq!(
        Vec::from_iter(app.read().money),
        ["kryptex-etc", "kryptex-xelis"]
    );
}

#[test]
fn groups_do_not_reach_each_other() {
    let slugs = |s: &[&str]| s.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let facts = Facts {
        running: slugs(&["a1"]).into_iter().collect(),
        unknown: slugs(&["c1"]).into_iter().collect(),
        groups: vec![
            slugs(&["a1", "a2"]),
            slugs(&["b1", "b2"]),
            slugs(&["c1", "c2"]),
        ],
        ..Facts::default()
    };
    let answer = facts.decide();
    assert_eq!(Vec::from_iter(answer.in_use), ["a1", "a2"]);
    assert_eq!(Vec::from_iter(answer.unknown), ["c1", "c2"]);
}

#[test]
fn a_node_needs_every_account_field() {
    let app = App::new();
    app.deploy("mysterium").is("mysterium", "not in use");
    // The login of another provider is none.
    app.save(
        "mysterium",
        &[("OTHER_EMAIL", "a"), ("OTHER_PASSWORD", "x")],
    );
    app.is("mysterium", "not in use");
    app.save("mysterium", &[("MYSTNODES_EMAIL", "a@example.test")]);
    app.is("mysterium", "not in use");
    app.save(
        "mysterium",
        &[
            ("MYSTNODES_EMAIL", "a@example.test"),
            ("MYSTNODES_PASSWORD", "x"),
        ],
    );
    app.is("mysterium", "in use");
    app.break_credentials("mysterium")
        .is("mysterium", "unknown");
}

#[test]
fn a_worker_counts_while_it_is_online() {
    let app = App::new();
    app.device("online", 0).is("honeygain", "in use");
    app.device("offline", 0).is("honeygain", "not in use");
    app.device("online", 30 * 86_400_000)
        .is("honeygain", "not in use");
}
