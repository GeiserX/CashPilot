#!/usr/bin/env bash
# The compose files a release ships as assets, and their SHA256SUMS.
#
#   release-assets.sh render <tag> <dir>   write the three compose files, pinned
#                                          to the tag's MAJOR.MINOR series as main
#                                          pins them after the release, the socket
#                                          proxy policy file they read, and SHA256SUMS
#   release-assets.sh check <dir>          SHA256SUMS must match every file, and a
#                                          tampered copy must not
#   release-assets.sh find <tag>                   find the single release for a tag
#   release-assets.sh remote-tag <tag>             resolve the tag to a commit on origin
#   release-assets.sh latest <tag>                 true when the tag is the highest published stable release
#   release-assets.sh provenance <bundle> <dir> <out> write the bundle's SLSA provenance
#                                          as in-toto JSON Lines, after checking it
#                                          covers every file in <dir>
#   release-assets.sh ship <tag> <id> <dir> <bundle> verify uploads and publish the draft
#
# A user installs with the same check: download a file and SHA256SUMS from
# releases/latest, then `sha256sum --ignore-missing -c SHA256SUMS`.
set -euo pipefail

# The compose files read the socket proxy's policy from the file next to them,
# so it ships with them, in the same SHA256SUMS and attestation.
FILES=(docker-compose.yml docker-compose.fleet.yml docker-compose.worker.yml cashpilot-socket-policy.yaml)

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
	local dir=$1 tmp listed
	# Exactly one line per compose file: a manifest that lists only some of
	# them would pass sha256sum -c while the others went unchecked.
	listed=$(awk '{ sub(/^\*/, "", $2); print $2 }' "$dir/SHA256SUMS" | LC_ALL=C sort)
	if [[ "$listed" != "$(printf '%s\n' "${FILES[@]}" | LC_ALL=C sort)" ]]; then
		echo "::error::SHA256SUMS must list exactly ${FILES[*]}, one line each"
		exit 1
	fi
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

# The attestation bundle holds a signed DSSE envelope whose payload is an
# in-toto statement with SLSA provenance for the release files. The same
# envelope, one JSON object per line, is the .intoto.jsonl asset that
# provenance tools (slsa-verifier, OpenSSF Scorecard) look for on a release.
provenance() {
	local bundle=$1 dir=$2 out=$3 statement f want got
	if ! statement=$(jq -er '.dsseEnvelope | select(.payloadType == "application/vnd.in-toto+json") | .payload | @base64d' "$bundle"); then
		echo "::error::$bundle holds no in-toto DSSE envelope"
		return 1
	fi
	if ! jq -e '._type == "https://in-toto.io/Statement/v1" and .predicateType == "https://slsa.dev/provenance/v1"' <<< "$statement" > /dev/null; then
		echo "::error::The statement in $bundle is not SLSA provenance"
		return 1
	fi
	for f in "${FILES[@]}" SHA256SUMS; do
		want=$(sha256sum "$dir/$f" | cut -d ' ' -f 1)
		got=$(jq -r --arg name "$f" '[.subject[] | select(.name == $name) | .digest.sha256] | if length == 1 then .[0] else "" end' <<< "$statement")
		if [[ "$got" != "$want" ]]; then
			echo "::error::The provenance does not cover $f as released (sha256 ${got:-missing}, file $want)"
			return 1
		fi
	done
	jq -c '.dsseEnvelope' "$bundle" > "$out"
}

release_list() {
	gh api --paginate "repos/$GITHUB_REPOSITORY/releases?per_page=100" \
		--jq '.[] | {id, tag_name, draft, prerelease}'
}

matching_release() {
	jq -cs --arg tag "$1" 'map(select(.tag_name == $tag)) |
		if length > 1 then error("Multiple releases for " + $tag) else .[0] end'
}

release_assets() {
	gh api --paginate --slurp "$1/assets?per_page=100" |
		jq -c 'add | map({id, name, state}) | sort_by(.name)'
}

