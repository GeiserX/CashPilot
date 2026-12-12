"""Compare the pinned CashPilot ASGI app with six isolated Tower routers."""

import argparse
import json
import re
from collections import Counter, defaultdict
import subprocess
import sys
from dataclasses import dataclass
from decimal import Decimal
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
PIN = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
SOURCE_DIGEST = "04dfb59e81764d095bae141dcdd17f8a2c9345dea03a8b6300fe54d335297c6a"


def verify(source):
    # Pin the inputs themselves so a read-only export works without VCS metadata.
    paths = [source / name for name in ("app/i18n/en.json", "pyproject.toml", "uv.lock")]
    paths.extend((source / "app").rglob("*.py"))
    for pattern in ("*.yaml", "*.yml", "*.json"):
        paths.extend((source / "services").rglob(pattern))
    manifest = sha256()
    for path in sorted(paths, key=lambda p: p.relative_to(source).as_posix()):
        digest = sha256(path.read_bytes()).hexdigest()
        manifest.update(f"{digest}  {path.relative_to(source).as_posix()}\n".encode())
    if manifest.hexdigest() != SOURCE_DIGEST:
        raise SystemExit(f"Reference inputs differ from CashPilot {PIN} in {source}")


@dataclass(frozen=True)
class Case:
    group: str
    path: str
    role: str | None = "owner"
    status: int = 200

    def request(self):
        return dict(group=self.group, path=self.path, role=self.role)


def ready():
    for group, path, role in [
        ("catalog", "/api/services", "viewer"),
        ("readings", "/api/earnings", "viewer"),
        ("readings", "/api/exchange-rates", "writer"),
        ("fleet-summary", "/api/fleet/summary", "viewer"),
        ("fleet-summary", "/api/usage", "viewer"),
        ("activity", "/api/audit", "owner"),
        ("activity", "/api/activity/summary", "owner"),
        ("payout-registry", "/api/payout-registry", "owner"),
        ("updates", "/api/update-status", "viewer"),
    ]:
        yield Case(group, path, role)
        yield Case(group, path, None, 401)
        yield Case(group, path, "fleet", 403)
        yield Case(group, path, "reader", 200 if path == "/api/fleet/summary" else 403)
        if role == "owner":
            yield Case(group, path, "viewer", 403)
            yield Case(group, path, "writer", 403)

    yield Case("catalog", "/api/services/deployed", "reader")
    yield Case("catalog", "/api/services/fixture-missing", "viewer", 404)
    yield Case("catalog", "/api/collectors/meta", "writer", 403)

    producer = "/api/services/fixture-missing/producer-state"
    yield Case("readings", producer, "viewer", 404)
    yield Case("readings", producer + "?worker_id=bad", "viewer", 422)
    yield Case("readings", producer + "?worker_id=bad&worker_id=4", "viewer", 404)
    nodes = "/api/services/fixture-missing/per-node-earnings"
    yield Case("readings", nodes)
    yield Case("readings", nodes, "writer", 403)

    yield Case("fleet-summary", "/api/usage?days=0&worker_id=99&container=absent")
    yield Case("fleet-summary", "/api/usage?days=bad&%64ays=8")
    yield Case("fleet-summary", "/api/usage?days=31")
    yield Case("fleet-summary", "/api/usage?days=1.5&worker_id=bad", status=422)
    yield Case("fleet-summary", "/api/usage?days=", None, 422)
    yield Case("fleet-summary", "/api/fleet/egress-groups?check_ip_quality=invalid", status=422)

    yield Case("activity", "/api/audit?limit=0")
    yield Case("activity", "/api/audit?limit=oops", status=422)
    yield Case("activity", "/api/activity/summary?days=1&days=7")
    yield Case("activity", "/api/activity/summary?days=30")
    yield Case("activity", "/api/activity/summary?days=2", status=400)
    yield Case("activity", "/api/activity/summary?days=bad", status=422)
    yield Case("activity", "/api/activity/container", status=400)
    yield Case("activity", "/api/activity/container?container=absent&worker_id=9", status=404)
    yield Case("activity", "/api/activity/container?container=absent&days=2", status=400)
    yield Case("activity", "/api/activity/container?container=absent&worker_id=bad&days=", status=422)

    yield Case("payout-registry", "/api/payout-balances")
    yield Case("payout-registry", "/api/payout-receipts")
    yield Case("updates", "/api/update-info", status=503)
    yield Case("updates", "/api/update-info", "viewer", 403)
    yield Case("updates", "/api/update-info?worker_id=bad", status=422)
    yield Case("updates", "/api/image-updates")
    yield Case("updates", "/api/image-updates", "writer", 403)


def incomplete():
    # The enriched catalog views depend on additional policy/collector metadata.
    yield Case("catalog", "/api/services/available", "viewer")
    yield Case("catalog", "/api/services/bitping", "viewer")
    yield Case("catalog", "/api/collectors/meta")
    # FastAPI validates malformed query scalars before the inline role guard.
    yield Case("activity", "/api/audit?limit=bad", None, 422)
    yield Case("activity", "/api/activity/summary?days=bad", "viewer", 422)
    yield Case("updates", "/api/update-info?worker_id=bad", "writer", 422)


