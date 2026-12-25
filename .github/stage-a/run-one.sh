#!/usr/bin/env bash
# Run one part and then each of its deliberate faults. Exit 0 only if the part passed and every fault went red.
#   run-one.sh part_a_fresh [arguments for the good run]
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
script=$here/${1:?part name}.py
shift
bad=0
python3 "$script" "$@" || bad=1
faults=$(python3 "$script" --help | tr -d '\n' | sed -n 's/.*--break {\([^}]*\)}.*/\1/p' | tr ',' ' ')
[ -n "$faults" ] || { echo "no deliberate fault found in $script" >&2; exit 1; }
for f in $faults; do python3 "$script" --break "$f" || bad=1; done
exit $bad
