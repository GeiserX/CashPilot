#!/bin/sh
# 4.0 image entrypoint: sets umask 077, fixes root-owned data/fleet files when
# started as root, adds the Docker socket group when a raw socket is mounted,
# and drops privileges to uid 1000 (gid 0) via setpriv. Skips privilege setup
# cleanly when the container is started with --user (non-root).
set -eu
umask 077

if [ "$(id -u)" != "0" ]; then
  exec "$@"
fi

DATA_DIR="${CASHPILOT_DATA_DIR:-/data}"
DATA_DIR="${DATA_DIR%/}"
[ -n "$DATA_DIR" ] || DATA_DIR="/data"
FLEET_DIR="${CASHPILOT_FLEET_DIR:-/fleet}"
FLEET_DIR="${FLEET_DIR%/}"
[ -n "$FLEET_DIR" ] || FLEET_DIR="/fleet"

chown 1000:0 "$DATA_DIR" 2>/dev/null || true
chmod 700 "$DATA_DIR" 2>/dev/null || true

CP_DATA_MOUNTS=$(awk -v pfx="${DATA_DIR}/" 'substr($5, 1, length(pfx)) == pfx { print $5 }' /proc/self/mountinfo 2>/dev/null || true)
export CP_DATA_MOUNTS
find "$DATA_DIR" -xdev -user 0 \( -type d -o \( -type f -links 1 \) \) -exec sh -c '
  set -f
  IFS="
"
  for f; do
    for m in $CP_DATA_MOUNTS; do
      m=$(printf "%bx" "$m")
      m=${m%x}
      case "$f" in "$m" | "$m"/*) continue 2 ;; esac
    done
    chown 1000:0 "$f"
  done' sh {} + 2>/dev/null || true
unset CP_DATA_MOUNTS

if [ -d "$FLEET_DIR" ]; then
  chown 1000:0 "$FLEET_DIR" 2>/dev/null || true
fi

EXTRA_GROUPS=""
SOCK=/var/run/docker.sock
case "${DOCKER_HOST:-}" in
  unix:///run/cashpilot-docker/*) SOCK= ;;
esac
if [ -n "$SOCK" ] && [ -S "$SOCK" ]; then
  SOCK_GID=$(stat -c '%g' "$SOCK" 2>/dev/null || true)
  if [ -n "$SOCK_GID" ] && [ "$SOCK_GID" != "0" ]; then
    EXTRA_GROUPS="0,${SOCK_GID}"
  fi
fi

if [ -n "$EXTRA_GROUPS" ]; then
  exec setpriv --reuid=1000 --regid=0 --groups="$EXTRA_GROUPS" -- "$@"
else
  exec setpriv --reuid=1000 --regid=0 --clear-groups -- "$@"
fi