# Read release_list output on stdin. Print true when tag is the highest
# published stable release: drafts, pre-releases and tags with a leading zero
# (v5.00.0) never count, so an older retry never takes Latest back.
is_latest() {
	local tag=$1 published newest
	published=$(jq -r 'select(.draft == false and .prerelease == false) | .tag_name |
		select(test("^v(0|[1-9][0-9]*)(\\.(0|[1-9][0-9]*)){2}$"))')
	newest=$(printf '%s\n' "$published" "$tag" | LC_ALL=C sort -V | tail -1)
	if [[ "$newest" == "$tag" ]]; then echo true; else echo false; fi
}

remote_tag_commit() {
	local tag=$1 refs
	refs=$(git ls-remote --exit-code --tags origin "refs/tags/$tag" "refs/tags/$tag^{}") || return $?
	# An annotated tag has both a tag object and a peeled commit.
	awk '{ commit = $1 } $2 ~ /\^\{\}$/ { exit } END { print commit }' <<< "$refs"
}

ship() {
	local tag=$1 id=$2 assets=$3 bundle=$4
	local release draft upload_url listing got f entry asset_id state expected
	local subjects=("${FILES[@]}" SHA256SUMS)
	local bundle_name=attestation.sigstore.json
	local provenance_name="cashpilot-${tag#v}.intoto.jsonl"
	[[ "$id" =~ ^[0-9]+$ ]] || { echo "::error::Missing release ID for $tag"; return 1; }
	local api="repos/$GITHUB_REPOSITORY/releases"
	local endpoint="$api/$id"
	release=$(gh api "$endpoint")
	if ! jq -e --arg tag "$tag" '.tag_name == $tag' <<< "$release" >/dev/null; then
		echo "::error::Release $id does not have tag $tag"
		return 1
	fi
	draft=$(jq -r '.draft' <<< "$release")
	upload_url=$(jq -r '.upload_url | split("{")[0]' <<< "$release")
	listing=$(release_assets "$endpoint")

	for f in "${subjects[@]}" "$bundle_name" "$provenance_name"; do
		entry=$(jq -r --arg name "$f" '.[] | select(.name == $name) | [.id, .state] | @tsv' <<< "$listing")
		IFS=$'\t' read -r asset_id state <<< "$entry"
		case "$state" in
			uploaded)
				# A retry keeps the bundle already on the release. Its own new bundle
				# differs (the run attempt is signed into it), so missing provenance
				# must come from the retained one.
				if [[ "$f" == "$bundle_name" ]]; then
					gh api "$api/assets/$asset_id" -H 'Accept: application/octet-stream' > "$assets/$f"
				fi
				continue ;;
			starter|"") ;;
			*) echo "::error::Unexpected asset state for $f: $state"; return 1 ;;
		esac
		if [[ "$draft" != true ]]; then
			echo "::error::Published release $tag is missing a complete $f"
			return 1
		fi
		# GitHub can leave an empty starter entry after a failed upload.
		if [[ "$state" == starter ]]; then
			gh api -X DELETE "$api/assets/$asset_id" --silent
		fi
		if [[ "$f" == "$bundle_name" ]]; then
			cp "$bundle" "$assets/$f"
		fi
		if [[ "$f" == "$provenance_name" ]]; then
			provenance "$assets/$bundle_name" "$assets" "$assets/$f"
		fi
		gh api -X POST "$upload_url?name=$f" -H 'Content-Type: application/octet-stream' \
			--input "$assets/$f" --silent
	done

	listing=$(release_assets "$endpoint")
	expected=$(printf '%s\n' "${subjects[@]}" "$bundle_name" "$provenance_name" | jq -Rsc 'split("\n")[:-1] | sort')
	if ! jq -e --argjson expected "$expected" \
		'map(.name) == $expected and all(.[]; .state == "uploaded")' <<< "$listing" >/dev/null; then
		echo "::error::Unexpected assets on release $id ($tag); expected exactly $expected"
		return 1
	fi
	got=$(mktemp -d "$RUNNER_TEMP/downloaded.XXXXXX")
	for f in "${subjects[@]}" "$bundle_name" "$provenance_name"; do
		asset_id=$(jq -r --arg name "$f" '.[] | select(.name == $name) | .id' <<< "$listing")
		gh api "$api/assets/$asset_id" -H 'Accept: application/octet-stream' > "$got/$f"
	done
	check "$got"
	# The provenance asset must be the uploaded bundle's own envelope, and must
	# cover the files as they were downloaded.
	provenance "$got/$bundle_name" "$got" "$got/expected.intoto.jsonl"
	if ! cmp -s "$got/expected.intoto.jsonl" "$got/$provenance_name"; then
		echo "::error::$provenance_name is not the provenance in $bundle_name"
		return 1
	fi
	local verify=(gh attestation verify)
	local policy=(-R "$GITHUB_REPOSITORY" --bundle "$got/$bundle_name"
		--signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release.yml"
		--source-digest "$GITHUB_SHA")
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
		local releases current current_listing remote_commit latest
		releases=$(release_list)
		current=$(matching_release "$tag" <<< "$releases")
		if ! jq -e --arg id "$id" '(.id | tostring) == $id and .draft' <<< "$current" >/dev/null; then
			echo "::error::Draft $id changed during verification"
			return 1
		fi
		# The candidate must itself be a stable release: a draft someone marked
		# as a pre-release, or a tag with a leading zero, is published without
		# taking Latest.
		latest=false
		if jq -e '.prerelease == false' <<< "$current" >/dev/null &&
			[[ "$tag" =~ ^v(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*)){2}$ ]]; then
			latest=$(is_latest "$tag" <<< "$releases")
		fi

		# Auto Release is the only publisher and is serialized on main. Another
		# writer can still change the tag, assets, or Latest between these reads and the PATCH.
		if ! remote_commit=$(remote_tag_commit "$tag") || [[ "$remote_commit" != "$GITHUB_SHA" ]]; then
			echo "::error::Could not verify remote tag $tag at $GITHUB_SHA before publication"
			return 1
		fi
		current_listing=$(release_assets "$endpoint")
		if [[ "$current_listing" != "$listing" ]]; then
			echo "::error::Draft $id's assets changed during verification"
			return 1
		fi
		gh api -X PATCH "$endpoint" -F draft=false -f "make_latest=$latest" --silent
	fi
}

case "${1:-}" in
render) render "$2" "$3" ;;
check) check "$2" ;;
provenance) provenance "$2" "$3" "$4" ;;
find) release_list | matching_release "$2" ;;
remote-tag) remote_tag_commit "$2" ;;
latest) release_list | is_latest "$2" ;;
ship) ship "$2" "$3" "$4" "$5" ;;
*) echo "usage: $0 render <tag> <dir> | check <dir> | find <tag> | remote-tag <tag> | latest <tag> | provenance <bundle> <dir> <out> | ship <tag> <id> <dir> <bundle>" >&2; exit 2 ;;
esac
