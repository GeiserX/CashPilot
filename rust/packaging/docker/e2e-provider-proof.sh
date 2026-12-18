#!/bin/bash
# B18-pre vertical production assembly proof harness.
#
# Phase 1 (default): proves the real server, worker, and socket-proxy images carry
# all packaged assets (catalog, themes, locales, static, per-mode web dists) with
# no CARGO_MANIFEST_DIR at runtime, write a matching socket-proxy policy digest,
# and start cleanly on a shared isolated Docker network.
#
# Phase 2 (--full or E2E_REQUIRE_PART3=1): proves one real provider end to end
# through live non-disposable server (8080/8443), worker, and socket-proxy
# containers. Marked PENDING_PART3 until B17b part3 and B17e part3 land.
set -euo pipefail

require_part3=${E2E_REQUIRE_PART3:-0}
while [[ $# -gt 0 ]]; do
    case "$1" in
        --full) require_part3=1; shift ;;
        *) echo "Usage: $0 [--full]" >&2; exit 2 ;;
    esac
done

[[ $OSTYPE == linux* ]] || { echo 'e2e-provider-proof.sh must run on Linux Docker' >&2; exit 2; }
umask 077

run_id="$$"
scratch=$(mktemp -d /tmp/cashpilot-e2e.XXXXXXXXXX)
net_name="cashpilot-e2e-net-${run_id}"
proxy_vol="cashpilot-e2e-proxy-${run_id}"
server_cid=""
worker_cid=""

docker_local() {
    env -i PATH="$PATH" HOME="$scratch" DOCKER_CONFIG="$scratch" \
        timeout --kill-after=2s 15s docker "$@"
}

