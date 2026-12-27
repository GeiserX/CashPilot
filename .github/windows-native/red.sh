#!/usr/bin/env bash
# Trial branch only. red.sh PATCH TEST TEXT: the test was green, and with the patch it has to fail
# with this text. Runs in rust/. The changed program is built first, so a build error is no red.
set -euo pipefail
name=$1 file=$2 text=$3
source=crates/desktop-runtime/src/process_probe.rs
log="$RUNNER_TEMP/$name-$file.log"
fail() { echo "::error::$name, $file: $1"; exit 1; }
grep -qE "^$file( \(windows\))?: [1-9][0-9]* passed; 0 failed" "$RUNNER_TEMP/native.log" || fail "it was not green before"
# Not the file of the checkout: that one can have the line ends of Windows.
git show "HEAD:.github/windows-native/$name.patch" > "$RUNNER_TEMP/$name.patch"
trap 'git checkout -q -- "$source"' EXIT
(cd .. && git apply --ignore-whitespace "$RUNNER_TEMP/$name.patch")
test "$(git diff --name-only)" = "rust/$source" || fail "the patch changed something else"
test=(cargo test --locked -p cashpilot-desktop-native --test "$file")
"${test[@]}" --no-run || fail "it does not build"
rc=0
"${test[@]}" > "$log" 2>&1 || rc=$?
cat "$log"
test "$rc" -ne 0 || fail "it is green without the guarantee"
grep -qF "$text" "$log" || fail "it failed, but not with its own assertion"
echo "Red as expected: $name, $file (exit $rc): $(grep -F -m1 "$text" "$log")" | tee -a "$GITHUB_STEP_SUMMARY"
