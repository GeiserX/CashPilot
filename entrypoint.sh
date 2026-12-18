#!/bin/sh
set -eu

# Ensure newly created files (DB, Fernet key, backups) are owner-only (0600/0700)
umask 077

# If already running as non-root (e.g. --user 1000:0), skip privilege setup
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
  chown -h cashpilot:root "$target" 2>/dev/null || true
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
      chown -h cashpilot:root "$f"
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
    chown -h cashpilot:root "$target" 2>/dev/null || true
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

# If Docker socket exists, ensure the cashpilot user can access it.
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
    addgroup cashpilot root 2>/dev/null || true
  fi
fi

exec su-exec cashpilot "$@"
