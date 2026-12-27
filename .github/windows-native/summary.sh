#!/usr/bin/env bash
# Trial branch only. Writes the results of the named logs into the summary of the job.
set -euo pipefail
{
  for name in "$@"; do
    log="$RUNNER_TEMP/$name.log"
    echo "### cashpilot-desktop-$name"
    [ -s "$log" ] || { echo "No test ran."; continue; }
    awk '/^test result:/ { p += $4; f += $6; i += $8 }
         END { printf "%d passed, %d failed, %d ignored\n", p, f, i }' "$log"
    echo '```'
    grep -E "^test .* FAILED$|panicked at |^native_gate|could not compile|^error" "$log" | sort -u || echo "no red test"
    echo '```'
    # A file whose tests are all for another system is green and shows nothing.
    awk '/^ +Running /     { if (file) print "No test ran in " file; file = $2 == "unittests" ? $3 : $2 }
         /^running [1-9]/  { file = "" }
         /: [1-9][0-9]* passed;/ { file = "" }
         /^ +Doc-tests /   { if (file) print "No test ran in " file; file = "" }
         END               { if (file) print "No test ran in " file }' "$log" | sed 's/$/  /'
    if [ "$name" = start ]; then
      echo "Known before this run: \`tests/fleet.rs:569\` and \`:629\` are unreliable and are being fixed,"
      echo "\`tests/start.rs:868\` is a real red. They still count as red here."
    fi
  done
} >> "$GITHUB_STEP_SUMMARY"
