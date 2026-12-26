#!/bin/bash
# B18-pre vertical production assembly proof harness.
#
# Phase 1 (default): proves the server image carries all packaged assets
# (catalog, themes, locales, static, per-mode web dists) with no
# CARGO_MANIFEST_DIR at runtime, verifies the socket-proxy writes a policy
# digest matching the worker's expected digest, and checks synthetic
# `--state-json` health probes for server and worker on an isolated Docker
# network. Live socket-proxy handoff and Docker control are deferred to Phase 2.
#
# Phase 2 (--full or E2E_REQUIRE_PART3=1|true): proves one real provider end to end
# through live non-disposable server (8080/8443), worker, and socket-proxy
# containers, including cross-container /api/health and /api/version checks.
# Marked PENDING_PART3 until B17b part3 and B17e part3 land.
set -euo pipefail

require_part3=0
if [[ -n ${E2E_REQUIRE_PART3+x} ]]; then
    case "$E2E_REQUIRE_PART3" in
        1|true) require_part3=1 ;;
        0|false) require_part3=0 ;;
        *)
            echo "invalid E2E_REQUIRE_PART3 value: ${E2E_REQUIRE_PART3} (expected 0, 1, false, or true)" >&2
            exit 2
            ;;
    esac
fi

while [[ $# -gt 0 ]]; do
    case "$1" in
        --full) require_part3=1; shift ;;
        *) echo "Usage: $0 [--full]" >&2; exit 2 ;;
    esac
done

[[ $OSTYPE == linux* ]] || { echo 'e2e-provider-proof.sh must run on Linux Docker' >&2; exit 2; }
umask 077

scratch=$(mktemp -d /tmp/cashpilot-e2e.XXXXXXXXXX)
run_id="${scratch##*.}"
[[ -n $run_id && $run_id =~ ^[A-Za-z0-9]+$ ]] || {
    echo "unexpected mktemp suffix: $scratch" >&2
    rm -rf -- "$scratch"
    exit 1
}
run_label="cashpilot.e2e.run=${run_id}"
net_name="cashpilot-e2e-net-${run_id}"
proxy_vol="cashpilot-e2e-proxy-${run_id}"
net_created=0
vol_created=0

docker_local() {
    env -i PATH="$PATH" HOME="$scratch" DOCKER_CONFIG="$scratch" \
        timeout --kill-after=2s 15s docker "$@"
}

remove_cidfile() {
    local cidfile=$1 id
    if [[ -s $cidfile ]]; then
        id=$(<"$cidfile")
        if [[ $id =~ ^[0-9a-f]{64}$ ]]; then
            docker_local rm -f -v "$id" >/dev/null 2>&1 || true
        fi
        rm -f -- "$cidfile"
    fi
}

