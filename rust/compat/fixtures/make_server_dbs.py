#!/usr/bin/env python3
"""Generate authentic 3.x SQLite upgrade fixtures from real Git checkouts.

Runs each tag's real `app.database.init_db` and `set_config` in an isolated
subprocess against a detached `git worktree` of:
  - v3.0.0  (schema 20, 32 tables)
  - v3.7.0  (schema 21, no claim_state / claim_log)
  - main    (schema 22, earning_accounts)

Usage:
  /path/to/.venv/bin/python rust/compat/fixtures/make_server_dbs.py \
      --repo /Volumes/Data/scratch/cp-b8-fix/base \
      --out rust/crates/store-server/tests/fixtures
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

SEED_SCRIPT = r"""
import asyncio
import os
import sqlite3
import sys
from pathlib import Path

tag = sys.argv[1]
worktree = Path(sys.argv[2])
data_dir = Path(sys.argv[3])
out_db = Path(sys.argv[4])
key_str = sys.argv[5]

os.environ.pop("CASHPILOT_ENCRYPTION_KEY_FILE", None)
os.environ["CASHPILOT_DATA_DIR"] = str(data_dir)
os.environ["CASHPILOT_ENCRYPTION_KEY"] = key_str
sys.path.insert(0, str(worktree))

import app.database as dbmod


async def seed():
    await dbmod.init_db()
    # Users
    db = await dbmod._get_db()
    try:
        await db.execute(
            "INSERT INTO users (username, password, role) VALUES (?, ?, ?)",
            ("owner", "$2b$12$fixturehashvalue0000000000000000000000000000000000000", "owner"),
        )
        await db.commit()
    finally:
        await db.close()

    # Secret and non-secret config via real set_config
    await dbmod.set_config("honeygain_password", f"hg-real-pass-{tag}")
    await dbmod.set_config("supporter_key", f"sup-key-{tag}-secret")
    await dbmod.set_config("drift_ignored", '["honeygain"]')
    await dbmod.set_config("_background_locale", "es")
    await dbmod.set_config("_removed_deployment:pawns", "2026-12-01T00:00:00Z")

    db = await dbmod._get_db()
    try:
        # Legacy plaintext secret predating encryption
        await db.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('earnapp_token', ?)",
            (f"legacy-plain-{tag}",),
        )
        # Inert environment-named rows written by 3.x "Save anyway"
        for inert_k, inert_v in [
            ("CASHPILOT_API_KEY", f"leaked-inert-{tag}"),
            ("CASHPILOT_HOSTNAME_PREFIX", f"old-prefix-{tag}"),
            ("CASHPILOT_COLLECT_INTERVAL", "30"),
            ("TZ", "Europe/Madrid"),
        ]:
            await db.execute(
                "INSERT OR REPLACE INTO config (key, value) VALUES (?, ?)",
                (inert_k, inert_v),
            )

        # Worker with Fernet-encrypted api_key_enc
        worker_key_enc = dbmod.encrypt_value(f"wk-secret-{tag}-key")
        await db.execute(
            "INSERT INTO workers (client_id, name, url, status, api_key_enc, key_confirmed) "
            "VALUES (?, ?, ?, 'online', ?, 1)",
            (f"worker-uuid-{tag}", f"box-{tag}", "http://10.0.0.22:8081", worker_key_enc),
        )

        # Deployment with spec_encrypted and one legacy row with env_vars_encrypted (§7 #50)
        spec_enc = dbmod.encrypt_value('{"service":"honeygain"}')
        legacy_env_enc = dbmod.encrypt_value('{"WALLET_SEED":"abandon ability able"}')
        await db.execute(
            "INSERT INTO deployments (slug, container_id, status, spec_encrypted, env_vars_encrypted) "
            "VALUES (?, ?, 'running', ?, '')",
            ("honeygain", "cp-honeygain", spec_enc),
        )
        await db.execute(
            "INSERT INTO deployments (slug, container_id, status, spec_encrypted, env_vars_encrypted) "
            "VALUES (?, ?, 'running', '', ?)",
            ("mystnode", "cp-mystnode", legacy_env_enc),
        )

        # Earnings row; include payout_address + daily_low when columns exist (v21/v22)
        cursor = await db.execute("PRAGMA table_info(earnings)")
        ecols = {row[1] for row in await cursor.fetchall()}
        if "account_id" in ecols and "payout_address" in ecols:
            await db.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency, fx_rate_usd, earned, payout_address, daily_low) "
                "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                ("honeygain", "server", "11111111-1111-4111-8111-111111111111", "2026-12-10", 12.5, "USD", 1.0, 2.5, "0xabc123", 10.25),
            )
            # Retired source_accounts row (for M2 idempotency checks)
            await db.execute(
                "INSERT INTO source_accounts (id, platform, source, account_id, retired) "
                "VALUES ('retired-stream-0001', 'pawns', 'server', '22222222-2222-4222-8222-222222222222', 1)"
            )
        elif "payout_address" in ecols:
            await db.execute(
                "INSERT INTO earnings (platform, source, date, balance, currency, fx_rate_usd, earned, payout_address, daily_low) "
                "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                ("honeygain", "server", "2026-12-10", 12.5, "USD", 1.0, 2.5, "0xabc123", 10.25),
            )
        else:
            await db.execute(
                "INSERT INTO earnings (platform, source, date, balance, currency, fx_rate_usd, earned) "
                "VALUES (?, ?, ?, ?, ?, ?, ?)",
                ("honeygain", "server", "2026-12-10", 12.5, "USD", 1.0, 2.5),
            )
        await db.commit()
    finally:
        await db.close()

    # Copy cleanly via sqlite3 backup API so WAL is checkpointed into a single .db file
    src = sqlite3.connect(str(data_dir / "cashpilot.db"))
    dst = sqlite3.connect(str(out_db))
    src.backup(dst)
    dst.close()
    src.close()


