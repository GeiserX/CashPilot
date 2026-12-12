"""Replay the pinned earnings GETs against one disposable demo-enabled server on Linux."""

import argparse
import json
import re
import runpy
import signal
import subprocess
import sys
from contextlib import closing
from datetime import date, timedelta
from http.client import HTTPConnection
from pathlib import Path
from tempfile import TemporaryDirectory

COMPAT = Path(__file__).resolve().parents[1]
INCOME = runpy.run_path(str(COMPAT / "income-http/check.py"))
SERVER = INCOME["SERVER"]
BASE = "/api/earnings/"
VIEWS = [BASE + name for name in ("summary", "daily", "breakdown", "history")]
DOWNLOAD = INCOME["Case"](
    "demo", rows=1, contains="1970-01-02,1970-01-01,earned,repocket,USD,6.25,1,6.25,USD,1,6.25,\r\n"
)
READINGS = [
    ("repocket", 0, 0, "USD"),
    ("repocket", 1, 6.25, "USD"),
    ("grass", 1, 420, "GRASS"),
]


def environment(work):
    return {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}


def reference(source, suite, case):
    with TemporaryDirectory(prefix=f"demo-{suite}-") as folder:
        work = Path(folder).resolve()
        output = subprocess.check_output(
            [sys.executable, "-IB", COMPAT / suite / "reference.py", work],
            cwd=source,
            env=environment(work),
            input=json.dumps(case, allow_nan=False).encode(),
            timeout=90,
        )
        if suite == "earnings-http":
            output = (work / "responses.json").read_bytes()
        replies = json.loads(output, object_pairs_hook=SERVER["unique"], parse_constant=SERVER["invalid_number"])
        if not isinstance(replies, list) or len(replies) != len(case["requests"]):
            raise ValueError(f"Unexpected response count from {suite}")
        return replies


def expected(source):
    earnings = {
        "now": 86_400,
        "requests": VIEWS,
        "rows": [
            dict(platform=slug, day=day, balance=balance, currency=unit, source="server", fx_rate_usd=None, earned=None)
            for slug, day, balance, unit in READINGS
        ],
        "services": {},
        "crypto_usd": {},
        "fiat": {},
        "active_services": None,
        "payouts": None,
    }
    epoch = date(1970, 1, 1)
    income = {
        "today": "1970-01-02",
        "requests": [{"path": DOWNLOAD.path, "role": DOWNLOAD.role}],
        "rows": [
            INCOME["close"](slug, (epoch + timedelta(days=day)).isoformat(), balance, unit)
            for slug, day, balance, unit in READINGS
        ],
        "services": {slug: {"category": "bandwidth", "pool": False} for slug in ("grass", "repocket")},
        "fx": {},
        "payouts": [],
        "fail_audit": False,
    }
    views = reference(source, "earnings-http", earnings)
    [download] = reference(source, "income-http", income)
    INCOME["check_reference"](DOWNLOAD, download)
    return views, download


def get(port, path):
    with closing(HTTPConnection("127.0.0.1", port, timeout=3)) as conn:
        conn.request("GET", path, headers={"Accept-Language": "en", "Accept-Encoding": "identity"})
        with conn.getresponse() as response:
            if response.getheader("Set-Cookie") is not None:
                raise ValueError(f"Unexpected cookie on GET {path}")
            length = response.length
            body = response.read(65_537)
            if len(body) > 65_536:
                raise ValueError(f"Oversized response on GET {path}")
            if length is not None and len(body) != length:
                raise ValueError(f"Incomplete response on GET {path}")
            headers = {
                name: response.getheader(name) for name in ("Content-Type", "Content-Disposition", "Cache-Control")
            }
            return response.status, headers, body


def compare(port, views, download):
    for path, reply in zip(VIEWS, views, strict=True):
        case = SERVER["Case"]("demo", path)
        status, headers, body = get(port, "/_demo" + path)
        left = SERVER["body"]("ASGI", case, reply)
        right = SERVER["body"]("HTTP", case, [status, headers["Content-Type"], body.decode("utf-8")])
        SERVER["compare"](left, right, path)
        print(f"Matched GET /_demo{path}")

    status, headers, body = get(port, "/_demo" + DOWNLOAD.path)
    # The in-process audit callback has no HTTP representation.
    for key, value in {
        "status": status,
        "type": headers["Content-Type"],
        "disposition": headers["Content-Disposition"],
        "cache": headers["Cache-Control"],
        "body": body.decode("utf-8"),
    }.items():
        if download[key] != value:
            raise AssertionError(f"income.csv {key}: ASGI {download[key]!r}, HTTP {value!r}")
    print(f"Matched GET /_demo{DOWNLOAD.path}")

    for path in [BASE.rstrip("/"), BASE, *VIEWS, DOWNLOAD.path]:
        status, _, _ = get(port, path)
        if status != 404:
            raise AssertionError(f"GET {path} expected 404, got {status}")
    print("Ordinary earnings paths returned 404")


def deadline(signum, frame):
    raise TimeoutError("Timed out waiting for demo readiness or HTTP responses")


def stop(signum, frame):
    raise SystemExit(128 + signum)


def probe(binary, work, views, download):
    with subprocess.Popen(
        [binary, "--disposable"], cwd=work, env=environment(work), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE
    ) as child:
        try:
            signal.alarm(15)
            line = child.stdout.readline(128)
            match = re.fullmatch(rb"http://127\.0\.0\.1:([1-9][0-9]{0,4})/api/health\n", line)
            if not match or int(match[1]) > 65535 or child.poll() is not None:
                raise RuntimeError(f"Invalid readiness line from {binary.name}: {line!r}")
            compare(int(match[1]), views, download)
            if child.poll() is not None:
                raise RuntimeError(f"{binary.name} exited during replay")
        finally:
            signal.alarm(0)
            child.terminate()
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
                raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="trusted pinned CashPilot source")
    parser.add_argument("--candidate", type=Path, default=COMPAT.parent / "target/debug/cashpilot-server")
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    binary = args.candidate.resolve(strict=True)
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGALRM, deadline)
    SERVER["verify"](source)
    print(f"Checking Python {SERVER['PIN']} against {binary}", flush=True)
    views, download = expected(source)
    with TemporaryDirectory(prefix="cashpilot-demo-http-") as folder:
        probe(binary, Path(folder).resolve(), views, download)


if __name__ == "__main__":
    main()