cleanup() {
    local rc=$?
    trap - EXIT
    trap '' HUP INT TERM
    remove_cidfile "$scratch/worker.cid"
    remove_cidfile "$scratch/server.cid"
    local labeled_cids
    labeled_cids=$(docker_local ps -aq --filter "label=${run_label}" 2>/dev/null || true)
    if [[ -n $labeled_cids ]]; then
        # shellcheck disable=SC2086
        docker_local rm -f -v $labeled_cids >/dev/null 2>&1 || true
    fi
    if [[ $net_created -eq 1 ]]; then
        docker_local network rm "$net_name" >/dev/null 2>&1 || true
    fi
    if [[ $vol_created -eq 1 ]]; then
        docker_local volume rm -f "$proxy_vol" >/dev/null 2>&1 || true
    fi
    rm -rf -- "$scratch"
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=verify-server-assets.sh
source "$script_dir/verify-server-assets.sh"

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
verify_server_assets "$SERVER_IMAGE" "$run_label"

# 3. Verify socket-proxy policy digest matches worker digest on a fresh volume.
if docker_local volume inspect "$proxy_vol" >/dev/null 2>&1; then
    echo "refusing to reuse existing docker volume: $proxy_vol" >&2
    exit 1
fi
docker_local volume create --label "$run_label" "$proxy_vol" >/dev/null
vol_created=1

worker_digest=$(docker_local run --rm --pull=never --network=none --label "$run_label" \
    --user 1000:0 --entrypoint /app/cashpilot-worker "$WORKER_IMAGE" policy digest)
# Run the proxy image without docker.sock so it writes policy.digest and exits
# (live socket-proxy startup is covered by smoke.sh; worker handoff is Phase 2).
docker_local run --rm --pull=never --network=none --label "$run_label" \
    -v "${proxy_vol}:/run/cashpilot-docker" \
    "$PROXY_IMAGE" >/dev/null 2>&1 || true
proxy_digest=$(docker_local run --rm --pull=never --network=none --label "$run_label" \
    -v "${proxy_vol}:/run/cashpilot-docker:ro" \
    --entrypoint /bin/cat "$PROXY_IMAGE" /run/cashpilot-docker/policy.digest)
[[ $proxy_digest == "$worker_digest" ]] || {
    echo "socket-proxy digest ($proxy_digest) != worker digest ($worker_digest)" >&2
    exit 1
}

# 4. Start server and worker on an isolated Docker network and probe health.
docker_local network create --internal --label "$run_label" "$net_name" >/dev/null
net_created=1

docker_local run -d --cidfile "$scratch/server.cid" --label "$run_label" \
    --pull=never --network "$net_name" \
    --user 1000:0 --read-only --workdir / --cap-drop=ALL --security-opt=no-new-privileges \
    --pids-limit=32 --memory=128m \
    --tmpfs /data:rw,noexec,nosuid,nodev,size=16m,uid=1000,gid=0,mode=0700 \
    --tmpfs /fleet:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=0,mode=0700 \
    --tmpfs /tmp:rw,noexec,nosuid,nodev,size=16m,mode=1777 \
    --entrypoint /app/entrypoint.sh "$SERVER_IMAGE" /app/cashpilot-server --disposable --port 8080 --state-json \
    '{"scheduler_running":true,"collection_interval_minutes":60,"collection_age_ms":0,"database_readable":true}' >/dev/null
server_cid=$(<"$scratch/server.cid")

docker_local run -d --cidfile "$scratch/worker.cid" --label "$run_label" \
    --pull=never --network "$net_name" \
    --user 1000:0 --read-only --workdir / --cap-drop=ALL --security-opt=no-new-privileges \
    --pids-limit=32 --memory=128m \
    --tmpfs /data:rw,noexec,nosuid,nodev,size=16m,uid=1000,gid=0,mode=0700 \
    --tmpfs /fleet:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=0,mode=0700 \
    --tmpfs /tmp:rw,noexec,nosuid,nodev,size=16m,mode=1777 \
    -v "${proxy_vol}:/run/cashpilot-docker:ro" \
    --entrypoint /app/entrypoint.sh "$WORKER_IMAGE" /app/cashpilot-worker --disposable --port 8081 --state-json \
    '{"worker":"e2e-box","heartbeat":{"state":"unconfigured"},"docker":{"state":"reachable"}}' >/dev/null
worker_cid=$(<"$scratch/worker.cid")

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

printf 'PHASE1_OK\tchecks=assets,policy_digest,synthetic_health\tpolicy_digest=%s\n' "$proxy_digest"

# Phase 2 (PENDING_PART3): real non-disposable server + worker + socket-proxy provider proof.
# Waiting on:
# - B17b part3: real ServerStore, scheduler, collectors, worker Docker/socket-policy wiring
# - B17e part3: real 8080/8443/8081 listeners mounting all routes with real auth/sessions
# - Cross-container /api/health and /api/version checks (CARRIED to Phase 2)
if [[ $require_part3 -eq 1 ]]; then
    echo "PENDING_PART3: Phase 2 live provider proof requires B17b part3 and B17e part3 trains to land" >&2
    exit 1
fi

printf 'PHASE2_STATUS\tPENDING_PART3\twaiting_on=b17b-part3,b17e-part3\n'
