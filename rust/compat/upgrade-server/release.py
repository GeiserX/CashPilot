"""Private v3.7.0 initializer and reader. Invoked in a fresh process per database."""

import asyncio
import json
import os
import sqlite3
import sys
from contextlib import closing
from pathlib import Path


def require(ok, message):
    if not ok:
        raise ValueError(message)


def offline(event, args):
    if event == "sqlite3.connect" and Path(args[0]) != Path.cwd() / "cashpilot.db":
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
        raise PermissionError(f"offline release reader blocked {event}")


async def exercise(source, action):
    sys.path.insert(0, str(source))
    from app import database

    path = Path.cwd() / "cashpilot.db"
    require(Path(database.__file__).resolve() == source / "app/database.py", "unexpected release module")
    require(path == database.DB_PATH and not path.is_symlink(), "unexpected release database")
    require(path.is_file() == (action == "reopen"), "unexpected initial database state")
    try:
        await database.init_db()
        if action == "seed":
            rows = Path(__file__).resolve().parents[1] / "storage" / "rows.sql"
            with closing(sqlite3.connect(path)) as db:
                db.execute("PRAGMA foreign_keys=ON")
                db.executescript(rows.read_text(encoding="utf-8"))
            await database.set_config("image_updates", '{"mode":"notify","hour":7}')
            await database.set_config("fixture_secret", "synthetic marker")
            with closing(sqlite3.connect(path)) as db:
                (value,) = db.execute("SELECT value FROM config WHERE key='fixture_secret'").fetchone()
                require(value.startswith("enc:"), "expected encrypted synthetic marker")

        require(await database.get_config("fixture_secret") == "synthetic marker", "encrypted config")
        require(
            json.loads(await database.get_config("image_updates")) == {"mode": "notify", "hour": 7}, "saved settings"
        )
        require(await database.get_worker_id("fixture-42") == 42, "worker identity")
        prefs = await database.get_user_preferences(12)
        require(prefs and (prefs["theme"], prefs["language"]) == ("dark", "es"), "preferences")
        earnings = await database.get_earnings_history("all")
        require(sorted(row["balance"] for row in earnings) == [0.0, 0.123456789], "earnings")
        payouts = await database.get_payouts("demo")
        require(
            [(row["id"], row["amount"], row["fx_rate_usd"]) for row in payouts]
            == [(76, 1e-8, None), (75, 7.005, 1.125)],
            "payouts",
        )
    finally:
        await database.close_shared()


if __name__ == "__main__":
    _, checkout, operation = sys.argv
    work = Path.cwd().resolve()
    scratch = Path(os.environ.get("CASHPILOT_UPGRADE_SCRATCH") or "/tmp").resolve()
    require(
        work.parent.parent == scratch and work.parent.name.startswith("cashpilot-upgrade-"),
        "private run only",
    )
    require(os.environ["CASHPILOT_DATA_DIR"] == str(work), "missing private data directory")
    require(operation in {"seed", "reopen"}, "unknown release operation")
    sys.addaudithook(offline)
    asyncio.run(exercise(Path(checkout), operation))
