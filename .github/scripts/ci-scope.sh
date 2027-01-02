#!/usr/bin/env bash
# Says how much of the CI a pull request needs, from the files that it changes.
#
#   ci-scope.sh desktop   prints desktop=false when nothing changed that the Desktop is built
#                         from. Its own jobs are then left out, and the workspace is
#                         tested on Linux only.
#   ci-scope.sh tests     prints tests=<files>: the Python tests to run. For a change in rust/
#                         or the documentation alone these are the tests that read such files.
#
# A branch with "train" in its name is a train, a pull request that joins others. That name is
# what gives it the full run, so every train needs it.
#
# Everything runs for a push, for a train, and whenever this script cannot tell: a file that it
# does not know, no list of changes, a command that fails. ci-scope.test.sh holds it to that.
#
# It reads the merge commit that GitHub checks out for a pull request, so the checkout needs
# fetch-depth: 2. EVENT, HEAD_REF and HEAD_SHA come from the event.
set -uo pipefail

# The crates that the Desktop is built from, and after them the others, as "in <folder>" and
# "out <folder>". Crates that only a test needs count for the packages the Desktop jobs test.
# A crate that is named after the Desktop counts before the Desktop uses it.
# shellcheck disable=SC2016 # the names with $ belong to jq
CRATES='
  .workspace_root as $root
  | (.packages | map({key: .name, value: {
      dir: (.manifest_path | ltrimstr($root + "/") | rtrimstr("/Cargo.toml")),
      build: [.dependencies[] | select(.path != null and .kind != "dev") | .name],
      test: [.dependencies[] | select(.path != null and .kind == "dev") | .name]}}) | from_entries) as $all
  | def closure: . as $now | (. + [.[] | $all[.].build[]] | unique) as $next
      | if $next == $now then $now else $next | closure end;
  ["cashpilot-desktop", "cashpilot-desktop-runtime", "cashpilot-desktop-shell"] as $tested
  | [$all | keys[] | select(startswith("cashpilot-desktop-") and (endswith("-replay") | not))] as $named
  | ($tested + $named + [$tested[] | $all[.].test[]] | unique | closure) as $in
  | ($in[] | "in \($all[.].dir)"), (($all | keys) - $in | .[] | "out \($all[.].dir)")'

everything() {
  echo "Everything runs: $1." >&2
  return 1
}

# Writes the changed files to $changes, each ended by a zero byte.
read_changes() {
  [ "${EVENT:-}" = pull_request ] || everything "this is no pull request" || return
  case "${HEAD_REF:-}" in
  *train*) everything "this is a train" || return ;;
  esac
  local head
  head=$(git rev-parse --quiet --verify 'HEAD^2') || everything "the merge commit is missing" || return
  [ "$head" = "${HEAD_SHA:-}" ] || everything "the merge commit is of another head" || return
  # Without renames, a file that moved counts in both places.
  git diff --no-renames --name-only -z 'HEAD^1' HEAD > "$changes" || everything "the list of changes cannot be read" || return
  [ -s "$changes" ] || everything "the list of changes is empty"
}

desktop_may_wait() {
  read_changes || return
  local crates file
  crates=$(cargo metadata --manifest-path rust/Cargo.toml --no-deps --locked --format-version 1 | jq -er "$CRATES") ||
    everything "the crates of the Desktop cannot be read" || return
  while IFS= read -r -d '' file; do
    case "$file" in
    docs/*) continue ;;
    rust/apps/*/* | rust/crates/*/*) crate=$(cut -d/ -f2,3 <<< "$file") ;;
    rust/tools*/*) crate=$(cut -d/ -f2 <<< "$file") ;;
    */*) everything "the Desktop may use $file" || return ;;
    *.md) continue ;;
    *) everything "the Desktop may use $file" || return ;;
    esac
    grep -qxF "out $crate" <<< "$crates" || everything "the Desktop uses $file" || return
  done < "$changes"
}

# The tests that read the changed files, for a change in rust/ or the documentation alone.
# They name the folder, or go through every file.
narrow_tests() {
  read_changes || return
  local file words='ls-files|rglob|os\.walk|git grep'
  while IFS= read -r -d '' file; do
    case "$file" in
    *.py) everything "$file is Python" || return ;;
    rust/*) words+='|(^|[^t])rust' ;; # not "trust"
    docs/*) words+='|docs|\.md' ;;
    */*) everything "a Python test may use $file" || return ;;
    *.md) words+='|docs|\.md' ;;
    *) everything "a Python test may use $file" || return ;;
    esac
  done < "$changes"
  grep -rlE --include='test_*.py' "$words" tests | LC_ALL=C sort | tr '\n' ' ' | sed 's/ $//'
}

changes=$(mktemp) || exit
trap 'rm -f "$changes"' EXIT
case "${1:-}" in
desktop)
  if desktop_may_wait; then
    echo "The Desktop is not built from these changes." >&2
    echo desktop=false
  else
    echo desktop=true
  fi
  ;;
tests)
  tests=$(narrow_tests) && [ -n "$tests" ] || tests=tests/
  echo "tests=$tests"
  ;;
*)
  echo "usage: ci-scope.sh desktop | tests" >&2
  exit 2
  ;;
esac
