#!/usr/bin/env bash
# The compose files a release ships as assets, and their SHA256SUMS.
#
#   release-assets.sh render <tag> <dir>   write the three compose files, pinned
#                                          to the tag's MAJOR.MINOR series as main
#                                          pins them after the release, and SHA256SUMS
#   release-assets.sh check <dir>          SHA256SUMS must match every file, and a
#                                          tampered copy must not
#   release-assets.sh ship <tag> <dir> <bundle>   verify uploads and publish the draft
#
# A user installs with the same check: download a file and SHA256SUMS from
# releases/latest, then `sha256sum --ignore-missing -c SHA256SUMS`.
set -euo pipefail

FILES=(docker-compose.yml docker-compose.fleet.yml docker-compose.worker.yml)

render() {
	local tag=$1 dir=$2 series
	series=${tag#v}
	series=${series%.*} # v3.2.1 -> 3.2
	[[ "$series" =~ ^[0-9]+\.[0-9]+$ ]] || { echo "::error::cannot read a MAJOR.MINOR series from '$tag'"; exit 1; }
	mkdir -p "$dir"
	for f in "${FILES[@]}"; do
		sed -E "s|(drumsergio/cashpilot(-worker)?):[0-9]+\.[0-9]+|\1:$series|g" "$f" > "$dir/$f"
		# The same rule the release applies to main: every pin on the series.
		if grep -ohE 'drumsergio/cashpilot(-worker)?:[0-9]+\.[0-9]+' "$dir/$f" | cut -d: -f2 | grep -vqx "$series"; then
			echo "::error::$f has a cashpilot pin that is not on $series"; exit 1
		fi
	done
	(cd "$dir" && sha256sum "${FILES[@]}" > SHA256SUMS)
	cat "$dir/SHA256SUMS"
}

check() {
	local dir=$1 tmp
	(cd "$dir" && sha256sum -c SHA256SUMS)
	tmp=$(mktemp -d)
	cp "$dir/SHA256SUMS" "$dir/docker-compose.yml" "$tmp/"
	printf '\n# tampered\n' >> "$tmp/docker-compose.yml"
	if (cd "$tmp" && sha256sum --ignore-missing -c SHA256SUMS) > /dev/null 2>&1; then
		echo "::error::SHA256SUMS accepted a tampered docker-compose.yml, so the check proves nothing"
		rm -rf "$tmp"; exit 1
	fi
	rm -rf "$tmp"
	echo "SHA256SUMS matches every file and refuses a tampered one"
}

ship() {
	local tag=$1 assets=$2 bundle=$3 release draft got f state
	local subjects=("${FILES[@]}" SHA256SUMS)
	local bundle_name=attestation.sigstore.json
	release=$(gh release view "$tag" -R "$GITHUB_REPOSITORY" --json isDraft,assets)
	draft=$(jq -r '.isDraft' <<< "$release")

	for f in "${subjects[@]}" "$bundle_name"; do
		state=$(jq -r --arg name "$f" '.assets[] | select(.name == $name) | .state' <<< "$release")
		case "$state" in
			uploaded) continue ;;
			starter|"") ;;
			*) echo "::error::Unexpected asset state for $f: $state"; return 1 ;;
		esac
		if [[ "$draft" != true ]]; then
			echo "::error::Published release $tag is missing a complete $f"
			return 1
		fi
		# GitHub can leave an empty starter entry after a failed upload.
		if [[ "$state" == starter ]]; then
			gh release delete-asset "$tag" "$f" --yes -R "$GITHUB_REPOSITORY"
		fi
		if [[ "$f" == "$bundle_name" ]]; then
			cp "$bundle" "$assets/$f"
		fi
		gh release upload "$tag" "$assets/$f" -R "$GITHUB_REPOSITORY"
	done

	got=$(mktemp -d "$RUNNER_TEMP/downloaded.XXXXXX")
	gh release download "$tag" -D "$got" -R "$GITHUB_REPOSITORY" 		-p 'docker-compose*.yml' -p SHA256SUMS -p "$bundle_name"
	check "$got"
	local verify=(gh attestation verify)
	local policy=(-R "$GITHUB_REPOSITORY" --bundle "$got/$bundle_name"
		--signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release.yml")
	for f in "${subjects[@]}"; do
		if ! cmp -s "$assets/$f" "$got/$f"; then
			echo "::error::The downloaded $f differs from the assets for $tag"
			return 1
		fi
		"${verify[@]}" "$got/$f" "${policy[@]}" > /dev/null
	done

	printf '\n# tampered\n' >> "$got/docker-compose.yml"
	if "${verify[@]}" "$got/docker-compose.yml" "${policy[@]}" > /dev/null 2>&1; then
		echo "::error::The attestation accepted a tampered docker-compose.yml"
		return 1
	fi
	if [[ "$draft" == true ]]; then
		gh release edit "$tag" --draft=false -R "$GITHUB_REPOSITORY"
	fi
}

case "${1:-}" in
render) render "$2" "$3" ;;
check) check "$2" ;;
ship) ship "$2" "$3" "$4" ;;
*) echo "usage: $0 render <tag> <dir> | check <dir> | ship <tag> <dir> <bundle>" >&2; exit 2 ;;
esac
