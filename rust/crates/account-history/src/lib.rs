//! Read a snapshot of the server's account history into the shared ledger.
//! The caller owns the connection, migration and reporting horizon.
//! Only the explicit [retain] operation deletes history.

use std::collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry};
use std::fmt;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use cashpilot_earnings::{CompactReport, Day, Ledger, Reading, Stream};
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};

mod retention;
pub use retention::{RetainError, RetainReport, retain, retain_in_tx, retain_in_tx_at};

#[derive(Debug)]
pub enum Error {
    UnsupportedSchema,
    InvalidHistory,
    Ledger(cashpilot_earnings::Error),
    Sqlite(rusqlite::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedSchema => "expected server account schema v22",
            Self::InvalidHistory => "invalid account registration, date or duplicate close",
            Self::Ledger(_) => "ledger rejected account history",
            Self::Sqlite(_) => "cannot read account history",
        })
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

/// Load every retained close and persisted decision, including future changes.
/// Reuse a caller's transaction or take a deferred read snapshot so that the
/// registry, readings and rules always describe the same database revision.
pub fn load(db: &Connection) -> Result<Ledger, Error> {
    if !db.is_autocommit() {
        return replay(db);
    }
    let snapshot = Transaction::new_unchecked(db, TransactionBehavior::Deferred)?;
    let ledger = replay(&snapshot)?;
    snapshot.commit()?;
    Ok(ledger)
}

struct Account {
    stream: Stream,
    retired: bool,
    last_day: Option<Day>,
}

fn replay(db: &Connection) -> Result<Ledger, Error> {
    replay_with_meta(db).map(|raw| raw.ledger)
}

fn replay_with_meta(db: &Connection) -> Result<RawHistory, Error> {
    let version: i32 = db.query_row("PRAGMA main.user_version", [], |row| row.get(0))?;
    if !cashpilot_store_server::is_supported_account_version(version) {
        return Err(Error::UnsupportedSchema);
    }

    let mut ledger = Ledger::default();
    let mut accounts = BTreeMap::new();
    let mut platforms = BTreeSet::new();
    let mut max_day: Option<Day> = None;
    let mut max_rule_day: Option<Day> = None;
    // Insert every close in ID order within its day, before restoring rules.
    // This preserves the legacy tie-break even across mapping boundaries.
    // A missing registration must fail the load, never hide a close.
    let mut closes = db.prepare(
        "SELECT a.id, e.platform, e.source, e.account_id, a.retired,
                CASE WHEN e.date >= '0001-01-01' AND e.date = date(e.date, '+0 days')
                     THEN unixepoch(e.date) / 86400 END,
                e.balance, e.currency, e.earned, e.fx_rate_usd
         FROM main.earnings e LEFT JOIN main.source_accounts a USING(platform, source, account_id)
         ORDER BY e.date, e.id",
    )?;
    let mut rows = closes.query([])?;
    while let Some(row) = rows.next()? {
        let id = row
            .get::<_, Option<String>>(0)?
            .ok_or(Error::InvalidHistory)?;
        let account = match accounts.entry(id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let platform: String = row.get(1)?;
                let local_id: String = row.get(3)?;
                let stream = Stream::new(
                    &platform,
                    &row.get::<_, String>(2)?,
                    (!local_id.is_empty()).then_some(local_id.as_str()),
                )
                .map_err(Error::Ledger)?;
                platforms.insert(platform);
                entry.insert(Account {
                    stream,
                    retired: row.get(4)?,
                    last_day: None,
                })
            }
        };
        let day = row.get::<_, Option<Day>>(5)?.ok_or(Error::InvalidHistory)?;
        if account.last_day.replace(day) == Some(day) {
            return Err(Error::InvalidHistory);
        }
        max_day = Some(max_day.map_or(day, |m| m.max(day)));
        let reading = Reading {
            day,
            balance: row.get(6)?,
            currency: row.get(7)?,
            earned: row.get(8)?,
            fx_rate_usd: row.get(9)?,
        };
        ledger
            .upsert(&account.stream, reading)
            .map_err(Error::Ledger)?;
    }

    // Read each decision once, even when it spans many closes or starts
    // after the most recent one. Retention may have purged an entire stream.
    let mut decisions = db.prepare(
        "SELECT a.id,
                CASE WHEN r.effective >= '0001-01-01' AND r.effective = date(r.effective, '+0 days')
                     THEN unixepoch(r.effective) / 86400 END,
                r.canonical
         FROM main.account_rules r LEFT JOIN main.source_accounts a ON a.id = r.stream
         ORDER BY r.stream, r.effective",
    )?;
    let mut rows = decisions.query([])?;
    let mut rules = Vec::new();
    while let Some(row) = rows.next()? {
        let id = row
            .get::<_, Option<String>>(0)?
            .ok_or(Error::InvalidHistory)?;
        if let Some(account) = accounts.get(&id) {
            let day = row.get::<_, Option<Day>>(1)?.ok_or(Error::InvalidHistory)?;
            max_rule_day = Some(max_rule_day.map_or(day, |m| m.max(day)));
            rules.push((account.stream.clone(), day, row.get::<_, String>(2)?));
        }
    }
    ledger.restore_rules(rules).map_err(Error::Ledger)?;
    for account in accounts.into_values().filter(|a| a.retired) {
        ledger.retire(&account.stream).map_err(Error::Ledger)?;
    }

    add_confirmed_payouts(db, &mut ledger)?;
    Ok(RawHistory {
        ledger,
        platforms,
        max_day,
        max_rule_day,
        strict: true,
    })
}

