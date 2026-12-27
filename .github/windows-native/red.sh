#!/usr/bin/env bash
# Trial branch only. red.sh PATCH SOURCE TEST TEXT: the test of desktop-runtime is green, and red with
# the code of before (PATCH changes only SOURCE), with TEXT, its own assertion. Runs in rust/. A build
# error is no red.
set -euo pipefail
fail() { echo "::error::$1"; exit 1; }
patch=$1 source=crates/desktop-runtime/src/$2 name=$3 text=$4
test=(cargo test --locked -p cashpilot-desktop-runtime --lib "$name")
"${test[@]}" 2>&1 | tee "$RUNNER_TEMP/green.log"
grep -qF 'test result: ok. 1 passed; 0 failed' "$RUNNER_TEMP/green.log" || fail "it was not green before"
# Not the file of the checkout: that one can have the line ends of Windows.
git show "HEAD:.github/windows-native/$patch" > "$RUNNER_TEMP/before.patch"
trap 'git checkout -q -- "$source"' EXIT
(cd .. && git apply --ignore-whitespace "$RUNNER_TEMP/before.patch")
test "$(git diff --name-only)" = "rust/$source" || fail "the patch changed something else"
"${test[@]}" --no-run || fail "it does not build"
rc=0
"${test[@]}" > "$RUNNER_TEMP/red.log" 2>&1 || rc=$?
cat "$RUNNER_TEMP/red.log"
test "$rc" -ne 0 || fail "it is green with the code of before"
grep -qF 'test result: FAILED. 0 passed; 1 failed' "$RUNNER_TEMP/red.log" || fail "it failed, but not in the one test"
grep -qF "$text" "$RUNNER_TEMP/red.log" || fail "it failed, but not with its own assertion"
echo "Red as expected with $patch: $(grep -m1 -F "$text" "$RUNNER_TEMP/red.log")" | tee -a "$GITHUB_STEP_SUMMARY"
