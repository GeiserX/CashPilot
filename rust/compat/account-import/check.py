"""Compare successful worker imports and each committed close against pinned Python."""

import argparse
import json
import shutil
import sys
from datetime import timedelta
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "account-history"))
import check as history  # noqa: E402
import reference as fixture  # noqa: E402
from imports import snapshot  # noqa: E402


def cases(today):
    # Backfill before the six seeded closes. Reuse a local UUID across workers.
    date = (fixture.EPOCH + timedelta(days=today - 4)).isoformat()
    row = {"slug": "grass", "date": date, "balance": 9}
    tagged = dict(row, account_id=fixture.ACCOUNTS["desktop"], currency="xmr", fx_rate_usd=15.5)
    other = dict(tagged, account_id=fixture.ACCOUNTS["server"], balance=11)
    unknown = [dict(row, slug=slug) for slug in ("zzz", " aaa ", "zzz ", " ", "")]
    skipped = ["(blank)", "aaa", "zzz"]
    mixed = {
        "client_id": " desktop\t",
        "readings": [dict(tagged, slug=" grass ", date=f"\t{date} "), *unknown],
    }
    duplicate = [
        dict(tagged, balance=10, fx_rate_usd=None),
        dict(tagged, balance=12, fx_rate_usd=16),
        dict(tagged, balance=12, fx_rate_usd=17),
    ]

    # Trusted caller, wire body, acknowledged rows, skipped slugs, total stored closes.
    yield "empty", "desktop", {"client_id": "desktop"}, 0, [], 6
    yield "skipped", "desktop", {"client_id": "desktop", "readings": unknown}, 0, skipped, 6
    yield "whitespace", "desktop", mixed, 1, skipped, 7
    yield "retry", "desktop", mixed, 1, skipped, 7
    yield "duplicate", "desktop", {"client_id": "desktop", "readings": duplicate}, 3, [], 7
    yield "tagged", "desktop", {"client_id": "desktop", "readings": [other]}, 1, [], 8
    yield "second", "second", {"client_id": "second", "readings": [tagged]}, 1, [], 9
    yield "legacy", "desktop", {"client_id": "desktop", "readings": [row]}, 1, [], 10
    yield "legacy-retry", "desktop", {"client_id": "desktop", "readings": [row]}, 1, [], 10
    for name, change in (
        ("padded-unit", dict(currency=" xmr ")),
        ("zero-quote", dict(currency="xmr", balance=13, fx_rate_usd=0)),
        ("empty-unit", dict(currency="", fx_rate_usd=None)),
    ):
        yield name, "second", {"client_id": "second", "readings": [tagged | change]}, 1, [], 10


def differences(label, actual, expected):
    # Preserve JSON types (in particular false != 0), fields and array order.
    if isinstance(expected, list) and isinstance(actual, list) and len(actual) == len(expected):
        for i, (a, e) in enumerate(zip(actual, expected, strict=True)):
            yield from differences(f"{label}/{i}", a, e)
    elif isinstance(expected, dict) and isinstance(actual, dict) and actual.keys() == expected.keys():
        for key, value in expected.items():
            yield from differences(f"{label}/{key}", actual[key], value)
    elif type(actual) is not type(expected) or actual != expected:
        yield f"{label} expected {expected!r}, got {actual!r}"


def replay(source, candidate, root):
    seed, python, rust = root / "seed", root / "python", root / "rust"
    today = history.run([sys.executable, "-IB", history.REFERENCE, seed, "separate"], source)["today"]
    before = history.fingerprint(seed)
    database = seed / "cashpilot.db"
    rust.mkdir(mode=0o700)
    target = rust / "import-fixture.sqlite"
    shutil.copyfile(database, target)
    initial = snapshot(target)
    if len(initial["closes"]) != 6:
        raise SystemExit("Expected six synthetic closes")

    steps = list(cases(today))
    requests = [(caller, json.dumps(body, allow_nan=False)) for _, caller, body, *_ in steps]
    expected = history.run([sys.executable, "-IB", HERE / "imports.py", python, database, json.dumps(requests)], source)
    if history.fingerprint(seed) != before:
        raise SystemExit("Python changed the seed")
    final = snapshot(python / "cashpilot.db")
    if any(final[key] != expected[-1][key] for key in final):
        raise SystemExit("Closing the Python writer changed the reported state")

    failed = []
    for step, request, report in zip(steps, requests, expected, strict=True):
        name, caller, _, imported, skipped, count = step
        reply = {"status": "ok", "source": caller, "imported": imported, "skipped": skipped}
        if report["response"] != reply or len(report["closes"]) != count or report["closes"][:6] != initial["closes"]:
            raise SystemExit(f"{name} unexpected reference response, close count or seed rows")
        response = history.run([candidate, caller, str(today * 86400), request[1]], rust)
        actual = {"response": response, **snapshot(target)}
        errors = list(differences(name, actual, report))
        if errors:
            failed.append(name)
            for message in errors:
                print(message, file=sys.stderr)
        else:
            print(f"{name} matched response and {count} stored closes", flush=True)
    if history.fingerprint(seed) != before:
        raise SystemExit("Rust changed the seed")
    if failed:
        raise SystemExit(f"Import mismatches in {', '.join(failed)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    history.verify(source)
    print(f"Comparing worker imports against Python {history.PIN}", flush=True)
    with TemporaryDirectory(prefix="account-import-") as directory:
        replay(source, candidate, Path(directory).resolve())


if __name__ == "__main__":
    main()
