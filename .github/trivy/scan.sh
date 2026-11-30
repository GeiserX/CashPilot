#!/usr/bin/env bash
# Scan every runnable manifest at its own digest. Release builds also supply
# the platforms that must be present in the index.
set -euo pipefail
ref=$1
shift
manifest=$(docker buildx imagetools inspect "$ref" --format '{{json .Manifest}}')
digest=$(jq -er '.digest | select(test("^sha256:[a-f0-9]{64}$"))' <<< "$manifest")
if [[ "$ref" == *@* ]]; then
	if [[ "$ref" != *"@$digest" ]]; then
		echo "::error::Registry returned $digest for $ref"
		exit 1
	fi
	repo=${ref%@*}
else
	repo=${ref%:*}
fi

# Buildx represents a single manifest as a descriptor without a platform.
# Read its platform from the config at the resolved digest.
platform_filter='.os + "/" + .architecture + (if (.variant // "") == "" then "" else "/" + .variant end)'
case "$(jq -er '.mediaType' <<< "$manifest")" in
application/vnd.oci.image.index.v1+json|application/vnd.docker.distribution.manifest.list.v2+json)
	entries=$(jq -er '
		.manifests[]
		| select(.annotations["vnd.docker.reference.type"] != "attestation-manifest"
			or .platform != {"os": "unknown", "architecture": "unknown"})
		| [(.platform | '"$platform_filter"'), .digest] | @tsv
	' <<< "$manifest")
	;;
application/vnd.oci.image.manifest.v1+json|application/vnd.docker.distribution.manifest.v2+json)
	entries=$(docker buildx imagetools inspect "$repo@$digest" --format '{{json .Image}}' |
		jq -er --arg digest "$digest" '['"$platform_filter"', $digest] | @tsv')
	;;
*)
	echo "::error::Unsupported manifest for $ref"
	exit 1
	;;
esac

status=0
scanned=()
while IFS=$'\t' read -r platform child; do
	if [[ ! "$platform" =~ ^[a-z0-9_]+/[a-z0-9_]+(/[a-zA-Z0-9_]+)?$ ||
		"$platform" == unknown/* || "$platform" == */unknown* ||
		! "$child" =~ ^sha256:[a-f0-9]{64}$ ]]; then
		echo "::error::Invalid platform descriptor in $ref: $platform $child"
		exit 1
	fi
	echo "Scanning $platform at $repo@$child"
	if trivy image --image-src remote --platform "$platform" --severity CRITICAL --ignore-unfixed --exit-code 1 "$repo@$child"; then
		IFS=/ read -r os arch _ <<< "$platform"
		scanned+=("$os/$arch")
	else
		status=1
	fi
done <<< "$entries"
if (( status != 0 )); then
	exit "$status"
fi
for required in "$@"; do
	if [[ " ${scanned[*]} " != *" $required "* ]]; then
		echo "::error::$ref is missing platform $required"
		exit 1
	fi
done
echo "Scanned every platform in $repo@$digest"
