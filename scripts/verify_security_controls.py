#!/usr/bin/env python3
"""Run the pytest suites behind each security control and write verified.json.

Each control maps to one or more pytest node IDs. Every control runs in its own
pytest invocation so a failure in one control is recorded accurately without
hiding the results of the others. A control passes only when pytest exits 0, at
least one test passed, and no test was skipped, deselected, xfailed or xpassed.
Exits 0 only when every control passes; exits 1 otherwise so CI goes red.

Output schema (one top-level key per control):
    {
      "<control>": {
        "test_ids": ["tests/...::..."],
        "passed": true,
        "verified_at": "YYYY-MM-DD",
        "commit": "<40-char git SHA>"
      }
    }
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import re
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

CONTROL_TESTS: dict[str, list[str]] = {
    # The worker has no raw socket, the proxy is pinned by digest and holds the
    # socket read-only, the shipped policy refuses privileged containers, and
    # each policy check is shown to fail on a broken policy.
    "socket_proxy": [
        "tests/test_socket_proxy.py::test_the_worker_has_no_socket_and_reaches_docker_through_the_proxy",
        "tests/test_socket_proxy.py::test_the_proxy_is_pinned_and_holds_the_socket_read_only",
        "tests/test_socket_proxy.py::test_the_shipped_policy_has_no_problems",
        "tests/test_socket_proxy.py::test_each_policy_check_can_fail",
        "tests/test_socket_proxy.py::test_every_compose_file_carries_the_generated_policy",
        "tests/test_worker_api_coverage.py::TestValidateDeploySpecRejections::test_privileged_rejected",
    ],
    # The ruleset drops the LAN, tailnet, metadata and the host; a new install
    # resolves to the fence and defaults to auto; a deploy lands behind it.
    "lan_fence": [
        "tests/test_lan_fence.py::TestTheRuleset",
        "tests/test_lan_fence.py::TestModes",
        "tests/test_lan_fence.py::TestDeploys",
    ],
    # cap_drop ALL, no-new-privileges, privileged=False, per-slug capabilities
    # and the 512 process limit.
    "min_capabilities": [
        "tests/test_worker_resources.py::TestDeployRawHardening",
        "tests/test_worker_resources.py::TestCapabilitiesArePerSlug",
        "tests/test_worker_resources.py::TestPidsLimitParsing",
    ],
    # Every deployable catalog image is pinned, and a dead or broken entry
    # (some carry unpinned images) cannot be deployed.
    "digest_pinning": [
        "tests/test_catalog_image_pins.py::test_active_and_beta_catalog_images_are_digest_pinned",
        "tests/test_main_deploy_routes.py::TestApiDeploy::test_deploy_dead_service",
        "tests/test_main_deploy_routes.py::TestApiDeploy::test_deploy_broken_service_refused",
    ],
    # Stored credentials are ciphertext in the database, not only that a key exists.
    "encrypted_logins": [
        "tests/test_secure_defaults.py::TestConfigCiphertext::test_a_collector_password_is_stored_with_the_enc_prefix",
        "tests/test_database.py::TestConfig::test_secret_key_encrypted",
        "tests/test_database.py::TestEncryption::test_encrypt_decrypt_round_trip",
        "tests/test_beads_batch_20.py::TestLegacyPlaintextIsEncryptedOnUpgrade::test_a_legacy_password_stops_being_readable_at_rest",
        "tests/test_deployed_spec.py::TestSpecPersistence::test_the_stored_spec_is_encrypted_at_rest",
        "tests/test_encryption_key.py::test_generates_and_persists_a_key_when_none_exists",
        "tests/test_encryption_key.py::test_key_file_wins_over_the_data_folder_and_the_variable",
        "tests/test_encryption_key.py::test_a_wrong_key_file_in_the_data_folder_is_refused",
    ],
}

# One "<count> <outcome>" pair of pytest's final summary line, for example
# "12 passed, 1 skipped, 3 deselected, 2 warnings in 4.20s".
_OUTCOME_RE = re.compile(r"\b(\d+) (passed|failed|errors?|skipped|deselected|xfailed|xpassed)\b")
_SUMMARY_LINE_RE = re.compile(r"\bin \d+(?:\.\d+)?s\b")
# Any of these means part of the control was not really run, so it is not verified.
_NOT_RUN = ("failed", "error", "skipped", "deselected", "xfailed", "xpassed")


def summary_counts(output: str) -> dict[str, int]:
    """Count the outcomes on pytest's final summary line; empty if there is none."""
    for line in reversed(output.splitlines()):
        if _SUMMARY_LINE_RE.search(line):
            counts: dict[str, int] = {}
            for number, outcome in _OUTCOME_RE.findall(line):
                key = "error" if outcome.startswith("error") else outcome
                counts[key] = counts.get(key, 0) + int(number)
            return counts
    return {}


