//! Regression tests for counting earnings around confirmed payouts (CashPilot-s9ld).
use cashpilot_account_history::load;
use cashpilot_account_schema::upgrade;
use cashpilot_earnings::Day;
use cashpilot_store_server::{CredentialMigration::SkipForCompatibility, migrate};
use rusqlite::{Connection, params};
use tempfile::{TempDir, tempdir};

const DEC_1: Day = 20_788; // 2026-12-01
const DEC_31: Day = 20_818; // 2026-12-31
const NOV_22: Day = 20_779; // 2026-11-22 (40 days through Dec 31)

fn db() -> (TempDir, Connection) {
    let dir = tempdir().unwrap();
    let path = dir.path().join("server.db");
    migrate(&path, SkipForCompatibility).unwrap();
    let mut conn = Connection::open(path).unwrap();
    upgrade(&mut conn).unwrap();
    (dir, conn)
}

#[allow(clippy::too_many_arguments)]
fn insert_reading(
    conn: &Connection,
    platform: &str,
    source: &str,
    account_id: &str,
    day: Day,
    balance: f64,
    currency: &str,
    fx_rate_usd: Option<f64>,
    earned: Option<f64>,
) {
    conn.execute(
        "INSERT INTO earnings(platform, source, account_id, date, balance, currency, fx_rate_usd, earned)
         VALUES (?1, ?2, ?3, date(?4 * 86400, 'unixepoch'), ?5, ?6, ?7, ?8)
         ON CONFLICT(platform, source, account_id, date) DO UPDATE SET
           balance = excluded.balance,
           currency = excluded.currency,
           fx_rate_usd = excluded.fx_rate_usd,
           earned = excluded.earned",
        params![
            platform,
            source,
            account_id,
            day,
            balance,
            currency,
            fx_rate_usd,
            earned
        ],
    )
    .unwrap();
}

fn usd_reading(conn: &Connection, platform: &str, day: Day, balance: f64) {
    insert_reading(
        conn, platform, "server", "", day, balance, "USD", None, None,
    );
}

fn insert_payout(
    conn: &Connection,
    platform: &str,
    amount: f64,
    currency: &str,
    confirmed: i64,
    detected_at: &str,
) -> i64 {
    conn.execute(
        "INSERT INTO payouts(platform, amount, currency, confirmed, method, detected_at)
         VALUES (?1, ?2, ?3, ?4, 'paypal', ?5)",
        params![platform, amount, currency, confirmed, detected_at],
    )
    .unwrap();
    conn.last_insert_rowid()
}

fn december_usd(conn: &Connection, platform: &str) -> f64 {
    let ledger = load(conn).unwrap();
    let report = ledger.report(platform, DEC_31);
    report
        .days
        .range(DEC_1..=DEC_31)
        .filter_map(|(_, f)| f.accrued_usd)
        .sum()
}

fn approx(actual: f64, expected: f64, label: &str) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "{label}: expected {expected:.4}, got {actual:.4}"
    );
}

