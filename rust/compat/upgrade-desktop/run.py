#!/usr/bin/env python3
"""Offline, synthetic Desktop v2.3.0 -> Rust store upgrade on Linux."""

import argparse
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
from contextlib import closing
from pathlib import Path

HERE = Path(__file__).resolve().parent
RUST = HERE.parents[1]
RELEASE = "0d0c3c0205666faabbffbce9bb091fdaf1e8e680"
DATABASE = "cashpilot-desktop.db"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def count_go_package_refs(code: bytes, package: str) -> int:
    """Count real Go selector references like `config.` outside comments and literals."""
    text = code.decode("utf-8")
    out = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if ch == "/" and nxt == "/":
            i += 2
            while i < n and text[i] != "\n":
                i += 1
            out.append(" ")
        elif ch == "/" and nxt == "*":
            i += 2
            while i + 1 < n and not (text[i] == "*" and text[i + 1] == "/"):
                i += 1
            i = min(i + 2, n)
            out.append(" ")
        elif ch == "`":
            i += 1
            while i < n and text[i] != "`":
                i += 1
            i = min(i + 1, n)
            out.append(" ")
        elif ch in ('"', "'"):
            quote = ch
            i += 1
            while i < n and text[i] != quote:
                if text[i] == "\\" and i + 1 < n:
                    i += 2
                else:
                    i += 1
            i = min(i + 1, n)
            out.append(" ")
        else:
            out.append(ch)
            i += 1
    stripped = "".join(out)
    return len(re.findall(rf"(?<![A-Za-z0-9_]){re.escape(package)}\.", stripped))


def build_fixture(repo, root):
    # Never use the working tree or resolve a moving tag. Extract committed files
    # into a private directory, including the release's module and checksum files.
    source = root / "release"
    source.mkdir()
    archive = root / "release.tar"
    subprocess.run(
        ["git", "-C", repo, "archive", "--format=tar", "-o", archive, RELEASE],
        env=dict(os.environ, GIT_NO_LAZY_FETCH="1", GIT_NO_REPLACE_OBJECTS="1"),
        check=True,
    )
    with tarfile.open(archive) as files:
        files.extractall(source, filter="data")

    # Replace the key provider import only. Guard against silently missing the seam.
    original = source / "internal/store/store.go"
    code = original.read_bytes()
    provider = b'"github.com/GeiserX/CashPilot-Desktop/internal/config"'
    require(
        code.count(provider) == 1 and count_go_package_refs(code, "config") == 1,
        "unexpected release key provider",
    )
    overlaid = root / "store.go"
    overlaid.write_bytes(
        code.replace(
            provider,
            b'config "github.com/GeiserX/CashPilot-Desktop/internal/compatkey"',
        )
    )
    overlay = root / "overlay.json"
    overlay.write_text(json.dumps({"Replace": {str(original): str(overlaid)}}))
    shutil.copytree(HERE / "compatkey", source / "internal/compatkey")
    (source / "compatfixture").mkdir()
    shutil.copyfile(HERE / "fixture.go", source / "compatfixture/main.go")

    env = dict(
        os.environ,
        GOWORK="off",
        GOFLAGS="",
        GOTOOLCHAIN="local",
        GOPROXY="off",
        GONOPROXY="none",
        GOVCS="*:off",
    )
    binary = root / "fixture"
    for args in (
        ["version"],
        ["list", "-mod=readonly", "-m", "modernc.org/sqlite"],
        [
            "build",
            "-mod=readonly",
            "-buildvcs=false",
            "-overlay",
            overlay,
            "-o",
            binary,
            "./compatfixture",
        ],
    ):
        subprocess.run(["go", *args], env=env, cwd=source, check=True)
    return binary


def snapshot(path):
    # Both implementations must close and checkpoint before any file copy.
    require(path.is_file() and path.stat().st_size, "missing database")
    for suffix in ("-wal", "-journal"):
        require(
            not path.with_name(DATABASE + suffix).exists(),
            "unexpected journal after close",
        )
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro&immutable=1", uri=True)) as db:
        require(
            db.execute("PRAGMA integrity_check").fetchall() == [("ok",)],
            "integrity check failed",
        )
        require(
            not db.execute("PRAGMA foreign_key_check").fetchall(),
            "foreign key check failed",
        )
        for field in ("application_id", "user_version"):
            require(db.execute(f"PRAGMA {field}").fetchone() == (0,), f"unexpected {field}")
        schema = db.execute("SELECT type,name,sql FROM sqlite_schema ORDER BY type,name").fetchall()
        db.row_factory = sqlite3.Row
        tables = {}
        for kind, name, _ in schema:
            if kind == "table":
                require(re.fullmatch(r"[a-z_]+", name), f"unexpected table {name}")
                tables[name] = [
                    dict(row) for row in db.execute(f'SELECT rowid AS _rowid, * FROM "{name}" ORDER BY rowid')
                ]
        copy_columns = {row["name"] for row in db.execute("PRAGMA table_xinfo(proxied_copies)")}
        return schema, tables, copy_columns


