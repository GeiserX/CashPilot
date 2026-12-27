#!/bin/bash
# ran.sh LOG: each test that needs a real Windows ran and was green.
rc=0
for test in \
  process_probe::windows_verified_kill_tests::the_folder_variables_of_a_windows_child_are_read_from_it \
  on_windows::a_helper_with_the_standard_folder_is_found_and_stopped \
  on_windows::a_helper_with_a_folder_of_its_own_is_judged_by_it \
  on_windows::a_folder_with_other_letters_is_told_by_what_it_is \
  on_windows::a_helper_whose_environment_cannot_be_read_blocks_and_goes_on
do
  if grep -qE "^test $test \.\.\. ok" "$1"; then echo "ok: $test"
  else echo "::error::not run or not green: $test"; rc=1; fi
done
exit $rc