#[test]
fn six_forty_day_cases_recover_recorded_payouts_to_50_15() {
    let (_dir, conn) = db();

    // Case 1 (manual_20): earns 0.25/day all 40 days; manual 20.00 typed in on Dec 10.
    // Hand Dec = 7.75; before fix = 7.50 (missing 0.25); after fix = 7.75.
    let mut bal = 15.25;
    for day in NOV_22..=DEC_31 {
        bal += 0.25;
        if day == DEC_1 + 9 {
            bal -= 20.00;
            insert_payout(&conn, "manual_20", 20.00, "USD", 1, "2026-12-10 12:00:00");
        }
        usd_reading(&conn, "manual_20", day, bal);
    }

    // Case 2 (detected_10): earns 0.40/day all 40 days; 10.00 detected and confirmed on Dec 10.
    // Hand Dec = 12.40; before fix = 12.00 (missing 0.40); after fix = 12.40.
    let mut bal = 2.40;
    for day in NOV_22..=DEC_31 {
        bal += 0.40;
        if day == DEC_1 + 9 {
            bal -= 10.00;
            insert_payout(
                &conn,
                "detected_10",
                10.00,
                "USD",
                1,
                "2026-12-10 14:30:00.123",
            );
        }
        usd_reading(&conn, "detected_10", day, bal);
    }

    // Case 3 (unrecorded_12): earns 0.30/day all 40 days; 12.00 payout NEVER confirmed/recorded.
    // Hand Dec = 9.30; before fix = 9.00; after fix stays 9.00 (missing 0.30).
    let mut bal = 6.30;
    for day in NOV_22..=DEC_31 {
        bal += 0.30;
        if day == DEC_1 + 9 {
            bal -= 12.00;
            // Pending unconfirmed row must NOT count.
            insert_payout(
                &conn,
                "unrecorded_12",
                12.00,
                "USD",
                0,
                "2026-12-10 14:30:00",
            );
        }
        usd_reading(&conn, "unrecorded_12", day, bal);
    }

    // Case 4 (control): no payout; earns 0.10/day Dec 1..21 = 2.10.
    // Hand Dec = 2.10; before fix = 2.10; after fix = 2.10.
    let mut bal = 1.00;
    for day in NOV_22..=DEC_31 {
        if (DEC_1..DEC_1 + 21).contains(&day) {
            bal += 0.10;
        }
        usd_reading(&conn, "control", day, bal);
    }

    // Case 5 (gap_5): 5.00 paid on Dec 12 during four days without readings (Dec 11..13 missing).
    // Dec 1..10: +0.10/day (1.00), Dec 11..14: +1.00 earned and -5.00 paid, Dec 15..31: +0.10/day (1.70).
    // Hand Dec = 3.70; before fix = 2.70 (missing 1.00); after fix = 3.70.
    let mut bal = 3.00;
    for day in NOV_22..=DEC_31 {
        if day < DEC_1 {
            usd_reading(&conn, "gap_5", day, bal);
        } else if day <= DEC_1 + 9 {
            bal += 0.10;
            usd_reading(&conn, "gap_5", day, bal);
        } else if day < DEC_1 + 13 {
            // 3 missing days (Dec 11, 12, 13); 4-day step Dec 10 -> Dec 14.
            if day == DEC_1 + 11 {
                insert_payout(&conn, "gap_5", 5.00, "USD", 1, "2026-12-12 12:00:00");
            }
        } else if day == DEC_1 + 13 {
            bal = bal + 1.00 - 5.00;
            usd_reading(&conn, "gap_5", day, bal);
        } else {
            bal += 0.10;
            usd_reading(&conn, "gap_5", day, bal);
        }
    }

    // Case 6 (small_030): earns 0.50/day all December (15.50), with 0.30 paid on Dec 15
    // (smaller than that day's 0.50, so balance still rises by 0.20).
    // Because the step does not drop, the payout is not applied so misdated/duplicate payouts
    // cannot overstate rising days. Hand Dec = 15.50; before = 15.20; after stays 15.20.
    let mut bal = 1.00;
    for day in NOV_22..=DEC_31 {
        if day >= DEC_1 {
            bal += 0.50;
            if day == DEC_1 + 14 {
                bal -= 0.30;
                insert_payout(&conn, "small_030", 0.30, "USD", 1, "2026-12-15 12:00:00");
            }
        }
        usd_reading(&conn, "small_030", day, bal);
    }

    let c1 = december_usd(&conn, "manual_20");
    let c2 = december_usd(&conn, "detected_10");
    let c3 = december_usd(&conn, "unrecorded_12");
    let c4 = december_usd(&conn, "control");
    let c5 = december_usd(&conn, "gap_5");
    let c6 = december_usd(&conn, "small_030");
    let total = c1 + c2 + c3 + c4 + c5 + c6;

    approx(c1, 7.75, "case 1 manual 20.00");
    approx(c2, 12.40, "case 2 detected+confirmed 10.00");
    approx(c3, 9.00, "case 3 unrecorded 12.00 stays missing 0.30");
    approx(c4, 2.10, "case 4 control");
    approx(c5, 3.70, "case 5 5.00 paid during 4-day gap");
    approx(
        c6,
        15.20,
        "case 6 0.30 paid smaller than 0.50 day stays 0.30 short",
    );
    approx(total, 50.15, "December total");

    // Days-to-minimum daily rate for manual_20 must be exact 0.25/day across Dec 1..31.
    let ledger = load(&conn).unwrap();
    let rate = ledger
        .report("manual_20", DEC_31)
        .daily_rate("USD", DEC_1)
        .unwrap();
    approx(rate, 0.25, "daily_rate recovers payout day");
}

