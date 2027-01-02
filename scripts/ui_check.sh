#!/usr/bin/env bash
# With a URL, check a running UI. --onboarding and --first-boot start a
# fresh UI with the project's Python on PATH. --hint-sanitizer needs only Chrome.
#
# Verifies in a real browser what static analysis cannot see: that no CSP
# violation fires and no handler silently stopped working.
set -euo pipefail

cd "$(dirname "$0")/.."
MODE="${1:-http://127.0.0.1:8099/onboarding}"

CHROME=""
for candidate in \
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
  "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser" \
  "$(command -v google-chrome || true)" \
  "$(command -v chromium || true)"; do
  if [ -x "$candidate" ]; then CHROME="$candidate"; break; fi
done
if [ -z "$CHROME" ]; then
  echo "No Chrome/Chromium found. This check needs a real browser engine; a" >&2
  echo "static parse cannot see a CSP violation." >&2
  exit 2
fi

UI_PID=""
CHROME_PID=""
WORK="$(mktemp -d "${TMPDIR:-/tmp}/cashpilot-ui.XXXXXXXX")"
# shellcheck disable=SC2329 # Called by the EXIT trap.
cleanup() {
  local status=$? delay
  if [[ -n "$UI_PID" ]]; then
    kill "$UI_PID" 2>/dev/null || true
    wait "$UI_PID" 2>/dev/null || true
  fi
  if [[ -n "$CHROME_PID" ]]; then
    kill "$CHROME_PID" 2>/dev/null || true
    wait "$CHROME_PID" 2>/dev/null || true
  fi
  # A Chrome child can still write to the profile after its parent exits.
  # Keep the browser result and only report removal errors that persist.
  for delay in 0.1 0.3 1; do
    if rm -rf -- "$WORK" 2>/dev/null; then
      exit "$status"
    fi
    sleep "$delay" || break
  done
  if ! rm -rf -- "$WORK"; then
    echo "Could not remove browser check directory: $WORK" >&2
    if [[ "$status" == 0 ]]; then status=2; fi
  fi
  exit "$status"
}
trap cleanup EXIT

# Chrome chooses a free port and records it in its private profile. Never
# drive an unrelated browser already listening on the default port.
"$CHROME" --headless=new --disable-gpu --no-first-run \
  --remote-debugging-port=0 --user-data-dir="$WORK/profile" about:blank \
  >"$WORK/chrome.log" 2>&1 &
CHROME_PID=$!
ready=false
for _ in {1..30}; do
  kill -0 "$CHROME_PID" 2>/dev/null || break
  if [[ -s "$WORK/profile/DevToolsActivePort" ]] &&
     read -r port < "$WORK/profile/DevToolsActivePort" &&
     [[ "$port" =~ ^[1-9][0-9]*$ ]] &&
     curl -fs -m 2 "http://127.0.0.1:$port/json/version" >/dev/null; then
    export CHROME_DEBUG_PORT="$port"
    ready=true
    break
  fi
  sleep 1
done
if [[ "$ready" != true ]]; then
  echo "Chrome did not start. Last startup messages:" >&2
  tail -n 12 "$WORK/chrome.log" >&2 || true
  exit 2
fi
case "$MODE" in
  --hint-sanitizer) node scripts/hint_sanitizer_check.mjs; exit ;;
  --onboarding|--first-boot) ;;
  *) node scripts/ui_check.mjs "$MODE"; exit ;;
esac

# Keep the fresh install and its startup log private. Only the first-boot
# check needs the single-use value, passed on stdin, never on the command line.
# The log exists before the server starts: the loop below reads it at once,
# and the server in the background may not have opened it yet.
: >"$WORK/ui.log"
CASHPILOT_DATA_DIR="$WORK/data" CASHPILOT_FLEET_DIR="$WORK/fleet" \
  CASHPILOT_FLEET_PORT=off CASHPILOT_UPDATE_CHECK=0 \
  python -m uvicorn app.main:app --host 127.0.0.1 --port 0 >"$WORK/ui.log" 2>&1 &
UI_PID=$!
for _ in {1..60}; do
  kill -0 "$UI_PID" 2>/dev/null || break
  base=$(sed -nE 's|.*Uvicorn running on (http://127\.0\.0\.1:[0-9]+).*|\1|p' "$WORK/ui.log")
  if [[ -n "$base" ]] && curl -fs -m 2 "$base/onboarding" >/dev/null; then
    if [[ "$MODE" == --onboarding ]]; then
      node scripts/ui_check.mjs "$base/onboarding"
    else
      python -c '
import sys
from app.setup_token import LOG_MARKER

for line in sys.stdin:
    _, marker, rest = line.partition(LOG_MARKER + ": ")
    if marker:
        print(rest.split()[0])
        break
' < "$WORK/ui.log" |
        node scripts/first_boot_check.mjs "$base" -
    fi
    exit
  fi
  sleep 1
done
echo "The fresh UI did not start or serve onboarding" >&2
exit 2
