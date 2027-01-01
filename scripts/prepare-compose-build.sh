#!/usr/bin/env bash
# Prepare the native Linux context for docker-compose.build.yml.
set -euo pipefail
cd "$(dirname "$0")/../rust"

host=$(rustc -vV | sed -n 's/^host: //p')
case "$host" in
    x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu) ;;
    *) echo "Run this on an amd64 or arm64 Linux host with glibc." >&2; exit 1 ;;
esac
version=$(awk -F'"' '$1 == "name = " && $2 == "wasm-bindgen" { getline; print $2 }' Cargo.lock)
if [[ -z $version || $(wasm-bindgen --version) != "wasm-bindgen $version" ]]; then
    echo "Install the matching CLI with cargo install wasm-bindgen-cli --version =$version --locked" >&2
    exit 1
fi
# Keep the release binaries and both web builds in this checkout.
export CARGO_TARGET_DIR="$PWD/target"
cargo fetch --locked --target wasm32-unknown-unknown --target "$host"
cargo build --locked --release --target "$host" -p cashpilot-server -p cashpilot-worker -p cashpilot-socket-proxy
sh apps/web/build.sh csr
sh apps/web/build.sh hydrate

# Copy only the files used by the release Dockerfiles. Start fresh so a deleted
# service or static asset cannot survive a second build.
work=$(mktemp -d "$PWD/target/compose.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
stage="$work/new"
mkdir "$stage"
install -m 0644 packaging/docker/Dockerfile{,.worker,.socket-proxy} "$stage/"
install -m 0644 packaging/docker/probe.sh "$stage/"
install -m 0755 packaging/docker/{entrypoint,cashpilot-cli,compat-python}.sh "$stage/"
install -m 0755 "target/$host/release/"cashpilot-{server,worker,socket-proxy} "$stage/"
gcc -static -Os -s -Wall -Werror -o "$stage/cashpilot-env" ../app/shim/cashpilot-env.c
"$stage/cashpilot-worker" policy render --out "$stage"

mkdir -p "$stage/scripts" "$stage/app/i18n" "$stage/web"
install -m 0644 ../scripts/cashpilot-{gvisor,vm} "$stage/scripts/"
cp -R ../services "$stage/services"
cp ../app/i18n/*.json "$stage/app/i18n/"
install -m 0644 ../app/themes.json "$stage/app/themes.json"
cp -R ../app/static "$stage/app/static"
cp -R apps/web/dist-{csr,hydrate} "$stage/web/"
for file in policy.digest sockguard.yaml web/dist-{csr,hydrate}/{index.html,cashpilot_web_bg.wasm}; do
    [[ -s $stage/$file ]] || { echo "Missing $file in the build context" >&2; exit 1; }
done

out="$PWD/target/compose"
if [[ -e $out || -L $out ]]; then
    [[ ! -L $out && -f $out/.generated-by-cashpilot ]] || { echo "Refusing to replace $out" >&2; exit 1; }
    mv -- "$out" "$work/previous"
    trap 'if [[ ! -e $out ]]; then mv -- "$work/previous" "$out"; fi; rm -rf -- "$work"' EXIT
fi
touch "$stage/.generated-by-cashpilot"
mv -- "$stage" "$out"
echo "Ready for docker compose -f docker-compose.build.yml up -d --build"