def check_upgrade(before, after):
    old_schema, old, _ = before
    schema, tables, copy_columns = after
    for kind, name, sql in old_schema:
        if kind == "index":
            require((kind, name, sql) in schema, f"changed release index {name}")
    for table, rows in old.items():
        current = tables[table]
        require(len(rows) == len(current), f"row count changed in {table}")
        for prior, now in zip(rows, current, strict=True):
            for column, value in prior.items():
                require(
                    type(value) is type(now[column]) and value == now[column],
                    f"changed {table}.{column} at row {prior['_rowid']}",
                )

    require(
        len(old["earnings"]) == 2 and len(old["runtime_events"]) == 4,
        "incomplete release history",
    )
    require(
        "generation" not in old["deployments"][0]
        and "fx_rate_usd" not in old["earnings"][0]
        and "removed_services" not in old,
        "unexpected baseline schema",
    )
    require(
        re.fullmatch("[0-9a-f]{16}", tables["deployments"][0]["generation"]),
        "missing generation backfill",
    )
    require(
        all(row["fx_rate_usd"] is None for row in tables["earnings"]),
        "historical FX rate should remain unknown",
    )
    require(
        [(row["slug"], row["removed_at"]) for row in tables["removed_services"]]
        == [("gone", old["runtime_events"][0]["created_at"])],
        "incorrect removal seed",
    )
    for name in ("earnings_currency_cutoffs", "securevm_sweeps", "securevm_placements"):
        require(tables[name] == [], f"unexpected rows in {name}")
    for column in ("tripped", "stopped_by_owner"):
        require(
            column in copy_columns,
            f"missing proxied_copies.{column}",
        )


def exercise(root, fixture):
    # The Go helper only sees an isolated home and a private working directory.
    env = {"HOME": str(root), "TMPDIR": str(root), "TZ": "UTC"}

    def reopen(path, expected):
        with tempfile.TemporaryDirectory(dir=root) as copy:
            target = Path(copy) / "data" / DATABASE
            target.parent.mkdir()
            shutil.copyfile(path, target)
            subprocess.run([fixture, "verify"], cwd=copy, env=env, check=True)
            require(snapshot(target) == expected, "Go reopen changed schema or rows")

    print("Seeding and closing the released Go store", flush=True)
    subprocess.run([fixture, "seed"], cwd=root, env=env, check=True)
    path = root / "data" / DATABASE
    baseline = snapshot(path)
    ciphertext = baseline[1]["credentials"][0]["value"]
    require(ciphertext and "fixture-only" not in ciphertext, "missing synthetic ciphertext")
    backup = root / "backup.db"
    shutil.copyfile(path, backup)
    original = path.read_bytes()
    require(backup.read_bytes() == original, "backup mismatch")

    try:
        for attempt in (1, 2):
            print(f"Rust migration {attempt} and Go reopen on a copy", flush=True)
            result = subprocess.run(
                [
                    "cargo",
                    "run",
                    "--quiet",
                    "--frozen",
                    "-p",
                    "cashpilot-store-desktop",
                    "--example",
                    "compat_upgrade",
                ],
                input=path.read_bytes(),
                stdout=subprocess.PIPE,
                cwd=RUST,
                check=True,
            )
            path.write_bytes(result.stdout)
            upgraded = snapshot(path)
            check_upgrade(baseline, upgraded)
            if attempt == 1:
                first = upgraded
            else:
                require(upgraded == first, "second Rust migration changed schema or rows")
            reopen(path, upgraded)
    finally:
        print("Restoring the pre-upgrade backup and reopening with Go", flush=True)
        require(backup.read_bytes() == original, "backup changed during upgrade")
        shutil.copyfile(backup, path)
        require(
            path.read_bytes() == original and snapshot(path) == baseline,
            "restore mismatch",
        )
        reopen(path, baseline)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("desktop", type=Path, help="local Desktop Git checkout containing v2.3.0")
    args = parser.parse_args()
    require(sys.platform == "linux", "run this harness on hosted Linux")
    print(
        f"Desktop v2.3.0 {RELEASE}, Python {sys.version.split()[0]}, SQLite {sqlite3.sqlite_version}",
        flush=True,
    )
    for tool in ("git", "cargo", "rustc"):
        subprocess.run([tool, "--version"], check=True)
    with tempfile.TemporaryDirectory(prefix="desktop-upgrade-") as temp:
        root = Path(temp).resolve()
        exercise(root, build_fixture(args.desktop.resolve(), root))
    print("Desktop v2.3.0 upgrade, repeat migration, Go reopen and recovery passed")


if __name__ == "__main__":
    main()
