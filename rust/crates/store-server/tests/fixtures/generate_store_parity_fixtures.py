#!/usr/bin/env python3
"""Generate store parity fixtures by running the REAL Python 3.x app.database functions
against a real v22 SQLite DB built from app/database.py _SCHEMA.

Run from the repo root with the project's Python 3.x venv:
    PYTHONPATH=. .venv/bin/python3 rust/crates/store-server/tests/fixtures/generate_store_parity_fixtures.py
"""

from __future__ import annotations

import asyncio
import json
import os
import pathlib
import sqlite3
import tempfile


def _query_all(db_path: pathlib.Path, sql: str) -> list[dict]:
    conn = sqlite3.connect(str(db_path))
    conn.row_factory = sqlite3.Row
    try:
        return [dict(r) for r in conn.execute(sql).fetchall()]
    finally:
        conn.close()


async def generate() -> dict:
    repo_root = pathlib.Path(__file__).resolve().parents[5]
    with tempfile.TemporaryDirectory(prefix="cp_parity_fix_") as tmp:
        os.environ["CASHPILOT_DATA_DIR"] = tmp
        import app.database as db

        db.DB_DIR = pathlib.Path(tmp)
        db.DB_PATH = db.DB_DIR / "cashpilot.db"
        try:
            await db.init_db()
            return await _generate_with_db(db)
        finally:
            await db.close_shared()


