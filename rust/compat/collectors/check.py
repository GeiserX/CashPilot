#!/usr/bin/env python3
"""Replay collector response fixtures offline against a trusted CashPilot checkout."""

import argparse
import asyncio
import io
import json
import logging
import os
import re
import subprocess
import sys
import tarfile
from http import HTTPStatus
from pathlib import Path
from types import ModuleType, SimpleNamespace
from unittest.mock import AsyncMock
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
DEFAULT_ROOT = Path(__file__).resolve().parents[3]

# The fixtures state what current 3.x answers. The pinned reference c3c833f4 is
# older than #1440, which stopped blaming the password when IdlePay refuses the
# balance request after a good sign-in. A source without that change gets the
# old answer for this one case.
IDLEPAY_REFUSED = "IdlePay refused the balance request"
BEFORE_1440 = {("idlepay", "denied"): {"error_kind": "auth"}}
# Collectors added after both pinned references. A pinned reference has none of
# them, and every newer source has all of them. Anything else is a mismatch.
ADDED_LATER = {"herominers-prl", "herominers-quantus"}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def read_source(root, revision, *paths):
    """Read files without checking anything out or importing the running app."""
    if not revision:
        files = []
        for path in paths:
            item = root / path
            files.extend(item.glob("*.py") if item.is_dir() else [item])
        return {p.relative_to(root).as_posix(): p.read_text(encoding="utf-8") for p in files}
    require(re.fullmatch("[0-9a-fA-F]{4,40}", revision), "expected a commit SHA")
    archive = subprocess.check_output(
        ["git", "-C", str(root), "archive", revision, "--", *paths],
        env={**os.environ, "GIT_NO_LAZY_FETCH": "1", "GIT_ALLOW_PROTOCOL": ""},
    )
    with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
        return {p.name: tar.extractfile(p).read().decode() for p in tar if p.isfile()}


def module(name, **attrs):
    mod = ModuleType(name)
    vars(mod).update(attrs)
    sys.modules[name] = mod
    parent, _, leaf = name.rpartition(".")
    if parent:
        setattr(sys.modules[parent], leaf, mod)
    return mod


class HTTPStatusError(Exception):
    def __init__(self, response):
        self.response = response
        super().__init__(f"HTTP {response.status_code}")


class Response:
    def __init__(self, step, path):
        self.url = SimpleNamespace(path=step.get("final_path", path))
        self.text = step["text"] if "text" in step else json.dumps(step["json"])
        self.status_code = step["status"]
        self.reason_phrase = HTTPStatus(self.status_code).phrase
        self.is_error = self.status_code >= 400
        self.is_redirect = 300 <= self.status_code < 400
        self.headers = {"Retry-After": "0"}

    def json(self):
        return json.loads(self.text)

    def raise_for_status(self):
        if self.is_error or self.is_redirect:
            raise HTTPStatusError(self)


class Replay:
    def __init__(self, steps):
        self.steps = steps.copy()
        self.cookies = {}
        self.calls = []

    def take(self, method, url):
        path = urlsplit(url).path
        self.calls.append((method, path))
        return Response(self.steps.pop(0), path)

    async def get(self, url, **kwargs):
        return self.take("GET", url)

    async def post(self, url, **kwargs):
        return self.take("POST", url)

    def verify(self, steps):
        # Verify outside collect(), which intentionally catches provider exceptions.
        require(len(self.calls) == len(steps), f"expected {len(steps)} calls, got {len(self.calls)}")
        for (method, path), step in zip(self.calls, steps, strict=True):
            require(
                method == step["method"] and path.endswith(step["path_suffix"]),
                f"expected {step['method']} …{step['path_suffix']}, got {method} …{path}",
            )


def load_web(files):
    # No real HTTP library, session, storage, notification or claim adapter.
    module(
        "httpx",
        HTTPStatusError=HTTPStatusError,
        TimeoutException=TimeoutError,
        NetworkError=ConnectionError,
        ConnectError=ConnectionRefusedError,
        RequestError=OSError,
    )
    module("app", __path__=[])
    module("app.catalog", get_service=lambda slug: None)
    module("app.i18n", t=lambda key, **kwargs: key)
    module("app.database")
    module("app.notify", redact=lambda _: "")
    registry = module("app.collectors", __path__=[])
    module("app.collectors.mysterium_claim", MysteriumClaimAdapter=object)

    def load(path, mod):
        mod.__file__ = path
        exec(compile(files[path], path, "exec"), vars(mod))  # noqa: S102 - trusted local collector source

    load("app/onchain.py", module("app.onchain"))
    base = "app/collectors/base.py"
    load(base, module("app.collectors.base"))
    for name in re.findall(r"^from app\.collectors\.(\w+) import ", files["app/collectors/__init__.py"], re.MULTILINE):
        if name not in {"base", "mysterium_claim"}:
            load(f"app/collectors/{name}.py", module("app.collectors." + name))
    load("app/collectors/__init__.py", registry)
    return registry


