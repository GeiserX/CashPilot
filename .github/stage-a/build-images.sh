#!/usr/bin/env bash
# Build the four 4.0 images from the archive of build-binaries.sh and load them into a throwaway
# Docker, under the names and tags of the release. Nothing is published: the only push goes to the
# registry on 127.0.0.1 inside the same machine.
#   build-images.sh [--dry-run] [--no-registry] ARCHIVE.tar.gz
#   build-images.sh --control ARCHIVE.tar.gz    only worker and socket proxy of an older commit, as VERSION-control
set -euo pipefail

dry=0 push=1 control=0
while :; do
    case ${1:-} in
        --dry-run) dry=1; shift ;;
        --no-registry) push=0; shift ;;
        --control) control=1; shift ;;
        *) break ;;
    esac
done
archive=${1:?usage: build-images.sh [--dry-run] [--no-registry] ARCHIVE.tar.gz}
here=$(cd "$(dirname "$0")" && pwd)
registry=${STAGE_A_REGISTRY:-127.0.0.1:5000}
case $registry in 127.0.0.1:* | localhost:*) ;; *) echo "refused: $registry is not this machine" >&2; exit 1 ;; esac

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
tar -xzf "$archive" -C "$work"
# shellcheck source=/dev/null
. "$work/BUILD"
# shellcheck disable=SC2154
echo "commit $commit, version $version, $arch"
if [ $dry = 1 ]; then
    echo "would build drumsergio/cashpilot, cashpilot-worker and cashpilot-socket-proxy as $version and ${version%.*}"
    exit 0
fi
grep -q cashpilot.stage-a=throwaway <<< "$(docker info --format '{{.Labels}}')" ||
    { echo "refused: this Docker is not a throwaway one (prepare-docker.sh sets the label)" >&2; exit 1; }
have=$(docker info --format '{{.Architecture}}')
case $have-$arch in x86_64-amd64 | aarch64-arm64) ;; *) echo "refused: $arch binaries on a $have Docker" >&2; exit 1 ;; esac

d=$work/docker
base=$(sed -n 's/^FROM \(debian:[^ ]*\).*/\1/p' "$d/Dockerfile" | head -1)
cp -R "$work/services" "$work/app" "$work/web" "$d/"
cp "$work"/bin/* "$d/"
gcc -static -Os -s -Wall -Werror -o "$d/cashpilot-env" "$work/cashpilot-env.c"
docker run --rm --network none -v "$d:/d" "$base" /d/cashpilot-worker policy render --out /d

# Until the release change is in, the images start a program that answers only the health check.
switched=
for f in Dockerfile Dockerfile.worker; do
    if grep -q '"--disposable"' "$d/$f"; then
        sed -i 's/"--disposable"/"serve"/' "$d/$f"
        switched="$switched $f"
    fi
    grep -q '^ENTRYPOINT.*"serve"' "$d/$f" || { echo "$f does not start 'serve'" >&2; exit 1; }
done
[ -n "$switched" ] || echo "START LINE: the images of this commit start 'serve' themselves; nothing was changed for the test"
[ -z "$switched" ] || echo "NOTE: this commit still ships '--disposable' in$switched. Changed to 'serve' for the test: the start line of the real images is NOT tested."

parts=(cashpilot-worker:Dockerfile.worker cashpilot-socket-proxy:Dockerfile.socket-proxy)
tags=("$version" "${version%.*}")
if [ $control = 1 ]; then
    tags=("$version-control")
else
    parts+=(cashpilot:Dockerfile)
    # An archive made before the tunnel was packed has no Dockerfile for it.
    [ ! -f "$d/Dockerfile.tunnel" ] || parts+=(cashpilot-tunnel:Dockerfile.tunnel)
fi
for part in "${parts[@]}"; do
    image=drumsergio/${part%%:*}
    docker build -q --build-arg "CASHPILOT_VERSION=$version" --label "org.opencontainers.image.revision=$commit" \
        "${tags[@]/#/--tag=$image:}" -f "$d/${part#*:}" "$d"
    [ $push = 1 ] || continue
    for tag in "${tags[@]}"; do
        docker tag "$image:$tag" "$registry/$image:$tag"
        docker push -q "$registry/$image:$tag"
        docker rmi "$registry/$image:$tag" >/dev/null
    done
done
if [ $control = 1 ]; then echo "ready: control images from $commit"; exit 0; fi
mkdir -p "$here/assets/new"
cp "$work/docker-compose.yml" "$work/docker-compose.worker.yml" "$work/backup-restore.md" "$work/backup.md" "$work/BUILD" "$here/assets/new/"
echo "ready: $version from $commit"
