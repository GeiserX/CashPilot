#!/usr/bin/env python3
"""Upgrade a populated CashPilot v3.7.0 database and reopen independent copies with v3.7.0."""

import argparse
import base64
import json
import os
import sqlite3
import subprocess
import sys
import tarfile
from contextlib import closing
from pathlib import Path
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from storage import check as storage

HERE = Path(__file__).resolve().parent
RELEASE = "0d9e6f7616023c47091034f66896b0a0f533d126"


def stage_release(source, home):
    env = {"PATH": os.defpath, "HOME": str(home), "GIT_CONFIG_NOSYSTEM": "1", "GIT_NO_LAZY_FETCH": "1"}
    git = ["git", "--no-replace-objects", "--no-optional-locks", "-C", source]
    head = subprocess.check_output([*git, "rev-parse", "HEAD"], env=env, text=True, timeout=10)
    storage.require(head.strip() == RELEASE, f"expected v3.7.0 checkout at {RELEASE}")
    storage.require(Path(sys.prefix).resolve() == (source / ".venv").resolve(), "use the release .venv interpreter")
    # Index flags and untracked modules can hide working-tree changes from git diff.
    # Import only the pinned tree, while keeping the prepared interpreter.
    archive = home / "release.tar"
    staged = home / "reader"
    staged.mkdir()
    subprocess.run([*git, "archive", "--format=tar", "-o", archive, RELEASE, "app"], env=env, check=True, timeout=30)
    with tarfile.open(archive) as files:
        files.extractall(staged, filter="data")
    return staged


def scratch_root():
    return Path(os.environ.get("TMPDIR") or "/tmp").resolve()


