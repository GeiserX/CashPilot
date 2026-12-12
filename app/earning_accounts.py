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
    rule = f"""(SELECT canonical FROM account_rules
                 WHERE stream=a.id AND effective <= {day} ORDER BY effective DESC LIMIT 1)"""
    if preview:
        rule = f"""CASE WHEN a.id IN (SELECT value FROM json_each(:ids)) AND {day} >= :effective
                      THEN :canonical ELSE {rule} END"""
    fallback = "CASE WHEN account_id='' THEN 'legacy' ELSE stream END" if balances else "stream"
    partition = "platform, series" if current else "platform, series, date"
    where = ["e.platform=:platform"] if platform else []
    if current:
        # An installation starts supplying ids, or changes its one configured
        # server login. The old stream is still history, not another holding.
        where.append("a.retired=0")
        where.append("""(e.account_id<>'' OR NOT EXISTS (
            SELECT 1 FROM earnings newer
            WHERE newer.platform=e.platform AND newer.source=e.source AND newer.account_id<>''
              AND newer.date>=e.date
        ))""")
    predicate = " WHERE " + " AND ".join(where) if where else ""
    return f"""
        WITH registered AS (
          SELECT e.*, a.id AS stream, {rule} AS mapped
          FROM earnings e JOIN source_accounts a USING(platform,source,account_id)
          {predicate}
        ), grouped AS (
          SELECT *, COALESCE(mapped,{fallback}) AS series FROM registered
        ), ranked AS (
          SELECT *, LAG(series) OVER (PARTITION BY stream ORDER BY date) AS prior_series,
            ROW_NUMBER() OVER (PARTITION BY {partition}
              ORDER BY date DESC, (source='server') DESC, (earned IS NOT NULL) DESC,
                       CASE WHEN series='legacy' THEN id END DESC, source, account_id, id DESC) AS rn
          FROM grouped
        )
        SELECT * FROM ranked WHERE rn=1
    """
