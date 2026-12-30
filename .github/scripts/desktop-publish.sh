#!/usr/bin/env bash
# Add the Desktop files to the published CashPilotClub release of their version.
#
#   desktop-publish.sh may-sign  <tag> <again>     stop an accidental second build: the release has Desktop
#                                                  files, or (unless <again> is true) a finished run
#                                                  has made the files of this version
#   desktop-publish.sh pack      <signed> <out>    copy the files a release gets, with their checksums
#   desktop-publish.sh target    <tag> <run>       check the release and the finished run, and write
#                                                  release=, commit=, built=, artifact= (the kept
#                                                  files) and server= (the approved server files)
#                                                  to $GITHUB_OUTPUT
#   desktop-publish.sh publish   <tag> <release> <commit> <built> <server> <files>
#   desktop-publish.sh verify    <tag> <built> <files> <downloaded>
#
# All Desktop files of a version match one build, and nothing public is ever replaced. Two
# builds of a version can exist, but files that differ between them never stand together.
#
# "publish" only adds. It never deletes, renames or replaces a file that is on the release,
# and SHA256SUMS of the server is not its business. A name that is absent is uploaded, one
# with the same bytes is skipped, and one with other bytes or an unfinished upload stops the
# run. The checksums of Desktop go up last, so a release that has them has every Desktop file.
# After any failure, start the same publication again: it goes on where it stopped, or says
# what a person has to do first.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
api="repos/$GITHUB_REPOSITORY/releases"
actions="repos/$GITHUB_REPOSITORY/actions"
workflow=.github/workflows/desktop-release.yml

fail() { echo "::error::$*" >&2; exit 1; }

names=$("$here/release-assets.sh" names desktop)
read -r -a DESKTOP <<< "$names" # The checksums are the last name.
SERVER=() # The files of the server's release <tag>. "pack" has no tag and does not need them.
case "${1:-}" in
target | publish | verify)
	names=$("$here/release-assets.sh" names server "${2:-}") || fail "${names#::error::}"
	read -r -a SERVER <<< "$names" ;;
