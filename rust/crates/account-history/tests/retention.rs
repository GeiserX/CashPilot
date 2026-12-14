//! Whole-platform retention: a platform keeps every row while it has a close
//! on or after the cutoff, and is otherwise removed with its registrations.
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use cashpilot_account_history::{Error, RetainError, load, retain};
use cashpilot_account_schema::upgrade;
use cashpilot_earnings::{Day, Ledger};
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::{Connection, params};
use tempfile::{TempDir, tempdir};

const SHARED: &str = "0faeca01-0000-4000-8000-000000000001";
const OTHER: &str = "0faeca01-0000-4000-8000-000000000002";
const HISTORY: &str = "0001-01-01";
const CUTOFF: Day = 10;

fn database() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("server.db");
    migrate(&path, SkipForCompatibility).unwrap();
    let mut db = Connection::open(path).unwrap();
    upgrade(&mut db).unwrap();
    (dir, db)
}

fn close(db: &Connection, platform: &str, source: &str, account: &str, day: Day, balance: f64) {
    db.execute(
        "INSERT INTO earnings(platform, source, account_id, date, balance)
         VALUES (?1, ?2, ?3, date(?4 * 86400, 'unixepoch'), ?5)",
        params![platform, source, account, day, balance],
    )
    .unwrap();
}

fn rule(
    db: &Connection,
    platform: &str,
    source: &str,
    account: &str,
    effective: &str,
    canonical: &str,
) {
    assert_eq!(
        db.execute(
            "INSERT INTO account_rules(stream, effective, canonical)
             SELECT id, ?1, ?2 FROM source_accounts
             WHERE platform=?3 AND source=?4 AND account_id=?5",
            params![effective, canonical, platform, source, account],
        )
        .unwrap(),
        1
    );
}

fn node(db: &Connection, platform: &str, account: &str) {
    db.execute(
        "INSERT INTO node_sources(platform, worker_id, account_id, node) VALUES (?1, 1, ?2, 'n1')",
        params![platform, account],
    )
    .unwrap();
}

/// Every row this pass may delete, per platform, in a stable order.
fn rows(db: &Connection) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::<String, Vec<String>>::new();
    for sql in [
        "SELECT platform, 'e' || id || platform || source || account_id || date || balance
                || currency || quote(earned) || quote(fx_rate_usd) || created_at FROM earnings",
        "SELECT platform, 's' || id || source || account_id || retired FROM source_accounts",
        "SELECT a.platform, 'r' || r.stream || r.effective || r.canonical
         FROM account_rules r JOIN source_accounts a ON a.id = r.stream",
        "SELECT platform, 'n' || worker_id || account_id || node FROM node_sources",
    ] {
        let mut statement = db.prepare(sql).unwrap();
        let mut found = statement.query([]).unwrap();
        while let Some(row) = found.next().unwrap() {
            out.entry(row.get(0).unwrap())
                .or_default()
                .push(row.get(1).unwrap());
        }
    }
    for list in out.values_mut() {
        list.sort();
    }
    out
}

fn count(db: &Connection, table: &str) -> i64 {
    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
        row.get(0)
    })
    .unwrap()
}

fn same_reports(
    before: &Ledger,
    after: &Ledger,
    platform: &str,
    days: impl IntoIterator<Item = Day>,
) {
    for day in days {
        assert_eq!(
            before.report(platform, day),
            after.report(platform, day),
            "{platform} through {day}"
        );
    }
}

