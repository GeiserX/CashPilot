#!/usr/bin/env bash
# Apply tags to the exact index that passed Trivy, then read them back.
set -euo pipefail
script_dir=$(dirname "${BASH_SOURCE[0]}")

# Auto Release holds its workflow slot across registry reads, tag writes, and
# read-back. An alias can move before its GitHub Release exists.
alias_version() {
	local tag=$1 config current
	config=$("$script_dir/read-tag.sh" "$tag" '{{json .Image}}' version) || return 1
	if [[ -z "$config" ]]; then
		return 0
	fi
	# Validate each platform before command substitution can change a raw value.
	if ! current=$(jq -er '
		def version:
			[.config.Env[] | select(startswith("CASHPILOT_VERSION=")) | ltrimstr("CASHPILOT_VERSION=")]
			| if length == 1 and (.[0] | length > 0 and (test("[^0-9A-Za-z.+-]") | not))
			  then .[0] else error("invalid CASHPILOT_VERSION") end;
		if has("config") then [.] else [.[]] end
		| map(version) | unique | select(length == 1) | .[0]' <<< "$config"); then
		echo "::error::Could not read the version from $tag" >&2
		return 1
	fi
	printf '%s\n' "$current"
}

plan_aliases() {
	local repo=$1 tags=$2 version=$3 exact=$4 digest=$5 tag name current got newer
	while IFS= read -r tag; do
		[[ "$tag" != "$exact" ]] || continue
		name=${tag##*:}
		if [[ "$tag" != "$repo:"* || ( "$name" != latest && ! "$name" =~ ^[0-9]+(\.[0-9]+)?$ ) ]]; then
			echo "::error::Unexpected tag $tag for $repo" >&2
			return 1
		fi
		if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
			echo "::error::A stable version is required to move $tag" >&2
			return 1
		fi
		current=$(alias_version "$tag") || return 1
		if [[ "$current" == "$version" ]]; then
			got=$("$script_dir/read-tag.sh" "$tag" '{{.Manifest.Digest}}' digest) || return 1
			if [[ "$got" == "$digest" ]]; then
				echo "$tag already resolves to the scanned index $digest" >&2
				continue
			fi
		# The old unversioned manual build published :latest with version latest.
		elif [[ -n "$current" && ( "$name" != latest || "$current" != latest ) ]]; then
			if ! newer=$(python3 "$script_dir/semver.py" "$current" "$version"); then
				echo "::error::Could not order $tag at version '$current'" >&2
				return 1
			fi
			if [[ "$newer" != true ]]; then
				echo "Keeping $tag at $current (build version $version)" >&2
				continue
			fi
		fi
		printf '%s\n' "$tag"
	done <<< "$tags"
}

build_run() {
	local config build
	config=$("$script_dir/read-tag.sh" "$1" '{{json .Image}}' build) || return 1
	if ! build=$(jq -er '(.config // .["linux/amd64"].config).Labels["io.cashpilot.build-run"]' <<< "$config") ||
		[[ ! "$build" =~ ^[0-9]+-[0-9]+$ ]]; then
		echo "::error::Could not read the build run from $1" >&2
		return 1
	fi
	printf '%s\n' "$build"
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

# Accept repo/digest/tags/version tuples in dependency order. Include the
# skipped repositories so their exact tags also count toward a partial release.
existing_refs=()
new_refs=()
new_tags=()
alias_refs=()
alias_plans=()
while (( $# )); do
	repo=$1 digest=$2 tags=$3 version=$4
	shift 4
	ref="$repo@$digest"
	if [[ -n "$tags" && ! "$digest" =~ ^sha256:[a-f0-9]{64}$ ]]; then
		echo "::error::Missing scanned index digest for $repo" >&2
		exit 1
	fi
	if [[ "$version" == latest ]]; then
		[[ -n "$tags" ]] || continue
		if [[ ! "${tags#"$repo:"}" =~ ^manual-[0-9]+$ || "$tags" != "$repo:"* ]]; then
			echo "::error::Expected a manual run tag for $repo" >&2
			exit 1
		fi
		new_refs+=("$ref")
		new_tags+=("$tags")
		continue
	fi
	python3 "$script_dir/semver.py" --check-tag "$version"
	exact="$repo:$version"
	current=$("$script_dir/read-tag.sh" "$exact" '{{.Manifest.Digest}}' digest)
	if [[ -n "$current" ]]; then
		existing_refs+=("$repo@$current")
	fi
	[[ -n "$tags" ]] || continue
	if [[ $'\n'"$tags"$'\n' != *$'\n'"$exact"$'\n'* ]]; then
		echo "::error::Missing exact tag $exact" >&2
		exit 1
	fi
	if [[ -z "$current" ]]; then
		new_refs+=("$ref")
		new_tags+=("$exact")
	elif [[ "$current" != "$digest" ]]; then
		echo "::error title=Version already published::Another build already published version $version. $exact points to $current, expected $digest. For Auto Release, choose 'Re-run all jobs' or start a new dispatch to allocate the next free version, rebuild, and scan." >&2
		exit 1
	else
		echo "$exact already resolves to the scanned index $digest"
	fi
	aliases=$(plan_aliases "$repo" "$tags" "$version" "$exact" "$digest")
	if [[ -n "$aliases" ]]; then
		alias_refs+=("$ref")
		alias_plans+=("$aliases")
	fi
done

# A partial version can only take new digests from the original build set.
# An attempt that rebuilds an image has a different label. A full release
# rerun skips any unannounced partial version and builds a new one.
if [[ -n "${existing_refs[0]:-}" && -n "${new_refs[0]:-}" ]]; then
	expected=$(build_run "${existing_refs[0]}")
	for ref in "${existing_refs[@]:1}" "${new_refs[@]}"; do
		build=$(build_run "$ref")
		if [[ "$build" != "$expected" ]]; then
			echo "::error::$ref does not belong to the build that started this version" >&2
			exit 1
		fi
	done
fi

for i in "${!new_refs[@]}"; do
	publish_tags "${new_refs[i]}" "${new_tags[i]}"
done
for i in "${!alias_refs[@]}"; do
	publish_tags "${alias_refs[i]}" "${alias_plans[i]}"
done
