#!/bin/sh
# `cashpilot` CLI alias for the 4.0 server and worker images (CARRIED.md q5).
set -eu

if [ -x /app/cashpilot-server ]; then
  exec /app/cashpilot-server "$@"
fi
if [ -x /app/cashpilot-worker ]; then
  exec /app/cashpilot-worker "$@"
fi
echo "cashpilot: no cashpilot-server or cashpilot-worker binary found in /app" >&2
exit 127
