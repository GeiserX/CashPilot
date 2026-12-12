"""Fail early if any account comparison targets a different mapping revision."""

import argparse
import runpy
from hashlib import sha256
from pathlib import Path

COMPAT = Path(__file__).resolve().parents[1]


def checker(name):
    return runpy.run_path(str(COMPAT / name / "check.py"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    source = parser.parse_args().source.resolve(strict=True)
    ledger = checker("earnings")  # Its merged ledger pin is checked by its own step.
    history = checker("account-history")  # Also used by imports, decisions, views and income.
    upgrade = checker("account-upgrade")
    income = checker("account-income")
    decisions = checker("account-decisions")
    pin = history["PIN"]
    if pin != upgrade["MAPPING"] or pin != income["PIN"] or pin != decisions["history"].PIN:
        raise SystemExit("Review the account upgrade, decisions and income fixtures against the same revision")
    if upgrade["DIGESTS"][pin] != history["SOURCE_DIGEST"]:
        raise SystemExit("Upgrade and history checks disagree about the mapping source digest")
    ledger["verify"](source, pin)
    # Includes the collector registry, whose isolated eligibility test also
    # checks its own file digest before extracting the pure selection rule.
    history["verify"](source)
    if sha256((source / "tests/test_account_mapping.py").read_bytes()).hexdigest() != decisions["TEST_DIGEST"]:
        raise SystemExit(f"Review the mapping regression cases at {pin}")
    print(f"Verified mapping source, fixtures and dependency inputs at {pin}")


if __name__ == "__main__":
    main()
