"""Compare the same synthetic readings against independently pinned Python implementations and Rust."""

import argparse
import json
import runpy
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

LEGACY = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
HISTORY = runpy.run_path(str(Path(__file__).resolve().parents[1] / "account-history/check.py"))
MAPPING = HISTORY["PIN"]
REFERENCE = Path(__file__).resolve().with_name("reference.py")
ACCOUNTS = {"server": "00000000-0000-4000-8000-000000000001", "desktop": "00000000-0000-4000-8000-000000000002"}


def row(day, balance, source="server", *, tagged=False, currency="USD", **fields):
    if tagged:
        fields["account_id"] = ACCOUNTS[source]
    return dict(day=day, balance=balance, source=source, currency=currency, **fields)


def mirror(tagged=False):
    return [row(day, day + 12, source, tagged=tagged) for source in ACCOUNTS for day in (-2, -1, 0)]


def currency_change(source="server", tagged=False):
    return [
        row(-4, 50, source, tagged=tagged),
        *[
            row(day, day + 4, source, tagged=tagged, currency="XMR", fx_rate_usd=rate)
            for day, rate in zip(range(-3, 1), [10, None, 12, 13], strict=True)
        ],
    ]


def case(rows, *, late=(), scope=None, unit="USD"):
    return dict(rows=rows, late=late, scope=scope, unit=unit)


def fixtures(mapping):
    settlement = [row(day, balance, earned=day + 12) for day, balance in [(-2, 10), (-1, 1), (0, 2)]]
    yield "settlement", case(settlement)
    yield "flat", case([row(-1, 7, "desktop")], late=[row(0, 7, "desktop")])
    yield "late-close", case(settlement, late=[row(0, 2.25, "desktop")])
    yield "switch", case(currency_change(), unit="XMR")
    yield "untagged", case(mirror(), scope="history" if mapping else None)
    if mapping:
        backfill = [row(-3, 9, source, tagged=True) for source in ACCOUNTS]
        yield "distinct-to-linked", case(mirror(True), scope="history", late=backfill * 2)
        yield "future", case(mirror(True), scope="future")
        yield (
            "overlap",
            case(
                [
                    *(dict(r, account_id=ACCOUNTS["server"]) for r in settlement),
                    row(-3, 9, "desktop", tagged=True),
                    row(-2, 10.25, "desktop", tagged=True),
                    row(-1, 1.25, "desktop", tagged=True),
                ],
                scope="history",
            ),
        )
        yield (
            "fallback",
            case(
                [
                    row(-2, 10, tagged=True, earned=10),
                    row(-1, 11, "desktop", tagged=True),
                    row(0, 1, tagged=True, earned=12),
                ],
                scope="history",
            ),
        )
        yield (
            "linked-switch",
            case([r for source in ACCOUNTS for r in currency_change(source, True)], scope="history", unit="XMR"),
        )


# Exact pairs (legacy Python, Rust) for historical query differences. An
# unexpected change on EITHER side, including convergence, requires review.
MIRROR_HISTORY = [[day, "USD", 12 + day] for day in (-2, -1, 0)]
SERVER_HISTORY = [[-2, "USD", 10], [-1, "USD", 1], [0, "USD", 2]]
LEGACY_DIFFERENCES = {
    ("untagged", "initial"): {
        "dashboard_usd": (24, 12),
        "history": (sorted(MIRROR_HISTORY * 2), MIRROR_HISTORY),
        "services": ([["USD", 12, 11, 12]] * 4, [["USD", 12, 11, 12]]),
    },
    ("late-close", "imported"): {
        "dashboard_usd": (4.25, 2.25),
        "history": (SERVER_HISTORY + [[0, "USD", 2.25]], SERVER_HISTORY[:-1] + [[0, "USD", 2.25]]),
        "services": ([["USD", 2, 1, 2], ["USD", 2.25, 1, 2.25]], [["USD", 2.25, 1, 2.25]]),
    },
    ("switch", "initial"): {"dashboard_usd": (50, 0)},
}