#[test]
fn payout_recorded_later_and_removed_again_updates_earned_immediately() {
    let (_dir, conn) = db();
    usd_reading(&conn, "hg", DEC_1, 19.75);
    usd_reading(&conn, "hg", DEC_1 + 1, 0.00);

    approx(december_usd(&conn, "hg"), 0.0, "before recording payout");

    // Recorded later as a pending payout -> still 0.0.
    let id = insert_payout(&conn, "hg", 20.00, "USD", 0, "2026-12-02 12:00:00");
    approx(
        december_usd(&conn, "hg"),
        0.0,
        "pending payout does not count",
    );

    // Confirmed later -> recovers 0.25 immediately.
    conn.execute(
        "UPDATE payouts SET confirmed = 1, confirmed_at = '2026-12-10 09:00:00' WHERE id = ?1",
        [id],
    )
    .unwrap();
    approx(december_usd(&conn, "hg"), 0.25, "after confirming payout");

    // Removed again -> reverts to 0.0 immediately.
    conn.execute("DELETE FROM payouts WHERE id = ?1", [id])
        .unwrap();
    approx(december_usd(&conn, "hg"), 0.0, "after removing payout");
}

#[test]
fn two_payouts_between_two_readings_both_apply() {
    let (_dir, conn) = db();
    usd_reading(&conn, "hg", DEC_1, 20.00);
    usd_reading(&conn, "hg", DEC_1 + 4, 1.50);
    insert_payout(&conn, "hg", 10.00, "USD", 1, "2026-12-02 10:00:00");
    insert_payout(&conn, "hg", 10.00, "USD", 1, "2026-12-04 10:00:00");

    approx(december_usd(&conn, "hg"), 1.50, "two payouts in one gap");
}

#[test]
fn payout_in_other_currency_never_adds_to_reading() {
    let (_dir, conn) = db();
    usd_reading(&conn, "hg", DEC_1, 19.75);
    usd_reading(&conn, "hg", DEC_1 + 1, 0.00);
    insert_payout(&conn, "hg", 20.00, "EUR", 1, "2026-12-02 12:00:00");

    approx(
        december_usd(&conn, "hg"),
        0.0,
        "EUR payout must not be added to USD reading",
    );
}

#[test]
fn multiple_accounts_and_sources_never_double_count_one_payout() {
    let (_dir, conn) = db();
    let acc_a = "00000000-0000-4000-8000-000000000001";
    let acc_b = "00000000-0000-4000-8000-000000000002";

    // Account A cashed out 20.00 after earning 0.25; Account B earned 0.50 with no payout.
    insert_reading(
        &conn, "hg", "server", acc_a, DEC_1, 19.75, "USD", None, None,
    );
    insert_reading(
        &conn,
        "hg",
        "server",
        acc_a,
        DEC_1 + 1,
        0.00,
        "USD",
        None,
        None,
    );
    insert_reading(
        &conn, "hg", "desktop", acc_b, DEC_1, 5.00, "USD", None, None,
    );
    insert_reading(
        &conn,
        "hg",
        "desktop",
        acc_b,
        DEC_1 + 1,
        5.50,
        "USD",
        None,
        None,
    );
    insert_payout(&conn, "hg", 20.00, "USD", 1, "2026-12-02 12:00:00");

    approx(
        december_usd(&conn, "hg"),
        0.75,
        "payout attributed to dropping account only",
    );

    // Two unlinked sources seeing the exact same drop still count the payout once.
    insert_reading(&conn, "dup", "server", "", DEC_1, 19.75, "USD", None, None);
    insert_reading(
        &conn,
        "dup",
        "server",
        "",
        DEC_1 + 1,
        0.00,
        "USD",
        None,
        None,
    );
    insert_reading(&conn, "dup", "desktop", "", DEC_1, 19.75, "USD", None, None);
    insert_reading(
        &conn,
        "dup",
        "desktop",
        "",
        DEC_1 + 1,
        0.00,
        "USD",
        None,
        None,
    );
    insert_payout(&conn, "dup", 20.00, "USD", 1, "2026-12-02 12:00:00");

    approx(
        december_usd(&conn, "dup"),
        0.25,
        "two unlinked sources never count one payout twice",
    );
}

