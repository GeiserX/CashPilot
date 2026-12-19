#!/usr/bin/env python3
"""Generate the real Go Desktop 2.4.0 (25918aaf) SQLite fixture offline.

Usage:
    python3 generate.py /path/to/CashPilot-Desktop

Extracts only `go.mod`, `go.sum` and `internal/` at pinned commit
25918aafceb41cc288887eff348ba5c99922fd7f into a temporary directory, replaces
the OS keyring import in `internal/store/store.go` with a deterministic
all-zero 32-byte test provider (so no host keyring is touched), builds and runs
a small Go program that calls the real Go `store.Open` / `store.Close`, seeds
two account-specific obligation clocks in `obligation_anchors` plus a late
Secure VM sweep in `securevm_sweeps`, and writes `cashpilot-desktop.db` next
to this script.
"""

from __future__ import annotations

import argparse
import io
import os
import shutil
import sqlite3
import subprocess
import tarfile
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
PINNED_GO_COMMIT = "25918aafceb41cc288887eff348ba5c99922fd7f"
DATABASE = "cashpilot-desktop.db"

PROVIDER_GO = """package compatprovider

func MasterKey(string) ([]byte, error) {
	return make([]byte, 32), nil
}
"""

SEED_GO = """package main

import (
	"fmt"
	"log"
	"os"
	"time"

	"github.com/GeiserX/CashPilot-Desktop/internal/store"
)

func main() {
	if len(os.Args) != 2 {
		log.Fatal("usage: gen240 <data-dir>")
	}
	s, err := store.Open(os.Args[1])
	if err != nil {
		log.Fatalf("store.Open: %v", err)
	}
	if err := s.SaveServiceDetail("alpha-service", `{"nodes":[{"name":"synthetic","amount":0.25}]}`); err != nil {
		log.Fatalf("SaveServiceDetail: %v", err)
	}
	if err := s.SetObligationAccountAnchor("alpha-service", "monthly-checkin", "acct-alpha", "2026-01-10", false); err != nil {
		log.Fatalf("SetObligationAccountAnchor acct-alpha: %v", err)
	}
	if err := s.SetObligationAccountAnchor("alpha-service", "monthly-checkin", "acct-beta", "2026-02-14", true); err != nil {
		log.Fatalf("SetObligationAccountAnchor acct-beta: %v", err)
	}
	if err := s.RecordSecureVMSweep(store.SecureVMSweep{
		InstallID: "install-240-fixture",
		SweptAt:   time.Unix(1767225600, 0).UTC(),
		Removed:   []string{"legacy-copy"},
		Done:      true,
		Late:      []string{"late-earner"},
	}); err != nil {
		log.Fatalf("RecordSecureVMSweep: %v", err)
	}
	if err := s.Close(); err != nil {
		log.Fatalf("store.Close: %v", err)
	}
	fmt.Println("Generated Go 2.4.0 fixture cleanly")
}
"""


def git_cmd(repo: Path, *args: str) -> list[str]:
    """Build a Git invocation pinned to real objects (never local replace refs)."""
    return ["git", "--no-replace-objects", "--no-optional-locks", "-C", str(repo), *args]


