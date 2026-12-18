#!/bin/sh
# 4.0 image entrypoint: sets umask 077, fixes root-owned files only on exact
# /data and /fleet without following symlinks (D1), keeps supplementary group
# 1000 so the worker can connect to the root:1000 0660 socket-proxy socket,
# adds the raw Docker socket group when mounted, and drops privileges to uid
# 1000 (gid 0) via setpriv --no-new-privs. Skips privilege setup cleanly when
# started with --user (non-root).
set -eu
umask 077

if [ "$(id -u)" != "0" ]; then
  exec "$@"
fi

# D1: fix ownership only on exact /data (and /fleet below); never follow symlinks.
fix_data_dir() {
  target="$1"
  if [ -L "$target" ]; then
    echo "entrypoint: $target is a symlink; ownership not changed" >&2
    return 0
  fi
  if [ ! -d "$target" ]; then
    return 0
  fi
  chown -h 1000:0 "$target" 2>/dev/null || true
  chmod 700 "$target" 2>/dev/null || true
  CP_DATA_MOUNTS=$(awk -v pfx="${target}/" 'substr($5, 1, length(pfx)) == pfx { print $5 }' /proc/self/mountinfo 2>/dev/null || true)
  export CP_DATA_MOUNTS
  find -P "$target" -xdev -user 0 ! -type l \( -type d -o \( -type f -links 1 \) \) -exec sh -c '
    set -f
    IFS="
"
    for f; do
      for m in $CP_DATA_MOUNTS; do
        m=$(printf "%bx" "$m")
        m=${m%x}
        case "$f" in "$m" | "$m"/*) continue 2 ;; esac
      done
      chown -h 1000:0 "$f"
    done' sh {} + 2>/dev/null || true
  unset CP_DATA_MOUNTS
}

fix_fleet_dir() {
  target="$1"
  if [ -L "$target" ]; then
    echo "entrypoint: $target is a symlink; ownership not changed" >&2
    return 0
  fi
  if [ -d "$target" ]; then
    chown -h 1000:0 "$target" 2>/dev/null || true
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
