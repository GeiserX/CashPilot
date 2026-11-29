#!/usr/bin/env bash
# Apply tags to the exact index that passed Trivy, then read them back.
set -euo pipefail
repo=$1
digest=$2
tags=$3
version=$4
if [[ -z "$tags" ]]; then
	exit 0
fi
if [[ ! "$digest" =~ ^sha256:[a-f0-9]{64}$ ]]; then
	echo "::error::Missing scanned index digest for $repo"
	exit 1
fi

# The promotion job holds the shared publishing slot across this lookup,
# the tag write, and the read-back. Compare with the registry because a
# previous build can move an alias before its GitHub Release is published.
alias_version() {
	local tag=$1 config current
	if ! config=$(docker buildx imagetools inspect "$tag" --format '{{json .Image}}' 2>&1); then
		if [[ "$config" == "ERROR: docker.io/$tag: not found" ]]; then
			return 0
		fi
		echo "::error::Could not inspect $tag: $config" >&2
		return 1
	fi
	if ! current=$(jq -er '(.config // .["linux/amd64"].config).Env[]
		| select(startswith("CASHPILOT_VERSION=")) | ltrimstr("CASHPILOT_VERSION=")' <<< "$config"); then
		echo "::error::Could not read the version from $tag" >&2
		return 1
	fi
	# Older unversioned manual builds could put an image reporting "latest"
	# there. The first versioned image establishes that alias's release number.
	if [[ "$tag" == *:latest && "$current" == latest ]]; then
		return 0
	fi
	if [[ ! "$current" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
		echo "::error::Could not order $tag at version '$current'" >&2
		return 1
	fi
	printf '%s\n' "$current"
}

args=()
published=()
while IFS= read -r tag; do
	if [[ "$tag" != "$repo:"* ]]; then
		echo "::error::Unexpected tag $tag for $repo"
		exit 1
	fi
	name=${tag##*:}
	if [[ "$name" == latest || "$name" =~ ^[0-9]+(\.[0-9]+)?$ ]]; then
		if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
			echo "::error::A stable version is required to move $tag"
			exit 1
		fi
		current=$(alias_version "$tag")
		newest=$(printf '%s\n' "$current" "$version" | LC_ALL=C sort -V | tail -n 1)
		if [[ "$current" == "$version" || "$newest" != "$version" ]]; then
			echo "Keeping $tag at $current (build version $version)"
			continue
		fi
	fi
	args+=(--tag "$tag")
	published+=("$tag")
done <<< "$tags"
if [[ -z "${published[0]:-}" ]]; then
	exit 0
fi
docker buildx imagetools create "${args[@]}" "$repo@$digest"
for tag in "${published[@]}"; do
	if ! got=$(docker buildx imagetools inspect "$tag" --format '{{.Manifest.Digest}}' 2>&1); then
		echo "::error::Could not read back $tag: $got" >&2
		exit 1
	fi
	if [[ "$got" != "$digest" ]]; then
		echo "::error::$tag resolves to $got, expected $digest"
		exit 1
	fi
	echo "$tag resolves to the scanned index $digest"
done
