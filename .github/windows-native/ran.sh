#!/usr/bin/env bash
# Trial branch only. ran.sh LOG TEST...: each test ran and was green, so none was filtered out.
set -euo pipefail
log="$RUNNER_TEMP/$1.log"
shift
rc=0
for test in "$@"; do
  grep -E "^test ([a-z0-9_]+::)*$test \.\.\. ok" "$log" || { echo "::error::not run or not green: $test"; rc=1; }
done
exit $rc