#[test]
fn same_second_and_timezone_month_edges_align_in_utc() {
    let (_dir, conn) = db();

    // Payout at exact midnight 2026-12-01 00:00:00 belongs to (Nov 30, Dec 1] -> December.
    usd_reading(&conn, "midnight", DEC_1 - 1, 19.75);
    usd_reading(&conn, "midnight", DEC_1, 0.00);
    usd_reading(&conn, "midnight", DEC_1 + 1, 0.50);
    insert_payout(&conn, "midnight", 20.00, "USD", 1, "2026-12-01 00:00:00");

    approx(
        december_usd(&conn, "midnight"),
        0.75,
        "midnight payout counted once on Dec 1, not Dec 2",
    );

    // Offset +02:00: 2026-12-01T00:30:00+02:00 is 2026-11-30 22:30:00 UTC -> November, NOT December.
    usd_reading(&conn, "east", DEC_1 - 2, 19.75);
    usd_reading(&conn, "east", DEC_1 - 1, 0.00);
    usd_reading(&conn, "east", DEC_1, 0.50);
    insert_payout(&conn, "east", 20.00, "USD", 1, "2026-12-01T00:30:00+02:00");

    approx(
        december_usd(&conn, "east"),
        0.50,
        "positive offset crossing midnight stays in November",
    );

    // Offset -05:00: 2026-11-30T23:30:00-05:00 is 2026-12-01 04:30:00 UTC -> December, NOT November.
    usd_reading(&conn, "west", DEC_1 - 2, 19.00);
    usd_reading(&conn, "west", DEC_1 - 1, 19.75);
    usd_reading(&conn, "west", DEC_1, 0.00);
    insert_payout(&conn, "west", 20.00, "USD", 1, "2026-11-30T23:30:00-05:00");

    approx(
        december_usd(&conn, "west"),
        0.25,
        "negative offset crossing midnight lands in December",
    );
}

#[test]
fn cumulative_earned_counter_never_double_counts_payout() {
    let (_dir, conn) = db();
    // Mysterium-like cumulative earned counter already includes settlements.
    insert_reading(
        &conn,
        "mysterium",
        "server",
        "",
        DEC_1,
        10.0,
        "MYST",
        Some(0.25),
        Some(10.0),
    );
    insert_reading(
        &conn,
        "mysterium",
        "server",
        "",
        DEC_1 + 1,
        2.0,
        "MYST",
        Some(0.25),
        Some(12.0),
    );
    insert_payout(&conn, "mysterium", 10.0, "MYST", 1, "2026-12-02 12:00:00");

    // 2.0 MYST * 0.25 = 0.50 USD, never (2.0 + 10.0) * 0.25.
    approx(
        december_usd(&conn, "mysterium"),
        0.50,
        "earned counter must not add payout again",
    );
}

#[test]
fn late_duplicate_non_dropping_and_early_payouts_never_overstate() {
    let (_dir, conn) = db();

    // 1. Payout typed 2 days after the drop (drop on Dec 08, payout typed Dec 10).
    for (offset, bal) in [(6, 19.75), (7, 0.00), (8, 0.25), (9, 0.50)] {
        usd_reading(&conn, "late", DEC_1 + offset, bal);
    }
    insert_payout(&conn, "late", 20.00, "USD", 1, "2026-12-10 12:00:00");
    approx(
        december_usd(&conn, "late"),
        0.50,
        "late payout date must not inflate day 10 to 20.25",
    );

    // 2. Same payout both detected and manually typed in (two rows on Dec 08).
    usd_reading(&conn, "dup", DEC_1 + 6, 19.75);
    usd_reading(&conn, "dup", DEC_1 + 7, 0.00);
    insert_payout(&conn, "dup", 20.00, "USD", 1, "2026-12-08 09:00:00");
    insert_payout(&conn, "dup", 20.00, "USD", 1, "2026-12-08 18:00:00");
    approx(
        december_usd(&conn, "dup"),
        0.25,
        "duplicate payout must only count once",
    );

    // 3. Balance that never drops ignores a confirmed payout.
    usd_reading(&conn, "rising", DEC_1, 10.00);
    usd_reading(&conn, "rising", DEC_1 + 1, 10.25);
    insert_payout(&conn, "rising", 20.00, "USD", 1, "2026-12-02 12:00:00");
    approx(
        december_usd(&conn, "rising"),
        0.25,
        "non-dropping balance must ignore payout",
    );

    // 4. Payout dated the day before the drop (Dec 07 before Dec 08 drop).
    for (offset, bal) in [(5, 19.50), (6, 19.75), (7, 0.00)] {
        usd_reading(&conn, "early", DEC_1 + offset, bal);
    }
    insert_payout(&conn, "early", 20.00, "USD", 1, "2026-12-07 12:00:00");
    approx(
        december_usd(&conn, "early"),
        0.25,
        "payout dated before drop must not inflate day 7 to 20.25",
    );
}