def atomic_copyfile(src: Path, dst: Path) -> None:
    """Copy src into a temp file in dst.parent, then atomically replace dst on success."""
    dst.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{dst.name}.", suffix=".tmp", dir=dst.parent)
    tmp_path = Path(tmp_name)
    try:
        with open(src, "rb") as f_in, os.fdopen(fd, "wb") as f_out:
            shutil.copyfileobj(f_in, f_out)
            f_out.flush()
            os.fsync(f_out.fileno())
        os.replace(tmp_path, dst)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("desktop_repo", type=Path, help="Local CashPilot-Desktop checkout containing 25918aaf")
    parser.add_argument(
        "--output",
        type=Path,
        default=HERE / DATABASE,
        help="Destination path for cashpilot-desktop.db",
    )
    parser.add_argument("--dump-schema", action="store_true", help="Print full sqlite_master after generation")
    args = parser.parse_args()

    repo = args.desktop_repo.resolve()
    sha = subprocess.check_output(
        git_cmd(repo, "rev-parse", "--verify", f"{PINNED_GO_COMMIT}^{{commit}}"),
        text=True,
    ).strip()
    if sha != PINNED_GO_COMMIT:
        raise RuntimeError(f"expected {PINNED_GO_COMMIT}, got {sha}")

    with tempfile.TemporaryDirectory(prefix="gen-desktop-240-", dir=os.environ.get("TMPDIR")) as tmp:
        root = Path(tmp).resolve()
        raw = subprocess.check_output(git_cmd(repo, "archive", "--format=tar", sha, "go.mod", "go.sum", "internal"))
        with tarfile.open(fileobj=io.BytesIO(raw)) as tf:
            tf.extractall(root, filter="data")

        store_go = root / "internal/store/store.go"
        code = store_go.read_text(encoding="utf-8")
        old_imp = '"github.com/GeiserX/CashPilot-Desktop/internal/config"'
        if code.count(old_imp) != 1 or code.count("config.MasterKey(") != 1:
            raise RuntimeError("unexpected config.MasterKey seam in internal/store/store.go")

        provider_dir = root / "internal/compatprovider"
        provider_dir.mkdir()
        (provider_dir / "provider.go").write_text(PROVIDER_GO, encoding="utf-8")
        store_go.write_text(
            code.replace(old_imp, 'config "github.com/GeiserX/CashPilot-Desktop/internal/compatprovider"'),
            encoding="utf-8",
        )

        gen_dir = root / "gen240"
        gen_dir.mkdir()
        (gen_dir / "main.go").write_text(SEED_GO, encoding="utf-8")

        env = dict(
            os.environ,
            GOWORK="off",
            GOFLAGS="",
            GOTOOLCHAIN="local",
            GOPROXY="off",
            GONOPROXY="none",
            GOVCS="*:off",
            CGO_ENABLED="0",
            GOMAXPROCS="2",
        )
        exe = root / "gen240-bin"
        subprocess.run(
            [
                "go",
                "build",
                "-v",
                "-p",
                "2",
                "-mod=readonly",
                "-buildvcs=false",
                "-ldflags=-w",
                "-o",
                str(exe),
                "./gen240",
            ],
            cwd=root,
            env=env,
            check=True,
        )
        symbols = subprocess.check_output(["go", "tool", "nm", str(exe)], cwd=root)
        if b"internal/config.MasterKey" in symbols:
            raise RuntimeError("unexpected OS keyring symbol linked into fixture generator")

        data_dir = root / "data"
        data_dir.mkdir()
        subprocess.run([str(exe), str(data_dir)], check=True)

        db_path = data_dir / DATABASE
        for suffix in ("-wal", "-shm", "-journal"):
            if (data_dir / f"{DATABASE}{suffix}").exists():
                raise RuntimeError(f"unexpected SQLite sidecar {DATABASE}{suffix} after Close()")

        # L7: Pin the three wall-clock datetime('now') timestamps so regenerating
        # the fixture is byte-for-byte deterministic across runs.
        pin_conn = sqlite3.connect(db_path)
        try:
            pin_conn.execute("PRAGMA journal_mode=DELETE")
            pin_conn.execute("UPDATE obligation_anchors SET updated_at = '2026-01-01 00:00:00'")
            pin_conn.execute("UPDATE service_details SET updated_at = '2026-01-01 00:00:00'")
            pin_conn.commit()
            pin_conn.execute("VACUUM")
        finally:
            pin_conn.close()
        for suffix in ("-wal", "-shm", "-journal"):
            if (data_dir / f"{DATABASE}{suffix}").exists():
                raise RuntimeError(f"unexpected SQLite sidecar {DATABASE}{suffix} after pinning timestamps")

        conn = sqlite3.connect(db_path.as_uri() + "?mode=ro&immutable=1", uri=True)
        try:
            if conn.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
                raise RuntimeError("integrity_check failed")
            if conn.execute("PRAGMA foreign_key_check").fetchall():
                raise RuntimeError("foreign_key_check failed")
            anchors = conn.execute(
                "SELECT slug, rule, account_id, anchor_at, anchor_censored FROM obligation_anchors ORDER BY account_id"
            ).fetchall()
            if anchors != [
                ("alpha-service", "monthly-checkin", "acct-alpha", "2026-01-10", 0),
                ("alpha-service", "monthly-checkin", "acct-beta", "2026-02-14", 1),
            ]:
                raise RuntimeError(f"unexpected obligation_anchors rows: {anchors}")
            sweeps = conn.execute("SELECT install_id, done, late FROM securevm_sweeps ORDER BY install_id").fetchall()
            if sweeps != [("install-240-fixture", 1, '["late-earner"]')]:
                raise RuntimeError(f"unexpected securevm_sweeps rows: {sweeps}")
            if args.dump_schema:
                rows = conn.execute(
                    "SELECT type, name, tbl_name, sql FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*' ORDER BY type, name"
                ).fetchall()
                print(f"TOTAL OBJECTS: {len(rows)}")
                for kind, name, _tbl, sql in rows:
                    print(f"{kind:6} | {name:32} | {' '.join(sql.split())}")
        finally:
            conn.close()

        atomic_copyfile(db_path, args.output)
        print(f"Wrote {args.output} ({args.output.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
