#!/bin/sh
# `cashpilot` CLI alias for the 4.0 server and worker images (CARRIED.md q5).
set -eu

if [ -x "${CP_SERVER_BIN:-/app/cashpilot-server}" ]; then
  exec "${CP_SERVER_BIN:-/app/cashpilot-server}" "$@"
fi
if [ -x "${CP_WORKER_BIN:-/app/cashpilot-worker}" ]; then
  exec "${CP_WORKER_BIN:-/app/cashpilot-worker}" "$@"
fi
echo "cashpilot: no cashpilot-server or cashpilot-worker binary found in /app" >&2
exit 127