cleanup() {
    local rc=$?
    trap - EXIT
    trap '' HUP INT TERM
    if [[ -n $worker_cid ]]; then
        docker_local rm -f -v "$worker_cid" >/dev/null 2>&1 || true
    fi
    if [[ -n $server_cid ]]; then
        docker_local rm -f -v "$server_cid" >/dev/null 2>&1 || true
    fi
    docker_local network rm "$net_name" >/dev/null 2>&1 || true
    docker_local volume rm -f "$proxy_vol" >/dev/null 2>&1 || true
    rm -rf -- "$scratch"
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

SERVER_IMAGE="${E2E_SERVER_IMAGE:-cashpilot-rust-server:disposable}"
WORKER_IMAGE="${E2E_WORKER_IMAGE:-cashpilot-rust-worker:disposable}"
PROXY_IMAGE="${E2E_PROXY_IMAGE:-cashpilot-rust-socket-proxy:disposable}"

# 1. Confirm all three images exist locally.
for img in "$SERVER_IMAGE" "$WORKER_IMAGE" "$PROXY_IMAGE"; do
    docker_local image inspect "$img" >/dev/null || {
        echo "missing required image: $img" >&2
        exit 1
    }
done

# 2. Verify packaged assets in server image from / with CARGO_MANIFEST_DIR unset.
docker_local run --rm --pull=never --network=none --user 1000:0 --read-only \
    --workdir / --cap-drop=ALL --security-opt=no-new-privileges \
    --tmpfs /data:rw,noexec,nosuid,nodev,size=16m,uid=1000,gid=0,mode=0700 \
    --tmpfs /fleet:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=0,mode=0700 \
    --entrypoint /bin/sh "$SERVER_IMAGE" -c '
        set -eu
        unset CARGO_MANIFEST_DIR
        test -f /app/services/_ratings.yml
        test -f /app/app/themes.json
        test -f /app/app/i18n/en.json
        test -f /app/app/static/favicon.svg
        test -f /app/web/dist-csr/index.html
        test -f /app/web/dist-csr/cashpilot_web_bg.wasm
        test -f /app/web/dist-hydrate/index.html
        test -f /app/web/dist-hydrate/cashpilot_web_bg.wasm
        ! cmp -s /app/web/dist-csr/index.html /app/web/dist-hydrate/index.html
        /usr/local/bin/cashpilot check --json >/dev/null
    '

# 3. Verify socket-proxy policy digest matches worker digest on a fresh volume.
docker_local volume create "$proxy_vol" >/dev/null
worker_digest=$(docker_local run --rm --pull=never --network=none --user 1000:0 \
    --entrypoint /app/cashpilot-worker "$WORKER_IMAGE" policy digest)
docker_local run --rm --pull=never --network=none \
    -v "${proxy_vol}:/run/cashpilot-docker" \
    "$PROXY_IMAGE" >/dev/null 2>&1 || true
proxy_digest=$(docker_local run --rm --pull=never --network=none \
    -v "${proxy_vol}:/run/cashpilot-docker:ro" \
    --entrypoint /bin/cat "$PROXY_IMAGE" /run/cashpilot-docker/policy.digest)
[[ $proxy_digest == "$worker_digest" ]] || {
    echo "socket-proxy digest ($proxy_digest) != worker digest ($worker_digest)" >&2
    exit 1
}

# 4. Start server and worker on an isolated Docker network and probe health.
docker_local network create --internal "$net_name" >/dev/null

server_cid=$(docker_local run -d --pull=never --network "$net_name" --name "cp-e2e-server-${run_id}" \
    --user 1000:0 --read-only --workdir / --cap-drop=ALL --security-opt=no-new-privileges \
    --pids-limit=32 --memory=128m \
    --tmpfs /data:rw,noexec,nosuid,nodev,size=16m,uid=1000,gid=0,mode=0700 \
    --tmpfs /fleet:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=0,mode=0700 \
    --tmpfs /tmp:rw,noexec,nosuid,nodev,size=16m,mode=1777 \
    "$SERVER_IMAGE" --state-json \
    '{"scheduler_running":true,"collection_interval_minutes":60,"collection_age_ms":0,"database_readable":true}')

worker_cid=$(docker_local run -d --pull=never --network "$net_name" --name "cp-e2e-worker-${run_id}" \
    --user 1000:0 --read-only --workdir / --cap-drop=ALL --security-opt=no-new-privileges \
    --pids-limit=32 --memory=128m \
    --tmpfs /data:rw,noexec,nosuid,nodev,size=16m,uid=1000,gid=0,mode=0700 \
    --tmpfs /fleet:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=0,mode=0700 \
    --tmpfs /tmp:rw,noexec,nosuid,nodev,size=16m,mode=1777 \
    -v "${proxy_vol}:/run/cashpilot-docker:ro" \
    "$WORKER_IMAGE" --state-json \
    '{"worker":"e2e-box","heartbeat":{"state":"unconfigured"},"docker":{"state":"reachable"}}')

wait_probe() {
    local cid=$1 port=$2 expected=$3
    local attempt body
    for ((attempt = 1; attempt <= 20; attempt++)); do
        if body=$(docker_local exec "$cid" timeout 3s /bin/bash /app/probe.sh "$port" 200 2>/dev/null); then
            if [[ $body == "$expected" ]]; then
                return 0
            fi
        fi
        sleep 0.2
    done
    echo "container $cid did not answer expected health body on port $port" >&2
    return 1
}

wait_probe "$server_cid" 8080 '{"status":"ok"}'
wait_probe "$worker_cid" 8081 '{"status":"ok","worker":"e2e-box"}'

printf 'PHASE1_OK\timages=3\tpolicy_digest=%s\n' "$proxy_digest"

# Phase 2 (PENDING_PART3): real non-disposable server + worker + socket-proxy provider proof.
# Waiting on:
# - B17b part3: real ServerStore, scheduler, collectors, worker Docker/socket-policy wiring
# - B17e part3: real 8080/8443/8081 listeners mounting all routes with real auth/sessions
if [[ $require_part3 == "1" ]]; then
    echo "PENDING_PART3: Phase 2 live provider proof requires B17b part3 and B17e part3 trains to land" >&2
    exit 1
fi

printf 'PHASE2_STATUS\tPENDING_PART3\twaiting_on=b17b-part3,b17e-part3\n'
