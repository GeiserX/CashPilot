use super::*;
use cashpilot_desktop_instances::{ExtensionId, ExtensionState};
use cashpilot_store_server::OpenOptions;

const HOME: &str = "81.2.69.142";
const AWAY: &str = "81.2.69.160";
const NOW: i64 = 1_800_000_000;
const WAIT: Duration = Duration::from_secs(60);

/// `solo` and `solo-home` allow one per household, `solo-home` no proxy, `free` has no limit.
fn rules(slug: &str) -> Option<Provider> {
    (slug != "stranger").then(|| Provider {
        name: slug.to_uppercase(),
        terms: None,
        one_per_household: slug.starts_with("solo"),
        home_connection_only: slug == "solo-home",
    })
}

struct Fleet {
    _dir: tempfile::TempDir,
    store: ServerStore,
    writes: Writes,
    /// The workers that do not answer.
    silent: Vec<i64>,
}

impl Fleet {
    /// Worker 1, 2 and on, with these public addresses.
    fn new(addresses: &[Option<&str>]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        for (n, ip) in addresses.iter().enumerate() {
            store.with_connection(|db| {
                db.execute(
                    "INSERT INTO workers (id, client_id, name, system_info) VALUES (?1, ?2, ?2, ?3)",
                    params![
                        n as i64 + 1,
                        format!("box-{}", n + 1),
                        json!({ "egress_ip": ip }).to_string()
                    ],
                )
                .unwrap()
            });
        }
        Self {
            _dir: dir,
            store,
            writes: Writes::default(),
            silent: Vec::new(),
        }
    }

    fn set(&self, worker_id: i64, column: &str, value: &Value) {
        self.store.with_connection(|db| {
            db.execute(
                &format!("UPDATE workers SET {column} = ?2 WHERE id = ?1"),
                params![worker_id, value.to_string()],
            )
            .unwrap()
        });
    }

    fn ask(&self, worker_id: i64, change: &Change<'_>) -> Result<Reserved, RuntimeError> {
        let answered = (1..=9).filter(|id| !self.silent.contains(id)).collect();
        reserve(
            &self.store,
            &self.writes,
            rules,
            worker_id,
            change,
            NOW,
            WAIT,
            &answered,
        )
    }

    fn create(
        &self,
        worker_id: i64,
        slugs: &[&str],
        route: Route,
    ) -> Result<Reserved, RuntimeError> {
        let extensions: Vec<String> = slugs.iter().map(|&slug| slug.to_owned()).collect();
        self.ask(
            worker_id,
            &Change::Create {
                id: None,
                name: "Chrome",
                extensions: &extensions,
                route,
            },
        )
    }

    /// A browser that the worker has confirmed.
    fn has(&self, worker_id: i64, slugs: &[&str], route: Route) -> DesktopInstance {
        let reserved = self.create(worker_id, &[], route).unwrap();
        let browser = desktop(&reserved.id, slugs, route);
        self.confirm(&browser, &reserved);
        browser
    }

    fn confirm(&self, browser: &DesktopInstance, done: &Reserved) {
        store_one(
            &self.store,
            &self.writes,
            done.worker_id,
            browser,
            Some(done),
        )
        .unwrap();
    }

    fn list(&self, worker_id: i64, all: &[DesktopInstance], at: i64) {
        let asked = self.writes.now();
        assert!(store_all(&self.store, &self.writes, worker_id, all, asked, at, None).unwrap());
    }

