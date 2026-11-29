#!/usr/bin/env bash
set -euo pipefail

image=$1 version=${2#v} digest=$3
if [[ ! "$version" =~ ^([0-9]+)\.[0-9]+\.[0-9]+$ || ! "$digest" =~ ^sha256:[0-9a-f]{64}$ ]]; then
  echo "::error::Expected an exact release version and its pushed digest"
  exit 1
fi
major=${version%%.*}

# Check both image repositories. A release can push just one before it
# fails, leaving no Git tag to record the newer version.
versions=$(git ls-remote --tags --refs "$GITHUB_SERVER_URL/$GITHUB_REPOSITORY" "refs/tags/v$major.*" |
  sed 's|.*refs/tags/v||') || {
  echo "::warning::Could not read release tags. Leaving :$major where it is."
  exit 0
}
for repo in drumsergio/cashpilot drumsergio/cashpilot-worker; do
  tags=$(skopeo list-tags "docker://docker.io/$repo" |
    jq -er '.Tags | if type == "array" then join("\n") else error("missing tags") end') || {
    echo "::warning::Could not read registry tags for $repo. Leaving :$major where it is."
    exit 0
  }
  versions+=$'\n'"$tags"
done
newest=$(printf '%s\n%s\n' "$versions" "$version" | grep -E "^$major\.[0-9]+\.[0-9]+$" | sort -V | tail -1)
if [[ "$version" != "$newest" ]]; then
  echo "::notice::$version is older than $newest. Leaving :$major where it is."
  exit 0
fi

docker buildx imagetools create --tag "$image:$major" "$image@$digest"
echo "tag=$image:$major" >> "$GITHUB_OUTPUT"
