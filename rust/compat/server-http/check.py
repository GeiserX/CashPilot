"""Compare the pinned CashPilot ASGI app with the shared Tower application."""

import argparse
import json
import re
import subprocess
import sys
from collections import Counter, defaultdict
from dataclasses import dataclass, field
from decimal import Decimal
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
PIN = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
SOURCE_DIGEST = "04dfb59e81764d095bae141dcdd17f8a2c9345dea03a8b6300fe54d335297c6a"
CATALOG_PIN = "7812c7bb63c58851cec1fda2b69435745d28d4ee"
CATALOG_DIGEST = "dba4c3618591f32c8057ff72b2ff207f5127a83474eec5079c7caec1f410adba"

# Balance readers that exist only here. The pinned catalog does not know them.
ADDED_READERS = {"herominers-prl", "herominers-quantus"}


def verify(source, *, pin=PIN, expected=SOURCE_DIGEST):
    # Pin the inputs themselves so a read-only export works without VCS metadata.
    paths = [source / name for name in ("app/i18n/en.json", "pyproject.toml", "uv.lock")]
    paths.extend((source / "app").rglob("*.py"))
    for pattern in ("*.yaml", "*.yml", "*.json"):
        paths.extend((source / "services").rglob(pattern))
    manifest = sha256()
    for path in sorted(paths, key=lambda p: p.relative_to(source).as_posix()):
        digest = sha256(path.read_bytes()).hexdigest()
        manifest.update(f"{digest}  {path.relative_to(source).as_posix()}\n".encode())
    if manifest.hexdigest() != expected:
        raise SystemExit(f"Reference inputs differ from CashPilot {pin} in {source}")


@dataclass(frozen=True)
class Case:
    group: str
    path: str
    role: str | None = "owner"
    status: int = 200
    method: str = "GET"
    body: dict | None = None
    fixture: dict = field(default_factory=dict)

    def request(self):
        return {
            "group": self.group,
            "path": self.path,
            "role": self.role,
            "method": self.method,
            "body": self.body,
            "fixture": {self.group: self.fixture} if self.fixture else {},
        }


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

    yield from successes()
    external = {"slug": "iproyal", "status": "external"}
    for fixture in (
        {"configured_keys": ["iproyal_email"]},
        {"deployments": [{"slug": "iproyal", "status": "running"}]},
        {"deployments": [external]},
        {"containers": [{"slug": "iproyal"}]},
        {"deployments": [external], "containers": [{"slug": "iproyal"}]},
        {"configured_keys": ["iproyal_unrelated", "honeygain_email"]},
    ):
        yield Case("catalog", "/api/collectors/meta", fixture=fixture)


def successes():
    yield Case(
        "catalog",
        "/api/services/custom-fixture",
        fixture={
            "custom_services": {"custom-fixture": {"name": "Fixture", "image": "fixture:1.0"}},
        },
    )
    yield Case(
        "readings",
        "/api/services/fixture/producer-state",
        "viewer",
        fixture={
            "services": {"fixture": {"slug": "fixture"}},
            "containers": [],
        },
    )
    yield Case("readings", "/api/reminders/tax-export/done", method="POST", fixture={"obligations_today": "2025-01-08"})

    yield Case("fleet-summary", "/api/fleet/economics", "viewer")
    yield Case("fleet-summary", "/api/fleet/egress-groups?check_ip_quality=false", "viewer")
    yield Case(
        "fleet-summary",
        "/api/fleet/isolation-guide",
        "viewer",
        fixture={
            "services": [
                {"slug": "fixture-bridge", "docker": {"image": "fixture:1.0"}},
                {
                    "slug": "fixture-host",
                    "name": "Fixture host",
                    "docker": {"image": "fixture:1.0", "network_mode": "host"},
                },
            ]
        },
    )

    worker = {"id": 7, "name": "Fixture", "client_id": "fixture", "status": "online"}
    activity = {"workers": [worker]}
    yield Case("activity", "/api/activity/container?worker_id=7&container=fixture&days=7", fixture=activity)
    yield Case(
        "activity", "/api/activity/settings", method="POST", body={"worker_id": 7, "enabled": False}, fixture=activity
    )
    yield Case("activity", "/api/activity/delete", method="POST", body={"worker_id": 7}, fixture=activity)
    yield Case(
        "activity",
        "/api/activity/asn/refresh",
        method="POST",
        fixture={
            "asn": {"present": True, "age_seconds": 0, "rows": 3, "download_enabled": True},
        },
    )

    backup = {
        "services": [{"slug": "fixture", "docker": {"critical_volumes": [{"target": "/fixture"}]}}],
        "workers": [{**worker, "containers": [{"slug": "fixture", "status": "running", "state_id": "demo"}]}],
    }
    path = "/api/payout-registry/fixture/backup-confirm"
    yield Case("payout-registry", path, method="POST", body={"worker_id": 7}, fixture=backup)
    yield Case("payout-registry", path + "?worker_id=7", method="DELETE", fixture=backup)

    managed = {
        "workers": [
            {
                **worker,
                "url": "fixture",
                "system_info": {"version": "3.5.1"},
                "updates": {
                    "worker": {"project": "demo", "working_dir": "/fixture", "service": "app", "image": "demo:3.5"},
                    "resolved": {"app": {"image": "demo:3.5.2"}},
                    "helper": {"id": "0123456789abcdef"},
                },
            }
        ],
        "config": {"worker_fixture_upgrade_mode": "managed"},
        "release": {"latest": "v3.5.2"},
    }
    yield Case("updates", "/api/update-info?worker_id=7", fixture=managed)
    yield Case("updates", "/api/update?worker_id=7", method="POST", fixture=managed)
    yield Case("updates", "/api/env-info", fixture={"env": {"TZ": "UTC", "CASHPILOT_DATA_DIR": "/fixture"}})
    yield Case(
        "updates",
        "/api/image-updates",
        method="PUT",
        body={"mode": "notify", "hour": 13, "workers": {"7": "off"}, "services": {"fixture": None}},
        fixture={"config": {"image_updates": {"last_run": "2025-01-07"}}},
    )
    yield Case("updates", "/api/image-updates/run", method="POST")


