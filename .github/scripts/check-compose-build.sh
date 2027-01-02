#!/usr/bin/env bash
# Check the contributor build without compiling Rust, contacting a registry or
# running Docker. Read the rendered Compose JSON from stdin.
set -euo pipefail
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cat > "$tmp/compose.json"
for service in cashpilot-ui cashpilot-worker cashpilot-socket-proxy; do
    case "$service" in
        cashpilot-ui) recipe=Dockerfile ;;
        *) recipe=Dockerfile.${service#cashpilot-} ;;
    esac
    jq -e --arg service "$service" --arg file "$recipe" '
        .services[$service] | .pull_policy == "build" and
        .build.context == "rust/target/compose" and .build.dockerfile == $file
    ' "$tmp/compose.json" >/dev/null
done

mkdir -p "$tmp/bin" "$tmp/rust/apps/web" "$tmp/rust/packaging" "$tmp/scripts"
cp scripts/prepare-compose-build.sh scripts/cashpilot-{gvisor,vm} "$tmp/scripts/"
cp rust/Cargo.lock "$tmp/rust/"
cp -R rust/packaging/docker "$tmp/rust/packaging/"
# Use the same asset roots as the Dockerfile, including the shim's source.
for path in services app/i18n app/themes.json app/static app/shim; do
    mkdir -p "$tmp/$(dirname "$path")"
    cp -R "$path" "$tmp/$path"
done
cd "$tmp"
export PATH="$tmp/bin:$PATH"
cat > bin/rustc <<'EOF'
#!/bin/sh
echo 'host: x86_64-unknown-linux-gnu'
EOF
cat > bin/wasm-bindgen <<'EOF'
#!/bin/sh
awk -F'"' '$1 == "name = " && $2 == "wasm-bindgen" { getline; print "wasm-bindgen", $2 }' Cargo.lock
EOF
cat > bin/cargo <<'EOF'
#!/usr/bin/env bash
set -eu
[[ $2 == --locked ]]
if [[ $1 == fetch ]]; then exit 0; fi
[[ $1 == build && $3 == --release && $4 == --target ]]
out="target/$5/release"
mkdir -p "$out"
shift 5
while (( $# )); do
    [[ $1 == -p ]]
    echo binary > "$out/$2"
    shift 2
done
[[ -s "$out/cashpilot-worker" ]]
cat > "$out/cashpilot-worker" <<'WORKER'
#!/bin/sh
set -eu
[ "$1 $2 $3" = "policy render --out" ]
echo policy > "$4/sockguard.yaml"
echo digest > "$4/policy.digest"
WORKER
EOF
cat > bin/gcc <<'EOF'
#!/usr/bin/env bash
set -eu
[[ $1 == -static && -s ${!#} ]]
while [[ $1 != -o ]]; do shift; done
echo shim > "$2"
chmod +x "$2"
EOF
chmod +x bin/*
cat > rust/apps/web/build.sh <<'EOF'
set -eu
mkdir -p "apps/web/dist-$1"
echo "$1" > "apps/web/dist-$1/index.html"
if [ "$1" != "${OMIT:-}" ]; then echo wasm > "apps/web/dist-$1/cashpilot_web_bg.wasm"; fi
EOF

bash scripts/prepare-compose-build.sh
stage=rust/target/compose
for recipe in Dockerfile{,.worker,.socket-proxy}; do
    cmp "rust/packaging/docker/$recipe" "$stage/$recipe"
    # The flat stage supplies the binaries. BuildKit skips bin-multiarch.
    while read -r src; do
        [[ -e "$stage/$src" ]] || { echo "$recipe missing $src" >&2; exit 1; }
    done < <(awk '$1=="COPY" && $2 !~ /^(--from=|bin\/)/ {print $2}' "$stage/$recipe")
done
for binary in server worker socket-proxy env; do test -x "$stage/cashpilot-$binary"; done
touch "$stage/obsolete"
bash scripts/prepare-compose-build.sh
test ! -e "$stage/obsolete"
rm -f rust/apps/web/dist-hydrate/cashpilot_web_bg.wasm
if OMIT=hydrate bash scripts/prepare-compose-build.sh > "$tmp/log" 2>&1; then
    echo "Accepted a missing dashboard" >&2
    exit 1
fi
grep -F 'Missing web/dist-hydrate/cashpilot_web_bg.wasm' "$tmp/log"
test -s "$stage/web/dist-hydrate/cashpilot_web_bg.wasm"
