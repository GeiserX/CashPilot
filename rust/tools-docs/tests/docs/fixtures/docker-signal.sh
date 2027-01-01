#!/bin/sh
set -u
cmd="$1"
shift
printf '%s %s\n' "$cmd" "$*" >> "$FAKE_DOCKER_LOG"
case "$cmd" in
  inspect) echo ui ;;
  run|stop|start)
    exit 0
    ;;
  cp)
    kill -TERM "$PPID" 2>/dev/null || true
    kill -HUP "$PPID" 2>/dev/null || true
    exit 1
    ;;
esac
