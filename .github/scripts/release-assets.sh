#!/usr/bin/env bash
# The compose files a release ships as assets, and their SHA256SUMS.
#
#   release-assets.sh render <tag> <dir>   write the compose files, pinned
#                                          to the tag's MAJOR.MINOR series as main
#                                          pins them after the release, their copies
#                                          for older Compose versions, and SHA256SUMS
#   release-assets.sh render <tag> <dir> <desktop-dir>
#                                          the same, plus the Desktop files, which
#                                          must be exactly the ones in <desktop-dir>,
#                                          and CashPilot-Desktop-SHA256SUMS for them
#   release-assets.sh check <dir> [desktop]
#                                          SHA256SUMS must match every file, and a
#                                          tampered copy must not. With "desktop", the
#                                          checksums of the Desktop files too
#   release-assets.sh names server <tag> | names desktop
#                                          the files on a complete release
#   release-assets.sh pins <tag> <dir>     the compose files a release ships must
#                                          match its SHA256SUMS, and every CashPilot
#                                          image in them must be from the tag's version
#   release-assets.sh find <tag>                   find the single release for a tag
#   release-assets.sh remote-tag <tag>             resolve the tag to a commit on origin
#   release-assets.sh latest <tag>                 true when the tag is the highest published stable release
#   release-assets.sh ship <tag> <id> <dir> <bundle> verify uploads and publish the draft
#
# A user installs with the same check: download a file and SHA256SUMS from
# releases/latest, then `sha256sum --ignore-missing -c SHA256SUMS`.
set -euo pipefail

MAIN_FILES=(docker-compose.yml docker-compose.worker.yml)
# The same two files for Docker Compose 2.20.1 to 2.23.3. cashpilot-tools makes them from the
# rendered main files, so they have the same image pins.
OLD_COMPOSE_FILES=(docker-compose.old-compose.yml docker-compose.worker.old-compose.yml)
# The first version that ships them. A release below it is complete without them, and every
# release from it on is refused without them. This is a version and not a look into the tag's
# tree, because the callers read releases without a checkout of their tag.
OLD_COMPOSE_SINCE=4.0.4
DESKTOP_FILES=(
	CashPilot-Desktop-darwin-amd64.zip
	CashPilot-Desktop-darwin-arm64.zip
	CashPilot-Desktop-linux-amd64.tar.gz
	CashPilot-Desktop-linux-arm64.tar.gz
	CashPilot-Desktop-windows-amd64-setup.exe
	CashPilot-Desktop-windows-amd64.exe
	CashPilot-Desktop-windows-arm64-setup.exe
	CashPilot-Desktop-windows-arm64.exe
)
# Desktop has checksums and a provenance of its own, because its files join a release that is
# already public. All eight Desktop files are published, the four Windows builds included; the
# Windows builds are unsigned and carry the shared provenance and checksums.
DESKTOP_SUMS=CashPilot-Desktop-SHA256SUMS
DESKTOP_RELEASED=("${DESKTOP_FILES[@]}" CashPilot-Desktop-provenance.intoto.jsonl "$DESKTOP_SUMS")