#[test]
fn malformed_non_ascii_payout_date_is_skipped_without_panicking() {
    let (_dir, conn) = db();
    usd_reading(&conn, "hg", DEC_1, 19.75);
    usd_reading(&conn, "hg", DEC_1 + 1, 0.00);
    // Stored malformed payout date must be skipped without panicking.
    insert_payout(&conn, "hg", 5.00, "USD", 1, "2026-12-0é");
    insert_payout(&conn, "hg", 5.00, "USD", 1, "2026-12-02T00:00:0é");
    insert_payout(&conn, "hg", 5.00, "USD", 1, "2026-12-02T00:00:00+1é0");
    // Valid payout still applies normally.
    insert_payout(&conn, "hg", 20.00, "USD", 1, "2026-12-02 12:00:00");

    approx(
        december_usd(&conn, "hg"),
        0.25,
        "valid payout still recovers 0.25 while malformed payout rows are skipped",
    );
}

#[test]
fn retention_old_payout_before_first_kept_reading_credits_nothing() {
    let (_dir, conn) = db();
    // Simulate history retention: readings before Dec 10 were purged, leaving only Dec 10..12.
    for (offset, bal) in [(9, 15.00), (10, 5.00), (11, 5.50)] {
        usd_reading(&conn, "hg", DEC_1 + offset, bal);
    }
    // Old confirmed payout from November (before the first kept reading) must credit nothing
    // and never leak onto the Dec 10 -> Dec 11 unrecorded drop.
    insert_payout(&conn, "hg", 20.00, "USD", 1, "2026-11-15 12:00:00");

    approx(
        december_usd(&conn, "hg"),
        0.50,
        "payout older than first kept reading must credit nothing",
    );
}

static CACHE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn cached_history_detects_small_crypto_currency_swap_and_null_vs_zero_earned() {
    let _cache_guard = CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Review Finding 7: full SHA-256 content digest must invalidate cache on:
    // 1) tiny BTC balance change (0.000005) alongside a huge point balance (1e12),
    // 2) currency swap with same first letter and length (ETH -> ETC),
    // 3) earned changing from NULL to 0.0,
    // 4) date/platform/source/account changes and rolled-back writes.
    let (_dir, conn) = db();
    // Large points row + small BTC rows.
    insert_reading(&conn, "pts", "server", "", DEC_1, 1e12, "PTS", None, None);
    insert_reading(
        &conn,
        "btc",
        "server",
        "",
        DEC_1,
        0.000010,
        "BTC",
        Some(100_000.0),
        None,
    );
    insert_reading(
        &conn,
        "btc",
        "server",
        "",
        DEC_1 + 1,
        0.000010,
        "BTC",
        Some(100_000.0),
        None,
    );
    // ETH rows for currency swap test.
    insert_reading(
        &conn,
        "eth",
        "server",
        "",
        DEC_1,
        1.0,
        "ETH",
        Some(2000.0),
        None,
    );
    insert_reading(
        &conn,
        "eth",
        "server",
        "",
        DEC_1 + 1,
        2.0,
        "ETH",
        Some(2000.0),
        None,
    );
    // Counter NULL vs 0.0 test.
    insert_reading(
        &conn,
        "cnt",
        "server",
        "",
        DEC_1,
        10.0,
        "USD",
        None,
        Some(5.0),
    );
    insert_reading(
        &conn,
        "cnt",
        "server",
        "",
        DEC_1 + 1,
        12.0,
        "USD",
        None,
        None,
    );

    let first = cashpilot_account_history::load_cached(&conn).unwrap();
    assert!(
        first
            .report("btc")
            .unwrap()
            .total
            .accrued_usd
            .unwrap_or(0.0)
            .abs()
            < 1e-9
    );
    assert!(
        (first
            .report("eth")
            .unwrap()
            .total
            .accrued_usd
            .unwrap_or(0.0)
            - 2000.0)
            .abs()
            < 1e-6
    );
    assert!(
        (first
            .report("cnt")
            .unwrap()
            .total
            .accrued_usd
            .unwrap_or(0.0)
            - 2.0)
            .abs()
            < 1e-6
    );

    // 1) Update BTC by 0.000005 (+$0.50 USD) alongside the 1e12 points row.
    conn.execute(
        "UPDATE earnings SET balance = 0.000015 WHERE platform = 'btc' AND date = '2026-12-02'",
        [],
    )
    .unwrap();
    let after_btc = cashpilot_account_history::load_cached(&conn).unwrap();
    let btc_usd = after_btc
        .report("btc")
        .unwrap()
        .total
        .accrued_usd
        .unwrap_or(0.0);
    assert!(
        (btc_usd - 0.50).abs() < 1e-6,
        "cache missed 0.000005 BTC change next to 1e12 points: got {btc_usd}"
    );

    // 2) Change ETH -> ETC on day 2 (same first letter + length; currency switch = 0 gain).
    conn.execute(
        "UPDATE earnings SET currency = 'ETC' WHERE platform = 'eth' AND date = '2026-12-02'",
        [],
    )
    .unwrap();
    let after_ccy = cashpilot_account_history::load_cached(&conn).unwrap();
    let eth_usd = after_ccy
        .report("eth")
        .unwrap()
        .total
        .accrued_usd
        .unwrap_or(0.0);
    assert!(
        eth_usd.abs() < 1e-6,
        "cache missed ETH -> ETC currency swap: got {eth_usd}"
    );

    // 3) Change earned from NULL to 0.0 on day 2 (counter 5 -> 0 clamps to 0 instead of balance diff +2).
    conn.execute(
        "UPDATE earnings SET earned = 0.0 WHERE platform = 'cnt' AND date = '2026-12-02'",
        [],
    )
    .unwrap();
    let after_null = cashpilot_account_history::load_cached(&conn).unwrap();
    let cnt_usd = after_null
        .report("cnt")
        .unwrap()
        .total
        .accrued_usd
        .unwrap_or(0.0);
    assert!(
        cnt_usd.abs() < 1e-6,
        "cache missed earned NULL -> 0.0 change: got {cnt_usd}"
    );

    // 4) Lenient loader shares the exact same Arc<CachedHistory> (zero duplicate memory).
    let lenient = cashpilot_account_history::load_lenient_cached(&conn).unwrap();
    assert!(
        std::sync::Arc::ptr_eq(&after_null, &lenient),
        "strict and lenient callers must share one CachedHistory instance"
    );
}