/// A live platform with linked accounts, a retired account and a legacy
/// stream, plus an expired platform with its own rules and nodes.
fn mixed(db: &Connection) {
    for day in 0..=12 {
        close(db, "grass", "server", SHARED, day, 10.0 + day as f64);
        close(db, "grass", "desktop", SHARED, day, 9.0 + day as f64);
    }
    for day in 0..=4 {
        close(db, "grass", "old", "", day, day as f64);
        close(db, "grass", "retired", OTHER, day, 2.0 * day as f64);
    }
    db.execute(
        "UPDATE source_accounts SET retired=1 WHERE source='retired'",
        [],
    )
    .unwrap();
    rule(db, "grass", "server", SHARED, HISTORY, "together");
    rule(db, "grass", "desktop", SHARED, HISTORY, "together");
    rule(db, "grass", "desktop", SHARED, "1970-01-21", "apart"); // Day 20
    node(db, "grass", SHARED);
    for day in 0..=6 {
        close(db, "honeygain", "server", SHARED, day, day as f64);
        close(db, "honeygain", "desktop", SHARED, day, day as f64);
    }
    rule(db, "honeygain", "server", SHARED, HISTORY, "pair");
    rule(db, "honeygain", "desktop", SHARED, HISTORY, "pair");
    node(db, "honeygain", SHARED);
}

#[test]
fn an_expired_platform_leaves_whole_and_a_live_one_keeps_every_row() {
    let (_dir, mut db) = database();
    mixed(&db);
    let before_rows = rows(&db);
    let before = load(&db).unwrap();

    let report = retain(&mut db, CUTOFF).unwrap();
    assert_eq!(report.removed, ["honeygain"]);
    assert_eq!(report.kept, 1);
    assert_eq!(report.earnings, 14);
    assert_eq!(report.source_accounts, 2);
    assert_eq!(report.account_rules, 2);
    assert_eq!(report.node_sources, 1);

    let after_rows = rows(&db);
    assert_eq!(after_rows.keys().collect::<Vec<_>>(), ["grass"]);
    assert_eq!(after_rows["grass"], before_rows["grass"]);
    let after = load(&db).unwrap();
    same_reports(&before, &after, "grass", -1..=25);
    assert_eq!(after.report("honeygain", 6), Default::default());
    // Rows before the cutoff and the retired and legacy streams stay.
    assert_eq!(count(&db, "earnings"), 2 * 13 + 2 * 5);

    assert_eq!(
        retain(&mut db, CUTOFF).unwrap().removed,
        Vec::<String>::new()
    );
    assert_eq!(rows(&db), after_rows);
}

#[test]
fn a_close_exactly_at_the_cutoff_keeps_its_platform_and_the_day_before_does_not() {
    let (_dir, mut db) = database();
    for day in 0..CUTOFF {
        close(&db, "edge", "server", SHARED, day, day as f64);
        close(&db, "early", "server", SHARED, day, day as f64);
    }
    close(&db, "edge", "desktop", OTHER, CUTOFF, 5.0);
    let before = load(&db).unwrap();
    let report = retain(&mut db, CUTOFF).unwrap();
    assert_eq!(report.removed, ["early"]);
    assert_eq!(report.earnings, CUTOFF as usize);
    assert_eq!(count(&db, "earnings"), CUTOFF + 1);
    let after = load(&db).unwrap();
    same_reports(&before, &after, "edge", -1..=CUTOFF + 1);
    assert_eq!(
        after
            .raw(&cashpilot_earnings::Stream::new("edge", "server", Some(SHARED)).unwrap())
            .count(),
        CUTOFF as usize
    );
}

#[test]
fn registrations_without_closes_and_orphan_nodes_expire_with_their_platform() {
    let (_dir, mut db) = database();
    close(&db, "grass", "server", SHARED, CUTOFF, 1.0);
    close(&db, "grass", "desktop", SHARED, 1, 1.0);
    db.execute_batch(
        "DELETE FROM earnings WHERE source='desktop';
         INSERT INTO source_accounts(platform, source, account_id) VALUES ('gone', 'server', '');",
    )
    .unwrap();
    rule(&db, "grass", "desktop", SHARED, HISTORY, "kept");
    node(&db, "lonely", SHARED);
    let report = retain(&mut db, CUTOFF).unwrap();
    assert_eq!(report.removed, ["gone", "lonely"]);
    assert_eq!(report.source_accounts, 1);
    assert_eq!(report.node_sources, 1);
    // A live platform keeps a registration and rule that have no close.
    assert_eq!(count(&db, "source_accounts"), 2);
    assert_eq!(count(&db, "account_rules"), 1);
    load(&db).unwrap();
}

