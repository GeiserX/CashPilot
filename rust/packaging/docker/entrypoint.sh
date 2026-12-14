#!/bin/sh
# 4.0 image entrypoint: validates CASHPILOT_DATA_DIR / CASHPILOT_FLEET_DIR
# before any chown, sets umask 077, fixes root-owned files under /data (or a
# mounted DATA_DIR), adds the Docker socket group when a raw socket is mounted,
# and drops privileges to uid 1000 (gid 0) via setpriv --no-new-privs. Skips
# privilege setup cleanly when started with --user (non-root).
set -eu
umask 077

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

chown 1000:0 "$DATA_DIR" 2>/dev/null || true
chmod 700 "$DATA_DIR" 2>/dev/null || true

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
      chown 1000:0 "$f"
    done' sh {} + 2>/dev/null || true
  unset CP_DATA_MOUNTS
else
  echo "entrypoint: $DATA_DIR is not /data or a mount point; skipping recursive chown" >&2
fi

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

export HOME="$DATA_DIR"

if [ -n "$EXTRA_GROUPS" ]; then
  exec setpriv --no-new-privs --reuid=1000 --regid=0 --groups="$EXTRA_GROUPS" -- "$@"
else
  exec setpriv --no-new-privs --reuid=1000 --regid=0 --clear-groups -- "$@"
fi
