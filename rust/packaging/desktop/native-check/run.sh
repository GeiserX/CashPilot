#!/usr/bin/env bash
# Run the real-binary Mysterium (no-Docker) verification harness on Linux or macOS.
#
# Isolation guarantees:
# - Uses a disposable HOME inside a temporary workspace (never touches real ~/.mysterium).
# - Sets DOCKER_HOST to a nonexistent socket so Docker cannot be used.
# - Runs unit tests, full real-binary lifecycle, and exact negative-control checks.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PYTHON_BIN="${PYTHON_BIN:-python3}"

if ! command -v "$PYTHON_BIN" >/dev/null 2>&1; then
    echo "FAIL: python3 is required" >&2
    exit 1
fi

TMP_BASE="${TMPDIR:-/tmp}"
WORKDIR="$(mktemp -d "${TMP_BASE%/}/cp-native-check.XXXXXX")"
CACHE_DIR="${CASHPILOT_NATIVE_CACHE:-${WORKDIR}/cache}"
RUN_NEGATIVES="${RUN_NEGATIVES:-1}"

cleanup() {
    rm -rf "$WORKDIR"
}
trap cleanup EXIT

export HOME="${WORKDIR}/isolated-home"
export XDG_CONFIG_HOME="${HOME}/.config"
export XDG_DATA_HOME="${HOME}/.local/share"
export DOCKER_HOST="unix:///nonexistent/cashpilot-native-check-no-docker.sock"
mkdir -p "$HOME" "$CACHE_DIR"

echo "==> 1/3: Harness unit tests"
"$PYTHON_BIN" "${SCRIPT_DIR}/test_harness.py"

echo "==> 2/3: Real Mysterium lifecycle check (install -> start -> stop -> reinstall+start -> crash+restart -> remove)"
"$PYTHON_BIN" "${SCRIPT_DIR}/check_mysterium.py" \
    --cache-dir "$CACHE_DIR" \
    "$@"

if [ "$RUN_NEGATIVES" = "1" ]; then
    echo "==> 3/3: Real-binary negative-control proofs (each must exit 1 with exact FAIL message)"
    run_negative() {
        local mode="$1"
        local expected="$2"
        shift 2
        set +e
        OUT="$("$PYTHON_BIN" "${SCRIPT_DIR}/check_mysterium.py" \
            --cache-dir "$CACHE_DIR" \
            --negative-control "$mode" \
            "$@" 2>&1)"
        RC=$?
        set -e
        if [ "$RC" -ne 1 ]; then
            echo "FAIL: negative control '${mode}' exited ${RC} (expected 1)" >&2
            echo "$OUT" >&2
            exit 1
        fi
        if ! printf '%s\n' "$OUT" | grep -Fq "$expected"; then
            echo "FAIL: negative control '${mode}' did not emit expected '${expected}'" >&2
            echo "$OUT" >&2
            exit 1
        fi
        FIRST_FAIL="$(printf '%s\n' "$OUT" | grep -m1 -F "$expected")"
        echo "  negative-control[${mode}]: RED as expected (rc=${RC}) -> ${FIRST_FAIL}"
    }

    run_negative bad-sha256         "FAIL: SHA-256 mismatch" "$@"
    run_negative leaked-child       "FAIL: leaked process(es)" "$@"
    run_negative identity-corrupted "FAIL: identity keystore mismatch" "$@"
    run_negative identity-missing   "FAIL: identity keystore directory missing" "$@"
fi

echo "PASS: all native Mysterium checks and negative controls succeeded"