def resolve_commit(repo_root: Path) -> str:
    """Return the current HEAD commit SHA, or 'unknown' outside a git checkout."""
    proc = subprocess.run(
        ["git", "rev-parse", "HEAD"],
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=False,
    )
    sha = proc.stdout.strip()
    return sha if proc.returncode == 0 and sha else "unknown"


def run_control(
    control: str,
    test_ids: list[str],
    *,
    repo_root: Path = REPO_ROOT,
    python_exe: str = sys.executable,
    commit: str | None = None,
    verified_at: str | None = None,
) -> tuple[dict[str, object], str]:
    """Run pytest for one control and return (record, combined_output)."""
    if not test_ids:
        raise ValueError(f"Control {control!r} has no test_ids configured")

    cmd = [python_exe, "-m", "pytest", "-q", "--no-header", "--tb=short", *test_ids]
    proc = subprocess.run(
        cmd,
        cwd=repo_root,
        capture_output=True,
        text=True,
        check=False,
    )
    output = (proc.stdout or "") + (proc.stderr or "")
    counts = summary_counts(output)
    # Require exit 0, at least one passed test, and nothing skipped, deselected,
    # xfailed or xpassed: pytest exits 0 for those too, and a control whose test
    # did not run is not verified.
    passed = (
        proc.returncode == 0 and counts.get("passed", 0) > 0 and not any(counts.get(outcome, 0) for outcome in _NOT_RUN)
    )

    record: dict[str, object] = {
        "test_ids": list(test_ids),
        "passed": passed,
        "verified_at": verified_at or dt.datetime.now(dt.UTC).strftime("%Y-%m-%d"),
        "commit": commit or resolve_commit(repo_root),
    }
    return record, output


def verify_all(
    controls: dict[str, list[str]] | None = None,
    *,
    repo_root: Path = REPO_ROOT,
    python_exe: str = sys.executable,
    commit: str | None = None,
    verified_at: str | None = None,
) -> tuple[dict[str, dict[str, object]], list[str]]:
    """Run all configured controls and return (stamp_map, failed_control_names)."""
    mapping = controls if controls is not None else CONTROL_TESTS
    sha = commit or resolve_commit(repo_root)
    stamp_date = verified_at or dt.datetime.now(dt.UTC).strftime("%Y-%m-%d")
    results: dict[str, dict[str, object]] = {}
    failed: list[str] = []

    for name, node_ids in mapping.items():
        record, output = run_control(
            name,
            node_ids,
            repo_root=repo_root,
            python_exe=python_exe,
            commit=sha,
            verified_at=stamp_date,
        )
        results[name] = record
        status = "PASS" if record["passed"] else "FAIL"
        print(f"[{status}] {name} ({len(node_ids)} test target(s))")
        if not record["passed"]:
            failed.append(name)
            print(output.rstrip(), file=sys.stderr)

    return results, failed


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify security controls via pytest and write a verified.json stamp.",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=Path("verified.json"),
        help="Path to write the JSON stamp (default: verified.json).",
    )
    parser.add_argument(
        "--control",
        action="append",
        dest="controls",
        help="Run only the named control(s). May be repeated.",
    )
    parser.add_argument(
        "--commit",
        default=None,
        help="Override the recorded commit SHA (defaults to git rev-parse HEAD).",
    )
    args = parser.parse_args(argv)

    if args.controls:
        unknown = [c for c in args.controls if c not in CONTROL_TESTS]
        if unknown:
            print(f"Unknown control(s): {', '.join(unknown)}", file=sys.stderr)
            return 2
        selected = {c: CONTROL_TESTS[c] for c in args.controls}
    else:
        selected = CONTROL_TESTS

    results, failed = verify_all(selected, commit=args.commit)

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(results, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"Wrote {args.output} ({len(results) - len(failed)}/{len(results)} controls passed)")

    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