def replay(args, cases):
    payload = json.dumps([case.request() for case in cases]).encode()
    with TemporaryDirectory(prefix="server-http-") as folder:
        work = Path(folder).resolve()
        env = {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}
        reference = subprocess.check_output(
            [sys.executable, "-IB", HERE / "reference.py", work],
            input=payload,
            cwd=args.source,
            env=env,
            timeout=90,
        )
        candidate = subprocess.check_output([args.candidate], input=payload, cwd=work, env=env, timeout=60)
    return json.loads(reference), json.loads(candidate)


def unique(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate JSON object key")
    return obj


def invalid_number(value):
    raise ValueError(f"non-finite JSON number {value}")


def body(side, case, reply):
    if not isinstance(reply, list) or len(reply) != 3 or reply[:2] != [case.status, "application/json"]:
        raise ValueError(f"{side} expected HTTP {case.status} JSON, got {str(reply)[:160]}")
    return json.loads(
        reply[2], parse_int=Decimal, parse_float=Decimal, parse_constant=invalid_number, object_pairs_hook=unique
    )


def compare(expected, actual, path="$"):
    # Both JSON number forms decode to Decimal. A boolean never equals 0 or 1.
    if type(expected) is not type(actual):
        raise ValueError(f"{path} ASGI {type(expected).__name__}, Tower {type(actual).__name__}")
    if isinstance(expected, dict):
        if expected.keys() != actual.keys():
            raise ValueError(
                f"{path} missing {sorted(expected.keys() - actual.keys())}, extra {sorted(actual.keys() - expected.keys())}"
            )
        for key, value in expected.items():
            compare(value, actual[key], f"{path}.{key}")
    elif isinstance(expected, list):
        if len(expected) != len(actual):
            raise ValueError(f"{path} ASGI length {len(expected)}, Tower length {len(actual)}")
        for index, value in enumerate(expected):
            compare(value, actual[index], f"{path}[{index}]")
    elif expected != actual:
        raise ValueError(f"{path} ASGI {repr(expected)[:120]}, Tower {repr(actual)[:120]}")


def coverage(selected, recorded, failures):
    """Count a success only after comparison, and withhold full credit for omitted cases."""
    patterns = []
    for line in (HERE.parent / "http/routes.jsonl").read_text().splitlines():
        operation = next(iter(json.loads(line)))
        if operation.startswith("server "):
            template = operation[7:]
            pieces = re.split(r"({[^}]+})", template)
            pattern = "".join(
                (".+" if ":path}" in piece else "[^/]+") if piece.startswith("{") else re.escape(piece)
                for piece in pieces
            )
            patterns.append((template.count("{"), re.compile(pattern), operation))
    patterns.sort(key=lambda row: row[0])

    def route(case):
        key = getattr(case, "method", "GET") + " " + case.path.split("?", 1)[0]
        if key in {"GET /docs", "GET /openapi.json", "GET /i18n/unknown.txt", "HEAD /i18n/unknown.txt"}:
            # Negative probes beyond the reference inventory do not create an operation.
            return None
        return next(op for _, regex, op in patterns if regex.fullmatch(key))

    required = Counter(map(route, recorded))
    results = defaultdict(list)
    for index, case in enumerate(selected):
        if route(case) is None:
            continue
        results[route(case)].append((index not in failures, 200 <= case.status < 300))
    for name, rows in sorted(results.items()):
        success = any(ok and good for ok, good in rows)
        full = success and len(rows) == required[name] and all(ok for ok, _ in rows)
        print(f"{name} success={int(success)} full={int(full)} cases={len(rows)}/{required[name]}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-server-http-replay")
    parser.add_argument("--suite", choices=("ready", "incomplete", "all"), default="ready")
    parser.add_argument("--group", choices=sorted({case.group for case in ready()}))
    args = parser.parse_args()
    args.source = args.source.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    verify(args.source)

    cases = [
        case
        for suite, fixtures in (("ready", ready), ("incomplete", incomplete))
        if args.suite in (suite, "all")
        for case in fixtures()
        if not args.group or case.group == args.group
    ]
    if not cases:
        parser.error("no cases for this suite and group")
    reference, candidate = replay(args, cases)
    for side, replies in (("ASGI", reference), ("Tower", candidate)):
        if not isinstance(replies, list) or len(replies) != len(cases):
            raise SystemExit(f"Expected {len(cases)} ordered responses from {side}")
    failures = set()
    for index, (case, left, right) in enumerate(zip(cases, reference, candidate, strict=True)):
        try:
            expected = body("ASGI", case, left)
            if case.path == "/api/services" and case.status == 200 and not expected:
                raise ValueError("empty reference catalog")
            compare(expected, body("Tower", case, right))
        except (TypeError, ValueError) as error:
            failures.add(index)
            print(f"{case.group} {case.role or 'anonymous'} GET {case.path} — {error}", file=sys.stderr)
    coverage(cases, [*ready(), *incomplete()], failures)
    failed = len(failures)
    print(f"{args.suite} matched {len(cases) - failed}/{len(cases)} complete JSON responses")
    return int(bool(failed))


if __name__ == "__main__":
    raise SystemExit(main())
