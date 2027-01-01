#!/bin/sh
set -u
cmd="$1"
shift
printf '%s %s\n' "$cmd" "$(printf '%s' "$*" | tr '\n' ' ')" >> "$FAKE_DOCKER_LOG"
case "$cmd" in
  inspect)
    [ "$*" = '-f {{.Image}} cashpilot-ui' ] || exit 99
    echo "${FAKE_DOCKER_IMAGE:-ui}"
    ;;
  run)
    prefix="--rm --sig-proxy=false --network none --volumes-from cashpilot-ui --user 0 -e"
    [ "$1 $2 $3 $4 $5 $6 $7 $8 $9" = "$prefix" ] || exit 99
    shift 9
    case "$1" in LOCK_ID=*) export "$1" ;; *) exit 99 ;; esac
    shift
    [ "$1 $2 $3 $4" = "--entrypoint sh ${FAKE_DOCKER_IMAGE:-ui} -c" ] || exit 99
    script=$(printf '%s' "$5" | sed "s|/data/|$FAKE_DOCKER_DATA/|g")
    sh -c "$script"
    ;;
  stop)
    echo stopped > "$FAKE_DOCKER_DATA/state"
    if [ "${FAKE_DOCKER_FAIL_STOP:-0}" = "1" ]; then
      echo "Error response from daemon: cannot stop container" >&2
      exit 1
    fi
    exit 0
    ;;
  start)
    echo running > "$FAKE_DOCKER_DATA/state"
    if [ "${FAKE_DOCKER_FAIL_START:-0}" = "1" ]; then
      echo "Error response from daemon: cannot start container" >&2
      exit 1
    fi
    exit 0
    ;;
  cp)
    src="$1"
    dst="$2"
    rel="${src#cashpilot-ui:/data/}"
    if [ "${FAKE_DOCKER_FAIL_FILE:-}" = "$rel" ]; then
      echo "${FAKE_DOCKER_FAIL_MSG:-Error response from daemon: no space left on device ($rel)}" >&2
      exit 1
    fi
    src_path="$FAKE_DOCKER_DATA/$rel"
    if [ ! -f "$src_path" ]; then
      echo "Error response from daemon: Could not find the file /data/$rel in container cashpilot-ui" >&2
      exit 1
    fi
    cp "$src_path" "$dst"
    exit $?
    ;;
  *)
    echo "unexpected docker command: $cmd" >&2
    exit 99
    ;;
esac
