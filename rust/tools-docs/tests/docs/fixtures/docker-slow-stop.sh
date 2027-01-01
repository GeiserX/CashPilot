#!/bin/sh
set -u
cmd="$1"
shift
printf '%s %s\n' "$cmd" "$*" >> "$FAKE_DOCKER_LOG"
state_file="$FAKE_STATE_FILE"
count_file="$FAKE_STATE_FILE.stops"
case "$cmd" in
  inspect) echo ui ;;
  run) exit 0 ;;
  stop)
    n=0
    [ -f "$count_file" ] && n=$(cat "$count_file")
    n=$((n + 1))
    printf '%s' "$n" > "$count_file"
    if [ "$n" -eq 1 ]; then
      printf 'stopping' > "$state_file"
      ( sleep 0.25; printf 'stopped' > "$state_file" ) </dev/null >/dev/null 2>&1 &
    fi
    [ "$n" -gt "$FAKE_INTERRUPTED" ] || exit 130
    while [ "$(cat "$state_file" 2>/dev/null)" != "stopped" ]; do
      sleep 0.05
    done
    exit 0
    ;;
  start)
    if [ ! -f "$state_file.start-interrupted" ]; then
      : > "$state_file.start-interrupted"
      exit 1
    fi
    if [ "$(cat "$state_file" 2>/dev/null)" = "stopped" ]; then
      printf 'running' > "$state_file"
    fi
    exit 0
    ;;
  cp)
    echo "unexpected cp after interrupted stop" >&2
    exit 1
    ;;
  *)
    echo "unexpected docker command: $cmd" >&2
    exit 99
    ;;
esac
