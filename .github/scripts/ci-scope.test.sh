#!/usr/bin/env bash
# Runs ci-scope.sh on pull requests made up for it, in a copy of this repository. A wrong "no"
# there would leave checks out without a red mark anywhere.
set -euo pipefail
cd "$(dirname "$0")/../.."
script=${1:-$PWD/.github/scripts/ci-scope.sh}
workflows=${2:-$PWD/.github/workflows}
copy=$(mktemp -d)
trap 'cd "$OLDPWD" && git worktree remove --force "$copy/tree"; rm -rf "$copy"' EXIT
git worktree add --quiet --detach "$copy/tree" HEAD
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@localhost GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@localhost
cd "$copy/tree"
base=$(git rev-parse HEAD)
failed=0

# Checks out the merge of a pull request that changes these files. "-name" deletes one.
pull_request() {
  git checkout --quiet --force --detach "$base"
  git clean -fdq
  local file tree
  for file; do
    case "$file" in
    -*) git rm --quiet "${file#-}" ;;
    *) mkdir -p "$(dirname "$file")" && echo >> "$file" && git add --force "$file" ;;
    esac
  done
  tree=$(git write-tree)
  HEAD_SHA=$(git commit-tree "$tree" -p "$base" -m change)
  git reset --quiet --hard "$(git commit-tree "$tree" -p "$base" -p "$HEAD_SHA" -m merge)"
  export EVENT=pull_request HEAD_REF=a-branch HEAD_SHA
}

# expect <what> <"all" or "less"> <case>
expect() {
  local got all right=no
  got=$(bash "$script" "$1" 2> "$copy/why") || got="failed: $got"
  case "$1" in desktop) all=desktop=true ;; *) all=tests=tests/ ;; esac
  case "$2" in
  all) [ "$got" != "$all" ] || right=yes ;;
  less) [[ "$got" != "$1="?* || "$got" = "$all" ]] || right=yes ;;
  esac
  if [ "$right" = no ]; then
    echo "WRONG $1 for $3: wanted $2, got ${got:0:100} ($(cat "$copy/why"))"
    failed=1
  fi
}

both() { expect desktop "$2" "$1" && expect tests "$3" "$1"; }

pull_request docs/faq.md README.md; both "the documentation" less less
pull_request rust/apps/server/src/main.rs; both "the server" less less
pull_request rust/apps/server/src/main.rs docs/faq.md rust/tools-docs/src/lib.rs; both "the server and the documentation" less less
pull_request rust/crates/worker-runtime/src/lib.rs; both "the worker" less less

pull_request rust/apps/desktop/src/main.rs; both "the Desktop" all less
pull_request rust/crates/pricing/src/lib.rs; both "a crate that the Desktop shares" all less
pull_request rust/crates/desktop-proxies/src/lib.rs; both "a Desktop crate that the Desktop does not use yet" all less
pull_request docs/faq.md rust/crates/i18n/src/lib.rs rust/apps/server/src/main.rs; both "a shared crate among others" all less
pull_request -rust/crates/pricing/src/lib.rs; both "a deleted file of a shared crate" all less
pull_request rust/Cargo.lock; both "the lockfile" all less
pull_request rust/packaging/desktop/window.sh; both "the packaging" all less
pull_request rust/crates/unknown/src/lib.rs; both "a crate without a manifest" all less
pull_request rust/tools-new/notes.txt; both "a folder that is no crate" all less
for file in rust-toolchain.toml .github/workflows/rust.yml .github/scripts/ci-scope.sh app/i18n/de.json \
  app/static/js/app.js app/templates/base.html services/bandwidth/honeygain.yml docker-compose.yml \
  unraid/cashpilot-ui.xml scripts/cashpilot-vm tests/desktop_links.json invented/folder/file.xyz new-file; do
  pull_request "$file" docs/faq.md; both "$file" all all
done
pull_request app/main.py; both "Python" all all
pull_request rust/apps/server/check.py; both "Python among the Rust files" less all

pull_request docs/faq.md
EVENT=push both "a push" all all
for name in train/u rust/ci-train-u-1234567 rust/z6-train-c ci/train-d-ci-and-docs t3/4-1-0-train-t-tests; do
  HEAD_REF=$name both "the train $name" all all