async def _generate_with_db(db) -> dict:

        # ── 1. upsert_earnings + collector_account + payout_account ────────
        await db.set_config("honeygain_email", "alice@example.com")
        acc1 = await db.collector_account("honeygain", "honeygain_email", "alice@example.com")
        assert acc1 is not None
        # Mismatched expected value returns None
        acc_mismatch = await db.collector_account("honeygain", "honeygain_email", "wrong@example.com")
        assert acc_mismatch is None

        # 1a. First reading for account 1
        r1 = await db.upsert_earnings(
            platform="honeygain",
            balance=10.0,
            currency="USD",
            date="2026-06-01",
            fx_rate_usd=1.0,
            source="server",
            payout_address="addr-A",
            account_id=acc1,
            collector=True,
        )
        # 1b. Same-day increase, NULL fx_rate_usd keeps 1.0, same address keeps addr-A, daily_low stays 10.0
        r2 = await db.upsert_earnings(
            platform="honeygain",
            balance=12.5,
            currency="USD",
            date="2026-06-01",
            fx_rate_usd=None,
            source="server",
            payout_address="addr-A",
            account_id=acc1,
            collector=True,
        )
        # 1c. Same-day drop (CashPilot-ftrt) sets daily_low to NULL; address change sets payout_address to ''
        r3 = await db.upsert_earnings(
            platform="honeygain",
            balance=8.0,
            currency="USD",
            date="2026-06-01",
            fx_rate_usd=1.0,
            source="server",
            payout_address="addr-B",
            account_id=acc1,
            collector=True,
        )
        # 1d. Subsequent rise keeps daily_low NULL (never revives a NULL daily_low)
        r4 = await db.upsert_earnings(
            platform="honeygain",
            balance=9.5,
            currency="USD",
            date="2026-06-01",
            fx_rate_usd=1.0,
            source="server",
            payout_address="addr-B",
            account_id=acc1,
            collector=True,
        )

        # 1e. Currency change resets payout_address to '' and replaces fx_rate_usd even when new rate is None
        r5 = await db.upsert_earnings(
            platform="unmineable",
            balance=100.0,
            currency="KAS",
            date="2026-06-02",
            fx_rate_usd=0.15,
            source="server",
            payout_address="kaspa:qq1",
        )
        r6 = await db.upsert_earnings(
            platform="unmineable",
            balance=50.0,
            currency="BTC",
            date="2026-06-02",
            fx_rate_usd=None,
            source="server",
            payout_address="kaspa:qq1",
        )

        # 1f. Currency change with new non-NULL fx_rate_usd uses the new rate
        r7 = await db.upsert_earnings(
            platform="twominers",
            balance=2.0,
            currency="ETC",
            date="2026-06-02",
            fx_rate_usd=25.0,
            source="server",
            payout_address="0xabc",
        )
        r8 = await db.upsert_earnings(
            platform="twominers",
            balance=2.0,
            currency="RVN",
            date="2026-06-02",
            fx_rate_usd=0.02,
            source="server",
            payout_address="0xabc",
        )

        # 1g. Account changed during collection: collector_account trigger deletes old stream
        await db.set_config("honeygain_email", "bob@example.com")
        r_stale_collector = await db.upsert_earnings(
            platform="honeygain",
            balance=99.0,
            currency="USD",
            date="2026-06-03",
            fx_rate_usd=1.0,
            source="server",
            account_id=acc1,
            collector=True,
        )
        acc2 = await db.collector_account("honeygain", "honeygain_email", "bob@example.com")
        assert acc2 is not None and acc2 != acc1
        r_new_collector = await db.upsert_earnings(
            platform="honeygain",
            balance=3.0,
            currency="USD",
            date="2026-06-01",
            fx_rate_usd=1.0,
            source="server",
            account_id=acc2,
            collector=True,
        )

        # 1h. PayoutAccount guard: passes when unchanged, returns False when config changed
        await db.set_config("repocket_email", "rp1@example.com")
        pa = await db.payout_account("repocket_email")
        assert pa is not None
        r_pa_ok = await db.upsert_earnings(
            platform="repocket",
            balance=5.0,
            currency="USD",
            date="2026-06-04",
            fx_rate_usd=1.0,
            source="server",
            account=pa,
        )
        await db.set_config("repocket_email", "rp2@example.com")
        r_pa_stale = await db.upsert_earnings(
            platform="repocket",
            balance=6.0,
            currency="USD",
            date="2026-06-04",
            fx_rate_usd=1.0,
            source="server",
            account=pa,
        )

        # Latest balance checks
        latest_hg_acc1 = await db.get_latest_balance("honeygain", "USD", account_id=acc1)
        latest_hg_acc2 = await db.get_latest_balance("honeygain", "USD", account_id=acc2)
        latest_hg_wrong_cur = await db.get_latest_balance("honeygain", "EUR", account_id=acc1)

        earnings_rows = _query_all(
            db.DB_PATH,
            "SELECT platform, balance, currency, date, fx_rate_usd, source, "
            "CASE WHEN account_id = '' THEN '' WHEN account_id = '" + acc1 + "' THEN '<acc1>' ELSE '<acc2>' END AS account_slot, "
            "earned, payout_address, daily_low "
            "FROM earnings ORDER BY platform, date, account_slot",
        )

        # ── 2. record_node_figures + node_sources ──────────────────────────
        t1 = await db.record_node_figures(
            "mysterium",
            [
                {
                    "node": "0xnode1",
                    "balance": 1.1234567,
                    "lifetime": 10.1234567,
                    "settled_net": 8.0,
                    "settled_fees": 1.0,
                    "worker_id": 7,
                    "account_id": "myst-acc-1",
                },
                {
                    "node": "0xnode2",
                    "balance": 0.5,
                    "lifetime": 2.5,
                },
            ],
            "MYST",
        )
        # Second sight: node1 lifetime rises (+1.25), node2 lifetime drops (must keep MAX 2.5),
        # plus a EUR node that must NOT be summed into MYST totals.
        t2 = await db.record_node_figures(
            "mysterium",
            [
                {
                    "node": "0xnode1",
                    "balance": 2.3734567,
                    "lifetime": 11.3734567,
                    "worker_id": 7,
                    "account_id": "myst-acc-1",
                },
                {
                    "node": "0xnode2",
                    "balance": 0.2,
                    "lifetime": 1.0,
                },
            ],
            "MYST",
        )
        t3_other_cur = await db.record_node_figures(
            "mysterium",
            [{"node": "0xnode_eur", "balance": 50.0, "lifetime": 100.0}],
            "EUR",
        )
        t4_myst_again = await db.record_node_figures("mysterium", [], "MYST")

        node_earnings_rows = _query_all(
            db.DB_PATH,
            "SELECT platform, node, balance, lifetime, baseline, currency, settled_net, settled_fees "
            "FROM node_earnings ORDER BY platform, node",
        )
        node_sources_rows = _query_all(
            db.DB_PATH,
            "SELECT platform, worker_id, account_id, node FROM node_sources ORDER BY platform, worker_id, node",
        )

        # ── 3. purge_activity_raw ──────────────────────────────────────────
        now_ts = 1_766_000_000
        conn = sqlite3.connect(str(db.DB_PATH))
        try:
            conn.execute(
                "INSERT INTO workers (id, client_id, name, url, status) "
                "VALUES (1, 'c1', 'box1', 'http://box1', 'online')"
            )
            conn.execute(
                "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class) "
                "VALUES (1, 'c', ?, 'out', 'tcp', '1.1.1.1', 443, 'web')",
                (now_ts - 86_401,),
            )
            conn.execute(
                "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class) "
                "VALUES (1, 'c', ?, 'out', 'tcp', '8.8.8.8', 443, 'web')",
                (now_ts - 50,),
            )
            conn.execute(
                "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class) "
                "VALUES (99, 'c', ?, 'out', 'tcp', '9.9.9.9', 443, 'web')",
                (now_ts - 50,),
            )
            conn.execute(
                "INSERT INTO activity_samples (worker_id, container, window_end, status) "
                "VALUES (1, 'c', ?, 'ok'), (99, 'c', ?, 'ok')",
                (now_ts - 50, now_ts - 50),
            )
            conn.execute(
                "INSERT INTO activity_hourly (worker_id, container, hour, dim, value, sightings) "
                "VALUES (1, 'c', ?, 'port', '443', 1), (99, 'c', ?, 'port', '443', 1)",
                (now_ts - 3600, now_ts - 3600),
            )
            conn.commit()
        finally:
            conn.close()

        purged_activity = await db.purge_activity_raw(now=float(now_ts))
        remaining_dest_raw = _query_all(
            db.DB_PATH,
            "SELECT worker_id, ip FROM activity_dest_raw ORDER BY worker_id, ip",
        )
        remaining_samples = _query_all(
            db.DB_PATH,
            "SELECT worker_id FROM activity_samples ORDER BY worker_id",
        )
        remaining_hourly = _query_all(
            db.DB_PATH,
            "SELECT worker_id FROM activity_hourly ORDER BY worker_id",
        )

        return {
            "schema_version": db.SCHEMA_VERSION,
            "upsert_earnings": {
                "returns": {
                    "r1": r1,
                    "r2": r2,
                    "r3": r3,
                    "r4": r4,
                    "r5": r5,
                    "r6": r6,
                    "r7": r7,
                    "r8": r8,
                    "r_stale_collector": r_stale_collector,
                    "r_new_collector": r_new_collector,
                    "r_pa_ok": r_pa_ok,
                    "r_pa_stale": r_pa_stale,
                },
                "latest_balances": {
                    "honeygain_acc1_usd": latest_hg_acc1,
                    "honeygain_acc2_usd": latest_hg_acc2,
                    "honeygain_acc1_eur": latest_hg_wrong_cur,
                },
                "earnings_rows": earnings_rows,
            },
            "record_node_figures": {
                "totals": {
                    "t1": t1,
                    "t2": t2,
                    "t3_other_cur": t3_other_cur,
                    "t4_myst_again": t4_myst_again,
                },
                "node_earnings_rows": node_earnings_rows,
                "node_sources_rows": node_sources_rows,
            },
            "purge_activity_raw": {
                "now_ts": now_ts,
                "purged_count": purged_activity,
                "remaining_dest_raw": remaining_dest_raw,
                "remaining_samples": remaining_samples,
                "remaining_hourly": remaining_hourly,
            },
        }


def main() -> int:
    data = asyncio.run(generate())
    out = pathlib.Path(__file__).resolve().parent / "store_parity_fixtures.json"
    out.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"Wrote {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