/// Read confirmed server payouts (all platforms or one platform) as UTC-day
/// [`cashpilot_earnings::Payout`] values. Returns an empty vector on minimal
/// schemas that do not include a `payouts` table.
pub fn load_confirmed_payouts(
    db: &Connection,
    platform: Option<&str>,
) -> rusqlite::Result<Vec<(String, cashpilot_earnings::Payout)>> {
    let has_payouts: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'table' AND name = 'payouts')",
        [],
        |row| row.get(0),
    )?;
    if !has_payouts {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let collect_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<_> {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, f64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    };
    let raw_rows: Vec<(String, f64, String, String)> = if let Some(slug) = platform {
        let mut stmt = db.prepare(
            "SELECT platform, amount, COALESCE(currency, 'USD'), COALESCE(detected_at, '')
             FROM main.payouts
             WHERE platform = ?1 AND COALESCE(confirmed, 0) != 0
             ORDER BY detected_at, id",
        )?;
        stmt.query_map([slug], collect_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut stmt = db.prepare(
            "SELECT platform, amount, COALESCE(currency, 'USD'), COALESCE(detected_at, '')
             FROM main.payouts
             WHERE COALESCE(confirmed, 0) != 0
             ORDER BY detected_at, id",
        )?;
        stmt.query_map([], collect_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (plat, amount, raw_currency, detected_at) in raw_rows {
        if !amount.is_finite() || amount <= 0.0 {
            continue;
        }
        let Some(day) = cashpilot_earnings::parse_utc_day(&detected_at) else {
            continue;
        };
        let trimmed = raw_currency.trim();
        let currency = if trimmed.is_empty() {
            "USD".to_owned()
        } else {
            trimmed.to_ascii_uppercase()
        };
        out.push((
            plat,
            cashpilot_earnings::Payout {
                day,
                amount,
                currency,
            },
        ));
    }
    Ok(out)
}

/// Load all confirmed server payouts from `db` into `ledger`.
pub fn add_confirmed_payouts(db: &Connection, ledger: &mut Ledger) -> rusqlite::Result<()> {
    for (platform, payout) in load_confirmed_payouts(db, None)? {
        let _ = ledger.add_payout(&platform, payout);
    }
    Ok(())
}

struct RawHistory {
    ledger: Ledger,
    platforms: BTreeSet<String>,
    max_day: Option<Day>,
    max_rule_day: Option<Day>,
    strict: bool,
}

type ConnStamp = (i64, i64, i64);

struct CacheSlot {
    db_path: String,
    conn_stamp: Option<ConnStamp>,
    content: [u8; 32],
}

/// Raw ledger rows read inside a single SQLite read snapshot on a cache miss.
/// Call [`PendingHistory::finish`] after releasing the database connection lock
/// to build compact reports and store the result in the process cache.
pub struct PendingHistory {
    cache_slot: Option<CacheSlot>,
    raw: RawHistory,
}

impl PendingHistory {
    pub fn max_day(&self) -> Option<Day> {
        self.raw.max_day
    }

    pub fn max_rule_day(&self) -> Option<Day> {
        self.raw.max_rule_day
    }

    /// True when the full-history (`Day::MAX`) reports will match `through`:
    /// no reading exists after `through` and no account rule starts after `through`.
    pub fn exact_at(&self, through: Day) -> bool {
        !self.raw.max_day.is_some_and(|d| d > through)
            && !self.raw.max_rule_day.is_some_and(|d| d > through)
    }

    pub fn platforms(&self) -> &BTreeSet<String> {
        &self.raw.platforms
    }

    pub fn ledger(&self) -> &Ledger {
        &self.raw.ledger
    }

    pub fn finish(self) -> Arc<CachedHistory> {
        let built = Arc::new(CachedHistory::from_ledger(
            self.raw.ledger,
            self.raw.platforms,
            self.raw.max_day,
            self.raw.max_rule_day,
            self.raw.strict,
        ));
        if let Some(CacheSlot {
            db_path,
            conn_stamp,
            content,
        }) = self.cache_slot
            && let Ok(mut guard) = history_cache().lock()
        {
            // Keep at most one cached history per database (strict serves both strict and lenient).
            guard.retain(|e| e.db_path != db_path);
            if guard.len() >= 2 {
                guard.pop_front();
            }
            guard.push_back(CacheEntry {
                db_path,
                conn_stamp,
                content,
                value: Arc::clone(&built),
            });
        }
        built
    }
}

/// Result of a cache lookup (plus atomic raw snapshot read on miss).
pub enum CacheStep {
    Hit(Arc<CachedHistory>),
    Miss(PendingHistory),
}

impl CacheStep {
    pub fn exact_at(&self, through: Day) -> bool {
        match self {
            Self::Hit(cached) => cached.exact_at(through),
            Self::Miss(pending) => pending.exact_at(through),
        }
    }

    pub fn finish(self) -> Arc<CachedHistory> {
        match self {
            Self::Hit(cached) => cached,
            Self::Miss(pending) => pending.finish(),
        }
    }
}

/// Cached full-history compact reports for one database revision.
///
/// Built ONCE over the whole history (`through = Day::MAX`) and then the raw
/// `Ledger` is dropped to keep memory well under 40 MB for 3 years x 30 services
/// x 3 accounts. Window-only consumers (`priced_spans`, `export_steps`, `has_day_in`)
/// filter this single cached history directly; callers that read `current()` balances,
/// `account_count`, `previous`, `delta`, `recorded`, `latest_days`, or `largest` at a
/// specific `through` day check [`CachedHistory::exact_at`] and fall back to an uncached
/// `Ledger::report(slug, through)` whenever a reading or account rule is dated after `through`.
pub struct CachedHistory {
    reports: BTreeMap<String, CompactReport>,
    platforms: Vec<String>,
    max_day: Option<Day>,
    max_rule_day: Option<Day>,
    strict: bool,
}

impl CachedHistory {
    fn from_ledger(
        ledger: Ledger,
        platforms: BTreeSet<String>,
        max_day: Option<Day>,
        max_rule_day: Option<Day>,
        strict: bool,
    ) -> Self {
        let mut reports = BTreeMap::new();
        for slug in &platforms {
            let compact = ledger.report(slug, Day::MAX).into_compact();
            reports.insert(slug.clone(), compact);
        }
        drop(ledger);
        let platforms: Vec<String> = platforms.into_iter().collect();
        Self {
            reports,
            platforms,
            max_day,
            max_rule_day,
            strict,
        }
    }

    pub fn platforms(&self) -> &[String] {
        &self.platforms
    }

    pub fn max_day(&self) -> Option<Day> {
        self.max_day
    }

    pub fn max_rule_day(&self) -> Option<Day> {
        self.max_rule_day
    }

    /// True when this full-history (`Day::MAX`) snapshot is identical to a report
    /// evaluated at `through`: no reading exists after `through` and no account rule
    /// becomes effective after `through`.
    pub fn exact_at(&self, through: Day) -> bool {
        !self.max_day.is_some_and(|d| d > through)
            && !self.max_rule_day.is_some_and(|d| d > through)
    }

    pub fn report(&self, platform: &str) -> Option<&CompactReport> {
        self.reports.get(platform)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &CompactReport)> {
        self.reports.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Approximate total heap footprint in bytes across all cached services.
    pub fn approx_heap_bytes(&self) -> usize {
        self.reports
            .iter()
            .map(|(k, v)| k.capacity() + 64 + v.approx_heap_bytes())
            .sum::<usize>()
            + self
                .platforms
                .iter()
                .map(|s| s.capacity() + 24)
                .sum::<usize>()
    }
}

/// Typed SHA-256 encoder for every column read by the earnings calculation,
/// keeping exact float bits, NULL vs 0.0 distinction, and length-prefixed strings.
struct DigestWriter(Sha256);

impl DigestWriter {
    fn new() -> Self {
        Self(Sha256::new())
    }

    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn update_i64(&mut self, v: i64) {
        self.0.update(v.to_le_bytes());
    }

    fn update_f64(&mut self, v: f64) {
        self.0.update(v.to_bits().to_le_bytes());
    }

    fn update_opt_f64(&mut self, v: Option<f64>) {
        match v {
            None => self.0.update([0]),
            Some(n) => {
                self.0.update([1]);
                self.update_f64(n);
            }
        }
    }

    fn update_str(&mut self, s: &str) {
        self.0.update((s.len() as u64).to_le_bytes());
        self.0.update(s.as_bytes());
    }

    fn update_opt_str(&mut self, s: Option<&str>) {
        match s {
            None => self.0.update([0]),
            Some(t) => {
                self.0.update([1]);
                self.update_str(t);
            }
        }
    }

    fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

struct CacheEntry {
    db_path: String,
    conn_stamp: Option<ConnStamp>,
    content: [u8; 32],
    value: Arc<CachedHistory>,
}

fn history_cache() -> &'static Mutex<VecDeque<CacheEntry>> {
    static CACHE: OnceLock<Mutex<VecDeque<CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
}

static NEXT_CONN_ID: AtomicI64 = AtomicI64::new(1);

/// Return a monotonic per-handle connection ID attached to `db` via a zero-arg SQLite
/// scalar function. Unlike pointer addresses or `data_version != 1`, this vanishes when
/// the connection closes, so a reopened connection (including on a WAL DB where
/// `data_version` starts at 2) always gets a new ID and verifies the SHA-256 digest.
fn connection_id(db: &Connection) -> rusqlite::Result<i64> {
    if let Ok(id) = db.query_row("SELECT __cp_history_conn_id()", [], |r| r.get(0)) {
        return Ok(id);
    }
    let id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
    db.create_scalar_function(
        "__cp_history_conn_id",
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        move |_| Ok(id),
    )?;
    Ok(id)
}

fn conn_stamp(db: &Connection) -> rusqlite::Result<(i64, i64)> {
    db.query_row(
        "SELECT total_changes(), data_version FROM pragma_data_version",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

/// Hash the full content of every column read by the earnings calculation across
/// `earnings`, `payouts`, `account_rules`, and `source_accounts`.
fn content_digest(db: &Connection) -> rusqlite::Result<[u8; 32]> {
    let mut h = DigestWriter::new();

    h.update(b"earnings\0");
    {
        let mut stmt = db.prepare(
            "SELECT id, platform, date, balance, currency, earned, fx_rate_usd, source, account_id
             FROM main.earnings ORDER BY id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            h.update_i64(r.get(0)?);
            h.update_opt_str(r.get_ref(1)?.as_str_or_null()?);
            h.update_opt_str(r.get_ref(2)?.as_str_or_null()?);
            h.update_f64(r.get(3)?);
            h.update_opt_str(r.get_ref(4)?.as_str_or_null()?);
            h.update_opt_f64(r.get(5)?);
            h.update_opt_f64(r.get(6)?);
            h.update_opt_str(r.get_ref(7)?.as_str_or_null()?);
            h.update_opt_str(r.get_ref(8)?.as_str_or_null()?);
        }
    }

    h.update(b"payouts\0");
    let has_payouts: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'table' AND name = 'payouts')",
        [],
        |r| r.get(0),
    )?;
    if has_payouts {
        let mut stmt = db.prepare(
            "SELECT id, platform, amount, currency, confirmed, detected_at
             FROM main.payouts ORDER BY id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            h.update_i64(r.get(0)?);
            h.update_opt_str(r.get_ref(1)?.as_str_or_null()?);
            h.update_opt_f64(r.get(2)?);
            h.update_opt_str(r.get_ref(3)?.as_str_or_null()?);
            h.update_i64(r.get::<_, Option<i64>>(4)?.unwrap_or(0));
            h.update_opt_str(r.get_ref(5)?.as_str_or_null()?);
        }
    }

    h.update(b"rules\0");
    let has_rules: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'table' AND name = 'account_rules')",
        [],
        |r| r.get(0),
    )?;
    if has_rules {
        let mut stmt = db.prepare(
            "SELECT stream, effective, canonical
             FROM main.account_rules ORDER BY stream, effective, canonical",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            h.update_opt_str(r.get_ref(0)?.as_str_or_null()?);
            h.update_opt_str(r.get_ref(1)?.as_str_or_null()?);
            h.update_opt_str(r.get_ref(2)?.as_str_or_null()?);
        }
    }

    h.update(b"accounts\0");
    let has_accounts: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'table' AND name = 'source_accounts')",
        [],
        |r| r.get(0),
    )?;
    if has_accounts {
        let mut stmt = db.prepare(
            "SELECT id, platform, source, account_id, retired
             FROM main.source_accounts ORDER BY id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            h.update_opt_str(r.get_ref(0)?.as_str_or_null()?);
            h.update_opt_str(r.get_ref(1)?.as_str_or_null()?);
            h.update_opt_str(r.get_ref(2)?.as_str_or_null()?);
            h.update_opt_str(r.get_ref(3)?.as_str_or_null()?);
            h.update_i64(r.get::<_, Option<i64>>(4)?.unwrap_or(0));
        }
    }

    Ok(h.finish())
}

