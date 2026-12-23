#!/usr/bin/env bash
# Check a built cashpilot-env: right machine, no loader, no shared library, and it starts
# a program with the values of its env file, also in a root folder that holds nothing else.
#
#   packaging/desktop/linux/start_program.sh BINARY x86_64|aarch64
#
# Writes /run/cashpilot-secret/env, so it is for a disposable CI runner.
set -euo pipefail
[ "${CI:-}" = true ] || { echo "run it on a disposable CI runner only" >&2; exit 2; }
binary=$1
case "$2" in
x86_64) machine='Advanced Micro Devices X86-64' ;;
aarch64) machine=AArch64 ;;
*) echo "unknown machine $2" >&2; exit 2 ;;
esac
fail() { echo "::error::$1" >&2; exit 1; }

# Read once into variables: grep -q on a pipe can end the writer early.
header=$(readelf -hW "$binary")
segments=$(readelf -lW "$binary")
dynamic=$(readelf -dW "$binary")
grep -qF "$machine" <<< "$header" || fail "$binary is not built for $2"
! grep -qw INTERP <<< "$segments" || fail "$binary needs a loader"
! grep -qF '(NEEDED)' <<< "$dynamic" || fail "$binary needs a shared library"
# The same checks must refuse a program that does need both.
grep -qw INTERP <<< "$(readelf -lW /bin/ls)" || fail "the loader check cannot fail"
grep -qF '(NEEDED)' <<< "$(readelf -dW /bin/ls)" || fail "the library check cannot fail"

root=$(mktemp -d)
trap 'sudo rm -rf "$root" /run/cashpilot-secret' EXIT
install -m 0755 "$binary" "$root/cashpilot-env"
code=0
message=$(sudo chroot "$root" /cashpilot-env 2>&1) || code=$?
[ "$code $message" = '127 cashpilot-env: no program to run' ] || fail "in an empty root: exit $code, $message"

sudo mkdir /run/cashpilot-secret
printf 'WORD=from the file\0' | sudo tee /run/cashpilot-secret/env > /dev/null
# The program under test fills in ${WORD}, not this shell.
# shellcheck disable=SC2016
got=$("$binary" /bin/sh -c 'printf "%s|%s" "$1" "$WORD"' sh '${WORD}')
[ "$got" = 'from the file|from the file' ] || fail "the program got '$got'"
echo "$binary: $2, static, starts in an empty root and fills in its env file"