esac
SUMS=${DESKTOP[${#DESKTOP[@]} - 1]}
PROVENANCE=${DESKTOP[${#DESKTOP[@]} - 2]}
ARCHIVES=("${DESKTOP[@]:0:${#DESKTOP[@]} - 2}")

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

sorted() { printf '%s\n' "$@" | LC_ALL=C sort; }

# The files of a release, with what tells a changed one from the same one.
assets() {
	gh api --paginate --slurp "$api/$1/assets?per_page=100" |
		jq -ce 'add | map({id, name, state, size, digest}) | sort_by(.name)'
}

# An upload that broke off holds its name, and only a person can know that nobody is still at
# it. An entry with size 0 and state starter may be removed by hand. Any other one may become a whole file.
require_no_unfinished() {
	local found
	found=$(jq -r --arg assets "$api/assets" '$ARGS.positional as $names | .[] | select(.name | IN($names[])) | select(.state != "uploaded")
		| "\(.name): ID \(.id), \(.size) bytes, state \(.state).", if .state == "starter" and .size == 0 then
			"  1. Stop all uploads to this release.",
			"  2. Look at the entry again: gh api \($assets)/\(.id) --jq \"{id, name, size, state}\"",
			"  3. Only if it still shows this ID and name, size 0 and state starter, remove it: gh api -X DELETE \($assets)/\(.id)",
			"  4. If it is uploaded now, do not delete it. In both cases, start the same publication again."
		else
			"  Do not delete it, because it may still become a whole file. Wait until no upload runs, then start the same publication again. If it stays like this, publish a new version."
		end' --args "${DESKTOP[@]}" <<< "$1") || fail "cannot read the entries of the release"
	[ -z "$found" ] || { echo "$found" >&2; fail "the release has an unfinished upload. This script deletes nothing: do what stands above."; }
}

# The id and the state of one file, or nothing.
entry() { jq -r --arg name "$2" '.[] | select(.name == $name) | "\(.id) \(.state)"' <<< "$1"; }

server_part() { jq -c '$ARGS.positional as $names | map(select(.name | IN($names[])))' --args "${SERVER[@]}" <<< "$1"; }

desktop_uploaded() {
	jq -r '$ARGS.positional as $names | map(select(.state == "uploaded" and (.name | IN($names[])))) | length' --args "${DESKTOP[@]}" <<< "$1"
}

# The server's files are all there, and nothing is that a release may not have.
require_known() {
	local listing=$1 name wrong
	for name in "${SERVER[@]}"; do
		[[ "$(entry "$listing" "$name")" == *" uploaded" ]] || fail "the release has no complete $name, so the server's part is not finished"
	done
	wrong=$(jq -r 'map(.name) - $ARGS.positional | join(" ")' --args "${SERVER[@]}" "${DESKTOP[@]}" <<< "$listing")
	[ -z "$wrong" ] || fail "the release has files that do not belong there: $wrong"
}

# The release is still the one that was approved. Only an answer counts: a lookup that fails
# stops the run. A newer release stops the start, but not the rest of what has begun.
require_release() {
	local tag=$1 id=$2 commit=$3 begun=$4 found newest # <begun>: how many Desktop files are public
	release=$(gh api "$api/$id") || fail "cannot read release $id"
	jq -e --arg tag "$tag" --argjson id "$id" '.id == $id and .tag_name == $tag and .draft == false and .prerelease == false' <<< "$release" > /dev/null ||
		fail "release $id is not the public release $tag"
	found=$("$here/release-assets.sh" remote-tag "$tag") || fail "cannot read the tag $tag"
	[ "$found" = "$commit" ] || fail "the tag $tag moved from $commit to $found"
	newest=$("$here/release-assets.sh" latest "$tag") || fail "cannot read the list of releases"
	[ "$newest" = true ] || [ "$begun" != 0 ] || fail "$tag is not the newest release"
}

same_bytes() {
	gh api "$api/assets/$2" -H 'Accept: application/octet-stream' > "$tmp/published" || fail "cannot read the published $(basename "$1")"
	cmp -s "$1" "$tmp/published"
}

attested() { # <file> <bundle> <signing workflow> [more rules]
	local file=$1 bundle=$2 signer=$3
	shift 3
	gh attestation verify "$file" --bundle "$bundle" -R "$GITHUB_REPOSITORY" --signer-workflow "$GITHUB_REPOSITORY/$signer" "$@" > /dev/null
}

# The commit that the server's release was built from, out of its provenance.
source_of() { # <file> <bundle>
	gh attestation verify "$1" --bundle "$2" -R "$GITHUB_REPOSITORY" --signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release.yml" \
		--source-ref refs/heads/main --format json |
		jq -er 'map(.verificationResult.signature.certificate.sourceRepositoryDigest) | unique | if length == 1 then .[0] else error("not one commit") end'
}

# Whether the provenance lists the bytes of a file: 0 yes, 1 no, 2 cannot tell. It needs no network.
listed() { # <file> <bundle>
	local sum subjects
	sum=$(sha256sum < "$1") || return 2
	subjects=$(jq -er '.dsseEnvelope.payload | @base64d | fromjson | [.subject[].digest.sha256 | strings] | if length > 0 then join(" ") else error("no files") end' "$2") || return 2
	[[ " $subjects " == *" ${sum%% *} "* ]]
}

checksums() { (cd "$1" && sha256sum "${ARCHIVES[@]}"); }

# The folder holds exactly the files of a release, and each one is from the run on <built>.
require_files() {
	local dir=$1 built=$2 found name
	found=$(cd "$dir" && find . -mindepth 1 | sed 's#^\./##' | LC_ALL=C sort)
	[ "$found" = "$(sorted "${DESKTOP[@]}")" ] || fail "a release gets exactly ${DESKTOP[*]}, not: ${found//$'\n'/ }"
	for name in "${DESKTOP[@]}"; do
		[ -f "$dir/$name" ] && [ -s "$dir/$name" ] || fail "$name is empty or not a file"
	done
	checksums "$dir" > "$tmp/sums"
	cmp -s "$tmp/sums" "$dir/$SUMS" || fail "$SUMS does not match the files"
	for name in "${ARCHIVES[@]}" "$SUMS"; do
		attested "$dir/$name" "$dir/$PROVENANCE" "$workflow" --source-ref refs/heads/main --source-digest "$built" ||
			fail "$name has no provenance of the run on $built"
	done
}

# The files that runs on main have kept for a version, without the expired ones.
kept() {
	gh api --paginate --slurp "$actions/artifacts?name=desktop-release-files-$1&per_page=100" |
		jq -ce 'map(.artifacts[] | select(.expired != true)
			| if (.id | type) == "number" and (.workflow_run.id | type) == "number" and (.created_at | type) == "string" then . else error("not an artifact") end
			| select(.workflow_run.head_branch == "main" and .workflow_run.repository_id == .workflow_run.head_repository_id))'
}

# The kept files of a run that can be published, as "<artifact> <commit>", or nothing. A run
# keeps its number when somebody starts it again, and then shows only the last attempt. So this
# looks for the attempt that succeeded, and for the files that were made during it.
finished() { # <run> <kept>
	local run=$1 files=$2 answer attempt from until='' found
	answer=$(gh api "$actions/runs/$run") || fail "cannot read run $run"
	attempt=$(jq -er '.run_attempt | numbers' <<< "$answer") || fail "cannot read run $run"
	while [ "$attempt" -gt 0 ]; do
		answer=$(gh api "$actions/runs/$run/attempts/$attempt") || fail "cannot read attempt $attempt of run $run"
		from=$(jq -er '.run_started_at | strings' <<< "$answer") || fail "cannot read attempt $attempt of run $run"
		if jq -e --arg path "$workflow" '(.path | split("@")[0]) == $path and .event == "workflow_dispatch" and .head_branch == "main"
			and .conclusion == "success" and .repository.id == .head_repository.id' <<< "$answer" > /dev/null; then
			found=$(jq -r --argjson run "$run" --arg from "$from" --arg until "$until" 'map(select(.workflow_run.id == $run
				and .created_at >= $from and ($until == "" or .created_at < $until)) | .id) | max // empty' <<< "$files")
			[ -z "$found" ] || { echo "$found $(jq -r .head_sha <<< "$answer")"; return; }
		fi
		until=$from
		attempt=$((attempt - 1))
	done
}

# A guard against an accidental second build. It does not promise that there is only one: a run
# that broke off can have signed files too. "publish" makes sure that all public files match one.
may_sign() {
	local tag=$1 again=$2 files run found done='' broken='' release id listing
	[[ "$again" =~ ^(true|false)$ ]] || fail "say true or false for signing again"
	files=$(kept "$tag") || fail "cannot read the files of earlier runs"
	for run in $(jq -r 'map(.workflow_run.id) | unique | .[]' <<< "$files"); do
		found=$(finished "$run" "$files") || exit 1
		if [ -n "$found" ]; then done+=" $run"; else broken+=" $run"; fi
	done
	release=$("$here/release-assets.sh" find "$tag") || fail "cannot read the list of releases"
	id=$(jq -r '.id // empty' <<< "$release")
	if [ -n "$id" ]; then
		listing=$(assets "$id") || fail "cannot read the files of $tag"
		found=$(jq -r 'map(.name | select(startswith("CashPilot-Desktop-"))) | join(" ")' <<< "$listing")
		[ -z "$found" ] || fail "$tag has Desktop files already ($found), and a new build has other bytes. Publish the run that made them:${done:- its files are gone, so publish a new version}"
	fi
	[ -z "$done" ] || [ "$again" = true ] || fail "the files of $tag are made and can be published: start this workflow with publish and run$done. To build again all the same, before anything is public, use sign_again."
	[ -z "$broken" ] || echo "::notice::Run$broken has files of $tag too, but did not finish, so they cannot be published. This build does not use them."
}

pack() {
	local signed=$1 out=$2 name
	mkdir "$out"
	for name in "${ARCHIVES[@]}"; do cp "$signed/$name" "$out/"; done
	checksums "$out" > "$out/$SUMS"
}

# The tag and the run have the same files. The tag moves the image versions in the install
# files, so the same change is made here to the files of the run. The texts are free: no
# build reads them, and the release itself changes some of them on main afterwards.
require_same_source() {
	local tag=$1 commit=$2 built=$3 tree="$tmp/run" changed
	git cat-file -e "$commit^{commit}" || fail "this checkout does not have the commit of $tag"
	git cat-file -e "$built^{commit}" || fail "this checkout does not have the commit of the run"
	git worktree add -q --detach "$tree" "$built"
	(cd "$tree" && python3 .github/scripts/release_pins.py bump "$tag" docker-compose.yml docker-compose.worker.yml && python3 .github/scripts/pin-unraid.py "$tag") >&2 ||
		fail "cannot move the versions in the install files to $tag"
	changed=$(git -C "$tree" diff --name-only "$commit" -- . ':!CHANGELOG.md' ':!README.md' ':!UPGRADING.md' ':!docs' ':!contrib/app-stores') || fail "cannot compare the run with $tag"
	git worktree remove --force "$tree"
	[ -z "$changed" ] || fail "the run was built from other files than $tag: ${changed//$'\n'/ }"
}

# The public server files belong together, and the tag is the commit that the release made from
# the one in their provenance. Otherwise the tag was moved, and nothing here can trust it.
require_server() {
	local tag=$1 commit=$2 listing=$3 dir="$tmp/server" name asset source='' found made
	mkdir "$dir"
	for name in "${SERVER[@]}"; do
		read -r asset _ <<< "$(entry "$listing" "$name")"
		gh api "$api/assets/$asset" -H 'Accept: application/octet-stream' > "$dir/$name" || fail "cannot read the published $name"
	done
	"$here/release-assets.sh" check "$dir" >&2 || fail "the server's files of $tag do not match their checksums"
	"$here/release-assets.sh" pins "$tag" "$dir" >&2 || fail "the server's files of $tag are for another version"
	for name in "${SERVER[@]}"; do
		[ "$name" != attestation.sigstore.json ] || continue
		found=$(source_of "$dir/$name" "$dir/attestation.sigstore.json") || fail "$name has no provenance of the server's release"
		[ "${source:=$found}" = "$found" ] || fail "the server's files of $tag are from different commits"
	done
	git cat-file -e "$source^{commit}" || fail "this checkout does not have the commit of the server's release"
	git worktree add -q --detach "$tmp/pins" "$source"
	made=$(cd "$tmp/pins" && env -u GITHUB_OUTPUT python3 .github/scripts/release_pins.py tag-commit "$tag" | sed -n 's/^tag=//p') || fail "cannot make the commit of $tag again"
	git worktree remove --force "$tmp/pins"
	[ "$made" = "$commit" ] || fail "the tag $tag is on $commit, but the server's release made $made from $source"
}

target() {
	local tag=$1 run=$2 files artifact built found id commit listing release
	[[ "$run" =~ ^[1-9][0-9]*$ ]] || fail "give the number of the finished run that made the files"
	files=$(kept "$tag") || fail "cannot read the files of earlier runs"
	found=$(finished "$run" "$files") || exit 1
	if [ -z "$found" ]; then
		jq -e --argjson run "$run" 'any(.workflow_run.id == $run)' <<< "$files" > /dev/null ||
			fail "run $run has no files of $tag. They stay 30 days. Give the number of a run of $workflow on main that made them, or start a new build."
		fail "run $run has files of $tag, but no attempt of it finished with them. Open the run, choose Re-run failed jobs, and publish it when it is green. If that fails too, start a new build."
	fi
	read -r artifact built <<< "$found"
	found=$("$here/release-assets.sh" find "$tag") || fail "cannot read the list of releases"
	id=$(jq -r '.id // empty' <<< "$found")
	[ -n "$id" ] || fail "$tag has no release"
	commit=$("$here/release-assets.sh" remote-tag "$tag") || fail "$tag is not a tag of this repository"
	listing=$(assets "$id") || fail "cannot read the files of $tag"
	require_known "$listing"
	require_no_unfinished "$listing"
	require_release "$tag" "$id" "$commit" "$(desktop_uploaded "$listing")"
	require_server "$tag" "$commit" "$listing"
	require_same_source "$tag" "$commit" "$built"
	printf 'release=%s\ncommit=%s\nbuilt=%s\nartifact=%s\nserver=%s\n' "$id" "$commit" "$built" "$artifact" "$(server_part "$listing")" | tee -a "$GITHUB_OUTPUT"
}

# Exactly the files that this run compared, by ID and digest. <count>: how many of them.
require_compared() {
	local listing=$1 count=$2 i name asset state digest sum
	for ((i = 0; i < count; i++)); do
		name=${DESKTOP[i]}
		read -r asset state digest <<< "$(jq -r --arg name "$name" '.[] | select(.name == $name) | "\(.id) \(.state) \(.digest)"' <<< "$listing")"
		[ "${asset:-}" = "${ids[i]}" ] && [ "$state" = uploaded ] || fail "$name of $tag changed during this run"
		if [ "$digest" = null ]; then
			same_bytes "$dir/$name" "$asset" || fail "$name of $tag changed during this run"
		else
			sum=$(sha256sum < "$dir/$name")
			[ "$digest" = "sha256:${sum%% *}" ] || fail "$name of $tag changed during this run"
		fi
	done
}

# Everything that must hold for the files on the release, on the list that was just read.
require_state() {
	local listing=$1
	require_known "$listing"
	[ "$(server_part "$listing")" = "$server" ] || fail "the server's files of $tag changed after they were approved"
	require_no_unfinished "$listing"
	# The checksums say that the release is complete, so nothing may be added under them.
	[ -z "$(entry "$listing" "$SUMS")" ] || [ "$(desktop_uploaded "$listing")" = "${#DESKTOP[@]}" ] ||
		fail "$tag has $SUMS, but not every file that it lists. Nothing was added under it. Somebody changed the release: look at it first."
}

publish() {
	local tag=$1 id=$2 commit=$3 built=$4 server=$5 dir=$6 release listing again i name asset state url ids=()
	local last=$((${#DESKTOP[@]} - 1))
	[[ "$id" =~ ^[0-9]+$ && "$commit" =~ ^[0-9a-f]{40}$ && "$built" =~ ^[0-9a-f]{40}$ && -n "$server" ]] || fail "the approved release, tag commit, run or server files are missing"
	require_files "$dir" "$built"
	listing=$(assets "$id") || fail "cannot read the files of $tag"
	require_state "$listing"
	# Every published file is compared before the first change.
	for name in "${DESKTOP[@]}"; do
		read -r asset state <<< "$(entry "$listing" "$name")"
		[ "${state:-}" != uploaded ] || same_bytes "$dir/$name" "$asset" || fail "$tag has another $name. Nothing was changed."
	done
	for ((i = 0; i <= last; i++)); do
		name=${DESKTOP[i]}
		# The slow questions come first. The list is read after them, right before the upload.
		# Each earlier file of this loop is public, also when this list is older than its upload.
		require_release "$tag" "$id" "$commit" $(($(desktop_uploaded "$listing") + i))
		listing=$(assets "$id") || fail "cannot read the files of $tag"
		require_state "$listing"
		read -r asset state <<< "$(entry "$listing" "$name")"
		if [ -n "${state:-}" ]; then
			same_bytes "$dir/$name" "$asset" || fail "$tag has another $name"
			ids[i]=$asset
			echo "$name is on the release already"
			continue
		fi
		if [ "$i" = "$last" ]; then
			# Without digests this comparison takes time, so the list must be the same after it.
			require_compared "$listing" "$last"
			again=$(assets "$id") || fail "cannot read the files of $tag"
			[ "$again" = "$listing" ] || fail "the files of $tag changed during this run"
		fi
		url=$(jq -r '.upload_url | split("{")[0]' <<< "$release")
		# GitHub refuses a name that is taken, so this cannot replace a file.
		gh api -X POST "$url?name=$name" -H 'Content-Type: application/octet-stream' --input "$dir/$name" > "$tmp/answer" ||
			fail "the upload of $name failed. Start the same publication again."
		asset=$(jq -er --arg name "$name" 'select(.name == $name and .state == "uploaded") | .id' "$tmp/answer") || fail "GitHub did not store $name"
		same_bytes "$dir/$name" "$asset" || fail "the published $name differs"
		ids[i]=$asset
		echo "$name is published"
	done
	listing=$(assets "$id") || fail "cannot read the files of $tag"
	require_state "$listing"
	require_compared "$listing" "${#DESKTOP[@]}"
	require_release "$tag" "$id" "$commit" "${#DESKTOP[@]}"
}

verify() {
	local tag=$1 built=$2 files=$3 got=$4 found name code
	found=$(cd "$got" && find . -mindepth 1 | sed 's#^\./##' | LC_ALL=C sort)
	[ "$found" = "$(sorted "${SERVER[@]}" "${DESKTOP[@]}")" ] || fail "$tag has other files than expected: ${found//$'\n'/ }"
	"$here/release-assets.sh" check "$got"
	"$here/release-assets.sh" pins "$tag" "$got"
	for name in "${SERVER[@]}"; do
		[ "$name" = attestation.sigstore.json ] || attested "$got/$name" "$got/attestation.sigstore.json" .github/workflows/release.yml --source-ref refs/heads/main || fail "$name has no provenance of the server's release"
	done
	mkdir "$tmp/desktop"
	for name in "${DESKTOP[@]}"; do
		cmp "$files/$name" "$got/$name" || fail "the downloaded $name differs"
		cp "$got/$name" "$tmp/desktop/"
	done
	require_files "$tmp/desktop" "$built"
	listed "$tmp/desktop/${ARCHIVES[0]}" "$got/$PROVENANCE" || fail "the provenance does not list ${ARCHIVES[0]}"
	printf x >> "$tmp/desktop/${ARCHIVES[0]}"
	code=0
	listed "$tmp/desktop/${ARCHIVES[0]}" "$got/$PROVENANCE" || code=$?
	[ "$code" = 1 ] || fail "the provenance did not refuse the digest of a changed file"
	echo "$tag is complete: ${#SERVER[@]} files of the server and ${#DESKTOP[@]} of Desktop"
}

case "${1:-}:$#" in
may-sign:3) may_sign "$2" "$3" ;;
pack:3) pack "$2" "$3" ;;
target:3) target "$2" "$3" ;;
publish:7) publish "$2" "$3" "$4" "$5" "$6" "$7" ;;
verify:5) verify "$2" "$3" "$4" "$5" ;;
*) sed -n '4,14s/^# *//p' "$0" >&2; exit 2 ;;
esac
