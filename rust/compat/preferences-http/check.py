"""Compare the pinned ASGI preferences and mode routes with an in-process Axum replay."""

import argparse
import json
import runpy
import subprocess
import sys
from datetime import datetime, timedelta
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
SERVER = runpy.run_path(str(HERE.parent / "server-http/check.py"))
PIN = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
SOURCE_DIGEST = "7f57ae8e4f32eb4c09f4d17276db130e4be6e6460bcceb53fb1b79f13f01524b"
PREFS = "/api/preferences"
MODE = "/api/mode"
OWNER, VIEWER, WRITER = (7, "owner"), (8, "viewer"), (9, "writer")


def verify(source):
    # Pin the imported Python sources, catalogs, themes and dependency inputs
    # by content so the same check also works with an unpacked source archive.
    digest = sha256()
    files = [source / "pyproject.toml", source / "uv.lock"]
    files.extend(sorted(path for path in (source / "app").rglob("*") if path.suffix in {".py", ".json"}))
    for path in files:
        digest.update(path.relative_to(source).as_posix().encode() + b"\0")
        digest.update(sha256(path.read_bytes()).digest())
    if digest.hexdigest() != SOURCE_DIGEST:
        raise SystemExit(f"Expected the Python sources and dependencies from {PIN} under {source}")


def get(name, caller=OWNER, *, path=PREFS, status=200, **facts):
    return name, dict(method="GET", path=path, caller=caller, body=""), status, facts, None


def post(name, body, caller=OWNER, *, status=200, collect=False):
    probe = dict(method="POST", path=PREFS, caller=caller, body=json.dumps(body, ensure_ascii=False))
    return name, probe, status, {"status": "saved"} if status == 200 else {}, caller[0] if collect else None


def fixtures():
    for name, caller, status in (
        ("anonymous", None, 401),
        ("reader", (0, "reader"), 403),
        ("fleet", (0, "fleet"), 403),
    ):
        yield get(f"{name}-mode", caller, path=MODE, status=status)
        yield get(f"{name}-read", caller, status=status)
        yield post(f"{name}-save", {"theme": 42}, caller, status=status)

    fresh = dict(
        setup_mode="fresh", selected_categories="[]", timezone="UTC", setup_completed=False, theme=None, language=None
    )
    yield get("uid-zero-defaults", (0, "owner"), **fresh)
    yield post("uid-zero-save", {"theme": "dark"}, (0, "owner"), status=400)
    yield post("uid-zero-validation-first", {"theme": "sepia"}, (0, "owner"), status=400)
    yield get("owner-mode", path=MODE, docker=False, mode="ui")
    yield get("owner-defaults", **fresh)
    yield post("theme-only", {"theme": "warm"})
    yield get("first-row", **(fresh | {"theme": "warm", "setup_completed": 0}))

    wizard = dict(setup_mode="mixed", selected_categories='["café", "cloud", "cloud"]', timezone="Europe/Madrid")
    yield post("complete-setup", {**wizard, "setup_completed": True}, collect=True)
    yield get("kept-theme", **wizard, theme="warm", setup_completed=1)
    yield post("supported-locale", {"language": "pt-BR"})
    yield post("partial-with-null", {"language": None, "theme": "classic", "setup_completed": None, "extra": 42})
    owner = dict(**wizard, theme="classic", setup_completed=1, language="pt-BR")
    yield get("kept-setup-and-language", **owner)

    viewer = dict(setup_mode="monitoring", theme="light", language="ja")
    yield get("other-defaults", VIEWER, **fresh)
    yield post("viewer-complete", {**viewer, "setup_completed": True}, VIEWER)
    yield get("viewer-row", VIEWER, **viewer, setup_completed=1, timezone="UTC")
    yield get("viewer-mode", VIEWER, path=MODE, docker=False, mode="ui")
    yield get("owner-isolated", **owner)

    yield post("invalid-setup-first", {"setup_mode": "legacy", "theme": "sepia", "timezone": "UTC"}, status=400)
    yield post("invalid-theme-first", {"theme": "sepia", "language": "unknown"}, status=400)
    yield post("invalid-language", {"theme": "dark", "language": "pt-br"}, status=400)
    yield post("field-errors", {"theme": 1, "selected_categories": [], "setup_completed": "maybe"}, status=422)
    yield post("null-body", None, status=422)
    yield post("array-body", [], status=422)
    yield get("unchanged-after-rejections", **owner)
    yield post("back-to-browser", {"language": "auto"})
    yield get("language-cleared", **(owner | {"language": None}))
    yield post("explicit-false", {"setup_completed": False})
    yield get("setup-reopened", **(owner | {"language": None, "setup_completed": 0}))

    yield post("empty-insert", {}, WRITER)
    yield get("writer-default-row", WRITER, **(fresh | {"setup_completed": 0}))
    yield post(
        "writer-complete", {"setup_completed": "YES", "language": "auto", "theme": "sunrise"}, WRITER, collect=True
    )
    yield get("writer-row", WRITER, setup_completed=1, language=None, theme="sunrise")
    yield get("viewer-still-isolated", VIEWER, **viewer, setup_completed=1)


