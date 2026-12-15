#!/bin/sh
# 4.0 image entrypoint: sets umask 077, fixes root-owned files only on exact
# /data and /fleet via descriptor-relative `fix-owner` without following
# symlinks (D1, P1-1, P1-2), keeps supplementary group 1000 so the worker can
# connect to the root:1000 0660 socket-proxy socket, adds the raw Docker socket
# group when mounted, and drops privileges to uid 1000 (gid 0) via
# setpriv --no-new-privs. Skips privilege setup cleanly when started with
# --user (non-root), and exits on failed UID lookup (P1-3).
set -eu
umask 077

# P1-3: capture and validate numeric UID; a failed `id -u` must never leave the
# process running as root.
uid=$(id -u) || {
  echo "entrypoint: id -u failed" >&2
  exit 1
}
case "$uid" in
  ''|*[!0-9]*)
    echo "entrypoint: invalid uid '$uid'" >&2
    exit 1
    ;;
esac
if [ "$uid" != "0" ]; then
  exec "$@"
fi

_fix_owner_bin() {
  if [ -n "${CASHPILOT_FIX_OWNER_BIN:-}" ]; then
    printf '%s\n' "$CASHPILOT_FIX_OWNER_BIN"
    return 0
  fi
  if [ -x /app/cashpilot-worker ]; then
    printf '%s\n' /app/cashpilot-worker
    return 0
  fi
  if [ -x /app/cashpilot-server ]; then
    printf '%s\n' /app/cashpilot-server
    return 0
  fi
  echo "entrypoint: no fix-owner binary found; ownership repair skipped" >&2
  return 1
}

# D1 / P1-1 / P1-2: descriptor-relative ownership repair only on exact /data
# and /fleet; errors are reported to stderr (no blanket suppression).
fix_data_dir() {
  target="$1"
  if bin=$(_fix_owner_bin); then
    "$bin" fix-owner --recursive --chmod-root 0700 "$target" 1000 0
  fi
}

fix_fleet_dir() {
  target="$1"
  if bin=$(_fix_owner_bin); then
    "$bin" fix-owner "$target" 1000 0
  fi
}

DATA_DIR="${CASHPILOT_DATA_DIR:-/data}"
FLEET_DIR="${CASHPILOT_FLEET_DIR:-/fleet}"

if [ "$DATA_DIR" = "/data" ]; then
  fix_data_dir /data
else
  echo "entrypoint: CASHPILOT_DATA_DIR=$DATA_DIR is custom; ownership not changed" >&2
fi

if [ "$FLEET_DIR" = "/fleet" ]; then
  fix_fleet_dir /fleet
else
  echo "entrypoint: CASHPILOT_FLEET_DIR=$FLEET_DIR is custom; ownership not changed" >&2
fi

# Always keep group 1000 so the worker can access the root:1000 0660 socket-proxy
# socket even when DOCKER_HOST points at /run/cashpilot-docker/docker.sock.
SETPRIV_GROUPS="0,1000"
SOCK=/var/run/docker.sock
case "${DOCKER_HOST:-}" in
  unix:///run/cashpilot-docker/*) SOCK= ;;
esac
if [ -n "$SOCK" ] && [ -S "$SOCK" ]; then
  SOCK_GID=$(stat -c '%g' "$SOCK" 2>/dev/null || true)
  if [ -n "$SOCK_GID" ] && [ "$SOCK_GID" != "0" ] && [ "$SOCK_GID" != "1000" ]; then
    SETPRIV_GROUPS="${SETPRIV_GROUPS},${SOCK_GID}"
  fi
fi

export HOME="$DATA_DIR"

exec setpriv --no-new-privs --reuid=1000 --regid=0 --groups="$SETPRIV_GROUPS" -- "$@"
