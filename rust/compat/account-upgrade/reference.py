"""Run a single trusted initializer and application read in an isolated interpreter."""

import asyncio
import os
import sqlite3
import sys
from contextlib import closing
from pathlib import Path

WORK = Path.cwd()
DATABASE = WORK / "cashpilot.db"


def offline(event, args):
    if event == "sqlite3.connect" and str(args[0]) != str(DATABASE):
        raise PermissionError("unexpected SQLite path")
    if event in {
        "socket.bind",
        "socket.connect",
        "socket.getaddrinfo",
        "socket.gethostbyname",
        "socket.gethostbyaddr",
        "socket.sendto",
        "socket.sendmsg",
        "subprocess.Popen",
        "os.system",
    }:
        raise PermissionError("offline initializer only")


def seed():
    with closing(sqlite3.connect(DATABASE)) as db:
        db.executescript("""
            PRAGMA foreign_keys=ON;
            BEGIN;
            INSERT INTO earnings(id,platform,source,date,balance,currency,fx_rate_usd,
                                 earned,payout_address,daily_low,created_at) VALUES
              (7,'pool','server','2025-01-01',10.5,'XMR',200,20,'example',8.25,'2025-01-01'),
              (21,'pool','server','2025-01-02',1,'XMR',NULL,21,'',0,'2025-01-02'),
              (42,'pool','desktop','2025-01-02',8,'XMR',NULL,NULL,NULL,NULL,'2025-01-02'),
              (99,'other','desktop','2025-01-02',2,'USD',1,NULL,NULL,NULL,'2025-01-02');
            CREATE INDEX keep_currency ON earnings(currency);
            INSERT INTO payouts(id,platform,amount,detected_at) VALUES (31,'other',7.25,'2025-01-01');
            INSERT INTO config(key,value,updated_at) VALUES ('fixture_display','compact','2025-01-02');
            COMMIT;
        """)


async def exercise(source, action):
    sys.path.insert(0, str(source))
    from app import database

    if Path(database.__file__).resolve() != source / "app/database.py" or database.DB_PATH != DATABASE:
        raise RuntimeError("unexpected initializer")
    if DATABASE.is_symlink() or DATABASE.exists() != (action != "seed"):
        raise RuntimeError("unexpected initial database state")
    try:
        await database.init_db()
        if action == "seed":
            seed()
        # v22 selects the highest legacy ID (42) on the overlapping day. The restored
        # v21 reader still returns both physical readings for that day.
        rows = await database.get_earnings_history("all")
        expected = [2, 8, 10.5] if action == "mapping" else [1, 2, 8, 10.5]
        if sorted(row["balance"] for row in rows) != expected:
            raise RuntimeError("unexpected history")
    finally:
        await database.close_shared()


if __name__ == "__main__":
    _, checkout, operation = sys.argv
    if (
        WORK.parent.parent != Path("/tmp")
        or not WORK.parent.name.startswith("cashpilot-account-upgrade-")
        or os.environ.get("CASHPILOT_DATA_DIR") != str(WORK)
        or operation not in {"seed", "mapping", "restore"}
    ):
        raise SystemExit("private account upgrade fixture required")
    sys.addaudithook(offline)
    asyncio.run(exercise(Path(checkout), operation))
