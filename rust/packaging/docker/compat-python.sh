#!/bin/sh
# Compatibility `python` entry for the 4.x worker image (D8).
# Accepts only the three module invocations from §3.9 plus the exact 3.7 Unraid
# policy-print `-c` snippet (unraid/cashpilot-socket-proxy.xml:16). Everything
# else is refused with a message naming the supported 4.0 commands.
set -eu

WORKER_BIN="${CP_WORKER_BIN:-/app/cashpilot-worker}"
SERVER_BIN="${CP_SERVER_BIN:-/app/cashpilot-server}"

UNRAID_POLICY_CMD="import sys; from app.socket_policy import policy, digest; sys.stdout.write(policy()); print('Proxy policy fingerprint:', digest(), file=sys.stderr)"

refuse() {
  cat >&2 <<'EOF'
CashPilotClub 4.0 images do not include Python.
Supported compatibility invocations:
  python -m app.owner_migrate [...]  -> cashpilot-worker migrate-owners [...]
  python -m app.socket_policy [...]  -> cashpilot-worker policy compose-patch [...]
  python -m app.users [...]          -> cashpilot users [...] (on the server image)
  python -c "<3.7 Unraid policy>"    -> cashpilot-worker policy render --unraid-stderr
EOF
  exit 1
}

if [ "${1:-}" = "-m" ] && [ "$#" -ge 2 ]; then
  mod="$2"
  shift 2
  case "$mod" in
    app.owner_migrate)
      exec "$WORKER_BIN" migrate-owners "$@"
      ;;
    app.socket_policy)
      exec "$WORKER_BIN" policy compose-patch "$@"
      ;;
    app.users)
      if [ -x "$SERVER_BIN" ]; then
        exec "$SERVER_BIN" users "$@"
      fi
      echo "python -m app.users is only available on the server image; run 'cashpilot users' on cashpilot-ui instead." >&2
      exit 1
      ;;
    *)
      refuse
      ;;
  esac
fi

if [ "${1:-}" = "-c" ] && [ "$#" -eq 2 ] && [ "$2" = "$UNRAID_POLICY_CMD" ]; then
  exec "$WORKER_BIN" policy render --unraid-stderr
fi

refuse
