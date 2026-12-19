#!/bin/bash
# Shared server-image asset verification helper sourced by smoke.sh and e2e-provider-proof.sh.
# Expects caller to define `docker_local`.

verify_server_assets() {
    local image=${1:?server image required}
    local label_arg=()
    if [[ -n ${2:-} ]]; then
        label_arg=(--label "$2")
    fi
    local out
    # The container shell expands these variables.
    # shellcheck disable=SC2016
    out=$(docker_local run --rm --pull=never --network=none "${label_arg[@]}" \
        --user 1000:0 --read-only --workdir / \
        --cap-drop=ALL --security-opt=no-new-privileges \
        --tmpfs /data:rw,noexec,nosuid,nodev,size=16m,uid=1000,gid=0,mode=0700 \
        --tmpfs /fleet:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=0,mode=0700 \
        --entrypoint /bin/sh "$image" -c '
            set -eu
            test -f /app/services/_ratings.yml
            svc_count=$(find /app/services -maxdepth 3 -name "*.yml" ! -name "_*" ! -path "*/_i18n/*" | wc -l)
            test "$svc_count" -ge 50
            test -f /app/app/themes.json
            locale_count=$(find /app/app/i18n -maxdepth 1 -name "*.json" | wc -l)
            test "$locale_count" -ge 20
            test -f /app/app/i18n/en.json
            test -f /app/app/static/favicon.svg
            test -f /app/web/dist-csr/index.html
            test -f /app/web/dist-csr/cashpilot_web_bg.wasm
            test -f /app/web/dist-hydrate/index.html
            test -f /app/web/dist-hydrate/cashpilot_web_bg.wasm
            cmp_rc=0
            cmp -s /app/web/dist-csr/index.html /app/web/dist-hydrate/index.html || cmp_rc=$?
            if [ "$cmp_rc" -ne 1 ]; then
                echo "dist-csr and dist-hydrate index.html must differ (cmp exit $cmp_rc)" >&2
                exit 1
            fi
            unset CARGO_MANIFEST_DIR
            /usr/local/bin/cashpilot check --json >/dev/null
            printf "ASSETS_OK services=%s locales=%s\n" "$svc_count" "$locale_count"
        ')
    [[ $out == ASSETS_OK* ]] || {
        echo "server image packaged asset check failed: $out" >&2
        return 1
    }
}