def incomplete():
    # The enriched catalog views depend on additional policy/collector metadata.
    yield Case("catalog", "/api/services/available", "viewer")
    yield Case("catalog", "/api/services/bitping", "viewer")
    yield Case("catalog", "/api/collectors/meta")
    # FastAPI validates malformed query scalars before the inline role guard.
    yield Case("activity", "/api/audit?limit=bad", None, 422)
    yield Case("activity", "/api/activity/summary?days=bad", "viewer", 422)
    yield Case("updates", "/api/update-info?worker_id=bad", "writer", 422)


def select(selected, groups):
    return [
        case
        for suite, fixtures in (("ready", ready), ("incomplete", incomplete))
        if selected in (suite, "all")
        for case in fixtures()
        if case.group in groups
    ]


def replay(args, source, groups, cases):
    payload = json.dumps([case.request() for case in cases]).encode()
    with TemporaryDirectory(prefix="server-http-") as folder:
        work = Path(folder).resolve()
        env = {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}
        reference = subprocess.check_output(
            [sys.executable, "-IB", HERE / "reference.py", work, args.suite, *groups],
            stdin=subprocess.DEVNULL,
            cwd=source,
            env=env,
            timeout=90,
        )
        candidate = subprocess.check_output(
            [args.candidate, source / "services"], input=payload, cwd=work, env=env, timeout=60
        )
    reference, candidate = json.loads(reference), json.loads(candidate)
    for side, replies in (("ASGI", reference), ("Tower", candidate)):
        if not isinstance(replies, list) or len(replies) != len(cases):
            raise SystemExit(f"Expected {len(cases)} ordered responses from {side} for {groups}")
    return reference, candidate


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
    parser.add_argument("--catalog-source", type=Path, help="Defaults to catalog-reference beside --source")
    parser.add_argument("--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-server-http-replay")
    parser.add_argument("--suite", choices=("ready", "incomplete", "all"), default="ready")
    groups = sorted({case.group for case in ready()})
    parser.add_argument("--group", choices=groups)
    args = parser.parse_args()
    args.source = args.source.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    if args.group:
        groups = [args.group]

    # Each reference gets its own ASGI process and Tower router. Keep the
    # non-catalog scenarios together so their state and relative order survive.
    cases, reference, candidate = [], [], []
    catalog_source = args.catalog_source or args.source.with_name("catalog-reference")
    for batch, root, pin, expected_digest in (
        (["catalog"] if "catalog" in groups else [], catalog_source, CATALOG_PIN, CATALOG_DIGEST),
        ([g for g in groups if g != "catalog"], args.source, PIN, SOURCE_DIGEST),
    ):
        selected = select(args.suite, batch)
        if not selected:
            continue
        source = root.resolve(strict=True)
        verify(source, pin=pin, expected=expected_digest)
        left, right = replay(args, source, batch, selected)
        cases.extend(selected)
        reference.extend(left)
        candidate.extend(right)
    if not cases:
        parser.error("no cases for this suite and group")
    failures = set()
    for index, (case, left, right) in enumerate(zip(cases, reference, candidate, strict=True)):
        try:
            expected = body("ASGI", case, left)
            if case.path == "/api/services" and case.status == 200 and not expected:
                raise ValueError("empty reference catalog")
            # B17b (D1 / CARRIED.md q2): 4.0 /api/env-info adds `source` and marks
            # environment-backed entries `read_only: true` so the UI shows their origin.
            if case.path == "/api/env-info" and case.status == 200 and isinstance(expected, list):
                for item in expected:
                    if isinstance(item, dict):
                        set_via_env = bool(item.get("set_via_env"))
                        item["source"] = "env" if set_via_env else "default"
                        item["read_only"] = bool(item.get("read_only")) or set_via_env
            actual = body("Tower", case, right)
            if case.path == "/api/collectors/meta" and case.status == 200:
                missing = ADDED_READERS - {item["slug"] for item in actual}
                if missing:
                    raise ValueError(f"$ Tower misses the added readers {sorted(missing)}")
                actual = [item for item in actual if item["slug"] not in ADDED_READERS]
            compare(expected, actual)
        except (TypeError, ValueError) as error:
            failures.add(index)
            print(f"{case.group} {case.role or 'anonymous'} {case.method} {case.path} — {error}", file=sys.stderr)
    coverage(cases, [*ready(), *incomplete()], failures)
    failed = len(failures)
    print(f"{args.suite} matched {len(cases) - failed}/{len(cases)} complete JSON responses")
    return int(bool(failed))


if __name__ == "__main__":
    raise SystemExit(main())
