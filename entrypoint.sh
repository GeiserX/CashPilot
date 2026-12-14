#!/bin/sh
# Everything the app creates is for its own user alone: the database and its
# WAL hold password hashes, payout addresses and the fleet layout, and the key
# files hold the session-signing key and the worker's own key. With the default
# 022 they were born world-readable, the key files until their chmod a moment
# later.
set -eu
umask 077

# Already running as non-root (e.g. Unraid --user flag) — skip privilege setup
if [ "$(id -u)" != "0" ]; then
  exec "$@"
fi

validate_dir() {
  var_name="$1"
  dir_val="$2"
  allow_kind="$3"
  case "$dir_val" in
    /*) ;;
    *) echo "entrypoint: $var_name=$dir_val must be an absolute path" >&2; exit 1 ;;
  esac
  case "$dir_val" in
    /|*//*|*/|*/.|*/..|*/./*|*/../*)
      echo "entrypoint: $var_name=$dir_val must be normalized (not /, no //, ., .., or trailing /)" >&2
      exit 1
      ;;
  esac
  case "$dir_val" in
    /etc|/etc/*|/usr|/usr/*|/bin|/bin/*|/sbin|/sbin/*|/lib|/lib/*|/lib64|/lib64/*|/var|/var/*|/proc|/proc/*|/sys|/sys/*|/dev|/dev/*|/boot|/boot/*|/root|/root/*|/home|/home/*|/run|/run/*|/app|/app/*|/tmp|/tmp/*)
      echo "entrypoint: $var_name=$dir_val refuses system directory" >&2
      exit 1
      ;;
  esac
  case "$allow_kind:$dir_val" in
    data:/data|data:/data/*|data:/mnt/*|data:/srv/*|data:/opt/cashpilot|data:/opt/cashpilot/*|data:/config|data:/config/*) ;;
    fleet:/fleet|fleet:/fleet/*|fleet:/data|fleet:/data/*|fleet:/mnt/*|fleet:/srv/*|fleet:/opt/cashpilot|fleet:/opt/cashpilot/*|fleet:/config|fleet:/config/*) ;;
    *)
      echo "entrypoint: $var_name=$dir_val is outside allowed mount roots (/data, /fleet, /mnt, /srv, /opt/cashpilot, /config)" >&2
      exit 1
      ;;
  esac
}

DATA_DIR="${CASHPILOT_DATA_DIR:-/data}"
FLEET_DIR="${CASHPILOT_FLEET_DIR:-/fleet}"
validate_dir CASHPILOT_DATA_DIR "$DATA_DIR" data
validate_dir CASHPILOT_FLEET_DIR "$FLEET_DIR" fleet

# Ensure data directory is writable by cashpilot
chown cashpilot:root "$DATA_DIR" 2>/dev/null || true
chmod 700 "$DATA_DIR" 2>/dev/null || true

# Run recursive ownership fix-up only when DATA_DIR is /data or is itself a
# mount point in /proc/self/mountinfo; otherwise warn and skip recursion.
IS_MOUNT=0
if [ "$DATA_DIR" = "/data" ]; then
  IS_MOUNT=1
elif awk -v target="$DATA_DIR" '$5 == target { found=1 } END { exit !found }' /proc/self/mountinfo 2>/dev/null; then
  IS_MOUNT=1
fi

if [ "$IS_MOUNT" = "1" ]; then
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
      chown cashpilot:root "$f"
    done' sh {} + 2>/dev/null || true
  unset CP_DATA_MOUNTS
else
  echo "entrypoint: $DATA_DIR is not /data or a mount point; skipping recursive chown" >&2
fi

if [ -d "$FLEET_DIR" ]; then
  chown cashpilot:root "$FLEET_DIR" 2>/dev/null || true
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
