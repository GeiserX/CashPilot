#!/bin/sh
# Everything the app creates is for its own user alone: the database and its
# WAL hold password hashes, payout addresses and the fleet layout, and the key
# files hold the session-signing key and the worker's own key. With the default
# 022 they were born world-readable, the key files until their chmod a moment
# later.
umask 077

# Already running as non-root (e.g. Unraid --user flag) — skip privilege setup
if [ "$(id -u)" != "0" ]; then
  exec "$@"
fi

# Honour custom CASHPILOT_DATA_DIR / CASHPILOT_FLEET_DIR (default /data, /fleet).
DATA_DIR="${CASHPILOT_DATA_DIR:-/data}"
DATA_DIR="${DATA_DIR%/}"
[ -n "$DATA_DIR" ] || DATA_DIR="/data"
FLEET_DIR="${CASHPILOT_FLEET_DIR:-/fleet}"
FLEET_DIR="${FLEET_DIR%/}"
[ -n "$FLEET_DIR" ] || FLEET_DIR="/fleet"

# Ensure data and fleet directories are writable by cashpilot
chown cashpilot:root "$DATA_DIR" 2>/dev/null || true
# Closes the files an older release created world-readable: nobody else can
# reach them through a folder only its owner may enter.
chmod 700 "$DATA_DIR" 2>/dev/null || true
# A restored backup can hand every file back to root: Home Assistant's
# Supervisor copies an add-on's data back as root and never chowns it, so the
# app could not open its own database or keys. The app never makes a file here
# as root, so a root-owned one goes back to it. Only folders and files with one
# link: a link the app's user made to a file of root's elsewhere is neither
# followed nor re-owned. Nothing mounted under DATA_DIR either (a host file or
# folder bound in): -xdev still visits a mount point itself, and a bind mount
# from the same filesystem is no device change at all, so the mount points
# come from mountinfo, one per line. They stay escaped there (\040 for a space,
# \012 for a newline) until each is decoded on its own with printf %b.
CP_DATA_MOUNTS=$(awk -v pfx="${DATA_DIR}/" 'substr($5, 1, length(pfx)) == pfx { print $5 }' /proc/self/mountinfo 2>/dev/null)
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
    chown cashpilot:root "$f"
  done' sh {} + 2>/dev/null || true
unset CP_DATA_MOUNTS
if [ -d "$FLEET_DIR" ]; then
  chown cashpilot:root "$FLEET_DIR" 2>/dev/null || true
fi

# If Docker socket exists, ensure the cashpilot user can access it. A worker
# whose DOCKER_HOST is the socket proxy never uses the raw socket, so a raw
# socket left mounted (an Unraid worker edited for the proxy that kept its
# Docker Socket path) gets no group. The cashpilot user then cannot open it, and
# the app reports "proxy" with a note on its status page.
SOCK=/var/run/docker.sock
case "${DOCKER_HOST:-}" in
  unix:///run/cashpilot-docker/*) SOCK= ;;
esac
if [ -n "$SOCK" ] && [ -S "$SOCK" ]; then
  SOCK_GID=$(stat -c '%g' "$SOCK" 2>/dev/null || stat -f '%g' "$SOCK" 2>/dev/null)
  if [ -n "$SOCK_GID" ] && [ "$SOCK_GID" != "0" ]; then
    addgroup -g "$SOCK_GID" -S docker 2>/dev/null || true
    addgroup cashpilot docker 2>/dev/null || true
  else
    # GID 0 means root owns the socket — add cashpilot to root group
    addgroup cashpilot root 2>/dev/null || true
  fi
fi

exec su-exec cashpilot "$@"
