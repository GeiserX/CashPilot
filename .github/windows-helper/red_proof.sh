#!/bin/bash
# red_proof.sh takeover|restart: the proof without one part fails, and with the words for it.
set -u
script=packaging/desktop/windows/proof_task_takeover.ps1
case $1 in
takeover) # The task keeps the old definition.
  words='the task brought the old helper back after the takeover'
  sed -i "/^    Register-Task 'taken' (Get-NewXml 'new')/d; /^    Assert-Definition 'taken' 'new' 0/d" $script;;
restart) # The old definition does not ask for a new start.
  words='INCONCLUSIVE:'
  sed -i "/<RestartOnFailure>/,/<\/RestartOnFailure>/d; s/^\( *Assert-Definition .*\) 3\r\{0,1\}\$/\1 0/" $script;;
*) exit 64;;
esac
git diff --stat -- $script
git diff --quiet -- $script && { echo '::error::not applied'; exit 1; }
pwsh -NoProfile -File $script > "$RUNNER_TEMP/red.log" 2>&1
code=$?
cat "$RUNNER_TEMP/red.log" | sed 's/^::error::/error: /'
[ $code -ne 0 ] || { echo '::error::the proof passed'; exit 1; }
grep -qF "error::$words" "$RUNNER_TEMP/red.log" || { echo "::error::the proof failed for another reason"; exit 1; }
if grep -q '^clean-up:' "$RUNNER_TEMP/red.log"; then echo '::error::the clean-up failed'; exit 1; fi
echo "red as it should be: $words"
