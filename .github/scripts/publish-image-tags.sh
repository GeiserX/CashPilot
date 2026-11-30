#!/usr/bin/env bash
set -euo pipefail

[[ "$DIGEST" =~ ^sha256:[0-9a-f]{64}$ ]]
args=()
while IFS= read -r tag; do
  if [[ -n "$tag" ]]; then
    args+=(--tag "$tag")
  fi
done <<< "$TAGS"
(("${#args[@]}" > 0))
docker buildx imagetools create "${args[@]}" "$IMAGE@$DIGEST"