# The compose files of a release, in FILES.
set_files() {
	local version='^v([0-9]+)\.([0-9]+)\.([0-9]+)(-[0-9A-Za-z.-]+)?$' since=() part
	[[ "$1" =~ $version ]] || { echo "::error::'$1' is not a release version"; exit 1; }
	local numbers=("${BASH_REMATCH[@]:1:3}")
	IFS=. read -r -a since <<< "$OLD_COMPOSE_SINCE"
	FILES=("${MAIN_FILES[@]}" "${OLD_COMPOSE_FILES[@]}")
	for part in 0 1 2; do
		if ((10#${numbers[part]} > since[part])); then return; fi
		if ((10#${numbers[part]} < since[part])); then FILES=("${MAIN_FILES[@]}"); return; fi
	done
}

# rust/tools: the binary in CASHPILOT_TOOLS, or else built from this checkout.
tools() {
	if [[ -n "${CASHPILOT_TOOLS:-}" ]]; then
		"$CASHPILOT_TOOLS" "$@"
	else
		cargo run --quiet --locked --manifest-path rust/Cargo.toml -p cashpilot-tools -- "$@"
	fi
}

render() {
	local tag=$1 dir=$2 desktop=${3:-} series found
	series=${tag#v}
	series=${series%.*} # v3.2.1 -> 3.2
	[[ "$series" =~ ^[0-9]+\.[0-9]+$ ]] || { echo "::error::cannot read a MAJOR.MINOR series from '$tag'"; exit 1; }
	set_files "$tag"
	mkdir -p "$dir"
	for f in "${MAIN_FILES[@]}"; do
		sed -E "s#(drumsergio/cashpilot(-worker|-socket-proxy)?):[0-9]+\.[0-9]+#\1:$series#g" "$f" > "$dir/$f"
		# The same rule the release applies to main: every pin on the series.
		if grep -ohE 'drumsergio/cashpilot(-worker|-socket-proxy)?:[0-9]+\.[0-9]+' "$dir/$f" | cut -d: -f2 | grep -vqx "$series"; then
			echo "::error::$f has a cashpilot pin that is not on $series"; exit 1
		fi
		if [[ " ${FILES[*]} " == *" ${f%.yml}.old-compose.yml "* ]]; then
			tools old-compose "$dir/$f" "$dir/${f%.yml}.old-compose.yml"
		fi
	done
	if [[ -n "$desktop" ]]; then
		found=$(cd "$desktop" && find . -mindepth 1 | sed 's#^\./##' | LC_ALL=C sort)
		if [[ "$found" != "$(printf '%s\n' "${DESKTOP_FILES[@]}" | LC_ALL=C sort)" ]]; then
			echo "::error::$desktop must hold exactly ${DESKTOP_FILES[*]}; it holds: ${found//$'\n'/ }"
			exit 1
		fi
		for f in "${DESKTOP_FILES[@]}"; do
			[[ -f "$desktop/$f" && -s "$desktop/$f" ]] || { echo "::error::$f is empty or not a file"; exit 1; }
			cp "$desktop/$f" "$dir/$f"
		done
		(cd "$dir" && sha256sum "${DESKTOP_FILES[@]}" > "$DESKTOP_SUMS")
		cat "$dir/$DESKTOP_SUMS"
	fi
	(cd "$dir" && sha256sum "${FILES[@]}" > SHA256SUMS)
	cat "$dir/SHA256SUMS"
}

# Exactly one line per file: a manifest that lists only some of them
# would pass sha256sum -c while the others went unchecked.
check_list() {
	local dir=$1 sums=$2 listed
	shift 2
	listed=$(awk '{ sub(/^\*/, "", $2); print $2 }' "$dir/$sums" | LC_ALL=C sort)
	if [[ "$listed" != "$(printf '%s\n' "$@" | LC_ALL=C sort)" ]]; then
		echo "::error::$sums must list exactly $*, one line each"
		exit 1
	fi
	(cd "$dir" && sha256sum -c "$sums")
}

check() {
	local dir=$1 tmp
	case "${2:-}" in
	"") ;;
	desktop) check_list "$dir" "$DESKTOP_SUMS" "${DESKTOP_FILES[@]}" ;;
	*) echo "::error::unknown file set '$2'"; exit 2 ;;
	esac
	# No tag here, so the folder says which set it is. "pins" knows the version, and refuses a
	# release that lacks the files for older Compose versions.
	local files=("${MAIN_FILES[@]}")
	if compgen -G "$dir/docker-compose*.old-compose.yml" > /dev/null; then files+=("${OLD_COMPOSE_FILES[@]}"); fi
	check_list "$dir" SHA256SUMS "${files[@]}"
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

# render writes the right pins, but a release made by hand can skip it: v3.7.3
# shipped files that installed 3.6, with a SHA256SUMS that matched them. So this
# reads the files a release really has. It takes every docker-compose*.yml it
# finds, because older side lines also ship docker-compose.fleet.yml.
pins() {
	local tag=$1 dir=$2 series version f image found bad=0
	[[ "$tag" =~ ^v([0-9]+\.[0-9]+)\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || { echo "::error::'$tag' is not a release version"; return 1; }
	series=${BASH_REMATCH[1]}
	version=${tag#v}
	set_files "$tag"
	for f in "${FILES[@]}" SHA256SUMS; do
		[[ -s "$dir/$f" ]] || { echo "::error::$tag has no $f"; return 1; }
	done
	for f in "$dir"/docker-compose*.yml; do
		f=${f##*/}
		# The line with this file's own hash, so a malformed one cannot count.
		if ! grep -qxF -e "$(sha256sum < "$dir/$f" | cut -d' ' -f1)  $f" "$dir/SHA256SUMS"; then
			echo "::error::SHA256SUMS of $tag has no matching line for $f"; bad=1
		fi
		found=0
		# Every mention on an image line: with a registry in front, inside a
		# ${VAR:-default}, and commented out, because people uncomment those.
		# A digest is refused, because Docker pulls it and ignores the tag.
		while read -r image; do
			found=1
			case "${image#drumsergio/cashpilot}" in
			:"$series" | :"$version" | -*:"$series" | -*:"$version") ;;
			*) echo "::error::$f of $tag names $image, not $series"; bad=1 ;;
			esac
		done < <(grep 'image:' "$dir/$f" | grep -oE "drumsergio/cashpilot(-[a-z-]+)?([:@][^][:space:]\"'}]*)?")
		[[ "$found" == 1 ]] || { echo "::error::$f of $tag names no CashPilot image"; bad=1; }
	done
	[[ "$bad" == 0 ]] || return 1
	echo "Every CashPilot image in the install files of $tag is from $series"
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
	set_files "$tag"
	local subjects=("${FILES[@]}" SHA256SUMS)
	local bundle_name=attestation.sigstore.json
	[[ "$id" =~ ^[0-9]+$ ]] || { echo "::error::Missing release ID for $tag"; return 1; }
	[[ "${TAG_COMMIT:-}" =~ ^[0-9a-f]{40}$ ]] || { echo "::error::Missing the tagged commit for $tag"; return 1; }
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

	for f in "${subjects[@]}" "$bundle_name"; do
		entry=$(jq -r --arg name "$f" '.[] | select(.name == $name) | [.id, .state] | @tsv' <<< "$listing")
		IFS=$'\t' read -r asset_id state <<< "$entry"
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
			gh api -X DELETE "$api/assets/$asset_id" --silent
		fi
		if [[ "$f" == "$bundle_name" ]]; then
			cp "$bundle" "$assets/$f"
		fi
		gh api -X POST "$upload_url?name=$f" -H 'Content-Type: application/octet-stream' \
			--input "$assets/$f" --silent
	done

	listing=$(release_assets "$endpoint")
	# Desktop adds its files after the release is public. A retry of this step then still
	# checks the server's files, and accepts the Desktop ones when they are complete.
	local allowed=("${subjects[@]}" "$bundle_name")
	if [[ "$draft" != true ]] && jq -e 'any(.[]; .name | startswith("CashPilot-Desktop-"))' <<< "$listing" >/dev/null; then
		allowed+=("${DESKTOP_RELEASED[@]}")
		if ! jq -e '$ARGS.positional - map(select(.state == "uploaded") | .name) == []' --args "${DESKTOP_RELEASED[@]}" <<< "$listing" >/dev/null; then
			echo "::error::The Desktop files of $tag are not complete. Finish their publication (desktop-release.yml), then run this again"
			return 1
		fi
	fi
	expected=$(printf '%s\n' "${allowed[@]}" | jq -Rsc 'split("\n")[:-1] | sort')
	if ! jq -e --argjson expected "$expected" \
		'map(.name) == $expected and all(.[]; .state == "uploaded")' <<< "$listing" >/dev/null; then
		echo "::error::Unexpected assets on release $id ($tag); expected exactly $expected"
		return 1
	fi
	got=$(mktemp -d "$RUNNER_TEMP/downloaded.XXXXXX")
	for f in "${subjects[@]}" "$bundle_name"; do
		asset_id=$(jq -r --arg name "$f" '.[] | select(.name == $name) | .id' <<< "$listing")
		gh api "$api/assets/$asset_id" -H 'Accept: application/octet-stream' > "$got/$f"
	done
	check "$got"
	pins "$tag" "$got"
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
		# The tag can sit on the pin commit above the build (TAG_COMMIT, from
		# the tag step); GITHUB_SHA stays the build the attestation names.
		if ! remote_commit=$(remote_tag_commit "$tag") || [[ "$remote_commit" != "$TAG_COMMIT" ]]; then
			echo "::error::Could not verify remote tag $tag at $TAG_COMMIT before publication"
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
render) render "$2" "$3" "${4:-}" ;;
check) check "$2" "${3:-}" ;;
pins) pins "$2" "$3" ;;
find) release_list | matching_release "$2" ;;
remote-tag) remote_tag_commit "$2" ;;
latest) release_list | is_latest "$2" ;;
ship) ship "$2" "$3" "$4" "$5" ;;
names)
	case "${2:-}" in
	server) set_files "${3:-}"; echo "${FILES[*]} SHA256SUMS attestation.sigstore.json" ;;
	desktop) echo "${DESKTOP_RELEASED[*]}" ;;
	*) echo "usage: $0 names server <tag> | names desktop" >&2; exit 2 ;;
	esac ;;
*) echo "usage: $0 render <tag> <dir> [desktop-dir] | check <dir> [desktop] | names server <tag> | names desktop | pins <tag> <dir> | find <tag> | remote-tag <tag> | latest <tag> | ship <tag> <id> <dir> <bundle>" >&2; exit 2 ;;
esac
