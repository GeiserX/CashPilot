#!/bin/sh
set -eu

pins=/usr/local/share/teneo-beacon
version=$(cat "$pins/VERSION")
data=/var/lib/teneo-beacon
cache="$data/.bin"

fail() {
    printf 'Teneo Beacon: %s\n' "$*" >&2
    exit 1
}

arch=$(dpkg --print-architecture)
case "$arch" in
    amd64) asset=teneo-beacon-x86_64 ;;
    arm64) asset=teneo-beacon-arm64 ;;
    *) fail "no Teneo Beacon build for $arch" ;;
esac
binary_hash=$(awk -v a="$arch" '$1 == a { print $2 }' "$pins/BINARY_SHA256")
[ -n "$binary_hash" ] || fail "no pinned SHA-256 for $arch"
beacon="$cache/teneo-beacon-$version"

verify() {
    printf '%s  %s\n' "$1" "$2" | sha256sum --check --status
}

mkdir -p -- "$cache" 2>/dev/null ||
    fail "mount a writable volume at $data for uid 10001"

if [ ! -x "$beacon" ] || ! verify "$binary_hash" "$beacon"; then
    url="https://github.com/TeneoProtocolAI/teneo-beacon-cli/releases/download/cli-v$version/$asset"
    # A container killed with SIGKILL mid-download cannot run its trap, so
    # clear any staging folder an earlier start left behind. Only one
    # container uses this volume, so no other install is running now.
    rm -rf -- "$cache"/.install.*
    tmp=$(mktemp -d "$cache/.install.XXXXXX") ||
        fail "mount a writable volume at $data for uid 10001"
    cleanup() {
        rm -f -- "$tmp/teneo-beacon"
        rmdir -- "$tmp"
    }
    trap cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM

    printf 'Downloading Teneo Beacon CLI %s from GitHub\n' "$version" >&2
    curl --disable --fail --silent --show-error --location \
        --proto '=https' --proto-redir '=https' --connect-timeout 10 \
        --max-time 120 --retry 2 --retry-max-time 90 \
        --output "$tmp/teneo-beacon" "$url" ||
        fail 'download failed. Allow outbound HTTPS to GitHub and its release asset host.'
    verify "$binary_hash" "$tmp/teneo-beacon" ||
        fail "executable SHA-256 mismatch for $version"
    chmod 0755 "$tmp/teneo-beacon"
    # Remove the executables of older pinned versions.
    find "$cache" -maxdepth 1 -type f -name 'teneo-beacon-*' -delete
    mv -fT -- "$tmp/teneo-beacon" "$beacon"
    printf 'Verified and installed Teneo Beacon CLI %s\n' "$version" >&2
    cleanup
    trap - EXIT INT TERM
fi

cd "$data"
exec "$beacon" "$@"