#[test]
fn collector_identity_and_other_platform_tables_stay() {
    let (_dir, mut db) = database();
    close(&db, "myst", "server", SHARED, 1, 1.0);
    db.execute_batch(&format!(
        "INSERT INTO config(key, value) VALUES ('MYST_TOKEN', 'x');
         INSERT INTO collector_accounts(platform, account_id, setting) VALUES ('myst', '{SHARED}', 'MYST_TOKEN');
         INSERT INTO node_earnings(platform, node, balance, lifetime, baseline, currency)
             VALUES ('myst', 'n1', 1, 2, 0, 'MYST');
         INSERT INTO payouts(platform, amount) VALUES ('myst', 5);"
    ))
    .unwrap();
    let tables = ["collector_accounts", "node_earnings", "payouts", "config"];
    let before = tables.map(|table| count(&db, table));
    assert_eq!(before[..3], [1, 1, 1]);
    assert_eq!(retain(&mut db, CUTOFF).unwrap().removed, ["myst"]);
    assert_eq!(tables.map(|table| count(&db, table)), before);
    // The next collection registers the same collector account again.
    close(&db, "myst", "server", SHARED, CUTOFF, 2.0);
    assert_eq!(count(&db, "source_accounts"), 1);
    load(&db).unwrap();
}

#[test]
fn a_delete_that_trims_a_live_platform_is_refused_and_rolled_back() {
    let (_dir, mut db) = database();
    mixed(&db);
    let before = rows(&db);
    // Each trigger breaks the delete in a different way. The first trims an
    // old row of the live platform, before the cutoff.
    let cases = [
        (
            "DELETE FROM earnings WHERE id=(SELECT min(id) FROM earnings WHERE platform='grass')",
            CUTOFF,
        ),
        (
            "UPDATE earnings SET balance=balance+1 WHERE platform='grass' AND date='1970-01-13'",
            12,
        ),
        ("DELETE FROM account_rules WHERE canonical='apart'", 20),
    ];
    for (body, day) in cases {
        db.execute_batch(&format!(
            "CREATE TRIGGER broken AFTER DELETE ON earnings WHEN OLD.platform='honeygain'
             AND (SELECT count(*) FROM earnings WHERE platform='honeygain')=0
             BEGIN {body}; END;"
        ))
        .unwrap();
        match retain(&mut db, CUTOFF) {
            Err(RetainError::WouldChangeReport { platform, day: at }) => {
                assert_eq!((platform.as_str(), at), ("grass", day), "{body}");
            }
            other => panic!("{body}: {other:?}"),
        }
        assert!(db.is_autocommit());
        assert_eq!(rows(&db), before);
        db.execute_batch("DROP TRIGGER broken").unwrap();
    }
    // Without the sabotage the same pass succeeds.
    assert_eq!(retain(&mut db, CUTOFF).unwrap().removed, ["honeygain"]);
}

#[test]
fn rows_left_behind_or_an_unloadable_result_are_refused() {
    let (_dir, mut db) = database();
    mixed(&db);
    let before = rows(&db);
    db.execute_batch(
        "CREATE TRIGGER keep AFTER DELETE ON node_sources
         BEGIN INSERT INTO node_sources VALUES ('honeygain', 9, '', 'back'); END;",
    )
    .unwrap();
    assert!(matches!(
        retain(&mut db, CUTOFF),
        Err(RetainError::Incomplete { platform }) if platform == "honeygain"
    ));
    assert_eq!(rows(&db), before);
    db.execute_batch(
        "DROP TRIGGER keep;
         CREATE TRIGGER orphan AFTER DELETE ON source_accounts WHEN OLD.platform='honeygain'
         BEGIN INSERT INTO account_rules VALUES (OLD.id, '0001-01-01', 'x'); END;",
    )
    .unwrap();
    assert!(matches!(
        retain(&mut db, CUTOFF),
        Err(RetainError::History(Error::InvalidHistory))
    ));
    assert_eq!(rows(&db), before);
}