fn lookup_or_read<E>(
    db: &Connection,
    require_strict: bool,
    reader: impl FnOnce(&Connection) -> Result<RawHistory, E>,
) -> Result<CacheStep, E>
where
    E: From<rusqlite::Error>,
{
    let db_path = db.path().unwrap_or("").to_owned();
    let was_autocommit = db.is_autocommit();
    if db_path.is_empty() || db_path == ":memory:" {
        let raw = if was_autocommit {
            let tx = Transaction::new_unchecked(db, TransactionBehavior::Deferred)?;
            let raw = reader(&tx)?;
            tx.commit()?;
            raw
        } else {
            reader(db)?
        };
        return Ok(CacheStep::Miss(PendingHistory {
            cache_slot: None,
            raw,
        }));
    }

    // Tag autocommit connections with a unique monotonic handle ID before starting
    // the read snapshot so reopened connections (even on WAL DBs with data_version 2
    // or reused heap addresses) never false-hit Tier 1. Non-autocommit transactions
    // stay uncached in Tier 1 so rolled-back writes can never poison it.
    let conn_id = was_autocommit.then(|| connection_id(db).ok()).flatten();

    // Run stamp check, SHA-256 content digest, and raw SQL load inside ONE shared
    // deferred read transaction so a concurrent writer on another connection cannot
    // land between the digest and the read.
    let snapshot = if was_autocommit {
        Some(Transaction::new_unchecked(
            db,
            TransactionBehavior::Deferred,
        )?)
    } else {
        None
    };
    let read_conn: &Connection = snapshot.as_deref().unwrap_or(db);

    let stamp = conn_stamp(read_conn)?;
    let usable_stamp = conn_id.map(|id| (id, stamp.0, stamp.1));
    if let Some(key) = usable_stamp
        && let Ok(guard) = history_cache().lock()
        && let Some(hit) = guard.iter().find(|e| {
            e.db_path == db_path && e.conn_stamp == Some(key) && (!require_strict || e.value.strict)
        })
    {
        let value = Arc::clone(&hit.value);
        drop(guard);
        if let Some(tx) = snapshot {
            tx.commit()?;
        }
        return Ok(CacheStep::Hit(value));
    }

    // Tier 2: full SHA-256 content digest across every column of the four ledger tables.
    // Survives unrelated writes (such as `workers.last_heartbeat`) while never missing
    // any change to earnings, payouts, rules, or source accounts.
    let digest = content_digest(read_conn)?;
    if let Ok(mut guard) = history_cache().lock()
        && let Some(hit) = guard.iter_mut().find(|e| {
            e.db_path == db_path && e.content == digest && (!require_strict || e.value.strict)
        })
    {
        hit.conn_stamp = usable_stamp;
        let value = Arc::clone(&hit.value);
        drop(guard);
        if let Some(tx) = snapshot {
            tx.commit()?;
        }
        return Ok(CacheStep::Hit(value));
    }

    let raw = reader(read_conn)?;
    if let Some(tx) = snapshot {
        tx.commit()?;
    }
    Ok(CacheStep::Miss(PendingHistory {
        cache_slot: Some(CacheSlot {
            db_path,
            conn_stamp: usable_stamp,
            content: digest,
        }),
        raw,
    }))
}

