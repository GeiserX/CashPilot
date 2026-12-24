//! Retention: a platform keeps every close while it has one on or after the
//! cutoff. Otherwise its closes go, and its registrations, rules and nodes stay.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cashpilot_account_history::{Error, RetainError, RetainReport, load, retain};
use cashpilot_account_schema::upgrade;
use cashpilot_earnings::{Day, Ledger};
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::{Connection, ErrorCode, params};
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

fn path(dir: &TempDir) -> PathBuf {
    dir.path().join("server.db")
}

fn close(db: &Connection, platform: &str, source: &str, account: &str, day: Day, balance: f64) {
    db.execute(
        "INSERT INTO earnings(platform, source, account_id, date, balance, created_at)
         VALUES (?1, ?2, ?3, date(?4 * 86400, 'unixepoch'), ?5, datetime(?4 * 86400, 'unixepoch'))",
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

/// Every row of the four history tables: closes per platform, the rest whole.
#[derive(Debug, PartialEq)]
struct Rows {
    earnings: BTreeMap<String, Vec<String>>,
    others: Vec<String>,
}

fn rows(db: &Connection) -> Rows {
    let read = |sql: &str| {
        let mut statement = db.prepare(sql).unwrap();
        statement
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<(String, String)>>()
    };
    let mut earnings = BTreeMap::<String, Vec<String>>::new();
    for (platform, row) in read(
        "SELECT platform, concat_ws(',', quote(id), quote(source), quote(account_id), quote(date),
                quote(balance), quote(currency), quote(earned), quote(fx_rate_usd), quote(created_at))
         FROM earnings ORDER BY id",
    ) {
        earnings.entry(platform).or_default().push(row);
    }
    let others = [
        "SELECT 's', concat_ws(',', quote(id), quote(platform), quote(source), quote(account_id),
                quote(retired)) FROM source_accounts ORDER BY id",
        "SELECT 'r', concat_ws(',', quote(stream), quote(effective), quote(canonical))
         FROM account_rules ORDER BY stream, effective",
        "SELECT 'n', concat_ws(',', quote(platform), quote(worker_id), quote(account_id), quote(node))
         FROM node_sources ORDER BY platform, worker_id, account_id, node",
    ]
    .into_iter()
    .flat_map(read)
    .map(|(table, row)| format!("{table}:{row}"))
    .collect();
    Rows { earnings, others }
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

fn refused(db: &mut Connection, cutoff: Day) -> RetainError {
    let error = retain(db, cutoff).unwrap_err();
    assert!(db.is_autocommit());
    error
}

/// A live platform with linked accounts, a retired account and a legacy
/// stream, plus an expired platform with its own rules, node and retirement.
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
    rule(db, "grass", "server", SHARED, "1970-01-07", "together"); // Day 6
    rule(db, "grass", "desktop", SHARED, "1970-01-21", "apart"); // Day 20
    node(db, "grass", SHARED);
    for day in 0..=6 {
        close(db, "honeygain", "server", SHARED, day, day as f64);
        close(db, "honeygain", "desktop", SHARED, day, day as f64);
    }
    rule(db, "honeygain", "server", SHARED, HISTORY, "pair");
    rule(db, "honeygain", "desktop", SHARED, HISTORY, "pair");
    node(db, "honeygain", SHARED);
    db.execute(
        "UPDATE source_accounts SET retired=1 WHERE platform='honeygain' AND source='desktop'",
        [],
    )
    .unwrap();
}

fn retired(db: &Connection, platform: &str, source: &str) -> bool {
    db.query_row(
        "SELECT retired FROM source_accounts WHERE platform=?1 AND source=?2",
        [platform, source],
        |row| row.get(0),
    )
    .unwrap()
}

