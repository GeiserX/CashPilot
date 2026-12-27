#!/usr/bin/env bash
# Trial branch only. count.sh LOG [CRATE...]: the names and the totals of the tests of each crate in
# this log of cargo. Red when one of the named crates, or without names the whole log, ran no test.
set -euo pipefail
log="$RUNNER_TEMP/$1.log"
shift
[ -s "$log" ] || { echo "::error::there is no log"; exit 1; }
tr -d '\r' < "$log" | awk '
  function of(name) {
    crate = name
    if (!(crate in passed)) { order[++n] = crate; passed[crate] = failed[crate] = ignored[crate] = 0 }
  }
  /^ +Running / {
    gsub(/\\/, "/")
    at = index($0, "/build/")
    name = at ? substr($0, at + 7) : "unknown"
    sub(/\/.*/, "", name)
    of(name)
    next
  }
  /^ +Doc-tests / { of($2); next }
  /^test result:/ { passed[crate] += $4; failed[crate] += $6; ignored[crate] += $8 }
  # The files without a harness say it in their own words.
  /^[a-z_]+( \(windows\))?: [0-9]+ passed; [0-9]+ failed/ {
    line = $0; sub(/^[^:]*: /, "", line); split(line, own, " ")
    passed[crate] += own[1]; failed[crate] += own[3]
  }
  /^test .* \.\.\. / && !/^test result:/ { names[crate] = names[crate] "  " $0 "\n" }
  END {
    for (i = 1; i <= n; i++) {
      crate = order[i]
      printf "::group::%s\n%s::endgroup::\n", crate, names[crate]
      printf "TOTAL %s %d passed, %d failed, %d ignored\n", crate, passed[crate], failed[crate], ignored[crate]
    }
  }' > "$log.count"
grep -v '^TOTAL ' "$log.count" || true
rc=0
{
  echo "### $(basename "$log" .log)"
  echo '```'
  sed -n 's/^TOTAL //p' "$log.count"
  echo "the red ones:"
  tr -d '\r' < "$log" | grep -E '^test .* FAILED$|panicked at |could not compile|^error' | sort -u || echo "none"
  echo '```'
} | tee -a "$GITHUB_STEP_SUMMARY"
ran() { awk -v crate="$1" '$1 == "TOTAL" && (crate == "" || $2 == crate) { n += $3 + $5 } END { print n + 0 }' "$log.count"; }
[ $# -gt 0 ] || set -- ""
for crate in "$@"; do
  [ "$(ran "$crate")" -gt 0 ] || { echo "::error::${crate:-every crate} ran 0 tests"; rc=1; }
done
exit $rc