async def replay(registry, fixture, case, older=None):
    slug = fixture["slug"]
    context = case.get("context", {})
    # Use the real slug/argument mapping with inert required-field placeholders.
    config = {
        f"{slug}_{key}": fixture["arguments"].get(key, "fixture")
        for key in registry._COLLECTOR_ARGS[slug]
        if not key.startswith("?")
    }
    collector, missing = registry.build_one(slug, config)
    require(collector is not None and missing == [], f"collector construction failed: {missing}")
    client = Replay(case["responses"])
    collector._get_client = lambda **kwargs: client
    for method in ("_authenticate", "_login", "_sign_in", "_refresh"):
        if hasattr(collector, method):
            setattr(collector, method, AsyncMock(return_value="fixture"))
    for field in ("_token", "_id_token", "_access_token"):
        if hasattr(collector, field):
            setattr(collector, field, "fixture")
    collector.device_ids = set(context.get("device_ids", []))
    collector.node_readings = context.get("node_readings")
    sys.modules["app.database"].get_latest_balance = AsyncMock(return_value=context.get("previous_balance"))
    if "now_unix" in fixture:
        sys.modules[type(collector).__module__].time = SimpleNamespace(time=lambda: fixture["now_unix"])
    result = await collector.collect()
    client.verify(case["responses"])
    require(result.platform == slug, f"unexpected platform {result.platform}")
    if result.error is None:
        state = "reading"
        require(result.currency == fixture["currency"], f"unexpected currency {result.currency}")
    else:
        require(result.error.strip() and result.balance == 0, "invalid failed result")
        state = "unknown" if "has no record of this" in result.error else "error"
    actual = {
        "state": state,
        "balance": result.balance if state == "reading" else None,
        "error_kind": result.error_kind,
        "warning": bool(result.warning),
        "nodes": result.nodes,
        "unlinked_devices": result.unlinked_devices,
        "hashrate": result.hashrate,
        "payout_address": result.payout_address,
        "payout_threshold": result.payout_threshold,
    }
    expected = {
        "error_kind": None,
        "warning": False,
        "nodes": None,
        "unlinked_devices": None,
        "hashrate": None,
        "payout_address": None,
        "payout_threshold": None,
    }
    expected.update(case["expected"])
    expected.update(older or {})
    fragment = expected.pop("error_contains", "")
    require(fragment in (result.error or ""), f"missing error fragment {fragment!r}")
    require(actual == expected, f"expected {expected}, got {actual}")


def check_desktop(files, fixtures):
    """Extract literal test evidence. This does not execute Go code."""
    go = files["internal/collectors/collectors.go"]
    dispatch = go.split("var collectorDispatch = map[string]collectorFunc{", 1)[1].split("\n}", 1)[0]
    slugs = set(re.findall(r'"([^"]+)":\s*\(\*Registry\)\.', dispatch))
    # The Go app gets no new collectors.
    expected = fixtures.keys() - ADDED_LATER
    require(slugs == expected, f"desktop dispatch mismatch: {slugs ^ expected}")
    tests = files["internal/collectors/collectors_http_test.go"]
    blocks = re.split(r'\n\s*name:\s*"', tests)[1:]
    successes = set()
    for block in blocks:
        match = re.search(r'wantPlatform:\s*"([^"]+)"', block)
        if not match:
            continue
        slug = match[1]
        successes.add(slug)
        case = next(c for c in fixtures[slug]["cases"] if c["id"] == "desktop-success")
        route = re.search(r'"GET https://[^/]+([^"]+)":\s*\{body: `([^`]+)`', block)
        step = case["responses"][-1]
        require(
            route
            and route[1].endswith(step["path_suffix"])
            and json.loads(route[2]) == step["json"]
            and step["method"] == "GET"
            and step["status"] == 200
            and case["expected"]["balance"] == float(re.search(r"wantBalance:\s*([\d.]+)", block)[1])
            and fixtures[slug]["currency"] == re.search(r'wantCurrency:\s*"([^"]+)"', block)[1],
            f"{slug}: Go HTTP test vector changed",
        )
    require(
        successes == {"earnfm", "honeygain", "iproyal", "repocket", "traffmonetizer", "vast-ai"},
        "desktop HTTP success cases changed",
    )
    vast = {c["id"]: c for c in fixtures["vast-ai"]["cases"]}
    test = files["internal/collectors/collectors_test.go"].split('t.Run("empty earnings is Balance 0', 1)[1]
    empty = test.split("t.Run(", 1)[0]
    require(
        vast["zero"]["expected"] == {"state": "reading", "balance": 0}
        and json.loads(re.search(r"body := `([^`]+)`", empty)[1]) == vast["zero"]["responses"][0]["json"]
        and "res.Balance != 0" in empty
        and 'res.Currency != "USD"' in empty,
        "Vast empty test changed",
    )
    bad = next(b for b in blocks if b.startswith("vast-ai malformed"))
    require(
        vast["malformed"]["expected"] == {"state": "error", "balance": None, "error_kind": None}
        and vast["malformed"]["responses"][0]["text"] == re.search(r"body: `([^`]+)`", bad)[1]
        and re.search(r"wantErr:\s*true", bad),
        "Vast malformed test changed",
    )