/// Deterministic synthetic UUIDv4 for legacy non-UUID `account_id` strings so lenient
/// server readers (`fleet_bridge`, `fleet_insights_routes`, `earning-accounts-api`)
/// can load every stream into [`Ledger`] without external hash dependencies.
pub fn normalize_stream(platform: &str, source: &str, account_id: &str) -> Option<Stream> {
    let source = if source.trim().is_empty() {
        "server"
    } else {
        source
    };
    let trimmed = account_id.trim();
    if trimmed.is_empty() {
        return Stream::new(platform, source, None).ok();
    }
    if let Ok(stream) = Stream::new(platform, source, Some(trimmed)) {
        return Some(stream);
    }
    // Two independent 64-bit FNV-1a passes produce 128 deterministic bits for UUIDv4.
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0xaf63_dc4c_8601_ec8c;
    for b in trimmed.as_bytes() {
        h1 ^= u64::from(*b);
        h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
        h2 = h2.wrapping_mul(0x0000_0100_0000_01b3);
        h2 ^= u64::from(*b);
    }
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&h1.to_be_bytes());
    bytes[8..].copy_from_slice(&h2.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let synthetic = format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    );
    Stream::new(platform, source, Some(&synthetic)).ok()
}

fn read_lenient_with_meta(conn: &Connection) -> rusqlite::Result<RawHistory> {
    if let Ok(strict) = replay_with_meta(conn) {
        return Ok(strict);
    }
    let mut ledger = Ledger::account_mapping();
    let mut platforms = BTreeSet::new();
    let mut loaded = BTreeSet::new();
    let mut max_day: Option<Day> = None;
    let mut max_rule_day: Option<Day> = None;

    let mut stmt = conn.prepare(
        "SELECT platform, date, balance, currency, fx_rate_usd, earned,
                COALESCE(source, 'server'), COALESCE(account_id, '')
         FROM main.earnings
         ORDER BY date, id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<f64>>(4)?,
            r.get::<_, Option<f64>>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
        ))
    })?;
    for row in rows {
        let (platform, date, balance, currency, fx_rate_usd, earned, source, account_id) = row?;
        if let Some(day) = cashpilot_earnings::parse_utc_day(&date)
            && let Some(stream) = normalize_stream(&platform, &source, &account_id)
            && ledger
                .upsert(
                    &stream,
                    Reading {
                        day,
                        balance,
                        currency,
                        earned,
                        fx_rate_usd,
                    },
                )
                .is_ok()
        {
            max_day = Some(max_day.map_or(day, |m| m.max(day)));
            platforms.insert(platform);
            loaded.insert(stream);
        }
    }

    let has_rules: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'table' AND name = 'account_rules')",
        [],
        |r| r.get(0),
    )?;
    let has_accounts: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'table' AND name = 'source_accounts')",
        [],
        |r| r.get(0),
    )?;
    if has_rules && has_accounts {
        let mut rules = Vec::new();
        let mut rstmt = conn.prepare(
            "SELECT a.platform, a.source, a.account_id, r.effective, r.canonical
             FROM main.account_rules r
             JOIN main.source_accounts a ON a.id = r.stream
             ORDER BY a.platform, r.effective, r.stream",
        )?;
        let rrows = rstmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        for row in rrows {
            let (platform, source, account_id, effective, canonical) = row?;
            if let Some(day) = cashpilot_earnings::parse_utc_day(&effective)
                && let Some(stream) = normalize_stream(&platform, &source, &account_id)
                && loaded.contains(&stream)
                && !canonical.trim().is_empty()
            {
                max_rule_day = Some(max_rule_day.map_or(day, |m| m.max(day)));
                rules.push((stream, day, canonical));
            }
        }
        let _ = ledger.restore_rules(rules);
    }
    if has_accounts {
        let mut ret_stmt = conn.prepare(
            "SELECT platform, source, account_id FROM main.source_accounts WHERE retired != 0",
        )?;
        let ret_rows = ret_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in ret_rows {
            let (platform, source, account_id) = row?;
            if let Some(stream) = normalize_stream(&platform, &source, &account_id)
                && loaded.contains(&stream)
            {
                let _ = ledger.retire(&stream);
            }
        }
    }

    add_confirmed_payouts(conn, &mut ledger)?;
    Ok(RawHistory {
        ledger,
        platforms,
        max_day,
        max_rule_day,
        strict: false,
    })
}