done
HEAD_SHA=$base both "another head" all all
HEAD_SHA="" both "no head" all all
pull_request; both "an empty list" all all
pull_request docs/faq.md && git reset --quiet --hard "$HEAD_SHA"; both "no merge commit" all all
pull_request docs/faq.md
mkdir "$copy/bin"
# shellcheck disable=SC2016 # the new script reads its own $1
printf '#!/bin/sh\n[ "$1" != diff ] || exit 128\nexec %s "$@"\n' "$(command -v git)" > "$copy/bin/git"
chmod +x "$copy/bin/git"
PATH="$copy/bin:$PATH" both "a list that cannot be read" all all
printf '#!/bin/sh\nexit 101\n' > "$copy/bin/cargo" && chmod +x "$copy/bin/cargo" && rm "$copy/bin/git"
PATH="$copy/bin:$PATH" expect desktop all "crates that cannot be read"

# The tests that read the changed files are among those that run.
reads() {
  local list test
  pull_request "$1"
  list=$(bash "$script" tests 2> /dev/null)
  for test in "${@:2}"; do
    [ ! -e "tests/test_$test.py" ] || [[ " ${list#tests=} " == *" tests/test_$test.py "* ]] ||
      { echo "WRONG: test_$test.py does not run for $1" && failed=1; }
  done
}
reads rust/apps/server/src/main.rs compat_python i18n_keys no_committed_credentials image_pins
reads docs/faq.md docs_header_matches_the_brand no_committed_credentials image_pins

# The workflows leave a job out for a clear "false" only. Without an answer they run it.
# All other builds in rust-desktop.yml need "frontend".
leaves_out() { # <workflow> <job> <how it asks>
  sed -n "/^  $2:\$/,/^    steps:/p" "$workflows/$1.yml" | grep -qF -- "$3" ||
    { echo "WRONG: $2 in $1.yml must ask for $3" && failed=1; }
}
leaves_out rust check "|| needs.dedup.outputs.desktop == 'false') &&"
leaves_out rust desktop "&& needs.dedup.outputs.desktop != 'false' &&"
leaves_out rust-desktop frontend "&& needs.dedup.outputs.desktop != 'false' }}"
leaves_out rust-desktop windows-task-proof "&& needs.dedup.outputs.desktop != 'false' &&"
leaves_out rust-desktop native "&& needs.frontend.result == 'success' }}"
leaves_out rust-desktop windows-release-start "&& needs.frontend.result == 'success' &&"

# "test" is the one check that stands for all jobs of test.yml. It needs each of them, runs even
# when one of them failed, and is red unless every one of them passed. One exception: browser-image
# is skipped, and must be, when browser-image-changed passed and says that nothing changed.
jobs_of() { sed -n '/^jobs:/,$s/^  \([a-z-]*\):$/\1/p' "$workflows/$1.yml"; }
gate=$(sed -n '/^  test:$/,$p' "$workflows/test.yml")
needs=$(sed -n 's/^    needs: \[\(.*\)\]$/\1/p' <<< "$gate" | tr -d ' ' | tr , '\n')
[ "$(sort <<< "$needs")" = "$(jobs_of test | grep -vx test | sort)" ] || { echo "WRONG: test must need every job" && failed=1; }
grep -qx '    if: always()' <<< "$gate" || { echo "WRONG: test must always run" && failed=1; }
results=$(sed -n 's/^          \([A-Z_]*\): \${{ needs\.\([a-z-]*\)\.result }}$/\2 \1/p' <<< "$gate")
verdict=$(awk '/^        run: \|$/ {on = 1; next} on && /^      [^ ]/ {exit} on' <<< "$gate")
passes() { # <changed> <job> <its result>, and every other job did what it should
  local job variable result
  (export BROWSER_CHANGED=$1
  while read -r job variable; do
    result=success
    [ "$job $1" != "browser-image false" ] || result=skipped
    [ "$job" != "$2" ] || result=$3
    export "$variable=$result"
  done <<< "$results"
  bash -e -c "$verdict") > /dev/null
}
for changed in true false ''; do
  passes "$changed" none "" || { echo "WRONG: test is red although every job passed (changed='$changed')" && failed=1; }
  for job in $needs; do
    for result in failure cancelled skipped ''; do
      [ "$changed $job $result" != "false browser-image skipped" ] || continue
      ! passes "$changed" "$job" "$result" ||
        { echo "WRONG: test is green with $job = '$result' (changed='$changed')" && failed=1; }
    done
  done
done
# The other required check waits for a job that may fail. It must run then too.
# shellcheck disable=SC2016 # GitHub expands it
sed -n '/^    name: build (strict)$/,/^    steps:/p' "$workflows/docs.yml" | grep -qx '    if: ${{ !cancelled() }}' ||
  { echo "WRONG: build (strict) would be skipped after a failed earner-scan" && failed=1; }

[ "$failed" = 0 ] && echo "ci-scope.sh runs what each change needs."
exit "$failed"
