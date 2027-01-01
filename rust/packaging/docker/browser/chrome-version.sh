#!/bin/sh
# Prints Google's current stable Chrome as Docker build arguments: one version, and the
# SHA-256 of its package for each platform. Fails when the platforms are not on one version.
set -eu
base=https://dl.google.com/linux/chrome/deb/dists/stable/main
version=''
args=''
for arch in amd64 arm64; do
    # Blank lines split the index into one record for each package.
    entry=$(curl -fsSL --retry 3 --max-time 60 "$base/binary-$arch/Packages" |
        awk 'BEGIN { RS = "" } /^Package: google-chrome-stable\n/')
    v=$(printf '%s\n' "$entry" | sed -n 's/^Version: //p')
    sha=$(printf '%s\n' "$entry" | sed -n 's/^SHA256: //p')
    printf '%s\n' "$v" | grep -qxE '[0-9]+(\.[0-9]+){3}-[0-9]+' || { echo "no Chrome version for $arch" >&2; exit 1; }
    printf '%s\n' "$sha" | grep -qxE '[0-9a-f]{64}' || { echo "no Chrome checksum for $arch" >&2; exit 1; }
    if [ -n "$version" ] && [ "$v" != "$version" ]; then
        echo "Chrome is $version on amd64 and $v on $arch" >&2
        exit 1
    fi
    version=$v
    args="$args
CHROME_SHA256_$(echo "$arch" | tr '[:lower:]' '[:upper:]')=$sha"
done
echo "CHROME_VERSION=$version$args"