def verify(source, pin):
    def git(*args):
        return subprocess.check_output(["git", "-C", source, *args], text=True, timeout=30).strip()

    if git("rev-parse", "HEAD") != pin or git("rev-parse", "--show-prefix"):
        raise SystemExit(f"Expected checkout root at {pin} in {source}")
    git("diff", "--no-ext-diff", "--quiet", "HEAD", "--", "app", "pyproject.toml", "uv.lock")
    if git("ls-files", "--others", "--exclude-standard", "--", "app"):
        raise SystemExit(f"Untracked app files under {source}")


def run(command, cwd, payload):
    result = subprocess.run(
        command, cwd=cwd, env={}, input=payload, stdout=subprocess.PIPE, check=True, timeout=45, text=True
    )
    data = json.loads(result.stdout)
    for name, snapshot in data.items():
        if name != "review":
            # Python's per-series order uses random registration IDs.
            snapshot["steps"].sort(key=json.dumps)
    return data


def compare(label, name, expected, actual):
    if expected.keys() != actual.keys():
        raise SystemExit(f"{label}/{name} differing phases {expected.keys()} vs {actual.keys()}")
    for phase, reference in expected.items():
        candidate = actual[phase]
        if reference.keys() != candidate.keys():
            raise SystemExit(f"{label}/{name}/{phase} differing fields {reference.keys()} vs {candidate.keys()}")
        differences = LEGACY_DIFFERENCES.get((name, phase), {}) if label == "legacy" else {}
        for field in reference.keys() | differences.keys():
            pair = reference[field], candidate[field]
            target = differences.get(field, (reference[field], reference[field]))
            if pair != target:
                raise SystemExit(f"{label}/{name}/{phase}/{field} (Python, Rust) expected {target!r}, got {pair!r}")
            if field in differences:
                print(f"Known difference {label}/{name}/{phase}/{field} Python {pair[0]} Rust {pair[1]}")
    if name == "late-close":
        for side, result in [("Python", expected), ("Rust", actual)]:
            close = result["imported"]
            if (close["latest"], close["latest_usd"], close["daily_rate"]) != (2.25, 2.25, 1.125):
                raise SystemExit(f"{label}/{name}/{side} expected the later untagged close and its daily rate")
    if "review" in expected:
        if expected["initial"] != expected["previewed"] or expected["initial"] != expected["refused"]:
            raise SystemExit(f"{label}/{name} changed before approval")
        if expected["initial"]["raw"] != expected["approved"]["raw"]:
            raise SystemExit(f"{label}/{name} rewrote history on approval")
    if name == "distinct-to-linked":
        for phase, target in [("initial", (24, 4)), ("approved", (12, 2)), ("imported", (12, 3))]:
            report = expected[phase]
            if (report["dashboard_usd"], report["accrued_usd"]) != target:
                raise SystemExit(f"{label}/{name}/{phase} expected balance and gain {target}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy", type=Path)
    parser.add_argument("--mapping", type=Path)
    parser.add_argument("--candidate", type=Path, required=True)
    args = parser.parse_args()
    if not args.legacy and not args.mapping:
        parser.error("Supply --legacy, --mapping or both")
    candidate = args.candidate.resolve(strict=True)
    failures = []
    for label, source, pin in [("legacy", args.legacy, LEGACY), ("mapping", args.mapping, MAPPING)]:
        if source is None:
            continue
        verify(source, pin)
        if label == "mapping":
            HISTORY["verify"](source)
        print(f"Checking {label} {pin}", flush=True)
        cases = list(fixtures(label == "mapping"))
        start = len(failures)
        for name, fixture in cases:
            payload = json.dumps(fixture, allow_nan=False)
            print(f"Running {label}/{name}", flush=True)
            reference = run([sys.executable, "-IB", REFERENCE, label], source, payload)
            with TemporaryDirectory() as work:
                request = json.dumps(dict(fixture, mapping=label == "mapping"), allow_nan=False)
                actual = run([candidate], work, request)
            try:
                compare(label, name, reference, actual)
            except SystemExit as exc:
                failures.append(f"{label}/{name}")
                print(str(exc), file=sys.stderr, flush=True)
        print(f"{label} passed {len(cases) - (len(failures) - start)}/{len(cases)} cases")
    if failures:
        raise SystemExit(f"Ledger discrepancies in {', '.join(failures)}")


if __name__ == "__main__":
    main()
