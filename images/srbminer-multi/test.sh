#!/usr/bin/env bash
set -euo pipefail

image=$1
version=$(cat "$(dirname "$0")/VERSION")
miner="/var/lib/srbminer/SRBMiner-MULTI-$version"
tmp=$(mktemp -d)
name="cpm-test-srbminer-${tmp##*.}"
cache="$name-cache"
mismatch="$name-mismatch"
stub_cache="$name-stub-cache"
stub_pins="$name-stub-pins"

cleanup() {
    containers=$(docker ps -aq --filter "name=$name")
    if [[ -n "$containers" ]]; then
        # Docker can leave a container running if the client hit its timeout.
        xargs docker rm -f <<<"$containers" >/dev/null
    fi
    docker volume rm "$cache" "$mismatch" "$stub_cache" "$stub_pins" >/dev/null
    rm -f -- "$tmp/ARCHIVE_SHA256"
    rmdir -- "$tmp"
}
trap cleanup EXIT
docker volume create "$cache" >/dev/null
docker volume create "$mismatch" >/dev/null
docker volume create "$stub_cache" >/dev/null
docker volume create "$stub_pins" >/dev/null

harden=(--rm --init --cap-drop ALL --security-opt no-new-privileges:true --pids-limit 512 --log-driver none)
cache_mount=(--mount "type=volume,src=$cache,dst=/var/lib/srbminer")
mismatch_mount=(--mount "type=volume,src=$mismatch,dst=/var/lib/srbminer")

# OpenCL ICD loader and NVIDIA ICD registration must be present and readable by uid 10001.
docker run "${harden[@]}" --name "$name-opencl" --network none \
    --entrypoint sh "$image" -c '
        test -d /etc/OpenCL/vendors
        test -r /etc/OpenCL/vendors/nvidia.icd
        test "$(cat /etc/OpenCL/vendors/nvidia.icd)" = "libnvidia-opencl.so.1"
        ldconfig -p | grep -F libOpenCL.so.1 >/dev/null
        command -v clinfo >/dev/null
    '

docker run "${harden[@]}" --name "$name-empty" --network none "${cache_mount[@]}" \
    --entrypoint sh "$image" -c 'entries=$(ls -A /var/lib/srbminer) && test -z "$entries"'
out=$(timeout 150s docker run "${harden[@]}" --name "$name-first" "${cache_mount[@]}" \
    "$image" --version 2>&1 | head -c 65536) || {
    printf '%s\n' "$out" >&2
    exit 1
}
printf '%s\n' "$out"
grep -F "Verified and installed SRBMiner-Multi $version" <<<"$out"
grep -iFx "SRBMiner-MULTI $version" <<<"$out"

out=$(timeout 15s docker run "${harden[@]}" --name "$name-offline" --network none \
    "${cache_mount[@]}" "$image" --version | head -c 65536)
grep -iFx "SRBMiner-MULTI $version" <<<"$out"

# A GPU run with no visible OpenCL GPU must fail loudly instead of exiting 0 silently.
if out=$(timeout 15s docker run "${harden[@]}" --name "$name-no-gpu" --network none \
    "${cache_mount[@]}" "$image" --disable-cpu --algorithm xelishashv3 2>&1 | head -c 65536); then
    echo "the container exited 0 with no GPU visible" >&2
    exit 1
fi
grep -F 'no GPU visible to SRBMiner: check the GPU runtime (--gpus / nvidia-container-toolkit) and OpenCL' <<<"$out"

# A CPU-only run (--disable-gpu) must bypass the GPU check and exec the miner.
stub_hash=$(docker run "${harden[@]}" --name "$name-stub-bin" --network none \
    --mount "type=volume,src=$stub_cache,dst=/var/lib/srbminer" \
    --entrypoint sh "$image" -c '
        printf "#!/bin/sh\nprintf \"stub-exec:%%s\\n\" \"\$*\"\n" > "$1"
        chmod 0755 "$1"
        sha256sum "$1" | cut -d " " -f 1
    ' sh "$miner")
docker run "${harden[@]}" --name "$name-stub-pins" --network none --user 0:0 \
    --mount "type=volume,src=$stub_pins,dst=/override" \
    --entrypoint sh "$image" -c '
        cp /usr/local/share/srbminer/* /override/
        printf "%s\n" "$1" > /override/BINARY_SHA256
    ' sh "$stub_hash"
out=$(timeout 15s docker run "${harden[@]}" --name "$name-cpu-only" --network none \
    --mount "type=volume,src=$stub_cache,dst=/var/lib/srbminer" \
    --mount "type=volume,src=$stub_pins,dst=/usr/local/share/srbminer,readonly" \
    "$image" --disable-gpu --algorithm randomx 2>&1 | head -c 65536) || {
    printf '%s\n' "$out" >&2
    exit 1
}
grep -Fx 'stub-exec:--disable-gpu --algorithm randomx' <<<"$out"

# A cached executable must still match the image's pin.
docker run "${harden[@]}" --name "$name-corrupt" --network none "${cache_mount[@]}" \
    --entrypoint sh "$image" -c 'printf corrupt > "$1"' sh "$miner"
if out=$(timeout 15s docker run "${harden[@]}" --name "$name-reject-cache" --network none \
    "${cache_mount[@]}" "$image" --version 2>&1 | head -c 65536); then
    echo "the container accepted a corrupted cache" >&2
    exit 1
fi
grep -F 'download failed.' <<<"$out"

# A successful HTTPS download alone must not install an unpinned archive.
printf '%064d\n' 0 > "$tmp/ARCHIVE_SHA256"
chmod 0444 "$tmp/ARCHIVE_SHA256"
if out=$(timeout 150s docker run "${harden[@]}" --name "$name-reject-archive" "${mismatch_mount[@]}" \
    --mount "type=bind,src=$tmp/ARCHIVE_SHA256,dst=/usr/local/share/srbminer/ARCHIVE_SHA256,readonly" \
    "$image" --version 2>&1 | head -c 65536); then
    echo "the container accepted an archive with a different SHA-256" >&2
    exit 1
fi
grep -F 'release archive SHA-256 mismatch' <<<"$out"
docker run "${harden[@]}" --name "$name-after-mismatch" --network none "${mismatch_mount[@]}" \
    --entrypoint sh "$image" -c 'entries=$(ls -A /var/lib/srbminer) && test -z "$entries"'

# A start killed with SIGKILL mid-download leaves its staging folder behind;
# the next start must clear it.
docker run "${harden[@]}" --name "$name-stale" --network none "${mismatch_mount[@]}" \
    --entrypoint sh "$image" -c 'mkdir /var/lib/srbminer/.install.stale && printf x > /var/lib/srbminer/.install.stale/release.tar.gz'
if timeout 15s docker run "${harden[@]}" --name "$name-clear-stale" --network none \
    "${mismatch_mount[@]}" "$image" --version >/dev/null 2>&1; then
    echo "the container ran without a verified executable" >&2
    exit 1
fi
docker run "${harden[@]}" --name "$name-after-stale" --network none "${mismatch_mount[@]}" \
    --entrypoint sh "$image" -c 'entries=$(ls -A /var/lib/srbminer) && test -z "$entries"'