    fn ids(&self, worker_id: i64) -> Vec<String> {
        self.store.with_connection(|db| {
            db.prepare("SELECT instance_id FROM desktop_instances WHERE worker_id = ?1 ORDER BY 1")
                .unwrap()
                .query_map([worker_id], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        })
    }
}

fn desktop(id: &InstanceId, slugs: &[&str], route: Route) -> DesktopInstance {
    let extension = ExtensionId::new("flemjfpeajijmofcpgfgckfbmomdflck").unwrap();
    DesktopInstance {
        id: id.clone(),
        name: "Chrome".into(),
        status: InstanceStatus::Running,
        status_detail: None,
        status_reason: None,
        route,
        extensions: slugs
            .iter()
            .map(|&slug| ExtensionState::unknown(slug, extension.clone(), Provider::default()))
            .collect(),
        security: None,
        chrome_version: None,
        update_available: false,
        warnings: Vec::new(),
    }
}

const PROXY: Route = Route::Proxy { proxy_id: 7 };

#[track_caller]
fn refused<T>(result: Result<T, RuntimeError>, text: &str) {
    match result {
        Err(RuntimeError::Conflict(why)) => assert!(why.text.contains(text), "{why}"),
        Err(other) => panic!("another error: {other}"),
        Ok(_) => panic!("it was allowed"),
    }
}

#[test]
fn a_second_browser_behind_one_address_is_refused_on_every_way_in() {
    let fleet = Fleet::new(&[Some(HOME), Some(HOME), Some(AWAY)]);
    fleet.has(1, &["solo"], Route::Fenced);
    let text = "share one public address";
    refused(fleet.create(2, &["solo"], Route::Fenced), text);
    // The same box too.
    refused(fleet.create(1, &["solo"], Route::Fenced), "already uses it");

    let other = fleet.has(2, &[], Route::Fenced);
    let solo = ["solo".to_owned()];
    refused(fleet.ask(2, &Change::Extensions(&other.id, &solo)), text);
    // Another address, and another provider.
    assert!(fleet.create(3, &["solo"], Route::Fenced).is_ok());
    assert!(fleet.create(2, &["free"], Route::Fenced).is_ok());
}

#[test]
fn an_unknown_address_counts_as_the_same_household_and_says_what_to_set() {
    for (addresses, place) in [
        ([Some(HOME), None], "on box-2 to its"),
        ([None, Some(HOME)], "on box-1 to its"),
        ([None, None], "on box-1 and on box-2, each to its own"),
        // A tailnet address says nothing about the household.
        ([Some("100.64.0.1"), Some(HOME)], "on box-1 to its"),
    ] {
        let fleet = Fleet::new(&addresses);
        // The first one has nobody to share with.
        fleet.has(1, &["solo"], Route::Fenced);
        let text = format!(
            "are not known or cannot be compared, so both workers count as one household. \
             If they are in different homes, set CASHPILOT_EGRESS_IP {place}"
        );
        refused(fleet.create(2, &["solo"], Route::Fenced), &text);
    }
}

#[test]
fn ipv6_counts_by_its_network() {
    const ONE: &str = "2a02:6b8:1:2::10";
    for (theirs, text) in [
        // Two machines on one line.
        ("2a02:6b8:1:2:a:b:c:d", Some("share one public address")),
        ("2a02:6b8:1:3::10", None),
        // One line can have both kinds.
        (HOME, Some("set CASHPILOT_EGRESS_IP on box-1 to")),
        // A private one says nothing.
        ("fd00::1", Some("on box-1 and on box-2, each to")),
    ] {
        let fleet = Fleet::new(&[Some(ONE), Some(theirs)]);
        fleet.has(1, &["solo"], Route::Fenced);
        let asked = fleet.create(2, &["solo"], Route::Fenced);
        match text {
            Some(text) => refused(asked, text),
            None => assert!(asked.is_ok(), "{theirs}"),
        }
    }
}

#[test]
fn a_proxy_does_not_change_the_household() {
    for (first, second) in [
        (Route::Fenced, PROXY),
        (PROXY, Route::Fenced),
        (PROXY, PROXY),
    ] {
        // In one home the proxy is no way round.
        let fleet = Fleet::new(&[Some(HOME), Some(HOME)]);
        fleet.has(1, &["solo"], first);
        refused(fleet.create(2, &["solo"], second), "already uses it");
        // And two homes stay two.
        let fleet = Fleet::new(&[Some(HOME), Some(AWAY)]);
        fleet.has(1, &["solo"], first);
        assert!(fleet.create(2, &["solo"], second).is_ok());
    }
}

#[test]
fn a_provider_for_home_connections_gets_no_proxy() {
    let fleet = Fleet::new(&[Some(HOME)]);
    let text = "needs your home connection";
    refused(fleet.create(1, &["solo-home"], PROXY), text);
    let home = fleet.has(1, &["solo-home"], Route::Fenced);
    refused(fleet.ask(1, &Change::Route(&home.id, PROXY)), text);
    let proxied = fleet.has(1, &[], PROXY);
    let wanted = ["solo-home".to_owned()];
    refused(
        fleet.ask(1, &Change::Extensions(&proxied.id, &wanted)),
        text,
    );
}

#[test]
fn a_silent_worker_blocks_only_its_own_household() {
    for (theirs, blocks) in [(Some(HOME), true), (None, true), (Some(AWAY), false)] {
        let mut fleet = Fleet::new(&[Some(HOME), theirs]);
        let first = fleet.has(1, &[], Route::Fenced);
        fleet.silent = vec![2];
        let wanted = ["solo".to_owned()];
        let change = Change::Extensions(&first.id, &wanted);
        if !blocks {
            assert!(fleet.ask(1, &change).is_ok());
            continue;
        }
        let what_to_do = "Start box-2 again, or remove it from CashPilot Club";
        refused(fleet.ask(1, &change), what_to_do);
        refused(fleet.create(1, &["solo"], Route::Fenced), what_to_do);
        // Nothing to ask it about.
        assert!(fleet.create(1, &["free"], Route::Fenced).is_ok());
        fleet.store.with_connection(|db| {
            db.execute("DELETE FROM workers WHERE id = 2", []).unwrap();
        });
        assert!(fleet.ask(1, &change).is_ok());
    }
}

#[test]
fn a_silent_worker_still_counts_with_what_it_had() {
    let mut fleet = Fleet::new(&[Some(HOME), Some(HOME), Some(AWAY)]);
    let first = fleet.has(1, &["solo"], Route::Fenced);
    fleet.silent = vec![1, 2];
    refused(fleet.create(2, &["solo"], Route::Fenced), "already uses it");
    assert!(fleet.create(3, &["solo"], Route::Fenced).is_ok());
    // A browser that has it starts again while the other worker is off.
    assert!(fleet.ask(1, &Change::Start(&first.id)).is_ok());
}

#[test]
fn a_service_without_an_entry_in_our_catalog_is_refused() {
    let fleet = Fleet::new(&[Some(HOME)]);
    let asked = fleet.create(1, &["stranger"], Route::Fenced);
    assert!(matches!(asked, Err(RuntimeError::InvalidInput(_))));
}

#[test]
fn a_container_of_the_provider_counts() {
    let proxied = json!({ "egress_ip": HOME, "proxied": [{ "slug": "solo", "proxy_id": 7 }] });
    for (column, value) in [
        ("containers", json!([{ "slug": "solo" }])),
        ("system_info", proxied),
    ] {
        let fleet = Fleet::new(&[Some(HOME), Some(HOME)]);
        fleet.set(2, column, &value);
        refused(
            fleet.create(1, &["solo"], Route::Fenced),
            "box-2 already runs it as a container",
        );
        assert!(fleet.create(1, &["free"], Route::Fenced).is_ok());
    }
}

#[test]
fn of_two_requests_at_the_same_moment_one_wins() {
    let fleet = Fleet::new(&[Some(HOME), Some(HOME)]);
    for _ in 0..20 {
        let results: Vec<_> = std::thread::scope(|scope| {
            let asks = [1, 2].map(|worker| {
                let fleet = &fleet;
                scope.spawn(move || fleet.create(worker, &["solo"], Route::Fenced))
            });
            asks.into_iter().map(|ask| ask.join().unwrap()).collect()
        });
        let won: Vec<_> = results.iter().flatten().collect();
        assert_eq!(won.len(), 1, "{results:?}");
        // The worker refused it, so the next round starts empty.
        let asked = fleet.writes.now();
        store_all(
            &fleet.store,
            &fleet.writes,
            won[0].worker_id,
            &[],
            asked,
            NOW,
            Some(won[0]),
        )
        .unwrap();
        assert!(fleet.ids(won[0].worker_id).is_empty());
    }
}

#[test]
fn an_unconfirmed_change_counts_until_the_worker_can_no_longer_do_it() {
    let fleet = Fleet::new(&[Some(HOME), Some(HOME)]);
    fleet.create(1, &["solo"], Route::Fenced).unwrap();
    // The worker does not show it yet. It may still be starting on it.
    fleet.list(1, &[], NOW + 30);
    refused(fleet.create(2, &["solo"], Route::Fenced), "already uses it");
    fleet.list(1, &[], NOW + 121);
    assert!(fleet.ids(1).is_empty());
    assert!(fleet.create(2, &["solo"], Route::Fenced).is_ok());
}

#[test]
fn while_a_change_is_under_way_the_old_and_the_new_state_count() {
    let fleet = Fleet::new(&[Some(HOME), Some(HOME)]);
    let first = fleet.has(1, &["solo"], Route::Fenced);
    fleet.ask(1, &Change::Extensions(&first.id, &[])).unwrap();
    refused(fleet.create(2, &["solo"], Route::Fenced), "already uses it");
    refused(
        fleet.ask(1, &Change::Start(&first.id)),
        "Another change to this browser",
    );
    // The worker's list is ahead of Chrome, which still runs the old extension.
    fleet.list(1, &[desktop(&first.id, &[], Route::Fenced)], NOW + 30);
    refused(fleet.create(2, &["solo"], Route::Fenced), "already uses it");
    fleet.list(1, &[desktop(&first.id, &[], Route::Fenced)], NOW + 121);
    assert!(fleet.create(2, &["solo"], Route::Fenced).is_ok());
}

#[test]
fn a_list_from_before_a_change_does_not_undo_it() {
    let fleet = Fleet::new(&[Some(HOME), Some(HOME)]);
    let asked = fleet.writes.now();
    fleet.has(1, &["solo"], Route::Fenced);
    assert!(!store_all(&fleet.store, &fleet.writes, 1, &[], asked, NOW, None).unwrap());
    assert_eq!(fleet.ids(1), ["default"]);
    refused(fleet.create(2, &["solo"], Route::Fenced), "already uses it");
}

#[test]
fn an_address_that_changes_later_warns_on_both_and_stops_only_a_new_start() {
    let fleet = Fleet::new(&[Some(HOME), Some(AWAY)]);
    let first = fleet.has(1, &["solo"], Route::Fenced);
    let second = fleet.has(2, &["solo"], Route::Fenced);
    let warned = |worker, browser| warnings(&fleet.store, rules, worker, browser).unwrap();
    assert!(warned(1, &first).is_empty() && warned(2, &second).is_empty());

    fleet.set(2, "system_info", &json!({ "egress_ip": HOME }));
    for (worker, browser, other) in [(1, &first, "box-2"), (2, &second, "box-1")] {
        let said = warned(worker, browser);
        assert!(said.len() == 1 && said[0].contains(other), "{said:?}");
    }
    assert_eq!((fleet.ids(1).len(), fleet.ids(2).len()), (1, 1));
    refused(fleet.ask(2, &Change::Start(&second.id)), "already uses it");
    // Another extension may come, and this one may go.
    let both = ["solo".to_owned(), "free".to_owned()];
    let ask = fleet.ask(1, &Change::Extensions(&first.id, &both)).unwrap();
    fleet.confirm(&first, &ask);
    assert!(
        fleet
            .ask(1, &Change::Extensions(&first.id, &both[1..]))
            .is_ok()
    );
}

#[test]
fn a_new_browser_gets_a_free_id_and_a_taken_one_is_refused() {
    let fleet = Fleet::new(&[Some(HOME)]);
    fleet.has(1, &[], Route::Fenced);
    let second = fleet.create(1, &[], Route::Fenced).unwrap();
    assert_eq!(second.id.as_str(), "browser-2");
    let taken = Change::Create {
        id: Some(&second.id),
        name: "x",
        extensions: &[],
        route: Route::Fenced,
    };
    refused(fleet.ask(1, &taken), "exists already");
}

/// The worker checks it too, but its answer comes after the row is written.
#[test]
fn a_name_the_worker_would_refuse_writes_no_row() {
    let fleet = Fleet::new(&[Some(HOME)]);
    let create = |name: &str| {
        fleet.ask(
            1,
            &Change::Create {
                id: None,
                name,
                extensions: &[],
                route: Route::Fenced,
            },
        )
    };
    let long = "é".repeat(MAX_NAME + 1);
    for name in ["", "  ", "two\nlines", &long] {
        match create(name) {
            Err(RuntimeError::InvalidInput(why)) => {
                assert!(why.text.contains("1 to 64 characters"), "{why}");
            }
            other => panic!("{name:?}: {other:?}"),
        }
    }
    assert!(fleet.ids(1).is_empty());
    create(&format!(" {} ", &long[2..])).unwrap();
    let kept: String = fleet.store.with_connection(|db| {
        db.query_row("SELECT name FROM desktop_instances", [], |row| row.get(0))
            .unwrap()
    });
    assert_eq!(kept, long[2..]);
}

#[test]
fn a_worker_gets_twenty_browsers_and_the_unconfirmed_ones_count() {
    let fleet = Fleet::new(&[Some(HOME), Some(AWAY)]);
    fleet.has(1, &[], Route::Fenced);
    for _ in 1..MAX_BROWSERS {
        fleet.create(1, &[], Route::Fenced).unwrap();
    }
    let text = "at most 20 browsers";
    refused(fleet.create(1, &[], Route::Fenced), text);
    let id = InstanceId::new("mine").unwrap();
    let named = Change::Create {
        id: Some(&id),
        name: "Chrome",
        extensions: &[],
        route: Route::Fenced,
    };
    refused(fleet.ask(1, &named), text);
    assert_eq!(fleet.ids(1).len(), MAX_BROWSERS);
    // Another worker has its own places, and a change to a browser that is there needs none.
    assert!(fleet.create(2, &[], Route::Fenced).is_ok());
    assert!(
        fleet
            .ask(1, &Change::Start(&InstanceId::default_id()))
            .is_ok()
    );
    // The worker never made them.
    fleet.list(1, &[], NOW + 121);
    assert!(fleet.create(1, &[], Route::Fenced).is_ok());
}

#[test]
fn an_extension_that_is_named_many_times_is_kept_once() {
    let fleet = Fleet::new(&[Some(HOME)]);
    let many: Vec<&str> = ["solo", "free"].into_iter().cycle().take(5000).collect();
    fleet.create(1, &many, Route::Fenced).unwrap();
    let kept: String = fleet.store.with_connection(|db| {
        db.query_row("SELECT pending FROM desktop_instances", [], |row| {
            row.get(0)
        })
        .unwrap()
    });
    let kept: Pending = serde_json::from_str(&kept).unwrap();
    assert_eq!(kept.extensions, ["solo", "free"]);
}
