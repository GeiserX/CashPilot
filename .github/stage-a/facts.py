"""Runs INSIDE the 3.x image (it has Python and cryptography): describe a data folder without showing it.

Prints JSON: for each table the row count and one keyed hash per row. A cell that holds an encrypted
value is decrypted first, so the hash proves the PLAINTEXT stayed the same. The hash key comes from
the caller and is new for each run. No value, name or address is printed.
"""

import hashlib
import hmac
import json
import os
import sqlite3
import sys

from cryptography.fernet import Fernet, InvalidToken

data, key = sys.argv[1], os.environ["FACTS_KEY"].encode()
only = json.loads(os.environ.get("FACTS_COLUMNS") or "null")
with open(os.path.join(data, ".fernet_key"), "rb") as fh:
    fernet = Fernet(fh.read().strip())
db = sqlite3.connect(f"file:{data}/cashpilot.db?mode=ro", uri=True)
out = {"integrity": db.execute("PRAGMA integrity_check").fetchone()[0], "user_version": db.execute("PRAGMA user_version").fetchone()[0], "tables": {}, "encrypted": 0, "unreadable": 0}
names = [r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
for name in names:
    have = [r[1] for r in db.execute(f'PRAGMA table_info("{name}")')]
    # After the upgrade a table can have more columns: compare the ones 3.x had.
    columns = only.get(name, have) if only else have
    missing = [c for c in columns if c not in have]
    rows, by_column = [], []
    for row in db.execute("SELECT {} FROM \"{}\"".format(", ".join(f'"{c}"' for c in columns if c in have), name)):
        cells = []
        for value in row:
            if isinstance(value, bytes):
                value = "bytes:" + value.hex()
            if isinstance(value, str) and value.startswith("enc:"):
                out["encrypted"] += 1
                try:
                    value = "plain:" + fernet.decrypt(value[4:].encode()).decode()
                except InvalidToken:
                    out["unreadable"] += 1
            cells.append(value)
        by_column.append([hmac.new(key, json.dumps(c).encode(), hashlib.sha256).hexdigest()[:12] for c in cells])
        rows.append([str(row[0]) if name == "config" and str(row[0]).startswith("_") else "", hmac.new(key, json.dumps(cells).encode(), hashlib.sha256).hexdigest()[:24]])
    out["tables"][name] = {"columns": columns, "missing": missing, "rows": rows, "cells": [list(c) for c in zip(*by_column)] or [[] for _ in columns]}
json.dump(out, sys.stdout)
