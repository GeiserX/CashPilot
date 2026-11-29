#!/usr/bin/env bash
# Apply tags to the exact index that passed Trivy, then read them back.
set -euo pipefail
script_dir=$(dirname "${BASH_SOURCE[0]}")

# The promotion job holds the shared publishing slot across this lookup,
# the tag write, and the read-back. Compare with the registry because a
# previous build can move an alias before its GitHub Release is published.
read_tag() {
	local tag=$1 format=$2 result
	if ! result=$(docker buildx imagetools inspect "$tag" --format "$format" 2>&1); then
		if [[ "$result" == "ERROR: docker.io/$tag: not found" || "$result" == "ERROR: $tag: not found" ]]; then
			return 0
		fi
		echo "::error::Could not inspect $tag: $result" >&2
		return 1
	fi
	if [[ -z "$result" ]]; then
		echo "::error::Could not read the $3 from $tag" >&2
		return 1
	fi
	printf '%s\n' "$result"
}

alias_version() {
	local tag=$1 config current
	config=$(read_tag "$tag" '{{json .Image}}' version) || return 1
	if [[ -z "$config" ]]; then
		return 0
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
	printf '%s\n' "$current"
}

plan_tags() {
	local repo=$1 digest=$2 tags=$3 version=$4 tag name current newer
	if [[ -z "$tags" ]]; then
		return 0
	fi
	if [[ ! "$digest" =~ ^sha256:[a-f0-9]{64}$ ]]; then
		echo "::error::Missing scanned index digest for $repo" >&2
		return 1
	fi
	while IFS= read -r tag; do
		if [[ "$tag" != "$repo:"* ]]; then
			echo "::error::Unexpected tag $tag for $repo" >&2
			return 1
		fi
		name=${tag##*:}
		if [[ "$name" == latest || "$name" =~ ^[0-9]+(\.[0-9]+)?$ ]]; then
			if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
				echo "::error::A stable version is required to move $tag" >&2
				return 1
			fi
			current=$(alias_version "$tag") || return 1
			if [[ -n "$current" ]]; then
				if ! newer=$(python3 "$script_dir/semver.py" "$current" "$version"); then
					echo "::error::Could not order $tag at version '$current'" >&2
					return 1
				fi
				if [[ "$newer" != true ]]; then
					echo "Keeping $tag at $current (build version $version)" >&2
					continue
				fi
			fi
		elif [[ ! "$name" =~ ^manual-[0-9]+$ ]]; then
			current=$(read_tag "$tag" '{{.Manifest.Digest}}' digest) || return 1
			if [[ -n "$current" ]]; then
				if [[ "$current" != "$digest" ]]; then
					echo "::error::$tag already points to $current, expected $digest" >&2
					return 1
				fi
				echo "$tag already resolves to the scanned index $digest" >&2
				continue
			fi
		fi
		printf '%s\n' "$tag"
	done <<< "$tags"
}

publish_tags() {
	local ref=$1 tags=$2 digest=${1##*@} tag got
	local args=() published=()
	while IFS= read -r tag; do
		args+=(--tag "$tag")
		published+=("$tag")
	done <<< "$tags"
	docker buildx imagetools create "${args[@]}" "$ref"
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
}

# Accept one or more repo/digest/tags/version tuples. Check every target
# before publishing any image, including when this script promotes just one.
refs=()
plans=()
while (( $# )); do
	plan=$(plan_tags "$1" "$2" "$3" "$4")
	if [[ -n "$plan" ]]; then
		refs+=("$1@$2")
		plans+=("$plan")
	fi
	shift 4
done
for i in "${!refs[@]}"; do
	publish_tags "${refs[i]}" "${plans[i]}"
done
