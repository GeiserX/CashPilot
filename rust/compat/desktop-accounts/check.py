"""Compare the pinned Desktop store and Rust on independent synthetic SQLite copies."""

import argparse
import json
import os
import shutil
import sqlite3
import subprocess
from contextlib import closing
from datetime import UTC, datetime
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

PIN = "968759f19db9b2c45f8f99561a05dea6d0df57ad"
DIGEST = "0e5978f01280a8275530f403e81a4a0c97f81f324c9f21d7256ca8c0d3c068b3"
PACKAGES = ("store", "config", "filelock", "miners", "statebackup", "linuxvm/allow", "engineid")
NOW = datetime(2025, 3, 1, 12, 0, tzinfo=UTC)
PRIMARY = ("server", "desktop")


def equal(label, actual, expected):
    if actual != expected:
        raise SystemExit(f"{label}: expected {expected!r}, got {actual!r}")


def build_reference(source, root):
    # Compile only verified inputs. Exclude the checkout's TestMain and all
    # original tests, including those that exercise the OS keyring.
    module = root / "module"
    paths = ["go.mod", "go.sum"] + sorted(
        path.relative_to(source).as_posix()
        for package in PACKAGES
        for path in (source / "internal" / package).glob("*.go")
        if not path.name.endswith("_test.go")
    )
    digest = sha256()
    for name in paths:
        data = (source / name).read_bytes()
        digest.update(name.encode() + b"\0")
        digest.update(sha256(data).digest())
        dest = module / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
    equal(f"Desktop source and modules at {PIN}", digest.hexdigest(), DIGEST)

    store = module / "internal/store"
    original = store / "account_import.go"
    code = original.read_text()
    equal("SQLite clock occurrences", code.count("date('now', ?)"), 1)
    frozen = root / "account_import.go"
    frozen.write_text(code.replace("date('now', ?)", f"date('{NOW.isoformat()}', ?)"))
    overlay = root / "overlay.json"
    replacements = {
        str(original): str(frozen),
        str(store / "reference_test.go"): str(Path(__file__).resolve().with_name("reference_test.go")),
    }
    overlay.write_text(json.dumps({"Replace": replacements}))

    gopath = os.environ.get("GOPATH", str(Path.home() / "go")).split(os.pathsep)[0]
    cache = os.environ.get("GOMODCACHE", str(Path(gopath) / "pkg/mod"))
    binary = root / "store.test"
    subprocess.run(
        ["go", "test", "-c", "-mod=readonly", "-vet=off", "-overlay", overlay, "-o", binary, "./internal/store"],
        cwd=module,
        env={
            "PATH": os.environ["PATH"],
            "HOME": str(root),
            "TMPDIR": str(root),
            "GOMODCACHE": cache,
            "GOCACHE": str(root / "build-cache"),
            "GOENV": "off",
            "GOWORK": "off",
            "GOTOOLCHAIN": "local",
            "CGO_ENABLED": "0",
            "GOPROXY": "off",
            "GOSUMDB": "off",
            "GOVCS": "*:off",
        },
        stdin=subprocess.DEVNULL,
        check=True,
        timeout=300,
    )
    return binary


def run(command, work):
    result = subprocess.run(
        command,
        cwd=work,
        env={"HOME": str(work), "TMPDIR": str(work)},
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        check=False,  # Include the Go test's stdout in the failure below.
        timeout=30,
    )
    if result.returncode:
        raise SystemExit(f"{command} exited {result.returncode}: {result.stdout.decode(errors='replace')}")
    return result.stdout


def snapshot(path):
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        readings = db.execute(
            """SELECT id,platform,account_id,created_at,balance,currency,pool_address_hash,
                      fx_rate_usd,error,error_kind FROM earnings ORDER BY id"""
        ).fetchall()
        imports = db.execute("SELECT target,client,through_id FROM earnings_imports ORDER BY 1,2").fetchall()
        accounts = db.execute("SELECT platform,lookup,account_id FROM earnings_accounts ORDER BY 1,2").fetchall()
    return readings, imports, accounts


