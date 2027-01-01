# The script kills processes by PID, and the tests hand it made-up ones (4242,
# 5151): a real kill would reach whatever runs under that PID on the test
# box. Every bash a test starts sources this first (BASH_ENV), and PATH has a
# kill and a pkill that do the same. A signal goes only to a process of this
# test: a live one with the test's token in its environment, or below one
# that has it (a child that changed its user cannot show its environment).
# A PID that is gone counts only when this test said it started it
# (cpvm_spawned), the guard saw it alive as the test's before, or it is the
# calling shell's own last background job ($!); a made-up PID never is.
# pkill only as pkill -P PARENT [-x NAME], with a parent of this test.
# Anything else gets no signal: the call goes to the test's log,
# and the test fails. kill -0 and kill -l send nothing. A test that needs a
# kill of a made-up PID stubs kill itself.
if [ "${CASHPILOT_VM_TEST:-}" = 1 ]; then
cpvm_spawned() {
  local p
  for p in "$@"; do printf '%s\n' "$p" >>"$CPVM_KILL_SEEN"; done
}
cpvm_guard_own() {
  local p=$1 st i
  [[ "$p" =~ ^[0-9]+$ ]] && [ "$p" -gt 1 ] || return 1
  for ((i = 0; i < 64; i++)); do
    if ! read -r st 2>/dev/null <"/proc/$p/stat"; then
      # The PID asked about is gone. An ancestor that went proves nothing.
      [ "$i" = 0 ] && { [ "$1" = "${!:-}" ] || grep -qxF "$1" "$CPVM_KILL_SEEN" 2>/dev/null; }
      return
    fi
    if grep -qzxF "CPVM_TEST_TOKEN=$CPVM_TEST_TOKEN" "/proc/$p/environ" 2>/dev/null; then
      cpvm_spawned "$1"
      return 0
    fi
    # Up from the parent read with the state, even if this one ends now.
    st=${st##*) }; st=${st#* }; p=${st%% *}
    [ "$p" -gt 1 ] || return 1
  done
  return 1
}
cpvm_guard_refuse() {
  printf '%s\n' "$*" >>"$CPVM_KILL_LOG"
  printf 'test guard: refused "%s": not a process of this test\n' "$*" >&2
  return 1
}
# Allowlist for kill:
#   kill -l [NUM] | kill -L
#   kill [-0 | -SIG | -s SIG | -n NUM] TARGET...
# One signal option at most, no --, and every TARGET is a positive numeric
# PID or a %jobspec. Bash's builtin kill keeps parsing -s SIG and -n NUM
# after -0 (so kill -0 -s 9 PID sends SIGKILL), so every word after the
# single signal option must be a plain target, even for signal 0.
kill() {
  local args=("$@") i=0 sig0=0 a
  case "${1:-}" in
    -l | -L)
      if [ "$#" = 1 ] || { [ "$#" = 2 ] && [[ "$2" =~ ^[0-9]+$ ]]; }; then
        if [ -n "${CPVM_REAL_KILL:-}" ]; then "$CPVM_REAL_KILL" "$@"; else builtin kill "$@"; fi
        return
      fi
      cpvm_guard_refuse "kill $*"; return 1 ;;
    -0) sig0=1; i=1 ;;
    -s)
      if [ "$#" -lt 3 ] || ! [[ "$2" =~ ^([A-Za-z][A-Za-z0-9]*|[0-9]+)$ ]]; then
        cpvm_guard_refuse "kill $*"; return 1
      fi
      [ "$2" != 0 ] || sig0=1
      i=2 ;;
    -n)
      if [ "$#" -lt 3 ] || ! [[ "$2" =~ ^[0-9]+$ ]]; then
        cpvm_guard_refuse "kill $*"; return 1
      fi
      [ "$2" != 0 ] || sig0=1
      i=2 ;;
    -*)
      if [[ "$1" =~ ^-([A-Za-z][A-Za-z0-9]*|[1-9][0-9]*)$ ]]; then
        i=1
      else
        cpvm_guard_refuse "kill $*"; return 1
      fi ;;
  esac
  if [ "$i" -ge "${#args[@]}" ]; then cpvm_guard_refuse "kill $*"; return 1; fi
  for a in "${args[@]:i}"; do
    case "$a" in %*) continue ;; esac
    if ! [[ "$a" =~ ^[0-9]+$ ]] || [ "$a" -le 0 ]; then
      cpvm_guard_refuse "kill $*"; return 1
    fi
    if [ "$sig0" = 1 ]; then cpvm_guard_own "$a" || true; continue; fi
    cpvm_guard_own "$a" || { cpvm_guard_refuse "kill $*"; return 1; }
  done
  if [ -n "${CPVM_REAL_KILL:-}" ]; then "$CPVM_REAL_KILL" "$@"; else builtin kill "$@"; fi
}
# pkill -P PARENT [-x NAME]: the one shape the script and the tests use,
# these words in this order and nothing else, PARENT a process of this test
# and NAME a plain program name. A list of what to refuse missed a new form
# each time: an abbreviated --inv, a -- before -P, a bundled -fP 1 after it.
pkill() {
  if { [ "$#" = 2 ] || { [ "$#" = 4 ] && [ "$3" = -x ] && [[ "$4" =~ ^[A-Za-z0-9_.][A-Za-z0-9_.+-]*$ ]]; }; } &&
    [ "$1" = -P ] && cpvm_guard_own "$2"; then
    "$CPVM_REAL_PKILL" "$@"
    return
  fi
  cpvm_guard_refuse "pkill $*"
}
fi
