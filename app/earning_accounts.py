"""Source registration and the common read model for earnings.

Only the owner writes a rule. A reading carries a source-local UUID, never
the registry key or a canonical id. A later rule takes effect at UTC midnight.
"""

from __future__ import annotations

from typing import Any

UUID4_PATTERN = r"^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$"

SCHEMA = """
CREATE TABLE IF NOT EXISTS source_accounts (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    platform TEXT NOT NULL,
    source TEXT NOT NULL,
    account_id TEXT NOT NULL,
    retired INTEGER NOT NULL DEFAULT 0,
    UNIQUE(platform, source, account_id)
);
CREATE TABLE IF NOT EXISTS node_sources (
    platform TEXT NOT NULL,
    worker_id INTEGER NOT NULL,
    account_id TEXT NOT NULL,
    node TEXT NOT NULL,
    PRIMARY KEY (platform, worker_id, account_id, node)
);
CREATE TABLE IF NOT EXISTS account_rules (
    stream TEXT NOT NULL,
    effective TEXT NOT NULL,
    canonical TEXT NOT NULL,
    PRIMARY KEY(stream, effective)
);
CREATE TABLE IF NOT EXISTS collector_accounts (
    platform TEXT PRIMARY KEY,
    account_id TEXT NOT NULL,
    setting TEXT NOT NULL
);
"""


async def migrate(db: Any, columns: set[str], applied: list[str]) -> None:
    if "account_id" not in columns:
        applied.append("earnings.account_id")
        await db.execute("ALTER TABLE earnings ADD COLUMN account_id TEXT NOT NULL DEFAULT ''")
    # Repair an interrupted upgrade too, including a column added without
    # the replacement index. The old index forbids same-day account changes.
    index = await db.execute("PRAGMA index_info(idx_earnings_platform_source_date)")
    fields = [row["name"] for row in await index.fetchall()]
    if fields and fields != ["platform", "source", "account_id", "date"]:
        await db.execute("DROP INDEX IF EXISTS idx_earnings_platform_source_date")
    await db.execute("""CREATE UNIQUE INDEX IF NOT EXISTS idx_earnings_platform_source_date
                        ON earnings(platform, source, account_id, date)""")
    # A trigger also registers old writers and makes a batch and its registrations
    # one transaction, including rollback on an interrupted import.
    await db.execute("""
        CREATE TRIGGER IF NOT EXISTS register_earning_account AFTER INSERT ON earnings BEGIN
          INSERT INTO source_accounts(platform,source,account_id)
          VALUES(NEW.platform,NEW.source,NEW.account_id)
          ON CONFLICT(platform,source,account_id) DO NOTHING;
        END
    """)
    await db.execute("""INSERT OR IGNORE INTO source_accounts(platform,source,account_id)
                        SELECT DISTINCT platform,source,account_id FROM earnings""")
    # A config revision invalidates the current random id. Never save the
    # credential (or a digest of it) in the account registry.
    await db.execute("""
        CREATE TRIGGER IF NOT EXISTS retire_collector BEFORE DELETE ON collector_accounts BEGIN
          UPDATE source_accounts SET retired=1 WHERE platform=OLD.platform AND source='server'
              AND account_id=OLD.account_id;
        END
    """)
    await db.execute("""
        CREATE TRIGGER IF NOT EXISTS rotate_collector_insert AFTER INSERT ON config BEGIN
          DELETE FROM collector_accounts WHERE setting=NEW.key;
        END
    """)
    for event, condition in (("UPDATE", "AND NEW.value IS NOT OLD.value"), ("DELETE", "")):
        await db.execute(f"""
            CREATE TRIGGER IF NOT EXISTS rotate_collector_{event} AFTER {event} ON config BEGIN
              DELETE FROM collector_accounts WHERE setting=OLD.key {condition};
            END
        """)


def readings(*, balances: bool = False, current: bool = False, preview: bool = False, platform: bool = False) -> str:
    """Pick one raw reading per account and day, or the latest per account.

    Legacy streams keep their separate deltas and the single platform balance
    used by old dashboards. An explicit rule takes precedence over both.
    A dry run substitutes a rule in this SELECT, without touching the ledger.
    """
    day = "date('now')" if current else "e.date"
    # A rule may start days before its first observation. Its predecessor
    # is the rule immediately before that boundary, even when the stream
    # did not supply the previous group's winning row.
    rules = "SELECT stream,effective,canonical FROM account_rules"
    if preview:
        rules += """
            WHERE effective < :effective OR stream NOT IN (SELECT value FROM json_each(:ids))
            UNION ALL SELECT value,:effective,:canonical FROM json_each(:ids)"""
    fallback = "CASE WHEN e.account_id='' THEN 'legacy' ELSE a.id END" if balances else "a.id"
    partition = "platform, series" if current else "platform, series, date"
    where = ["e.platform=:platform"] if platform else []
    tagged = ""
    if current:
        # Compute the cutover once per source, including retired tagged
        # readings. A legacy-only stream must not rescan its history per row.
        tagged = f"""LEFT JOIN (
            SELECT platform,source,MAX(date) AS latest_tagged
            FROM earnings WHERE account_id<>'' {"AND platform=:platform" if platform else ""}
            GROUP BY platform, source
        ) t ON t.platform=e.platform AND t.source=e.source"""
        where += ["a.retired=0", "(e.account_id<>'' OR t.latest_tagged IS NULL OR e.date>t.latest_tagged)"]
    predicate = " WHERE " + " AND ".join(where) if where else ""
    return f"""
        WITH rules AS ({rules}), intervals AS (
          SELECT *, LAG(canonical) OVER changes AS prior,
                    LEAD(effective) OVER changes AS until
          FROM rules WINDOW changes AS (PARTITION BY stream ORDER BY effective)
        ), splits AS (
          SELECT prior, json_group_array(DISTINCT effective) AS split_dates
          FROM intervals WHERE prior IS NOT NULL GROUP BY prior
        ), registered AS (
          SELECT e.*, a.id AS stream, r.canonical AS mapped, r.effective AS boundary, s.split_dates,
                 COALESCE(r.canonical,{fallback}) AS series, COALESCE(r.prior,{fallback}) AS prior_series
          FROM earnings e JOIN source_accounts a USING(platform,source,account_id)
          LEFT JOIN intervals r ON r.stream=a.id AND r.effective<={day} AND (r.until IS NULL OR r.until>{day})
          LEFT JOIN splits s ON s.prior=r.canonical
          {tagged}
          {predicate}
        ), ranked AS (
          SELECT *, ROW_NUMBER() OVER (PARTITION BY {partition}
              ORDER BY date DESC, CASE WHEN series='legacy' THEN id END DESC,
                       (source='server') DESC, (earned IS NOT NULL) DESC, source, account_id, id DESC) AS rn
          FROM registered
        )
        SELECT * FROM ranked WHERE rn=1
    """
