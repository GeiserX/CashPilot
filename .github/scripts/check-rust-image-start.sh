#!/usr/bin/env bash
# Prove that a built Rust image actually starts its binary on every target
# platform (catching dynamic-linker / glibc mismatches under QEMU before tags
# are published). Needs no Docker socket and no settings; every call ends by
# itself and fails unless both exit code and output match the binary itself.
set -euo pipefail

pull_mode=always
case "${1:-}" in
  --pull=always|--pull=never)
    pull_mode="${1#--pull=}"
    shift
    ;;
esac

if [ "$#" -lt 3 ]; then
  echo "usage: $0 [--pull=always|never] <server|worker|socket-proxy> <image> <platform> [platform ...]" >&2
  exit 2
fi

role="$1"
image="$2"
shift 2

if [ -z "$image" ]; then
  echo "::error::check-rust-image-start.sh: image reference is empty" >&2
  exit 2
fi

case "$role" in
  server|worker|socket-proxy) ;;
  *)
    echo "::error::check-rust-image-start.sh: unknown role '$role'" >&2
    exit 2
    ;;
esac

# A program that hangs must not hold the release job. Generous, because arm64 runs emulated.
pull_limit=(timeout --kill-after=30s 300s)
run_limit=(timeout --kill-after=30s 120s)

for platform in "$@"; do
  if [ "$pull_mode" = always ]; then
    if ! pull_out=$("${pull_limit[@]}" docker pull --platform "$platform" "$image" 2>&1); then
      echo "::error::Could not pull $image for $platform: $pull_out" >&2
      exit 1
    fi
  else
    if ! inspect_out=$(docker image inspect "$image" 2>&1 >/dev/null); then
      echo "::error::Image $image is not present locally: $inspect_out" >&2
      exit 1
    fi
  fi

  rc=0
  case "$role" in
    server)
      out=$("${run_limit[@]}" docker run --rm --pull=never --platform "$platform" --network=none \
        --user 1000:0 --read-only --cap-drop=ALL --security-opt=no-new-privileges \
        --tmpfs /data:rw,noexec,nosuid,nodev,size=16m,uid=1000,gid=0,mode=0700 \
        --tmpfs /fleet:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=0,mode=0700 \
        --entrypoint /app/cashpilot-server "$image" check --json 2>&1) || rc=$?
      if [ "$rc" -ne 0 ] || ! grep -qE '"exit"[[:space:]]*:[[:space:]]*0' <<<"$out"; then
        echo "::error::$role ($platform) failed startup check (rc=$rc): $out" >&2
        exit 1
      fi
      ;;
    worker)
      out=$("${run_limit[@]}" docker run --rm --pull=never --platform "$platform" --network=none \
        --user 1000:0 --read-only --cap-drop=ALL --security-opt=no-new-privileges \
        --entrypoint /app/cashpilot-worker "$image" policy digest 2>&1) || rc=$?
      if [ "$rc" -ne 0 ] || [[ ! "$out" =~ ^[0-9a-f]{16}$ ]]; then
        echo "::error::$role ($platform) failed startup check (rc=$rc): $out" >&2
        exit 1
      fi
      ;;
    socket-proxy)
      out=$("${run_limit[@]}" docker run --rm --pull=never --platform "$platform" --network=none \
        --read-only --cap-drop=ALL --security-opt=no-new-privileges \
        "$image" verify 2>&1) || rc=$?
      if [ "$rc" -ne 1 ] || [[ "$out" != *"cashpilot-socket-proxy: listener check failed:"* ]]; then
        echo "::error::$role ($platform) failed startup check (rc=$rc): $out" >&2
        exit 1
      fi
      ;;
  esac
  echo "ok      $role ($platform) $image"
done
