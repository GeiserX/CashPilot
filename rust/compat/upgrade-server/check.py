#!/usr/bin/env python3
"""Upgrade a populated CashPilot v3.7.0 database and reopen independent copies with v3.7.0."""

import argparse
import base64
import os
import sqlite3
import subprocess
import sys
from contextlib import closing
from pathlib import Path
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from storage import check as storage

HERE = Path(__file__).resolve().parent
RELEASE = "0d9e6f7616023c47091034f66896b0a0f533d126"


def verify_checkout(source, home):
    env = {"PATH": os.defpath, "HOME": str(home), "GIT_CONFIG_NOSYSTEM": "1", "GIT_NO_LAZY_FETCH": "1"}
    git = ["git", "--no-optional-locks", "-C", source]
    head = subprocess.check_output([*git, "rev-parse", "HEAD"], env=env, text=True, timeout=10)
    storage.require(head.strip() == RELEASE, f"expected v3.7.0 checkout at {RELEASE}")
    subprocess.run(
        [*git, "diff", "--quiet", "HEAD", "--", "app", "pyproject.toml", "uv.lock"], env=env, check=True, timeout=10
    )
    storage.require(Path(sys.prefix).resolve() == (source / ".venv").resolve(), "use the release .venv interpreter")


def release(source, path, key, action):
    directory = str(path.parent)
    subprocess.run(
        [sys.executable, "-IB", HERE / "release.py", source, action],
        cwd=directory,
        env={
            "HOME": directory,
            "TMPDIR": directory,
            "PATH": os.defpath,
            "CASHPILOT_DATA_DIR": directory,
            "CASHPILOT_ENCRYPTION_KEY": key,
            "DOCKER_HOST": f"unix://{directory}/absent.sock",
        },
        stdin=subprocess.DEVNULL,
        timeout=30,
        check=True,
    )


def copy_database(source, directory):
    """Capture committed WAL frames too. Never open a missing source with CREATE."""
    storage.require(source.is_file() and not source.is_symlink(), "missing backup source")
    directory.mkdir()
    dest = directory / "cashpilot.db"
    with (
        closing(sqlite3.connect(source.as_uri() + "?mode=ro", uri=True)) as reader,
        closing(sqlite3.connect(dest)) as writer,
    ):
        reader.backup(writer)
    return dest


def expected_upgrade(original, before, directory):
    # Both versions stamp 21. Require the specific schema delta independently of the candidate.
    expected = copy_database(original, directory)
    additions = {"claim_state", "claim_log", "idx_claim_log_slug_at"}
    old = {name for _, name, _ in before["objects"]}
    storage.require(old.isdisjoint(additions), "release already has claim objects")
    with closing(sqlite3.connect(expected)) as db:
        db.executescript(storage.fixture("server.sql"))
    target = storage.snapshot(expected)
    names = {name for _, name, _ in target["objects"]}
    storage.require(names - old == additions | {"sqlite_autoindex_claim_state_1"}, "unexpected schema additions")
    storage.require(old <= names, "target fixture removed release objects")
    for key, value in before.items():
        if key != "objects":
            storage.require(target.get(key) == value, f"target fixture changed {key}")
    return target


def run(work, source, binary):
    verify_checkout(source, work)
    key = base64.urlsafe_b64encode(os.urandom(32)).decode("ascii")
    original = work / "release" / "cashpilot.db"
    original.parent.mkdir()
    release(source, original, key, "seed")
    before = storage.snapshot(original)
    storage.require(
        (before["user_version"], before["journal_mode"], before["auto_vacuum"]) == (21, "wal", 2),
        "unexpected v3.7.0 database settings",
    )
    backup = copy_database(original, work / "backup")
    storage.same(before, storage.snapshot(backup), "pre-upgrade backup")
    print("PASS v3.7.0 initialization, synthetic reads and SQLite backup", flush=True)

    try:
        expected = expected_upgrade(original, before, work / "expected")
        migrated = copy_database(original, work / "candidate")
        for attempt in (1, 2):
            result = storage.candidate(binary, migrated)
            storage.require(result == 0, f"migration {attempt} exited {result}")
            storage.same(expected, storage.snapshot(migrated), f"migration {attempt}")
            print(f"PASS Rust migration {attempt} including schema and every row", flush=True)

        fallback = copy_database(migrated, work / "fallback")
        storage.rollback_probe(fallback)
        storage.same(expected, storage.snapshot(fallback), "constraint and rollback probe")
        # The old reader must also leave data in tables it has never seen intact.
        with closing(sqlite3.connect(fallback)) as db:
            db.executescript("""
                INSERT INTO claim_state (slug, status_amount) VALUES ('demo', 0.125);
                INSERT INTO claim_log (slug, at, trigger, result) VALUES ('demo', '2025-01-02', 'manual', 'skip');
            """)
        populated = storage.snapshot(fallback)
        release(source, fallback, key, "reopen")
        storage.same(populated, storage.snapshot(fallback), "v3.7.0 reopen after Rust")
        print("PASS v3.7.0 reopen of upgraded copy", flush=True)
    finally:
        restored = copy_database(backup, work / "restored")
        storage.same(before, storage.snapshot(restored), "restored backup")
        release(source, restored, key, "reopen")
        storage.same(before, storage.snapshot(restored), "v3.7.0 reopen after restore")
        storage.same(before, storage.snapshot(original), "untouched release database")
        print("PASS independent recovery from pre-upgrade backup", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="clean v3.7.0 Git checkout")
    parser.add_argument("--candidate", required=True, type=Path, help="cashpilot-store-server executable")
    args = parser.parse_args()
    os.umask(0o077)
    with TemporaryDirectory(prefix="cashpilot-upgrade-", dir="/tmp") as tmp:
        run(Path(tmp), args.source.resolve(strict=True), args.candidate.resolve(strict=True))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, sqlite3.Error, subprocess.SubprocessError) as error:
        sys.exit(f"FAIL server upgrade: {error}")
