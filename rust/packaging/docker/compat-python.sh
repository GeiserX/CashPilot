#!/bin/sh
# Compatibility `python` entry for the 4.x server and worker images (D8).
# Accepts the documented 3.x module invocations plus the exact 3.7 Unraid
# policy-print `-c` snippet (unraid/cashpilot-socket-proxy.xml:16). Everything
# else is refused with a message naming the supported 4.0 commands.
set -eu

SERVER_BIN="/app/cashpilot-server"
WORKER_BIN="/app/cashpilot-worker"

UNRAID_POLICY_CMD="import sys; from app.socket_policy import policy, digest; sys.stdout.write(policy()); print('Proxy policy fingerprint:', digest(), file=sys.stderr)"

refuse() {
  cat >&2 <<'EOF'
CashPilotClub 4.0 images do not include Python.
Supported compatibility invocations:
  python -m app.users [...]          -> cashpilot-server users [...]
  python -m app.state_backup [...]   -> cashpilot backup [...]
  python -m app.worker_retire [...]  -> cashpilot-worker retire [...]
  python -m app.owner_migrate [...]  -> cashpilot-worker migrate-owners [...]
  python -m app.socket_policy [...]  -> cashpilot-worker policy compose-patch [...]
  python -c "<3.7 Unraid policy>"    -> cashpilot-worker policy render --unraid-stderr
EOF
  exit 1
}

if [ "${1:-}" = "-m" ] && [ "$#" -ge 2 ]; then
  mod="$2"
  shift 2
  case "$mod" in
    app.users)
      if [ -x "$SERVER_BIN" ]; then
        exec "$SERVER_BIN" users "$@"
      fi
      echo "python -m app.users must be run in the CashPilotClub UI container (cashpilot-server users)." >&2
      exit 1
      ;;
    app.state_backup)
      if [ -x "$SERVER_BIN" ]; then
        exec "$SERVER_BIN" backup "$@"
      fi
      if [ -x "$WORKER_BIN" ]; then
        exec "$WORKER_BIN" backup "$@"
      fi
      echo "python -m app.state_backup requires cashpilot-server or cashpilot-worker." >&2
      exit 1
      ;;
    app.worker_retire)
      if [ -x "$WORKER_BIN" ]; then
        exec "$WORKER_BIN" retire "$@"
      fi
      echo "python -m app.worker_retire must be run in the CashPilotClub worker container (cashpilot-worker retire)." >&2
      exit 1
      ;;
    app.owner_migrate)
      if [ -x "$WORKER_BIN" ]; then
        exec "$WORKER_BIN" migrate-owners "$@"
      fi
      echo "python -m app.owner_migrate must be run in the CashPilotClub worker container (cashpilot-worker migrate-owners)." >&2
      exit 1
      ;;
    app.socket_policy)
      if [ -x "$WORKER_BIN" ]; then
        exec "$WORKER_BIN" policy compose-patch "$@"
      fi
      echo "python -m app.socket_policy must be run in the CashPilotClub worker container (cashpilot-worker policy compose-patch)." >&2
      exit 1
      ;;
    *)
      refuse
      ;;
  esac
fi

if [ "${1:-}" = "-c" ] && [ "$#" -eq 2 ] && [ "$2" = "$UNRAID_POLICY_CMD" ]; then
  if [ -x "$WORKER_BIN" ]; then
    exec "$WORKER_BIN" policy render --unraid-stderr
  fi
  echo "The Unraid policy command must be run in the CashPilotClub worker container (cashpilot-worker policy render --unraid-stderr)." >&2
  exit 1
fi

refuse