def forbid_network(event, args):
    if event in {"socket.connect", "socket.getaddrinfo", "socket.sendto", "socket.gethostbyname"}:
        raise SystemExit("network access blocked in offline collector replay")


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=DEFAULT_ROOT)
    parser.add_argument("--revision", help="web commit SHA (default: working files)")
    parser.add_argument("--desktop", type=Path, help="optional CashPilot-Desktop checkout")
    parser.add_argument(
        "--desktop-revision",
        help="desktop SHA (default: 26eaf87a with --revision in a Git checkout, else working files)",
    )
    args = parser.parse_args()
    if args.desktop_revision and not args.desktop:
        parser.error("--desktop-revision requires --desktop")
    sys.addaudithook(forbid_network)
    logging.disable(logging.CRITICAL)
    fixtures = {}
    for path in sorted((HERE / "fixtures").glob("*.json")):
        doc = json.loads(path.read_text(encoding="utf-8"))
        slug = doc["slug"]
        require(path.stem == slug and doc["version"] == 1, f"{path}: invalid fixture header")
        require(doc["source"] == ("desktop" if slug == "vast-ai" else "web"), f"{slug}: wrong source")
        cases = doc["cases"]
        require(len({c["id"] for c in cases}) == len(cases), f"{slug}: duplicate ids")
        require(
            any(c["expected"]["balance"] == 0 for c in cases)
            and any((c["expected"]["balance"] or 0) > 0 for c in cases)
            and any(c["expected"]["state"] == "error" for c in cases),
            f"{slug}: incomplete cases",
        )
        for c in cases:
            expected = c["expected"]
            require(
                expected["state"] in {"reading", "unknown", "error"}
                and (expected["state"] == "reading") == (expected["balance"] is not None),
                f"{slug}/{c['id']}: invalid state",
            )
            for step in c["responses"]:
                require(("text" in step) != ("json" in step), f"{slug}/{c['id']}: invalid body")
        fixtures[slug] = doc
    require("vast-ai" in fixtures, "missing desktop fixture")
    require(
        {slug for slug, doc in fixtures.items() if any(c["expected"]["state"] == "unknown" for c in doc["cases"])}
        == {"ocean", "supportxmr", "herominers-kas", "2miners-etc", "unmineable"} | ADDED_LATER,
        "pool unknown-address coverage changed",
    )
    if args.desktop:
        if args.revision and not args.desktop_revision and (args.desktop / ".git").exists():
            args.desktop_revision = "26eaf87a"
        check_desktop(
            read_source(
                args.desktop,
                args.desktop_revision,
                "internal/collectors/collectors.go",
                "internal/collectors/collectors_http_test.go",
                "internal/collectors/collectors_test.go",
            ),
            fixtures,
        )
        print("Desktop dispatch and 8 Go test vectors matched (static)")
    else:
        print("Desktop source comparison skipped (pass --desktop PATH)")
    files = read_source(args.source, args.revision, "app/collectors", "app/onchain.py")
    registry = load_web(files)
    web = {slug for slug, doc in fixtures.items() if doc["source"] == "web"}
    pinned = IDLEPAY_REFUSED not in files["app/collectors/idlepay.py"]
    if pinned:
        web -= ADDED_LATER
        print(f"Not in this older reference, so not replayed: {', '.join(sorted(ADDED_LATER))}")
    require(web == registry.COLLECTOR_MAP.keys(), f"web dispatch mismatch: {web ^ registry.COLLECTOR_MAP.keys()}")
    older = BEFORE_1440 if pinned else {}
    count = 0
    for slug in sorted(web):
        for case in fixtures[slug]["cases"]:
            try:
                await replay(registry, fixtures[slug], case, older.get((slug, case["id"])))
            except Exception as exc:
                raise ValueError(f"{slug}/{case['id']}: {exc}") from exc
            count += 1
    print(f"Offline replay matched {count} cases across {len(web)} web collectors")


if __name__ == "__main__":
    asyncio.run(main())