#[test]
fn invalid_input_fails_before_any_delete() {
    let (_dir, mut db) = database();
    mixed(&db);
    let before = rows(&db);
    db.execute(
        "DELETE FROM source_accounts WHERE platform='grass' AND source='old'",
        [],
    )
    .unwrap();
    assert!(matches!(
        retain(&mut db, CUTOFF),
        Err(RetainError::History(Error::InvalidHistory))
    ));
    db.execute(
        "INSERT INTO source_accounts(platform, source, account_id) VALUES ('grass', 'old', '')",
        [],
    )
    .unwrap();
    db.execute_batch("BEGIN").unwrap();
    assert!(matches!(
        retain(&mut db, CUTOFF),
        Err(RetainError::Sqlite(_))
    ));
    db.execute_batch("ROLLBACK").unwrap();
    assert_eq!(rows(&db).len(), before.len());
    assert_eq!(
        retain(&mut db, i64::MIN).unwrap().removed,
        Vec::<String>::new()
    );
    assert_eq!(
        retain(&mut db, i64::MAX).unwrap().removed,
        ["grass", "honeygain"]
    );
    assert_eq!(count(&db, "earnings"), 0);
    load(&db).unwrap();
}

/// splitmix64, so that every case is reproducible from its seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> i64 {
        (self.next() % n) as i64
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

const PLATFORMS: [&str; 4] = ["grass", "honeygain", "myst", "pawns"];
const SOURCES: [&str; 3] = ["server", "desktop", "w1"];
const ACCOUNTS: [&str; 3] = ["", SHARED, OTHER];

/// Fill a random history. Returns each platform's last close day, if any.
fn generate(db: &Connection, rng: &mut Rng) -> BTreeMap<String, Option<Day>> {
    let mut last = BTreeMap::new();
    let mut inserts = Vec::new();
    let mut registered = Vec::new();
    let present: Vec<_> = PLATFORMS.into_iter().filter(|_| rng.chance(80)).collect();
    for platform in present {
        last.insert(platform.to_owned(), None);
        let streams: BTreeSet<_> = (0..1 + rng.below(4))
            .map(|_| {
                (
                    SOURCES[rng.below(3) as usize],
                    ACCOUNTS[rng.below(3) as usize],
                )
            })
            .collect();
        for (source, account) in streams {
            let days: BTreeSet<Day> = (0..rng.below(7)).map(|_| rng.below(40)).collect();
            if days.is_empty() && !rng.chance(50) {
                continue;
            }
            for &day in &days {
                let entry = last.get_mut(platform).unwrap();
                *entry = Some(entry.map_or(day, |d: Day| d.max(day)));
                let myst = rng.chance(30);
                inserts.push((
                    platform,
                    source,
                    account,
                    day,
                    rng.below(50) as f64,
                    if myst { "MYST" } else { "USD" },
                    rng.chance(30).then(|| rng.below(100) as f64),
                    (myst && rng.chance(70)).then_some(0.5),
                ));
            }
            registered.push((platform, source, account));
        }
        if rng.chance(50) {
            node(db, platform, ACCOUNTS[rng.below(3) as usize]);
        }
    }
    // Shuffle so that row IDs and day order disagree.
    for i in (1..inserts.len()).rev() {
        inserts.swap(i, rng.below(i as u64 + 1) as usize);
    }
    for (platform, source, account, day, balance, currency, earned, rate) in inserts {
        db.execute(
            "INSERT INTO earnings(platform, source, account_id, date, balance, currency, earned, fx_rate_usd)
             VALUES (?1, ?2, ?3, date(?4 * 86400, 'unixepoch'), ?5, ?6, ?7, ?8)",
            params![platform, source, account, day, balance, currency, earned, rate],
        )
        .unwrap();
    }
    for (platform, source, account) in registered {
        db.execute(
            "INSERT OR IGNORE INTO source_accounts(platform, source, account_id) VALUES (?1, ?2, ?3)",
            params![platform, source, account],
        )
        .unwrap();
        for _ in 0..rng.below(3) {
            let effective = if rng.chance(30) {
                HISTORY.to_owned()
            } else {
                format!("1970-01-{:02}", 1 + rng.below(31))
            };
            db.execute(
                "INSERT OR IGNORE INTO account_rules(stream, effective, canonical)
                 SELECT id, ?1, ?2 FROM source_accounts
                 WHERE platform=?3 AND source=?4 AND account_id=?5",
                params![
                    effective,
                    ["a", "b"][rng.below(2) as usize],
                    platform,
                    source,
                    account
                ],
            )
            .unwrap();
        }
        if rng.chance(20) {
            db.execute(
                "UPDATE source_accounts SET retired=1 WHERE platform=?1 AND source=?2 AND account_id=?3",
                params![platform, source, account],
            )
            .unwrap();
        }
    }
    last
}

