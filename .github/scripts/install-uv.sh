#!/usr/bin/env bash
# Install uv into <dir> and put <dir> on the job's PATH.
#
# The binary comes out of the uv image that Dockerfile pins by tag AND digest
# (`FROM ghcr.io/astral-sh/uv:X.Y.Z@sha256:... AS uv`). So the bytes are fixed
# by a hash, Dependabot moves this pin together with the images', and CI, the
# release job's change detector and both images all run one uv. A plain
# `pip install uv` took whatever PyPI served that day, with no hash.
set -euo pipefail

dir=${1:?usage: install-uv.sh <dir>}
dockerfile=${DOCKERFILE:-Dockerfile}
ref=$(grep -m1 -oE 'ghcr\.io/astral-sh/uv:[0-9]+\.[0-9]+\.[0-9]+@sha256:[0-9a-f]{64}' "$dockerfile" || true)
if [[ -z "$ref" ]]; then
	echo "::error::$dockerfile has no uv image pinned by tag and digest (ghcr.io/astral-sh/uv:X.Y.Z@sha256:...)"
	exit 1
fi
version=${ref#*:}
version=${version%@*}

docker pull --quiet "$ref" > /dev/null
cid=$(docker create "$ref" /uv)
trap 'docker rm "$cid" > /dev/null' EXIT
mkdir -p "$dir"
docker cp "$cid:/uv" "$dir/uv"
docker cp "$cid:/uvx" "$dir/uvx"

got=$("$dir/uv" --version)
if [[ "$got" != "uv $version "* && "$got" != "uv $version" ]]; then
	echo "::error::$ref reports '$got', not uv $version"
	exit 1
fi
echo "$got, from $ref"
if [[ -n "${GITHUB_PATH:-}" ]]; then
	echo "$dir" >> "$GITHUB_PATH"
fi
