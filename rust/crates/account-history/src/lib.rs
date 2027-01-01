//! Read a snapshot of the server's account history into the shared ledger.
//! The caller owns the connection, migration and reporting horizon.
//! Only the explicit [retain] operation deletes history.

use std::collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry};
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use cashpilot_earnings::{CompactReport, Day, Ledger, Reading, Stream};
use rusqlite::{Connection, Transaction, TransactionBehavior};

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
    let version: i32 = db.query_row("PRAGMA main.user_version", [], |row| row.get(0))?;
    if !cashpilot_store_server::is_supported_account_version(version) {
        return Err(Error::UnsupportedSchema);
    }

    let mut ledger = Ledger::default();
    let mut accounts = BTreeMap::new();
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
                let local_id: String = row.get(3)?;
                let stream = Stream::new(
                    &row.get::<_, String>(1)?,
                    &row.get::<_, String>(2)?,
                    (!local_id.is_empty()).then_some(local_id.as_str()),
                )
                .map_err(Error::Ledger)?;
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
            rules.push((account.stream.clone(), day, row.get::<_, String>(2)?));
        }
    }
    ledger.restore_rules(rules).map_err(Error::Ledger)?;
    for account in accounts.into_values().filter(|a| a.retired) {
        ledger.retire(&account.stream).map_err(Error::Ledger)?;
    }

    add_confirmed_payouts(db, &mut ledger)?;
    Ok(ledger)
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

/// Cached full-history compact reports for one database revision.
///
/// Built ONCE over the whole history (`through = Day::MAX`) and then the raw
/// `Ledger` is dropped to keep memory well under 40 MB for 3 years x 30 services
/// x 3 accounts. Every window, summary, heartbeat, economics view, producer-state
/// check, and export filters this single cached history; no per-end-date report is
/// ever cached.
pub struct CachedHistory {
    reports: BTreeMap<String, CompactReport>,
    platforms: Vec<String>,
    max_day: Option<Day>,
    strict: bool,
}