def release(source, path, key, action):
    directory = str(path.parent)
    subprocess.run(
        [sys.executable, "-IB", HERE / "release.py", source, action],
        cwd=directory,
        env={
            "HOME": directory,
            "TMPDIR": directory,
            "CASHPILOT_UPGRADE_SCRATCH": str(scratch_root()),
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
    return expected, target


def claim_ids(source, directory):
    """A bare INTEGER PRIMARY KEY may reuse the highest deleted ID."""
    probe = copy_database(source, directory)
    insert = "INSERT INTO claim_log (slug, at, trigger, result) VALUES ('demo', '2025-01-02', 'manual', 'skip')"
    with closing(sqlite3.connect(probe)) as db, db:
        first = db.execute(insert).lastrowid
        db.execute("DELETE FROM claim_log WHERE id=?", (first,))
        second = db.execute(insert).lastrowid
        return first, second


def run_v4_upgrade(work, reader, original, key, binary, restore_binary):
    """Exercise the real 4.0 upgrade (schema 23 + credential conversion + pre-4.0.0 backup/restore)."""
    v4_dir = work / "v4-upgrade"
    v4_db = copy_database(original, v4_dir)
    plain_val = base64.urlsafe_b64encode(os.urandom(18)).decode("ascii")
    with closing(sqlite3.connect(v4_db)) as db, db:
        db.execute("INSERT OR REPLACE INTO config (key, value) VALUES ('earnapp_token', ?)", (plain_val,))
    v4_before = storage.snapshot(v4_db)

    env = {
        "HOME": str(v4_dir),
        "TMPDIR": str(v4_dir),
        "PATH": os.defpath,
        "CASHPILOT_DATA_DIR": str(v4_dir),
        "CASHPILOT_ENCRYPTION_KEY": key,
    }
    for attempt in (1, 2):
        proc = subprocess.run(
            [binary, "compat", "upgrade", "--data-dir", v4_dir],
            cwd=v4_dir,
            env=env,
            stdin=subprocess.DEVNULL,
            timeout=30,
            check=False,
        )
        storage.require(proc.returncode == 0, f"v4 compat upgrade {attempt} exited {proc.returncode}")

    manifest_path = v4_dir / "backups" / "pre-4.0.0" / "manifest.json"
    storage.require(manifest_path.is_file(), "v4 compat upgrade did not write pre-4.0.0 manifest.json")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    storage.require(manifest.get("version") == 1, "unexpected backup manifest version")
    storage.require("cashpilot.db" in manifest.get("sqlite_files", []), "manifest missing cashpilot.db in sqlite_files")

    with closing(sqlite3.connect(v4_db)) as db:
        storage.require(db.execute("PRAGMA user_version").fetchone() == (23,), "expected schema version 23")
        (converted,) = db.execute("SELECT value FROM config WHERE key='earnapp_token'").fetchone()
        storage.require(converted.startswith("enc:"), "legacy plaintext credential was not converted to enc:")
    print("PASS Rust 4.0 upgrade (schema 23, credential conversion, pre-4.0.0 backup)", flush=True)

    # F10: Keep a real live WAL frame on disk before restore so restore-backup must clear
    # `-wal`/`-shm` sidecars rather than letting the v4 WAL replay on top of the v21 snapshot.
    wal_path = v4_dir / "cashpilot.db-wal"
    shm_path = v4_dir / "cashpilot.db-shm"
    with closing(sqlite3.connect(v4_db)) as db:
        db.execute("PRAGMA journal_mode=WAL")
        db.execute("PRAGMA wal_autocheckpoint=0")
        db.execute("INSERT OR REPLACE INTO config (key, value) VALUES ('v4_only_wal_marker', 'must-not-survive')")
        db.commit()
        storage.require(wal_path.is_file() and wal_path.stat().st_size > 0, "expected live WAL before restore")
        wal_bytes = wal_path.read_bytes()
        shm_bytes = shm_path.read_bytes() if shm_path.is_file() else None
    wal_path.write_bytes(wal_bytes)
    if shm_bytes is not None:
        shm_path.write_bytes(shm_bytes)

    proc = subprocess.run(
        [restore_binary, "restore-backup", "pre-4.0.0"],
        cwd=v4_dir,
        env=env,
        stdin=subprocess.DEVNULL,
        timeout=30,
        check=False,
    )
    storage.require(proc.returncode == 0, f"restore-backup pre-4.0.0 exited {proc.returncode}")
    storage.require(not wal_path.exists(), "restore-backup left cashpilot.db-wal behind")
    restored_snap = storage.snapshot(v4_db)
    storage.require(restored_snap["user_version"] == 21, "restored DB should be v21")
    # The snapshot taken by Rust switches the backup copy to DELETE journal mode (F2),
    # while every table, row, schema object, and user_version must match pre-upgrade state.
    expected_before = dict(v4_before)
    expected_before["journal_mode"] = restored_snap["journal_mode"]
    storage.same(expected_before, restored_snap, "restored v4 backup")
    release(reader, v4_db, key, "reopen")
    print("PASS restore-backup pre-4.0.0 and v3.7.0 reopen", flush=True)


def run(work, source, binary, restore_binary=None):
    reader = stage_release(source, work)
    key = base64.urlsafe_b64encode(os.urandom(32)).decode("ascii")
    original = work / "release" / "cashpilot.db"
    original.parent.mkdir()
    release(reader, original, key, "seed")
    before = storage.snapshot(original)
    storage.require(
        (before["user_version"], before["journal_mode"], before["auto_vacuum"]) == (21, "wal", 2),
        "unexpected v3.7.0 database settings",
    )
    backup = copy_database(original, work / "backup")
    storage.same(before, storage.snapshot(backup), "pre-upgrade backup")
    print("PASS v3.7.0 initialization, synthetic reads and SQLite backup", flush=True)

    try:
        target_db, expected = expected_upgrade(original, before, work / "expected")
        target_ids = claim_ids(target_db, work / "target-ids")
        storage.require(target_ids == (1, 2), "unexpected target claim_log allocation")
        migrated = copy_database(original, work / "candidate")
        for attempt in (1, 2):
            result = storage.candidate(binary, migrated)
            storage.require(result == 0, f"migration {attempt} exited {result}")
            storage.same(expected, storage.snapshot(migrated), f"migration {attempt}")
            actual_ids = claim_ids(migrated, work / f"candidate-ids-{attempt}")
            storage.require(actual_ids == target_ids, f"migration {attempt} changed claim_log ID allocation")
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
        release(reader, fallback, key, "reopen")
        storage.same(populated, storage.snapshot(fallback), "v3.7.0 reopen after Rust")
        print("PASS v3.7.0 reopen of upgraded copy", flush=True)

        run_v4_upgrade(work, reader, original, key, binary, restore_binary)
    finally:
        restored = copy_database(backup, work / "restored")
        storage.same(before, storage.snapshot(restored), "restored backup")
        release(reader, restored, key, "reopen")
        storage.same(before, storage.snapshot(restored), "v3.7.0 reopen after restore")
        storage.same(before, storage.snapshot(original), "untouched release database")
        print("PASS independent recovery from pre-upgrade backup", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="clean v3.7.0 Git checkout")
    parser.add_argument("--candidate", required=True, type=Path, help="cashpilot-store-server executable")
    parser.add_argument(
        "--restore-candidate",
        required=True,
        type=Path,
        help="cashpilot-server executable for restore-backup",
    )
    args = parser.parse_args()
    os.umask(0o077)
    restore_bin = args.restore_candidate.resolve(strict=True)
    with TemporaryDirectory(prefix="cashpilot-upgrade-", dir=str(scratch_root())) as tmp:
        run(Path(tmp), args.source.resolve(strict=True), args.candidate.resolve(strict=True), restore_bin)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, sqlite3.Error, subprocess.SubprocessError) as error:
        sys.exit(f"FAIL server upgrade: {error}")