#[test]
fn cached_history_3y_30x3_memory_stays_under_40mb() {
    let _cache_guard = CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Review Finding 3: verify 3 years x 30 services x 3 accounts (98,550 rows)
    // stays well below 40 MB in RAM and shares one cached instance across strict & lenient.
    let (_dir, conn) = db();
    let accounts = [
        ("server", "00000000-0000-4000-8000-000000000001"),
        ("worker-1", "00000000-0000-4000-8000-000000000002"),
        ("worker-2", "00000000-0000-4000-8000-000000000003"),
    ];
    conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
    {
        let mut e_stmt = conn
            .prepare(
                "INSERT INTO earnings(platform, source, account_id, date, balance, currency)
                 VALUES (?1, ?2, ?3, date(?4 * 86400, 'unixepoch'), ?5, 'USD')",
            )
            .unwrap();
        let mut p_stmt = conn
            .prepare(
                "INSERT INTO payouts(platform, amount, currency, confirmed, method, detected_at)
                 VALUES (?1, 20.0, 'USD', 1, 'paypal', date(?2 * 86400, 'unixepoch') || ' 12:00:00')",
            )
            .unwrap();
        let start = 19_723_i64; // 2024-01-01
        for i in 0..30 {
            let svc = format!("svc-{i:02}");
            for (src, acct) in accounts {
                let mut bal = 0.0_f64;
                for d in 0..1095_i64 {
                    bal += 0.25;
                    if d > 0 && d % 80 == 0 {
                        bal = (bal - 20.0).max(0.0);
                        p_stmt.execute(params![&svc, start + d]).unwrap();
                    }
                    e_stmt
                        .execute(params![&svc, src, acct, start + d, bal])
                        .unwrap();
                }
            }
        }
    }
    conn.execute_batch("COMMIT;").unwrap();

    let t0 = std::time::Instant::now();
    let strict = cashpilot_account_history::load_cached(&conn).unwrap();
    let build_ms = t0.elapsed();
    let lenient = cashpilot_account_history::load_lenient_cached(&conn).unwrap();
    assert!(
        std::sync::Arc::ptr_eq(&strict, &lenient),
        "strict and lenient must share one CachedHistory (no duplicate 66 MB copy)"
    );
    let bytes = strict.approx_heap_bytes();
    let mb = bytes as f64 / (1024.0 * 1024.0);
    // Force a Tier 2 SHA-256 digest scan by writing an unrelated config row.
    conn.execute(
        "INSERT OR REPLACE INTO config(key, value) VALUES ('bench_touch', '1')",
        [],
    )
    .unwrap();
    let t1 = std::time::Instant::now();
    let after_unrelated = cashpilot_account_history::load_cached(&conn).unwrap();
    let digest_ms = t1.elapsed();
    assert!(
        std::sync::Arc::ptr_eq(&strict, &after_unrelated),
        "unrelated config write must hit Tier 2 SHA-256 cache"
    );
    eprintln!(
        "3y 30x3 CachedHistory: {mb:.2} MB ({bytes} bytes), cold build={build_ms:?}, Tier-2 SHA-256 hit={digest_ms:?}"
    );
    assert!(
        bytes < 40 * 1024 * 1024,
        "CachedHistory exceeded 40 MB budget: {mb:.2} MB"
    );
}