asyncio.run(seed())
os._exit(0)
"""


def build_for_ref(repo: Path, ref: str, tag_label: str, out_db: Path, key_str: str) -> None:
    with tempfile.TemporaryDirectory(prefix=f"cp-fixture-{tag_label}-") as tmp_root_str:
        tmp_root = Path(tmp_root_str)
        wt_dir = tmp_root / "wt"
        data_dir = tmp_root / "data"
        data_dir.mkdir()
        with tempfile.NamedTemporaryFile(
            dir=out_db.parent,
            prefix=f".{out_db.name}.tmp.",
            delete=False,
        ) as tmp_db_handle:
            tmp_db = Path(tmp_db_handle.name)
        worktree_added = False
        try:
            subprocess.run(
                ["git", "-C", str(repo), "worktree", "add", "--detach", str(wt_dir), ref],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
            )
            worktree_added = True
            subprocess.run(
                [
                    sys.executable,
                    "-c",
                    SEED_SCRIPT,
                    tag_label,
                    str(wt_dir),
                    str(data_dir),
                    str(tmp_db),
                    key_str,
                ],
                check=True,
                timeout=60,
            )
            tmp_db.replace(out_db)
        except BaseException:
            if tmp_db.exists():
                tmp_db.unlink()
            raise
        finally:
            if worktree_added:
                subprocess.run(
                    ["git", "-C", str(repo), "worktree", "remove", "--force", str(wt_dir)],
                    check=False,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True, type=Path, help="Git repository containing v3.0.0, v3.7.0, main")
    parser.add_argument("--out", required=True, type=Path, help="Output fixtures directory")
    args = parser.parse_args()

    args.out.mkdir(parents=True, exist_ok=True)
    key_str = base64.urlsafe_b64encode(hashlib.sha256(b"cashpilot-fernet-fixture-v1").digest()).decode("ascii")

    # Pinned 3.x commits (N6): never follow a moving branch name.
    targets = [
        ("80ba34ecad9a443d361f9d26eff54d00022bab41", "3.0.0", args.out / "server_v0_3_0.db"),
        ("0d9e6f7616023c47091034f66896b0a0f533d126", "3.7.0", args.out / "server_v21_3_7.db"),
        ("1442ad534b027e9e8aa53d76e9a11c434bc59640", "main", args.out / "server_v22_main.db"),
    ]
    for sha, label, out_db in targets:
        print(f"Building {out_db.name} from pinned commit {sha} ({label})...")
        build_for_ref(args.repo, sha, label, out_db, key_str)
        conn = sqlite3.connect(str(out_db))
        uv = conn.execute("PRAGMA user_version").fetchone()[0]
        tables = conn.execute("SELECT count(*) FROM sqlite_master WHERE type='table'").fetchone()[0]
        conn.close()
        print(
            f"Generated {out_db.name} @ {sha[:12]}: user_version={uv}, tables={tables}, size={out_db.stat().st_size}B"
        )


if __name__ == "__main__":
    main()