#[test]
fn random_histories_match_the_reference_rule_and_keep_reports() {
    let (_dir, mut db) = database();
    let mut rng = Rng(0x0b16_0001);
    let (mut kept_total, mut removed_total) = (0, 0);
    for case in 0..500 {
        db.execute_batch(
            "DELETE FROM account_rules; DELETE FROM earnings;
             DELETE FROM node_sources; DELETE FROM source_accounts;",
        )
        .unwrap();
        let last = generate(&db, &mut rng);
        let cutoff = rng.below(44) - 2;
        // Node rows can name a platform with no closes or registrations.
        let mut universe = rows(&db);
        let reference: BTreeSet<String> = universe
            .keys()
            .filter(|p| {
                last.get(*p)
                    .copied()
                    .flatten()
                    .is_none_or(|day| day < cutoff)
            })
            .cloned()
            .collect();
        let before = load(&db).unwrap();

        let report = retain(&mut db, cutoff).unwrap_or_else(|e| panic!("case {case}: {e:?}"));
        assert_eq!(
            report.removed.iter().cloned().collect::<BTreeSet<_>>(),
            reference,
            "case {case}"
        );
        universe.retain(|platform, _| !reference.contains(platform));
        assert_eq!(rows(&db), universe, "case {case}");
        let after = load(&db).unwrap();
        for platform in universe.keys() {
            same_reports(&before, &after, platform, -3..=45);
        }
        for platform in &reference {
            assert_eq!(after.report(platform, 45), Default::default());
        }
        kept_total += universe.len();
        removed_total += reference.len();
    }
    // The generator must exercise both outcomes, or this test proves nothing.
    assert!(
        kept_total > 300 && removed_total > 300,
        "{kept_total} {removed_total}"
    );
}

/// Run with `--release --ignored --nocapture` to measure the check.
#[test]
#[ignore]
fn cost_of_400_days_for_20_platforms_with_3_accounts() {
    let (_dir, mut db) = database();
    let tx = db.transaction().unwrap();
    for platform in 0..20 {
        for (index, source) in ["server", "desktop", "w1"].into_iter().enumerate() {
            for day in 0..400 {
                close(
                    &tx,
                    &format!("p{platform}"),
                    source,
                    SHARED,
                    day,
                    (day * (index as i64 + 1)) as f64,
                );
            }
            rule(&tx, &format!("p{platform}"), source, SHARED, HISTORY, "all");
        }
    }
    tx.commit().unwrap();
    let start = Instant::now();
    let report = retain(&mut db, 0).unwrap();
    eprintln!(
        "retain over 24000 rows, 20 x 400 checks: {:?}",
        start.elapsed()
    );
    assert_eq!(report.kept, 20);
}
