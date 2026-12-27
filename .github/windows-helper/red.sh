#!/bin/bash
# In rust/: takes one rule out, and the test for it has to be red with a failed assertion.
set -u
src=crates/desktop-runtime/src
rc=0
red() { # FILE OLD NEW TEST cargo-arguments...
  local file=$1 old=$2 new=$3 test=$4; shift 4
  local log="$RUNNER_TEMP/red.log"
  OLD=$old NEW=$new perl -0pi -e 'my $n = s/\Q$ENV{OLD}\E/$ENV{NEW}/g; die "$n places\n" if $n != 1' "$file" || { echo "::error::not applied: $old"; rc=1; git checkout -q -- "$file"; return; }
  cargo test --locked -p cashpilot-desktop-runtime --features fault-injection "$@" "$test" > "$log" 2>&1
  local code=$?
  git checkout -q -- "$file"
  if [ $code -ne 0 ] && grep -qE "^test .*$test \.\.\. FAILED" "$log" && ! grep -qF 'NOTHING WAS TESTED' "$log"; then echo "red as it should be: $test"
  else echo "::error::not red: $test"; tail -40 "$log"; rc=1; fi
}
red $src/takeover.rs 'Some(false) => FolderComparison::Different,' 'Some(false) if same_letters => FolderComparison::Same, Some(false) => FolderComparison::Different,' \
  a_folder_with_other_letters_is_told_by_what_it_is --test handover_helpers
red $src/handover/helpers.rs 'ctx.processes.folder_env(pid, id.start_time_ms)' 'None::<std::collections::BTreeMap<String, String>>' \
  a_helper_with_the_standard_folder_is_found_and_stopped --test handover_helpers
red $src/process_probe.rs 'code == STILL_ACTIVE && created == start_time_ms' 'code == STILL_ACTIVE && created != start_time_ms - 1_000_000' \
  the_folder_variables_of_a_windows_child_are_read_from_it --lib
red $src/takeover.rs 'if cfg!(windows) {' 'if false {' \
  a_helper_with_the_standard_folder_is_found_and_stopped --test handover_helpers
exit $rc