#[test]
fn an_expired_platform_loses_its_closes_and_a_live_one_keeps_every_row() {
    let (_dir, mut db) = database();
    mixed(&db);
    let before_rows = rows(&db);
    let before = load(&db).unwrap();

    let report = retain(&mut db, CUTOFF).unwrap();
    assert_eq!(
        report,
        RetainReport {
            removed: vec!["honeygain".into()],
            kept: 1,
            earnings: 14,
        }
    );
    let after_rows = rows(&db);
    assert_eq!(after_rows.earnings.keys().collect::<Vec<_>>(), ["grass"]);
    assert_eq!(after_rows.earnings["grass"], before_rows.earnings["grass"]);
    // Registrations, rules and nodes of both platforms stay.
    assert_eq!(after_rows.others, before_rows.others);
    assert_eq!(
        ["source_accounts", "account_rules", "node_sources"].map(|t| count(&db, t)),
        [6, 6, 2]
    );
    let after = load(&db).unwrap();
    same_reports(&before, &after, "grass", -1..=25);
    assert_eq!(after.report("honeygain", 6), Default::default());
    // Rows before the cutoff and the retired and legacy streams stay.
    assert_eq!(count(&db, "earnings"), 2 * 13 + 2 * 5);

    let again = retain(&mut db, CUTOFF).unwrap();
    assert_eq!((again.removed.len(), again.kept, again.earnings), (0, 1, 0));
    assert_eq!(rows(&db), after_rows);

    // A late reading for the retired account does not make it active again.
    close(&db, "honeygain", "desktop", SHARED, 15, 1.0);
    assert!(retired(&db, "honeygain", "desktop"));
    assert_eq!(count(&db, "source_accounts"), 6);
    load(&db).unwrap();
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
fn platforms_without_closes_keep_their_registrations_rules_and_nodes() {
    let (_dir, mut db) = database();
    close(&db, "grass", "server", SHARED, CUTOFF, 1.0);
    close(&db, "grass", "desktop", SHARED, 1, 1.0);
    close(&db, "early", "server", SHARED, 1, 1.0);
    db.execute_batch(
        "DELETE FROM earnings WHERE platform='grass' AND source='desktop';
         INSERT INTO source_accounts(platform, source, account_id) VALUES ('gone', 'server', '');",
    )
    .unwrap();
    rule(&db, "grass", "desktop", SHARED, HISTORY, "kept");
    rule(&db, "gone", "server", "", HISTORY, "kept");
    node(&db, "lonely", SHARED);
    let before = rows(&db);
    let report = retain(&mut db, CUTOFF).unwrap();
    assert_eq!((report.removed, report.kept), (vec!["early".into()], 1));
    assert_eq!(rows(&db).others, before.others);
    assert_eq!(
        ["source_accounts", "account_rules", "node_sources"].map(|t| count(&db, t)),
        [4, 2, 1]
    );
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
    let tables = [
        "collector_accounts",
        "node_earnings",
        "payouts",
        "config",
        "source_accounts",
    ];
    let before = tables.map(|table| count(&db, table));
    assert_eq!(before[..3], [1, 1, 1]);
    assert_eq!(retain(&mut db, CUTOFF).unwrap().removed, ["myst"]);
    assert_eq!(tables.map(|table| count(&db, table)), before);
    // The next collection reuses the same registration.
    close(&db, "myst", "server", SHARED, CUTOFF, 2.0);
    assert_eq!(count(&db, "source_accounts"), 1);
    load(&db).unwrap();
}

#[test]
fn several_expired_platforms_add_up() {
    let (_dir, mut db) = database();
    for (platform, days) in [("pawns", 3), ("bytelixir", 5), ("earnapp", 2)] {
        for day in 0..days {
            close(&db, platform, "server", SHARED, day, 1.0);
            close(&db, platform, "desktop", OTHER, day, 1.0);
        }
    }
    close(&db, "grass", "server", SHARED, CUTOFF, 1.0);
    let report = retain(&mut db, CUTOFF).unwrap();
    assert_eq!(
        report,
        RetainReport {
            removed: vec!["bytelixir".into(), "earnapp".into(), "pawns".into()],
            kept: 1,
            earnings: 2 * (3 + 5 + 2),
        }
    );
    assert_eq!(count(&db, "earnings"), 1);
    assert_eq!(count(&db, "source_accounts"), 7);
}

#[test]
fn journaling_off_is_refused_before_any_delete() {
    let (_dir, mut db) = database();
    mixed(&db);
    let mode: String = db
        .query_row("PRAGMA journal_mode=off", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "off");
    let before = rows(&db);
    assert!(matches!(
        refused(&mut db, CUTOFF),
        RetainError::JournalingDisabled
    ));
    assert_eq!(rows(&db), before);
}

#[test]
fn closes_left_behind_are_refused_and_rolled_back() {
    let (_dir, mut db) = database();
    mixed(&db);
    let before = rows(&db);
    db.execute_batch(&format!(
        "CREATE TRIGGER back AFTER DELETE ON earnings WHEN OLD.platform='honeygain'
         AND (SELECT count(*) FROM earnings WHERE platform='honeygain')=0
         BEGIN INSERT INTO earnings(platform, source, account_id, date, balance)
               VALUES ('honeygain', 'server', '{SHARED}', '1970-01-02', 1); END;"
    ))
    .unwrap();
    assert!(matches!(
        refused(&mut db, CUTOFF),
        RetainError::Incomplete { platform } if platform == "honeygain"
    ));
    assert_eq!(rows(&db), before);
}

#[test]
fn a_changed_row_on_an_intermediate_day_is_refused_and_rolled_back() {
    let (_dir, mut db) = database();
    mixed(&db);
    let before = rows(&db);
    // Each trigger runs once the expired platform's closes are gone.
    let cases = [
        (
            // Day 5: before the cutoff, after the first close.
            "DELETE FROM earnings WHERE platform='grass' AND source='server' AND date='1970-01-06'",
            "earnings",
            "grass",
        ),
        (
            // Day 11: after the cutoff, before the last close.
            "UPDATE earnings SET balance=balance+1
             WHERE platform='grass' AND source='desktop' AND date='1970-01-12'",
            "earnings",
            "grass",
        ),
        (
            "INSERT INTO earnings(platform, source, account_id, date, balance)
             VALUES ('pawns', 'server', '', '1970-01-08', 1)",
            "earnings",
            "pawns",
        ),
        (
            "UPDATE source_accounts SET retired=0 WHERE platform='grass' AND source='retired'",
            "source_accounts",
            "grass",
        ),
        (
            "UPDATE source_accounts SET retired=0 WHERE platform='honeygain' AND source='desktop'",
            "source_accounts",
            "honeygain",
        ),
        (
            // The rule that starts on day 6.
            "DELETE FROM account_rules WHERE effective='1970-01-07'",
            "account_rules",
            "grass",
        ),
        (
            "UPDATE account_rules SET canonical='other' WHERE canonical='pair'",
            "account_rules",
            "honeygain",
        ),
        (
            "UPDATE node_sources SET node='n2' WHERE platform='grass'",
            "node_sources",
            "grass",
        ),
        (
            // Every row of one group goes, so only the copy from before has it.
            "DELETE FROM node_sources WHERE platform='grass'",
            "node_sources",
            "grass",
        ),
    ];
    for (body, table, platform) in cases {
        db.execute_batch(&format!(
            "CREATE TRIGGER broken AFTER DELETE ON earnings WHEN OLD.platform='honeygain'
             AND (SELECT count(*) FROM earnings WHERE platform='honeygain')=0
             BEGIN {body}; END;"
        ))
        .unwrap();
        match refused(&mut db, CUTOFF) {
            RetainError::WouldChangeReport {
                table: at,
                platform: of,
                ..
            } => assert_eq!((at, of.as_str()), (table, platform), "{body}"),
            other => panic!("{body}: {other:?}"),
        }
        assert_eq!(rows(&db), before, "{body}");
        db.execute_batch("DROP TRIGGER broken").unwrap();
    }
    // Without the sabotage the same pass succeeds.
    assert_eq!(retain(&mut db, CUTOFF).unwrap().removed, ["honeygain"]);
}

#[test]
fn a_pass_with_nothing_expired_writes_and_loads_nothing() {
    let (dir, mut db) = database();
    mixed(&db);
    // A rule without a registration makes every load fail, so a pass that
    // succeeds here cannot have loaded the history.
    db.execute(
        "INSERT INTO account_rules VALUES ('missing', ?1, 'x')",
        [HISTORY],
    )
    .unwrap();
    assert!(matches!(load(&db), Err(Error::InvalidHistory)));
    let files = |dir: &Path| {
        ["server.db", "server.db-wal"].map(|name| std::fs::read(dir.join(name)).unwrap_or_default())
    };
    let bytes = files(dir.path());

    // Honeygain's last close is day 6, so cutoff 6 expires nothing.
    let report = retain(&mut db, 6).unwrap();
    assert_eq!(
        report,
        RetainReport {
            removed: vec![],
            kept: 2,
            earnings: 0,
        }
    );
    assert!(db.is_autocommit());
    assert!(files(dir.path()) == bytes, "the database files changed");
    // The write lock is free again at once.
    let other = Connection::open(path(&dir)).unwrap();
    other.busy_timeout(Duration::ZERO).unwrap();
    other.execute_batch("BEGIN IMMEDIATE; ROLLBACK").unwrap();

    // With something to expire, the expired platform is removed while kept
    // rows and rules stay untouched.
    let report = retain(&mut db, 7).unwrap();
    assert_eq!(report.removed, ["honeygain"]);
    assert_eq!(report.kept, 1);
}

#[test]
fn a_concurrent_writer_holds_off_even_a_pass_that_deletes_nothing() {
    let (dir, mut db) = database();
    mixed(&db);
    db.busy_timeout(Duration::ZERO).unwrap();
    let writer = Connection::open(path(&dir)).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    close(&writer, "honeygain", "server", SHARED, 15, 9.0);

    // The pass takes the write lock before it reads anything, so it cannot
    // decide on rows that a writer is about to change.
    for cutoff in [CUTOFF, 0] {
        match refused(&mut db, cutoff) {
            RetainError::Sqlite(error) => {
                assert_eq!(error.sqlite_error_code(), Some(ErrorCode::DatabaseBusy))
            }
            other => panic!("{other:?}"),
        }
    }
    writer.execute_batch("COMMIT").unwrap();
    // Honeygain now has a close after the cutoff and keeps everything.
    let before = rows(&db);
    let report = retain(&mut db, CUTOFF).unwrap();
    assert_eq!((report.removed.len(), report.kept), (0, 2));
    assert_eq!(rows(&db), before);
}

#[test]
fn report_figures_that_are_nan_do_not_refuse_the_pass() {
    let (_dir, mut db) = database();
    // Two unlinked streams move by +2e308 and -2e308 on one day. Each delta
    // overflows, and their sum in the report is NaN.
    close(&db, "big", "server", SHARED, 11, -1e308);
    close(&db, "big", "server", SHARED, 12, 1e308);
    close(&db, "big", "desktop", OTHER, 11, 1e308);
    close(&db, "big", "desktop", OTHER, 12, -1e308);
    close(&db, "early", "server", SHARED, 1, 1.0);
    let before = load(&db).unwrap();
    assert_ne!(
        before.report("big", 12),
        before.report("big", 12),
        "the fixture must produce a NaN figure"
    );

    let rows_before = rows(&db).earnings["big"].clone();
    assert_eq!(retain(&mut db, CUTOFF).unwrap().removed, ["early"]);
    assert_eq!(rows(&db).earnings["big"], rows_before);
    let after = load(&db).unwrap();
    for day in 10..=13 {
        assert_eq!(
            format!("{:?}", before.report("big", day)),
            format!("{:?}", after.report("big", day))
        );
    }
}

#[test]
fn invalid_date_does_not_stop_purge_and_bad_schema_is_refused() {
    let (_dir, mut db) = database();
    mixed(&db);
    let before = rows(&db);

    // Another schema version is refused before anything is read or deleted,
    // even when nothing would expire.
    db.execute_batch("PRAGMA user_version=21").unwrap();
    assert!(matches!(
        refused(&mut db, Day::MIN),
        RetainError::History(Error::UnsupportedSchema)
    ));
    db.execute_batch("PRAGMA user_version=22").unwrap();
    assert_eq!(rows(&db), before);

    // An invalid reading date on a kept platform must not stop the purge of
    // expired platforms; the kept platform's rows stay intact.
    db.execute(
        "UPDATE earnings SET date='1970-01-05 00:00' WHERE platform='grass' AND source='old'
         AND date='1970-01-05'",
        [],
    )
    .unwrap();
    let grass_before = rows(&db).earnings["grass"].clone();
    let report = retain(&mut db, CUTOFF).unwrap();
    assert_eq!(report.removed, ["honeygain"]);
    assert_eq!(rows(&db).earnings["grass"], grass_before);
    db.execute(
        "UPDATE earnings SET date='1970-01-05' WHERE date='1970-01-05 00:00'",
        [],
    )
    .unwrap();

    db.execute_batch("BEGIN").unwrap();
    assert!(matches!(
        retain(&mut db, CUTOFF),
        Err(RetainError::Sqlite(_))
    ));
    db.execute_batch("ROLLBACK").unwrap();
    assert!(retain(&mut db, i64::MIN).unwrap().removed.is_empty());
    assert_eq!(retain(&mut db, i64::MAX).unwrap().removed, ["grass"]);
    assert_eq!(count(&db, "earnings"), 0);
    assert_eq!(count(&db, "source_accounts"), 6);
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

/// Fill a random history. Returns the last close day of each platform with closes.
fn generate(db: &Connection, rng: &mut Rng) -> BTreeMap<String, Day> {
    let mut last = BTreeMap::new();
    let mut inserts = Vec::new();
    let mut registered = Vec::new();
    let present: Vec<_> = PLATFORMS.into_iter().filter(|_| rng.chance(80)).collect();
    for platform in present {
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
                let entry = last.entry(platform.to_owned()).or_insert(day);
                *entry = (*entry).max(day);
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
            "INSERT INTO earnings(platform, source, account_id, date, balance, currency, earned, fx_rate_usd, created_at)
             VALUES (?1, ?2, ?3, date(?4 * 86400, 'unixepoch'), ?5, ?6, ?7, ?8, datetime(?4 * 86400, 'unixepoch'))",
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
    let mut rng = Rng(0x0b16_0002);
    let (mut kept_total, mut removed_total) = (0, 0);
    for case in 0..500 {
        db.execute_batch(
            "DELETE FROM account_rules; DELETE FROM earnings;
             DELETE FROM node_sources; DELETE FROM source_accounts;",
        )
        .unwrap();
        let last = generate(&db, &mut rng);
        let cutoff = rng.below(44) - 2;
        // The reference rule: a platform with closes, all before the cutoff.
        let reference: Vec<String> = last
            .iter()
            .filter(|&(_, &day)| day < cutoff)
            .map(|(platform, _)| platform.clone())
            .collect();
        let mut expected = rows(&db);
        let before = load(&db).unwrap();

        let report = retain(&mut db, cutoff).unwrap_or_else(|e| panic!("case {case}: {e:?}"));
        assert_eq!(report.removed, reference, "case {case}");
        assert_eq!(report.kept, last.len() - reference.len(), "case {case}");
        let mut deleted = 0;
        for platform in &reference {
            deleted += expected.earnings.remove(platform).unwrap().len();
        }
        assert_eq!(report.earnings, deleted, "case {case}");
        assert_eq!(rows(&db), expected, "case {case}");

        let after = load(&db).unwrap();
        for platform in PLATFORMS
            .into_iter()
            .filter(|p| !reference.iter().any(|r| r == *p))
        {
            same_reports(&before, &after, platform, -3..=45);
        }
        for platform in &reference {
            assert_eq!(after.report(platform, 45), Default::default());
        }
        kept_total += report.kept;
        removed_total += reference.len();
    }
    // The generator must exercise both outcomes, or this test proves nothing.
    assert!(
        kept_total > 300 && removed_total > 300,
        "{kept_total} {removed_total}"
    );
}

#[test]
fn purge_keeps_provider_written_recently_with_old_dates() {
    let (_dir, mut db) = database();
    // Imported history: reading dates are older than 400 days (1970-01-02..03),
    // but rows were written recently (after CUTOFF = 1970-01-11).
    db.execute(
        "INSERT INTO earnings(platform, source, account_id, date, balance, created_at)
         VALUES ('imported', 'desktop', ?1, '1970-01-02', 1.5, '1970-01-12 00:00:00'),
                ('imported', 'desktop', ?1, '1970-01-03', 2.5, '1970-01-12 00:00:00')",
        params![SHARED],
    )
    .unwrap();
    // Stale provider: written before CUTOFF, so it expires.
    db.execute(
        "INSERT INTO earnings(platform, source, account_id, date, balance, created_at)
         VALUES ('stale', 'server', ?1, '1970-01-02', 1.0, '1970-01-02 00:00:00')",
        params![SHARED],
    )
    .unwrap();
    // Another provider with an invalid reading date must not stop the purge of 'stale'.
    db.execute(
        "INSERT INTO earnings(platform, source, account_id, date, balance, created_at)
         VALUES ('quirky', 'server', ?1, '1970-01-05 00:00', 3.0, '1970-01-12 00:00:00')",
        params![SHARED],
    )
    .unwrap();

    let report = retain(&mut db, CUTOFF).unwrap();
    assert_eq!(report.removed, vec!["stale".to_owned()]);
    assert_eq!(report.kept, 2);
    assert_eq!(report.earnings, 1);

    let remaining: Vec<String> = {
        let mut stmt = db
            .prepare("SELECT DISTINCT platform FROM earnings ORDER BY platform")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(remaining, vec!["imported", "quirky"]);
}

/// Run with `--release --ignored --nocapture` to measure a pass.
#[test]
#[ignore]
fn cost_of_1095_days_for_20_platforms_with_3_accounts() {
    let (_dir, mut db) = database();
    let tx = db.transaction().unwrap();
    for platform in 0..20 {
        // Half the platforms stop 548 days earlier.
        let first = if platform < 10 { 0 } else { -548 };
        for (index, source) in SOURCES.into_iter().enumerate() {
            for day in first..first + 1095 {
                close(
                    &tx,
                    &format!("p{platform:02}"),
                    source,
                    SHARED,
                    day,
                    (day * (index as i64 + 1)) as f64,
                );
            }
            rule(
                &tx,
                &format!("p{platform:02}"),
                source,
                SHARED,
                HISTORY,
                "all",
            );
        }
    }
    close(&tx, "tiny", "server", SHARED, 0, 1.0);
    tx.commit().unwrap();
    assert_eq!(count(&db, "earnings"), 20 * 3 * 1095 + 1);
    let mut timed = |cutoff| {
        let start = Instant::now();
        let report = retain(&mut db, cutoff).unwrap();
        (start.elapsed(), report)
    };
    let (noop, report) = timed(0);
    assert!(report.removed.is_empty());
    let (check, report) = timed(1);
    assert_eq!((report.removed.len(), report.earnings), (1, 1));
    let (purge, report) = timed(600);
    assert_eq!((report.removed.len(), report.earnings), (10, 10 * 3 * 1095));
    eprintln!(
        "65701 rows: no-op {noop:?}; 1 close expires, 65700 kept rows checked {check:?}; \
         10 platforms expire, 32850 deleted and 32850 checked {purge:?}"
    );
}

#[test]
fn a_row_with_an_unknown_write_time_keeps_its_platform() {
    let (_dir, mut db) = database();
    close(&db, "old", "server", SHARED, 1, 1.0);
    close(&db, "unknown", "server", SHARED, 1, 1.0);
    close(&db, "unknown", "server", SHARED, 2, 2.0);
    // An early database can hold a nullable `created_at`.
    db.pragma_update(None, "writable_schema", true).unwrap();
    let changed = db
        .execute(
            "UPDATE sqlite_master SET sql = replace(sql, 'created_at TEXT    NOT NULL', 'created_at TEXT')
             WHERE type = 'table' AND name = 'earnings'",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    db.pragma_update(None, "writable_schema", "RESET").unwrap();
    db.execute(
        "UPDATE earnings SET created_at = NULL WHERE platform = 'unknown' AND balance = 2.0",
        [],
    )
    .unwrap();
    let before = rows(&db);

    let report = retain(&mut db, CUTOFF).unwrap();
    assert_eq!(report.removed, ["old"]);
    assert_eq!(rows(&db).earnings["unknown"], before.earnings["unknown"]);
}
