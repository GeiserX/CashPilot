#!/bin/sh
# Runs offline with a populated Cargo cache and a matching wasm-bindgen CLI.
set -eu
cd "$(dirname "$0")/../.."
mode=${1:-csr}
case "$mode" in
    csr) out=apps/web/dist-csr ;;
    hydrate) out=apps/web/dist-hydrate ;;
    desktop) out=apps/web/dist-desktop ;;
    *) echo "usage: sh apps/web/build.sh [csr|hydrate|desktop]" >&2; exit 2 ;;
esac

target_dir=${CARGO_TARGET_DIR:-target}
cargo build --locked --offline --release --target-dir "$target_dir" \
    --target wasm32-unknown-unknown -p cashpilot-web --lib \
    --no-default-features --features "$mode"
mkdir -p "$out"
wasm-bindgen --target web --no-typescript --out-dir "$out" \
    "$target_dir/wasm32-unknown-unknown/release/cashpilot_web.wasm"
cp apps/web/bootstrap.js "$out/"
if [ "$mode" = hydrate ]; then
    cargo run --quiet --locked --offline -p cashpilot-web --bin cashpilot-web \
        -- --hydrate > "$out/index.html"
else
    cat apps/web/shell.css crates/ui/src/dashboard.css > "$out/dashboard.css"
    if [ "$mode" = desktop ]; then
        cat crates/catalog-ui/src/catalog.css crates/preferences-ui/src/screens.css \
            crates/fleet-ui/src/fleet.css crates/account-ui/src/account.css \
            apps/web/desktop.css >> "$out/dashboard.css"
    fi
    {
        cat <<'HTML'
<!doctype html>
<html lang="en" dir="ltr">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>CashPilot · Offline demo</title>
<link rel="stylesheet" href="./dashboard.css">
HTML
        cat apps/web/script.html
        echo '</head><body></body></html>'
    } > "$out/index.html"
fi