def replay(source, candidate, probes):
    payload = json.dumps(probes, allow_nan=False).encode()

    def run(command, cwd, work, timeout):
        env = {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}
        output = subprocess.check_output(command, env=env, input=payload, cwd=cwd, timeout=timeout)
        replies = json.loads(output)
        if not isinstance(replies, list) or len(replies) != len(probes):
            raise ValueError(f"Expected {len(probes)} replies from {command[0]}")
        return replies

    with TemporaryDirectory(prefix="preferences-asgi-") as folder:
        work = Path(folder).resolve()
        reference = run([sys.executable, "-IB", HERE / "reference.py", work / "data"], source, work, 90)
    with TemporaryDirectory(prefix="preferences-tower-") as folder:
        work = Path(folder).resolve()
        return reference, run([candidate], work, work, 30)


def unique_object(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("Duplicate JSON key")
    return result


def unexpected_number(raw):
    raise ValueError(f"Unexpected JSON number {raw}")


def decode(reply, status, intent):
    if not isinstance(reply, list) or len(reply) != 4:
        raise ValueError("Malformed preferences response")
    code, mime, raw, requested = reply
    if json.dumps([code, mime, requested]) != json.dumps([status, "application/json", intent]):
        raise ValueError(f"Expected HTTP {status}, application/json, collection uid {intent}")
    return json.loads(
        raw, object_pairs_hook=unique_object, parse_float=unexpected_number, parse_constant=unexpected_number
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="trusted pinned Python server directory")
    parser.add_argument(
        "--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-preferences-http-replay"
    )
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    verify(source)
    print(f"Checking Python {PIN} against {candidate}", flush=True)
    steps = list(fixtures())
    if len(steps) != 42 or len({step[0] for step in steps}) != len(steps):
        raise SystemExit("Expected 42 uniquely named preferences and mode requests")
    created = {}
    updated = {}
    for index, (_, probe, status, facts, _) in enumerate(steps):
        probe["now"] = (datetime(2024, 3, 1, 1, 30) + timedelta(seconds=index)).isoformat(" ")
        if status == 200 and probe["path"] == PREFS:
            uid = probe["caller"][0]
            if probe["method"] == "POST":
                created.setdefault(uid, probe["now"])
                updated[uid] = probe["now"]
            elif uid in created:
                facts.update(user_id=uid, created_at=created[uid], updated_at=updated[uid])

    reference, actual = replay(source, candidate, [step[1] for step in steps])
    cases = []
    failures = set()
    for index, ((name, probe, status, facts, intent), left, right) in enumerate(
        zip(steps, reference, actual, strict=True)
    ):
        cases.append(SERVER["Case"](name, probe["path"], status=status, method=probe["method"]))
        label = f"{name} {probe['method']} {probe['path']}"
        try:
            expected = decode(left, status, intent)
            received = decode(right, status, intent)
            # Canonical JSON distinguishes a stored integer flag from a fresh boolean.
            if any(json.dumps(expected[k]) != json.dumps(v) for k, v in facts.items()):
                raise ValueError(f"Reference fixture did not match {facts}")
            if json.dumps(expected, sort_keys=True) != json.dumps(received, sort_keys=True):
                raise ValueError("Different response bodies")
        except (ValueError, KeyError, TypeError) as exc:
            failures.add(index)
            print(f"FAILED {label}: {exc}\nASGI {left}\nTower {right}", file=sys.stderr)
        else:
            print(f"Matched {label} ({status})")
    SERVER["coverage"](cases, cases, failures)
    if failures:
        raise SystemExit(f"{len(failures)} of {len(steps)} requests failed")
    print(f"Matched all {len(steps)} preferences and mode requests.")


if __name__ == "__main__":
    main()
