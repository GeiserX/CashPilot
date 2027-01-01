#!/usr/bin/env bash
# Startup checks for the image: run on any platform it is built for.
#   test.sh IMAGE [PLATFORM]
set -euo pipefail

image=$1
platform=${2:-}
dir=$(dirname "$0")
version=$(cat "$dir/VERSION")
beacon="/var/lib/teneo-beacon/.bin/teneo-beacon-$version"
tmp=$(mktemp -d)
name="cpm-test-teneo-${tmp##*.}"
cache="$name-cache"
mismatch="$name-mismatch"

cleanup() {
    containers=$(docker ps -aq --filter "name=$name")
    if [[ -n "$containers" ]]; then
        # Docker can leave a container running if the client hit its timeout.
        xargs docker rm -f <<<"$containers" >/dev/null
    fi
    docker volume rm "$cache" "$mismatch" >/dev/null
    rm -f -- "$tmp/BINARY_SHA256"
    rmdir -- "$tmp"
}
trap cleanup EXIT
docker volume create "$cache" >/dev/null
docker volume create "$mismatch" >/dev/null

harden=(--rm --init --cap-drop ALL --security-opt no-new-privileges:true --pids-limit 512 --log-driver none)
if [[ -n "$platform" ]]; then
    harden+=(--platform "$platform")
fi
cache_mount=(--mount "type=volume,src=$cache,dst=/var/lib/teneo-beacon")
mismatch_mount=(--mount "type=volume,src=$mismatch,dst=/var/lib/teneo-beacon")

docker run "${harden[@]}" --name "$name-empty" --network none "${cache_mount[@]}" \
    --entrypoint sh "$image" -c 'entries=$(ls -A /var/lib/teneo-beacon) && test -z "$entries"'
out=$(timeout 150s docker run "${harden[@]}" --name "$name-first" "${cache_mount[@]}" \
    "$image" --version 2>&1 | head -c 65536) || {
    printf '%s\n' "$out" >&2
    exit 1
}
printf '%s\n' "$out"
grep -F "Verified and installed Teneo Beacon CLI $version" <<<"$out"
grep -Fx "teneo-beacon $version" <<<"$out"

out=$(timeout 30s docker run "${harden[@]}" --name "$name-offline" --network none \
    "${cache_mount[@]}" "$image" --version | head -c 65536)
grep -Fx "teneo-beacon $version" <<<"$out"

# The Beacon itself starts on this base with the default command and tries to
# pair. There is no network, so it reaches nobody and keeps retrying until the
# timeout stops it: only the message and the device id it saved count.
out=$(timeout 20s docker run "${harden[@]}" --name "$name-start" --network none \
    "${cache_mount[@]}" "$image" 2>&1 | head -c 65536) || true
printf '%s\n' "$out"
grep -F 'pair register network error' <<<"$out"
docker run "${harden[@]}" --name "$name-device-id" --network none "${cache_mount[@]}" \
    --entrypoint sh "$image" -c 'test -s /var/lib/teneo-beacon/.teneo-beacon/device_id'

# A cached executable must still match the image's pin.
docker run "${harden[@]}" --name "$name-corrupt" --network none "${cache_mount[@]}" \
    --entrypoint sh "$image" -c 'printf corrupt > "$1"' sh "$beacon"
if out=$(timeout 30s docker run "${harden[@]}" --name "$name-reject-cache" --network none \
    "${cache_mount[@]}" "$image" --version 2>&1 | head -c 65536); then
    echo "the container accepted a corrupted cache" >&2
    exit 1
fi
grep -F 'download failed.' <<<"$out"

# A successful HTTPS download alone must not install an unpinned executable.
printf 'amd64 %064d\narm64 %064d\n' 0 0 > "$tmp/BINARY_SHA256"
chmod 0444 "$tmp/BINARY_SHA256"
if out=$(timeout 150s docker run "${harden[@]}" --name "$name-reject-binary" "${mismatch_mount[@]}" \
    --mount "type=bind,src=$tmp/BINARY_SHA256,dst=/usr/local/share/teneo-beacon/BINARY_SHA256,readonly" \
    "$image" --version 2>&1 | head -c 65536); then
    echo "the container accepted an executable with a different SHA-256" >&2
    exit 1
fi
grep -F 'executable SHA-256 mismatch' <<<"$out"
docker run "${harden[@]}" --name "$name-after-mismatch" --network none "${mismatch_mount[@]}" \
    --entrypoint sh "$image" -c 'test ! -e "$1" && entries=$(ls -A /var/lib/teneo-beacon/.bin) && test -z "$entries"' sh "$beacon"

# A start killed with SIGKILL mid-download leaves its staging folder behind;
# the next start must clear it.
docker run "${harden[@]}" --name "$name-stale" --network none "${mismatch_mount[@]}" \
    --entrypoint sh "$image" -c 'mkdir /var/lib/teneo-beacon/.bin/.install.stale && printf x > /var/lib/teneo-beacon/.bin/.install.stale/teneo-beacon'
if timeout 30s docker run "${harden[@]}" --name "$name-clear-stale" --network none \
    "${mismatch_mount[@]}" "$image" --version >/dev/null 2>&1; then
    echo "the container ran without a verified executable" >&2
    exit 1
fi
docker run "${harden[@]}" --name "$name-after-stale" --network none "${mismatch_mount[@]}" \
    --entrypoint sh "$image" -c 'entries=$(ls -A /var/lib/teneo-beacon/.bin) && test -z "$entries"'
