#!/usr/bin/env bash
# Return an empty result only when the registry confirms the tag is absent.
set -euo pipefail

tag=$1 format=$2 field=$3
if ! result=$(docker buildx imagetools inspect "$tag" --format "$format" 2>&1); then
	if [[ "$result" == "ERROR: docker.io/$tag: not found" || "$result" == "ERROR: $tag: not found" ]]; then
		exit 0
	fi
	echo "::error::Could not inspect $tag: $result" >&2
	exit 1
fi
if [[ -z "$result" ]]; then
	echo "::error::Could not read the $field from $tag" >&2
	exit 1
fi
printf '%s\n' "$result"