/// Uncached lenient loader matching [`load_lenient_cached`] for callers that need a
/// report evaluated at a specific `through` day when [`CachedHistory::exact_at`] is false.
pub fn load_lenient(db: &Connection) -> rusqlite::Result<Ledger> {
    if !db.is_autocommit() {
        return read_lenient_with_meta(db).map(|raw| raw.ledger);
    }
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Deferred)?;
    let raw = read_lenient_with_meta(&tx)?;
    tx.commit()?;
    Ok(raw.ledger)
}

/// Strict two-phase cached loader: performs the cache check, SHA-256 digest, and (on miss)
/// raw SQL load inside ONE shared read snapshot so callers can release the database
/// connection lock before calling [`CacheStep::finish`].
pub fn prepare_cached(db: &Connection) -> Result<CacheStep, Error> {
    lookup_or_read(db, true, replay_with_meta)
}

/// Strict cached loader matching [`load`], returning a compact [`CachedHistory`]
/// reused across reads until any reading, payout, rule, or account row changes.
pub fn load_cached(db: &Connection) -> Result<Arc<CachedHistory>, Error> {
    Ok(prepare_cached(db)?.finish())
}

/// Lenient two-phase cached loader for server routes (`fleet_bridge`,
/// `fleet_insights_routes`, `producer-state`). Reuses the strict [`CachedHistory`]
/// whenever the database has valid v22+ history so only ONE copy stays in memory.
pub fn prepare_lenient_cached(db: &Connection) -> rusqlite::Result<CacheStep> {
    lookup_or_read(db, false, read_lenient_with_meta)
}

/// Lenient full-history cached loader matching [`prepare_lenient_cached`].
pub fn load_lenient_cached(db: &Connection) -> rusqlite::Result<Arc<CachedHistory>> {
    Ok(prepare_lenient_cached(db)?.finish())
}
