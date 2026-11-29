#!/usr/bin/env bash
# Apply tags to the exact index that passed Trivy, then read them back.
set -euo pipefail
repo=$1
digest=$2
tags=$3
if [[ -z "$tags" ]]; then
	exit 0
fi
if [[ ! "$digest" =~ ^sha256:[a-f0-9]{64}$ ]]; then
	echo "::error::Missing scanned index digest for $repo"
	exit 1
fi
args=()
while IFS= read -r tag; do
	if [[ "$tag" != "$repo:"* ]]; then
		echo "::error::Unexpected tag $tag for $repo"
		exit 1
	fi
	args+=(--tag "$tag")
done <<< "$tags"
docker buildx imagetools create "${args[@]}" "$repo@$digest"
while IFS= read -r tag; do
	got=$(docker buildx imagetools inspect "$tag" --format '{{.Manifest.Digest}}')
	if [[ "$got" != "$digest" ]]; then
		echo "::error::$tag resolves to $got, expected $digest"
		exit 1
	fi
	echo "$tag resolves to the scanned index $digest"
done <<< "$tags"
