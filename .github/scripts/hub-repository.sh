#!/usr/bin/env bash
# hub-repository.sh <owner/name>
#
# Prints how many tags a Docker Hub repository has, or `missing`. The registry cannot answer
# this: for a repository that does not exist it says "unauthorized". A private repository is
# also `missing`, as it is for users. Any other answer is an error.
set -euo pipefail
repo=$1
api=https://hub.docker.com/v2/repositories/$repo

body=$(mktemp)
trap 'rm -f "$body"' EXIT
status=$(curl -sS --retry 3 -m 30 -o "$body" -w '%{http_code}' "$api/tags?page_size=1") || {
	echo "::error::Docker Hub did not answer for $repo" >&2
	exit 1
}
case $status in
200) jq -er '.count | numbers' "$body" || {
	echo "::error::Docker Hub gave no tag count for $repo" >&2
	exit 1
} ;;
404) echo missing ;;
*)
	echo "::error::Docker Hub answered $status for $repo" >&2
	exit 1
	;;
esac