#[test]
fn cached_history_pending_future_link_and_split_respect_effective_day() {
    let _cache_guard = CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Review Finding 1 (Major): an account link or split starting tomorrow must not
    // change today's balance, and must take effect tomorrow even when the cache was
    // populated the day before.
    const JAN_1: Day = 20_819; // 2027-01-01
    const JAN_2: Day = 20_820; // 2027-01-02
    let acc_a = "00000000-0000-4000-8000-000000000001";
    let acc_b = "00000000-0000-4000-8000-000000000002";

    // Case A: pending future LINK (effective 2027-01-02).
    {
        let (_dir, conn) = db();
        insert_reading(
            &conn,
            "honeygain",
            "server",
            acc_a,
            DEC_31,
            10.0,
            "USD",
            None,
            None,
        );
        insert_reading(
            &conn,
            "honeygain",
            "desktop",
            acc_b,
            DEC_31,
            10.0,
            "USD",
            None,
            None,
        );
        insert_reading(
            &conn,
            "honeygain",
            "server",
            acc_a,
            JAN_1,
            10.0,
            "USD",
            None,
            None,
        );
        insert_reading(
            &conn,
            "honeygain",
            "desktop",
            acc_b,
            JAN_1,
            12.0,
            "USD",
            None,
            None,
        );
        let stream_a: String = conn
            .query_row(
                "SELECT id FROM source_accounts WHERE platform='honeygain' AND source='server' AND account_id=?1",
                [acc_a],
                |r| r.get(0),
            )
            .unwrap();
        let stream_b: String = conn
            .query_row(
                "SELECT id FROM source_accounts WHERE platform='honeygain' AND source='desktop' AND account_id=?1",
                [acc_b],
                |r| r.get(0),
            )
            .unwrap();
        // Link both streams to `stream_a` starting tomorrow (2027-01-02).
        conn.execute(
            "INSERT INTO account_rules(stream, effective, canonical) VALUES (?1, '2027-01-02', ?2), (?3, '2027-01-02', ?2)",
            params![&stream_a, &stream_a, &stream_b],
        )
        .unwrap();

        // Cold lenient prepare sees the pending rule before finishing into the cache.
        let lenient_step = cashpilot_account_history::prepare_lenient_cached(&conn).unwrap();
        assert!(
            !lenient_step.exact_at(JAN_1),
            "lenient cache must reject JAN_1 while a 2027-01-02 link is pending"
        );
        assert!(lenient_step.exact_at(JAN_2));
        let lenient_today = match &lenient_step {
            cashpilot_account_history::CacheStep::Miss(pending) => {
                pending.ledger().report("honeygain", JAN_1)
            }
            cashpilot_account_history::CacheStep::Hit(_) => panic!("expected cold miss"),
        };
        let lenient_cached = lenient_step.finish();
        let strict_cached = cashpilot_account_history::load_cached(&conn).unwrap();
        assert!(
            !strict_cached.exact_at(JAN_1),
            "strict cache must reject JAN_1 while a 2027-01-02 link is pending"
        );
        assert!(strict_cached.exact_at(JAN_2));

        // Today (2027-01-01): uncached strict and pending lenient reports show 22.00 and delta 2.00.
        let strict_today = load(&conn).unwrap().report("honeygain", JAN_1);
        approx(
            strict_today.total.balances["USD"],
            22.0,
            "strict pending link today",
        );
        approx(strict_today.delta["USD"], 2.0, "strict pending link delta");
        approx(
            lenient_today.total.balances["USD"],
            22.0,
            "lenient pending link today",
        );

        // Tomorrow (2027-01-02): using the SAME cache filled on 2027-01-01 -> 10.00.
        approx(
            strict_cached.report("honeygain").unwrap().total.balances["USD"],
            10.0,
            "strict link takes effect tomorrow from day-before cache",
        );
        approx(
            lenient_cached.report("honeygain").unwrap().total.balances["USD"],
            10.0,
            "lenient link takes effect tomorrow from day-before cache",
        );
    }

    // Case B: pending future SPLIT (linked since 2026-12-30, split effective 2027-01-02).
    {
        let (_dir, conn) = db();
        insert_reading(
            &conn,
            "honeygain",
            "server",
            acc_a,
            JAN_1,
            10.0,
            "USD",
            None,
            None,
        );
        insert_reading(
            &conn,
            "honeygain",
            "desktop",
            acc_b,
            JAN_1,
            12.0,
            "USD",
            None,
            None,
        );
        let stream_a: String = conn
            .query_row(
                "SELECT id FROM source_accounts WHERE platform='honeygain' AND source='server' AND account_id=?1",
                [acc_a],
                |r| r.get(0),
            )
            .unwrap();
        let stream_b: String = conn
            .query_row(
                "SELECT id FROM source_accounts WHERE platform='honeygain' AND source='desktop' AND account_id=?1",
                [acc_b],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO account_rules(stream, effective, canonical) VALUES
               (?1, '2026-12-30', ?1),
               (?2, '2026-12-30', ?1),
               (?2, '2027-01-02', ?2)",
            params![&stream_a, &stream_b],
        )
        .unwrap();

        let lenient_step = cashpilot_account_history::prepare_lenient_cached(&conn).unwrap();
        assert!(!lenient_step.exact_at(JAN_1));
        assert!(lenient_step.exact_at(JAN_2));
        let lenient_today = match &lenient_step {
            cashpilot_account_history::CacheStep::Miss(pending) => {
                pending.ledger().report("honeygain", JAN_1)
            }
            cashpilot_account_history::CacheStep::Hit(_) => panic!("expected cold miss"),
        };
        let lenient_cached = lenient_step.finish();
        let strict_cached = cashpilot_account_history::load_cached(&conn).unwrap();
        assert!(!strict_cached.exact_at(JAN_1));
        assert!(strict_cached.exact_at(JAN_2));

        // Today (2027-01-01): still linked -> 10.00 (server wins over desktop).
        let strict_today = load(&conn).unwrap().report("honeygain", JAN_1);
        approx(
            strict_today.total.balances["USD"],
            10.0,
            "strict pending split still linked today",
        );
        approx(
            lenient_today.total.balances["USD"],
            10.0,
            "lenient pending split still linked today",
        );

        // Tomorrow (2027-01-02): split takes effect from the day-before cache -> 22.00.
        approx(
            strict_cached.report("honeygain").unwrap().total.balances["USD"],
            22.0,
            "strict split takes effect tomorrow from day-before cache",
        );
        approx(
            lenient_cached.report("honeygain").unwrap().total.balances["USD"],
            22.0,
            "lenient split takes effect tomorrow from day-before cache",
        );
    }
}