class Replay:
    def __init__(self, root, reference, candidate):
        self.reference = [reference, "-test.run=^TestDesktopAccountReplay$", "--"]
        self.candidate = candidate
        self.go = root / "reference"
        self.rust = root / "rust"
        self.go.mkdir()
        self.rust.mkdir()
        self.paths = [work / "fixture.db" for work in (self.go, self.rust)]
        self.readings = [(1, "honeygain", "", "2025-03-01T00:00:00Z", 99, "USD", "", None, "", "")]
        self.checkpoints = {}
        self.invoke("legacy")
        # Copy only a closed, checkpointed database.
        equal("legacy files", list(self.go.glob("fixture.db*")), [self.paths[0]])
        shutil.copyfile(*self.paths)
        self.step("upgrade")

    def invoke(self, *args, work=None):
        output = run([*self.reference, *args], self.go if work is None else work)
        if not output.endswith(b"PASS\n"):
            raise SystemExit(f"Go {args} did not report success")
        return output.removesuffix(b"PASS\n")

    def step(self, *args):
        expected = self.invoke(*args)
        clock = [str(int(NOW.timestamp()))] if args[0] == "pending" else []
        actual = run([self.candidate, *args, *clock], self.rust)
        imports = sorted((*pair, through) for pair, through in self.checkpoints.items())
        for path in self.paths:
            equal(f"{path.parent.name} persisted data after {args}", snapshot(path), (self.readings, imports, []))
        if args[0] == "pending":
            batch = json.loads(expected)
            equal(f"Rust vs Go {args}", json.loads(actual), batch)
            return batch

    def add(self, *rows):
        for path in self.paths:
            with closing(sqlite3.connect(path)) as db, db:
                db.executemany(
                    """INSERT INTO earnings(id,platform,account_id,created_at,balance,currency,
                                            pool_address_hash,fx_rate_usd,error,error_kind)
                       VALUES(?,?,?,?,?,?,?,?,?,?)""",
                    rows,
                )
        self.readings.extend(rows)

    def pending(self, label, through, balances, pair=PRIMARY, days=1):
        batch = self.step("pending", *pair, str(days))
        equal(label, (batch["through"], [row["Balance"] for row in batch["rows"]]), (through, balances))
        print(f"{label} matched through {through}, {len(balances)} closes", flush=True)
        return batch["through"]

    def confirm(self, through, pair=PRIMARY):
        self.checkpoints[pair] = max(self.checkpoints.get(pair, 0), through)
        self.step("confirm", *pair, str(through))

    def store_round_trip(self):
        # Go and Rust take turns on one file. Never copy or reconstruct its schema.
        path = self.rust / "cashpilot-desktop.db"
        equal("no existing Desktop file or journals", list(self.rust.glob(path.name + "*")), [])
        self.invoke("store-seed", work=self.rust)
        readings = [
            (1, "honeygain", "", "2025-03-01T00:00:00Z", 99, "USD", "", None, "", ""),
            (2, "grass", "go", "2025-03-01T10:00:00Z", 5, "USD", "", None, "", ""),
        ]
        other = ("server", "other")
        imports = [(*PRIMARY, 2), (*other, 1)]
        equal("Go Desktop seed", snapshot(path), (readings, imports, []))

        run([self.candidate, "store-add"], self.rust)
        readings.append((3, "honeygain", "rust", "2025-03-01T11:00:00Z", 7.5, "EUR", "pool-rust", 1.25, "", ""))
        equal("Desktop store write", snapshot(path), (readings, imports, []))

        for pair, balances in ((PRIMARY, [7.5]), (other, [5, 7.5])):
            args = ["store-pending", *pair, "1"]
            batch = json.loads(run([self.candidate, *args, str(int(NOW.timestamp()))], self.rust))
            equal(f"Desktop store reopen {pair}", snapshot(path), (readings, imports, []))
            closes = [row["Balance"] for row in batch["rows"]]
            equal(f"Desktop closes {pair}", (batch["through"], closes), (3, balances))
            go = json.loads(self.invoke(*args, work=self.rust))
            equal(f"Go readback {pair}", go, batch)
            equal(f"after Go readback {pair}", snapshot(path), (readings, imports, []))
        print("Go Desktop file matched after Rust write, reopen and Go readback", flush=True)


def exercise(replay):
    replay.pending("legacy row only", 1, [])
    today = "2025-03-01T10:00:00Z"
    # Explicit IDs make the distinction between insertion and timestamp order
    # observable. The two honeygain accounts sort in reverse account ID order.
    replay.add(
        (2, "grass", "g", "2025-02-27T23:59:59Z", 2, "USD", "", None, "", ""),
        (3, "grass", "g", "2025-02-28T00:00:00Z", 3, "USD", "", 1, "", ""),
        (4, "repocket", "r", "2025-03-01T00:30:00+01:00", 4, "USD", "", 0, "", ""),
        (5, "honeygain", "a", today, 5, "USD", "old", 1, "", ""),
        (6, "honeygain", "z", today, 0, "USD", "", None, "", ""),
        (7, "repocket", "r", today, 7, "USD", "", -1, "", ""),
        (8, "honeygain", "a", "2025-03-01T01:00:00Z", 8.5, "EUR", "pool-a", 1.25, "", ""),
        (9, "honeygain", "a", today, 900, "USD", "", None, "unavailable", "unread"),
        (10, "grass", "g", today, 1000, "USD", "", None, "offline", ""),
        (11, "repocket", "", today, 11, "USD", "", 1, "", ""),
    )
    replay.pending("same UTC day", 11, [0, 8.5, 7], days=0)
    replay.pending("inclusive cutoff and ordered closes", 11, [3, 4, 0, 8.5, 7])
    first = replay.pending("retry before acknowledgment", 11, [3, 4, 0, 8.5, 7])

    # Another connection commits after the heartbeat read, before its ACK.
    replay.add(
        (12, "honeygain", "a", today, 12, "EUR", "pool-b", None, "", ""),
        (13, "grass", "g", today, 13, "USD", "", 1, "", ""),
    )
    replay.confirm(first)
    replay.step("upgrade")
    second = replay.pending("post-read additions after reopen", 13, [13, 12])
    replay.confirm(second)
    replay.confirm(second)
    replay.confirm(first)
    replay.pending("duplicate and stale acknowledgments", 0, [])

    other = ("server", "other")
    latest = [3, 4, 13, 0, 12, 7]
    replay.confirm(replay.pending("other source", 13, latest, other), other)
    replay.pending("other target", 13, latest, ("other", "desktop"))
    # Leave a gap so the high-water mark differs from the row count.
    replay.add((20, "grass", "g", today, 20, "USD", "", None, "offline", "unread"))
    replay.confirm(replay.pending("error-only tail", 20, []))
    replay.step("upgrade")
    replay.pending("confirmed empty batch after reopen", 0, [])
    replay.pending("independent source still behind", 20, [], other)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    with TemporaryDirectory(prefix="cashpilot-desktop-accounts-", dir="/tmp") as directory:
        root = Path(directory).resolve()
        reference = build_reference(source, root)
        print(f"Checking Desktop {PIN} against {candidate}", flush=True)
        replay = Replay(root, reference, candidate)
        exercise(replay)
        replay.store_round_trip()


if __name__ == "__main__":
    main()
