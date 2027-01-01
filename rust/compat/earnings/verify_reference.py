"""Fail early if any account comparison targets a different mapping revision."""

import argparse
import runpy
from hashlib import sha256
from pathlib import Path

COMPAT = Path(__file__).resolve().parents[1]
BALANCE_TESTS = "3adf9de0769d172d2cb500bd55e98da7d284a43383f42274e797906268b82bac"


def checker(name):
    return runpy.run_path(str(COMPAT / name / "check.py"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    source = parser.parse_args().source.resolve(strict=True)
    ledger = checker("earnings")
    history = ledger["HISTORY"]  # Also used by imports, decisions, views and income.
    income = checker("account-income")
    decisions = checker("account-decisions")
    pin = history["PIN"]
    if pin != income["PIN"] or pin != decisions["history"].PIN:
        raise SystemExit("Review the account decisions and income fixtures against the same revision")
    ledger["verify"](source, pin)
    # Includes the collector registry, whose isolated eligibility test also
    # checks its own file digest before extracting the pure selection rule.
    history["verify"](source)
    if sha256((source / "tests/test_account_mapping.py").read_bytes()).hexdigest() != decisions["TEST_DIGEST"]:
        raise SystemExit(f"Review the mapping regression cases at {pin}")
    if sha256((source / "tests/test_balance_snapshots.py").read_bytes()).hexdigest() != BALANCE_TESTS:
        raise SystemExit(f"Review the balance snapshot regression cases at {pin}")
    print(f"Verified mapping source, fixtures and dependency inputs at {pin}")


if __name__ == "__main__":
    main()