#[test]
fn reopened_wal_connection_sees_concurrent_write_via_digest() {
    let _cache_guard = CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // On a WAL database, a reopened connection verifies the SHA-256 content digest
    // and never serves stale cached figures after a write on another connection.
    let dir = tempdir().unwrap();
    let path = dir.path().join("wal_server.db");
    migrate(&path, SkipForCompatibility).unwrap();
    {
        let mut conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        upgrade(&mut conn).unwrap();
        usd_reading(&conn, "hg", DEC_1, 10.0);
        usd_reading(&conn, "hg", DEC_1 + 1, 12.0);
        let first = cashpilot_account_history::load_cached(&conn).unwrap();
        approx(
            first.report("hg").unwrap().total.accrued_usd.unwrap_or(0.0),
            2.0,
            "initial WAL cached load",
        );
    }
    // Separate connection updates the WAL DB while the first connection is closed.
    {
        let writer = Connection::open(&path).unwrap();
        usd_reading(&writer, "hg", DEC_1 + 1, 17.0);
    }
    // Reopened connection must get a fresh connection_id and verify SHA-256 (Tier 2).
    {
        let reopened = Connection::open(&path).unwrap();
        let after = cashpilot_account_history::load_cached(&reopened).unwrap();
        approx(
            after.report("hg").unwrap().total.accrued_usd.unwrap_or(0.0),
            7.0,
            "reopened WAL connection must see updated 7.00 gain",
        );
    }
}
