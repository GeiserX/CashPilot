use super::*;
use cashpilot_desktop_instances::{ExtensionId, ExtensionState};
use cashpilot_store_server::OpenOptions;

const HOME: &str = "81.2.69.142";
const AWAY: &str = "81.2.69.160";
const NOW: i64 = 1_800_000_000;
const WAIT: Duration = Duration::from_secs(60);

/// `solo` and `solo-direct` allow one per household, `solo-direct` no proxy, `free` has no limit.
fn rules(slug: &str) -> Option<Rule> {
    Some(Rule {
        slug: slug.to_owned(),
        name: slug.to_uppercase(),
        one_per_household: slug.starts_with("solo"),
        no_proxy: slug == "solo-direct",
    })
}

struct Fleet {
    _dir: tempfile::TempDir,
    store: ServerStore,
    writes: Writes,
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
        reserve(
            &self.store,
            &self.writes,
            rules,
            worker_id,
            change,
            NOW,
            WAIT,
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
        store_all(&self.store, &self.writes, worker_id, all, asked, at, None).unwrap();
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
        route,
        extensions: slugs
            .iter()
            .map(|&slug| ExtensionState::unknown(slug.to_owned(), extension.clone()))
            .collect(),
        security: None,
        chrome_version: None,
        update_available: false,
    }
}

const PROXY: Route = Route::Proxy { proxy_id: 7 };

#[track_caller]
fn refused<T>(result: Result<T, RuntimeError>, text: &str) {
    match result {
        Err(RuntimeError::Conflict(why)) => assert!(why.contains(text), "{why}"),
        Err(other) => panic!("another error: {other}"),
        Ok(_) => panic!("it was allowed"),
    }
}

#[test]
fn a_second_browser_behind_one_address_is_refused_on_every_way_in() {
    let fleet = Fleet::new(&[Some(HOME), Some(HOME), Some(AWAY)]);
    fleet.has(1, &["solo"], Route::Fenced);
    let text = "from the same public address";
    refused(fleet.create(2, &["solo"], Route::Fenced), text);
    // The same box too.
    refused(fleet.create(1, &["solo"], Route::Fenced), text);

    let other = fleet.has(2, &[], Route::Fenced);
    let solo = ["solo".to_owned()];
    refused(fleet.ask(2, &Change::Extensions(&other.id, &solo)), text);
    // Another address, and another provider.
    assert!(fleet.create(3, &["solo"], Route::Fenced).is_ok());
    assert!(fleet.create(2, &["free"], Route::Fenced).is_ok());
}

#[test]
fn an_unknown_address_counts_as_the_same_household_and_says_so() {
    for addresses in [[Some(HOME), None], [None, Some(HOME)], [None, None]] {
        let fleet = Fleet::new(&addresses);
        fleet.has(1, &["solo"], Route::Fenced);
        refused(fleet.create(2, &["solo"], Route::Fenced), "is not known");
    }
    // A tailnet address says nothing about the household.
    let fleet = Fleet::new(&[Some("100.64.0.1"), Some("100.64.0.2")]);
    // The first one has nobody to share with.
    fleet.has(1, &["solo"], Route::Fenced);
    refused(fleet.create(2, &["solo"], Route::Fenced), "is not known");
}

#[test]
fn a_proxy_is_no_way_round() {
    let fleet = Fleet::new(&[Some(HOME), Some(AWAY)]);
    let first = fleet.has(1, &["solo"], Route::Fenced);
    refused(
        fleet.create(2, &["solo"], PROXY),
        "does not make a second household",
    );
    // Nor when the browser that is there uses one.
    fleet.confirm(
        &desktop(&first.id, &["solo"], PROXY),
        &fleet.ask(1, &Change::Route(&first.id, PROXY)).unwrap(),
    );
    refused(
        fleet.create(2, &["solo"], Route::Fenced),
        "does not make a second household",
    );
}

#[test]
fn a_provider_without_vpn_lines_gets_no_proxy() {
    let fleet = Fleet::new(&[Some(HOME)]);
    let text = "does not allow VPN";
    refused(fleet.create(1, &["solo-direct"], PROXY), text);
    let direct = fleet.has(1, &["solo-direct"], Route::Fenced);
    refused(fleet.ask(1, &Change::Route(&direct.id, PROXY)), text);
    let proxied = fleet.has(1, &[], PROXY);
    let wanted = ["solo-direct".to_owned()];
    refused(
        fleet.ask(1, &Change::Extensions(&proxied.id, &wanted)),
        text,
    );
}

#[test]
fn a_container_of_the_provider_counts() {
    for (column, value, text) in [
        (
            "containers",
            json!([{ "slug": "solo" }]),
            "its container on box-2 already uses it from",
        ),
        (
            "system_info",
            json!({ "egress_ip": AWAY, "proxied": [{ "slug": "solo", "proxy_id": 7 }] }),
            "does not make a second household",
        ),
    ] {
        let fleet = Fleet::new(&[Some(HOME), Some(HOME)]);
        fleet.set(2, column, &value);
        refused(fleet.create(1, &["solo"], Route::Fenced), text);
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
}

#[test]
fn a_list_from_before_a_change_does_not_undo_it() {
    let fleet = Fleet::new(&[Some(HOME), Some(HOME)]);
    let asked = fleet.writes.now();
    fleet.has(1, &["solo"], Route::Fenced);
    store_all(&fleet.store, &fleet.writes, 1, &[], asked, NOW, None).unwrap();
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