impl CachedHistory {
    fn from_ledger(
        ledger: Ledger,
        platforms: BTreeSet<String>,
        max_day: Option<Day>,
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
            strict,
        }
    }

    pub fn platforms(&self) -> &[String] {
        &self.platforms
    }

    pub fn max_day(&self) -> Option<Day> {
        self.max_day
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

/// Minimal FIPS 180-4 SHA-256 hasher (zero extra dependencies) used to digest
/// every column read by the earnings calculation without lossy sums or truncation.
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const H0: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: Self::H0,
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (slot, &chunk) in w.iter_mut().take(16).zip(block.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for (&k, &word) in Self::K.iter().zip(&w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().expect("64-byte slice");
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn update_i64(&mut self, v: i64) {
        self.update(&v.to_le_bytes());
    }

    fn update_f64(&mut self, v: f64) {
        self.update(&v.to_bits().to_le_bytes());
    }

    fn update_opt_f64(&mut self, v: Option<f64>) {
        match v {
            None => self.update(&[0]),
            Some(n) => {
                self.update(&[1]);
                self.update_f64(n);
            }
        }
    }

    fn update_str(&mut self, s: &str) {
        self.update(&(s.len() as u64).to_le_bytes());
        self.update(s.as_bytes());
    }

    fn update_opt_str(&mut self, s: Option<&str>) {
        match s {
            None => self.update(&[0]),
            Some(t) => {
                self.update(&[1]);
                self.update_str(t);
            }
        }
    }

    fn finish(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        if self.buf_len > 56 {
            let pad = [0u8; 64];
            self.update(&pad[..64 - self.buf_len]);
        }
        let zeros = 56 - self.buf_len;
        if zeros > 0 {
            let pad = [0u8; 56];
            self.update(&pad[..zeros]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

struct CacheEntry {
    db_path: String,
    conn_stamp: Option<(usize, i64, i64)>,
    content: [u8; 32],
    value: Arc<CachedHistory>,
}

fn history_cache() -> &'static Mutex<VecDeque<CacheEntry>> {
    static CACHE: OnceLock<Mutex<VecDeque<CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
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
    let mut h = Sha256::new();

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

fn cache_lookup_or_load<E>(
    db: &Connection,
    require_strict: bool,
    loader: impl FnOnce(&Connection) -> Result<CachedHistory, E>,
) -> Result<Arc<CachedHistory>, E>
where
    E: From<rusqlite::Error>,
{
    let db_path = db.path().unwrap_or("").to_owned();
    if db_path.is_empty() || db_path == ":memory:" {
        return Ok(Arc::new(loader(db)?));
    }
    let autocommit = db.is_autocommit();
    let conn_ptr = std::ptr::from_ref(db) as usize;
    let stamp = conn_stamp(db)?;
    // Tier 1: fast hit on a live autocommit connection when no write has occurred.
    // Skip (0, 1) so a freshly reopened connection at the same heap address always verifies Tier 2,
    // and skip non-autocommit transactions so rolled-back writes can never poison Tier 1.
    let usable_stamp = (autocommit && stamp != (0, 1)).then_some((conn_ptr, stamp.0, stamp.1));
    if let Some(key) = usable_stamp
        && let Ok(guard) = history_cache().lock()
        && let Some(hit) = guard.iter().find(|e| {
            e.db_path == db_path && e.conn_stamp == Some(key) && (!require_strict || e.value.strict)
        })
    {
        return Ok(Arc::clone(&hit.value));
    }
    // Tier 2: full SHA-256 content digest across every column of the four ledger tables.
    // Survives unrelated writes (such as `workers.last_heartbeat`) while never missing
    // any change to earnings, payouts, rules, or source accounts.
    let digest = content_digest(db)?;
    if let Ok(mut guard) = history_cache().lock()
        && let Some(hit) = guard.iter_mut().find(|e| {
            e.db_path == db_path && e.content == digest && (!require_strict || e.value.strict)
        })
    {
        hit.conn_stamp = usable_stamp;
        return Ok(Arc::clone(&hit.value));
    }
    let built = Arc::new(loader(db)?);
    if let Ok(mut guard) = history_cache().lock() {
        // Keep at most one cached history per database (strict serves both strict and lenient).
        guard.retain(|e| e.db_path != db_path);
        if guard.len() >= 2 {
            guard.pop_front();
        }
        guard.push_back(CacheEntry {
            db_path,
            conn_stamp: usable_stamp,
            content: digest,
            value: Arc::clone(&built),
        });
    }
    Ok(built)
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

fn build_strict_history(conn: &Connection) -> Result<CachedHistory, Error> {
    let ledger = load(conn)?;
    let mut stmt = conn.prepare("SELECT DISTINCT platform FROM main.earnings")?;
    let platforms: BTreeSet<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let max_date: Option<String> =
        conn.query_row("SELECT MAX(date) FROM main.earnings", [], |r| r.get(0))?;
    let max_day = max_date
        .as_deref()
        .and_then(cashpilot_earnings::parse_utc_day);
    Ok(CachedHistory::from_ledger(ledger, platforms, max_day, true))
}

/// Strict cached loader matching [`load`], returning a compact [`CachedHistory`]
/// reused across reads until any reading, payout, rule, or account row changes.
pub fn load_cached(db: &Connection) -> Result<Arc<CachedHistory>, Error> {
    cache_lookup_or_load(db, true, build_strict_history)
}

/// Lenient full-history cached loader for server routes (`fleet_bridge`,
/// `fleet_insights_routes`, `producer-state`). Reuses the strict [`CachedHistory`]
/// whenever the database has valid v22+ history so only ONE copy stays in memory;
/// falls back to lenient loading only for legacy non-UUID or minimal-schema DBs.
pub fn load_lenient_cached(db: &Connection) -> rusqlite::Result<Arc<CachedHistory>> {
    cache_lookup_or_load(db, false, |conn| {
        if let Ok(strict) = build_strict_history(conn) {
            return Ok(strict);
        }
        let mut ledger = Ledger::account_mapping();
        let mut platforms = BTreeSet::new();
        let mut loaded = BTreeSet::new();
        let mut max_day: Option<Day> = None;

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
        Ok(CachedHistory::from_ledger(
            ledger, platforms, max_day, false,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::Sha256;

    fn hex(bytes: [u8; 32]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            hex(Sha256::new().finish()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(
            hex(h.finish()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
