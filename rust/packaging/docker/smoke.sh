#!/bin/bash
# Run on an isolated Linux host with the two candidate images already loaded.
set -euo pipefail
[[ $OSTYPE == linux* && $# == 0 ]] || { echo 'Usage on Linux: ./smoke.sh' >&2; exit 2; }
umask 077
scratch=$(mktemp -d /tmp/cashpilot-smoke.XXXXXXXXXX)
proxy_vol=""
mig_state=""

# Use only the default local engine. Ignore host contexts, proxies and credentials.
docker_local() {
    env -i PATH="$PATH" HOME="$scratch" DOCKER_CONFIG="$scratch" \
        timeout --kill-after=2s 8s docker "$@"
}

remove_candidate() {
    local id
    if [[ -s $scratch/cid ]]; then
        id=$(<"$scratch/cid")
        [[ $id =~ ^[0-9a-f]{64}$ ]] || return 1
        docker_local rm --force --volumes "$id" >/dev/null || return 1
        rm "$scratch/cid"
    fi
}

cleanup() {
    local result=$?
    trap - EXIT
    trap '' HUP INT TERM
    if ! remove_candidate; then
        echo "Container cleanup failed. Check $scratch/cid on this host." >&2
        exit 1
    fi
    # The detached proxy container pins its volume and mounts docker.sock,
    # so remove it first on every exit path, including a failed start.
    if [[ -s $scratch/proxy.cid ]]; then
        docker_local rm -f "$(<"$scratch/proxy.cid")" >/dev/null 2>&1 || true
    fi
    local labeled_cids
    labeled_cids=$(docker_local ps -aq --filter "label=cashpilot.smoke-run=$scratch" 2>/dev/null || true)
    if [[ -n $labeled_cids ]]; then
        # shellcheck disable=SC2086
        docker_local rm -f -v $labeled_cids >/dev/null 2>&1 || true
    fi
    if [[ -n $proxy_vol ]]; then
        docker_local volume rm -f "$proxy_vol" >/dev/null 2>&1 || true
    fi
    if [[ -n $mig_state ]]; then
        docker_local volume rm -f "$mig_state" >/dev/null 2>&1 || true
    fi
    rm -rf -- "$scratch"
    exit "$result"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# Linux reports uptime in hundredths of a second, independent of wall clock changes.
uptime_ms() {
    local uptime
    read -r uptime _ </proc/uptime
    echo "$((10#${uptime/./} * 10))"
}

observe() {
    local role=$1 port=$2 image=$3 bytes=$4 status=$5 expected=$6
    shift 6
    local id start body elapsed memory rss attempt
    id=$(docker_local create --cidfile "$scratch/cid" --pull=never --network=none \
        --user 1000:0 --read-only --cap-drop=ALL --security-opt=no-new-privileges \
        --pids-limit=32 --memory=128m --log-driver=none \
        --tmpfs /data:rw,noexec,nosuid,nodev,size=16m,uid=1000,gid=0,mode=0700 \
        --tmpfs /fleet:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=0,mode=0700 \
        --tmpfs /tmp:rw,noexec,nosuid,nodev,size=16m,mode=1777 \
        --entrypoint /app/entrypoint.sh "$image" "/app/cashpilot-$role" --disposable --port "$port" "$@")
    start=$(uptime_ms)
    docker_local start "$id" >/dev/null
    for ((attempt = 1; attempt <= 10; attempt++)); do
        if (( $(uptime_ms) - start >= 15000 )); then
            break
        fi
        if body=$(docker_local exec "$id" timeout 3s /bin/bash /app/probe.sh "$port" "$status"); then
            elapsed=$(( $(uptime_ms) - start ))
            [[ $body == "$expected" ]] || { echo "$role unexpected health body" >&2; exit 1; }
            memory=$(docker_local exec "$id" grep '^VmRSS:' /proc/1/status)
            read -r _ rss _ <<<"$memory"
            [[ $rss =~ ^[1-9][0-9]*$ ]] || { echo "$role missing PID 1 RSS" >&2; exit 1; }
            printf '%s\t%s\t%s\t%s\t%s\n' "$role" "$status" "$bytes" "$rss" "$elapsed"
            remove_candidate
            return
        fi
        sleep 0.2
    done
    echo "$role did not return HTTP $status within the startup budget" >&2
    exit 1
}

smoke_role() {
    local role=$1 port=$2 ports=$3 snapshot=$4 expected=$5
    local metadata image bytes exposed volumes
    metadata=$(docker_local image inspect --format \
        '{{.Id}} {{.Size}} {{json .Config.ExposedPorts}} {{json .Config.Volumes}}' \
        "cashpilot-rust-$role:disposable")
    read -r image bytes exposed volumes <<<"$metadata"
    [[ $exposed == "$ports" && $volumes == '{"/data":{}}' ]] || {
        echo "$role unexpected image ports or volumes" >&2
        exit 1
    }
    observe "$role" "$port" "$image" "$bytes" 503 '{"status":"unavailable"}'
    observe "$role" "$port" "$image" "$bytes" 200 "$expected" --state-json "$snapshot"
}

printf 'role\thttp\timage_bytes\tpid1_rss_kib\tstart_to_response_ms\n'
smoke_role server 8080 '{"8080/tcp":{},"8443/tcp":{}}' \
    '{"scheduler_running":true,"collection_interval_minutes":60,"collection_age_ms":0,"database_readable":true}' \
    '{"status":"ok"}'
smoke_role worker 8081 '{"8081/tcp":{}}' \
    '{"worker":"box","heartbeat":{"state":"unconfigured"},"docker":{"state":"reachable"}}' \
    '{"status":"ok","worker":"box"}'

# Worker image ships the static cashpilot-env secret shim and it runs.
shim_rc=0
shim_out=$(docker_local run --rm --pull=never --network=none \
    --entrypoint /usr/local/lib/cashpilot/cashpilot-env \
    cashpilot-rust-worker:disposable 2>&1) || shim_rc=$?
[[ $shim_rc -eq 127 && $shim_out == *"cashpilot-env: no program to run"* ]] || {
    echo "worker cashpilot-env shim check failed (rc=$shim_rc): $shim_out" >&2
    exit 1
}

# Matrix row 1 + CARRIED q5: `cashpilot check` alias works in both images. The worker
# has no Docker here, so its check exits 2: ownership could not be inspected.
for role in server worker; do
    check_rc=0
    docker_local run --rm --pull=never --network=none --user 1000:0 --read-only \
        --cap-drop=ALL --security-opt=no-new-privileges \
        --tmpfs /data:rw,noexec,nosuid,nodev,size=16m,uid=1000,gid=0,mode=0700 \
        --tmpfs /fleet:rw,noexec,nosuid,nodev,size=1m,uid=1000,gid=0,mode=0700 \
        --entrypoint /usr/local/bin/cashpilot "cashpilot-rust-$role:disposable" check --json >/dev/null || check_rc=$?
    want_rc=0
    [[ $role == worker ]] && want_rc=2
    [[ $check_rc -eq $want_rc ]] || {
        echo "FAIL: $role check exited $check_rc, expected $want_rc" >&2
        exit 1
    }
done

# Matrix row 8 (§7 #13, #35): root-owned /data and custom mounted CASHPILOT_DATA_DIR / FLEET_DIR
# are re-owned to 1000:0 and privileges dropped with HOME set to DATA_DIR.
# The container shell expands these variables.
# shellcheck disable=SC2016
row8_out=$(docker_local run --rm --pull=never --network=none \
    --tmpfs /data:rw,noexec,nosuid,nodev,size=16m,uid=0,gid=0,mode=0755 \
    --tmpfs /fleet:rw,noexec,nosuid,nodev,size=1m,uid=0,gid=0,mode=0755 \
    --entrypoint /bin/sh cashpilot-rust-server:disposable -c \
    'touch /data/restored.db && exec /app/entrypoint.sh /bin/sh -c "id -u && stat -c %u:%g /data/restored.db && echo \$HOME"')
[[ $row8_out == $'1000\n1000:0\n/data' ]] || {
    echo "row 8 /data entrypoint failed: got $row8_out" >&2
    exit 1
}

row8_custom_err="$scratch/row8_custom.stderr"
# The container shell expands these variables.
# shellcheck disable=SC2016
row8_custom=$(docker_local run --rm --pull=never --network=none \
    -e CASHPILOT_DATA_DIR=/mnt/custom-data \
    -e CASHPILOT_FLEET_DIR=/mnt/custom-fleet \
    --tmpfs /mnt/custom-data:rw,noexec,nosuid,nodev,size=16m,uid=0,gid=0,mode=0755 \
    --tmpfs /mnt/custom-fleet:rw,noexec,nosuid,nodev,size=1m,uid=0,gid=0,mode=0755 \
    --entrypoint /bin/sh cashpilot-rust-server:disposable -c \
    'touch /mnt/custom-data/restored.db && exec /app/entrypoint.sh /bin/sh -c "id -u && stat -c %u:%g /mnt/custom-data/restored.db && stat -c %u:%g /mnt/custom-fleet && echo \$HOME"' \
    2>"$row8_custom_err")
[[ $row8_custom == $'1000\n0:0\n0:0\n/mnt/custom-data' ]] || {
    echo "row 8 custom DATA_DIR/FLEET_DIR (D1) failed: got $row8_custom" >&2
    exit 1
}
grep -q 'CASHPILOT_DATA_DIR=/mnt/custom-data is custom; ownership not changed' "$row8_custom_err" || {
    echo "row 8 custom DATA_DIR missing D1 log line: $(cat "$row8_custom_err")" >&2
    exit 1
}

# Item #1: worker entrypoint keeps supplementary group 1000 even when
# DOCKER_HOST points at the proxy socket, so it can connect to a root:1000 0660 socket.
# The container shell expands these variables.
# shellcheck disable=SC2016
proxy_sock_ok=$(docker_local run --rm --pull=never --network=none \
    -e DOCKER_HOST=unix:///run/cashpilot-docker/docker.sock \
    --tmpfs /run/cashpilot-docker:rw,noexec,nosuid,nodev,size=1m,uid=0,gid=0,mode=0755 \
    --entrypoint /bin/sh cashpilot-rust-worker:disposable -c \
    'perl -MIO::Socket::UNIX -e "my \$s = IO::Socket::UNIX->new(Type => SOCK_STREAM(), Local => \"/run/cashpilot-docker/docker.sock\", Listen => 1) or die \$!; chown 0, 1000, \"/run/cashpilot-docker/docker.sock\"; chmod 0660, \"/run/cashpilot-docker/docker.sock\"; sleep 5" &
     i=0; until [ "$(stat -c %u:%g:%a /run/cashpilot-docker/docker.sock 2>/dev/null)" = 0:1000:660 ]; do i=$((i+1)); [ "$i" -le 50 ] || { echo "proxy socket not ready" >&2; exit 1; }; sleep 0.1; done
     exec /app/entrypoint.sh /bin/sh -c "id -G && perl -MIO::Socket::UNIX -e \"IO::Socket::UNIX->new(Peer => q(/run/cashpilot-docker/docker.sock)) or die \\\$!; print q(SOCK_OK)\""')
[[ $proxy_sock_ok == *"1000"* && $proxy_sock_ok == *"SOCK_OK"* ]] || {
    echo "worker entrypoint failed to connect to root:1000 0660 proxy socket: $proxy_sock_ok" >&2
    exit 1
}

# Matrix row 9 (D8, Q2, Q4): compatibility `python` entry on worker image.
# -m app.owner_migrate forwards exact argv, exit code, and stderr: a DOCKER_HOST that is not a
# Unix socket is refused with exit 1, before any Docker call.
mig_rc=0
mig_err=$(docker_local run --rm --pull=never --network=none --user 1000:0 --read-only \
    --cap-drop=ALL --security-opt=no-new-privileges -e DOCKER_HOST=tcp://docker.invalid:2375 \
    --entrypoint /usr/local/bin/python cashpilot-rust-worker:disposable \
    -m app.owner_migrate 2>&1) || mig_rc=$?
[[ $mig_rc -eq 1 && $mig_err == *"DOCKER_HOST must name a Unix socket"* ]] || {
    echo "compat python -m app.owner_migrate unexpected result (rc=$mig_rc): $mig_err" >&2
    exit 1
}
# The exit-0 leg: the 3.7 compose service's `cashpilot-migrate` shape after a tag swap (root, the
# host's socket, a state folder, the compose volume list) runs the migration to the end, twice.
mig_state="cashpilot-smoke-migrate-${$}"
docker_local volume create --label "cashpilot.smoke-run=$scratch" "$mig_state" >/dev/null
for pass in 1 2; do
    mig_rc=0
    mig_out=$(env -i PATH="$PATH" HOME="$scratch" DOCKER_CONFIG="$scratch" \
        timeout --kill-after=2s 120s docker run --rm --pull=never --network=none --user 0:0 \
        --cap-drop=ALL --security-opt=no-new-privileges \
        -v /var/run/docker.sock:/var/run/docker.sock -v "${mig_state}:/state" \
        -e CASHPILOT_MIGRATE_COMPOSE_VOLUMES='cashpilot_worker_data=cashpilot_worker_data_owned,cashpilot_fleet=cashpilot_fleet_owned' \
        --entrypoint python cashpilot-rust-worker:disposable -m app.owner_migrate 2>&1) || mig_rc=$?
    [[ $mig_rc -eq 0 && $mig_out =~ Migration\ (complete|done) ]] || {
        docker_local volume rm -f "$mig_state" >/dev/null 2>&1 || true
        echo "compat python -m app.owner_migrate pass $pass did not finish (rc=$mig_rc): $mig_out" >&2
        exit 1
    }
done
docker_local volume rm -f "$mig_state" >/dev/null

unraid_cmd="import sys; from app.socket_policy import policy, digest; sys.stdout.write(policy()); print('Proxy policy fingerprint:', digest(), file=sys.stderr)"
unraid_err="$scratch/unraid.stderr"
unraid_yaml=$(docker_local run --rm --pull=never --network=none --user 1000:0 --read-only \
    --cap-drop=ALL --security-opt=no-new-privileges \
    --entrypoint /usr/local/bin/python cashpilot-rust-worker:disposable \
    -c "$unraid_cmd" 2>"$unraid_err")
[[ $unraid_yaml == *"socket_gid: 1000"* ]] || { echo "compat unraid -c missing policy" >&2; exit 1; }
grep -q '^Proxy policy fingerprint: [0-9a-f]\{16\}$' "$unraid_err" || {
    echo "compat unraid -c missing fingerprint: $(cat "$unraid_err")" >&2
    exit 1
}
if docker_local run --rm --pull=never --network=none --user 1000:0 --read-only \
    --cap-drop=ALL --security-opt=no-new-privileges \
    --entrypoint /usr/local/bin/python cashpilot-rust-worker:disposable \
    -c "${unraid_cmd} " >/dev/null 2>&1; then
    echo "compat python accepted a 1-char variant of the Unraid -c command" >&2
    exit 1
fi

# Socket-proxy image (Finding #6): fail if image is missing, run the real
# entrypoint with a volume, and assert /run/cashpilot-docker/policy.digest.
docker_local image inspect cashpilot-rust-socket-proxy:disposable >/dev/null || {
    echo "cashpilot-rust-socket-proxy:disposable image is missing" >&2
    exit 1
}
worker_digest=$(docker_local run --rm --pull=never --network=none --user 1000:0 \
    --entrypoint /app/cashpilot-worker cashpilot-rust-worker:disposable policy digest)
docker_local volume create "cashpilot-smoke-proxy-${$}" >/dev/null
proxy_vol="cashpilot-smoke-proxy-${$}"
# Run the real proxy container with a live upstream socket so sockguard starts
# cleanly, assert proxy health via its verify subcommand (no `|| true`), and
# then assert /run/cashpilot-docker/policy.digest matches the worker digest.
proxy_cid=$(docker_local run -d --cidfile "$scratch/proxy.cid" --pull=never --network=none \
    -v /var/run/docker.sock:/var/run/docker.sock:ro \
    -v "${proxy_vol}:/run/cashpilot-docker" \
    cashpilot-rust-socket-proxy:disposable)
proxy_ready=0
for _ in $(seq 1 30); do
    # Sockguard 3 skips an absent listener in verify. Wait for validation
    # to publish the digest and for serve to bind before probing health.
    if docker_local exec "$proxy_cid" test -s /run/cashpilot-docker/policy.digest &&
        docker_local exec "$proxy_cid" test -S /run/cashpilot-docker/docker.sock &&
        docker_local exec "$proxy_cid" /usr/local/bin/cashpilot-socket-proxy verify >/dev/null 2>&1; then
        proxy_ready=1
        break
    fi
    sleep 0.2
done
if [[ $proxy_ready -ne 1 ]]; then
    docker_local logs "$proxy_cid" >&2 || true
    docker_local rm -f "$proxy_cid" >/dev/null 2>&1 || true
    docker_local volume rm -f "$proxy_vol" >/dev/null 2>&1 || true
    echo "socket-proxy timed out waiting for policy.digest, docker.sock and a successful verify" >&2
    exit 1
fi
docker_local rm -f "$proxy_cid" >/dev/null 2>&1 || true
written_digest=$(docker_local run --rm --pull=never --network=none \
    -v "${proxy_vol}:/run/cashpilot-docker:ro" \
    --entrypoint /bin/cat cashpilot-rust-socket-proxy:disposable /run/cashpilot-docker/policy.digest)
[[ $written_digest == "$worker_digest" ]] || {
    docker_local volume rm -f "$proxy_vol" >/dev/null 2>&1 || true
    echo "socket-proxy runtime policy.digest ($written_digest) != worker digest ($worker_digest)" >&2
    exit 1
}
# The digest survives proxy shutdown. A fresh health probe on that volume
# must reject the stopped listener, even if its socket inode survived too.
stopped_rc=0
stopped_err=$(docker_local run --rm --pull=never --network=none \
    -v "${proxy_vol}:/run/cashpilot-docker:ro" \
    cashpilot-rust-socket-proxy:disposable verify 2>&1) || stopped_rc=$?
[[ $stopped_rc -eq 1 && $stopped_err == *"listener check failed"* ]] || {
    docker_local volume rm -f "$proxy_vol" >/dev/null 2>&1 || true
    echo "socket-proxy verify did not reject a stopped listener (rc=$stopped_rc): $stopped_err" >&2
    exit 1
}
# Stray SOCKGUARD_* env var must fail with the specific refusal message AND
# overwrite policy.digest with "custom policy" (Item #4).
stray_rc=0
stray_err=$(docker_local run --rm --pull=never --network=none \
    -e SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOW_PRIVILEGED=true \
    -v "${proxy_vol}:/run/cashpilot-docker" \
    cashpilot-rust-socket-proxy:disposable 2>&1) || stray_rc=$?
[[ $stray_rc -eq 1 && $stray_err == *"SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOW_PRIVILEGED is not accepted"* ]] || {
    docker_local volume rm -f "$proxy_vol" >/dev/null 2>&1 || true
    echo "socket-proxy stray SOCKGUARD_* did not emit expected refusal (rc=$stray_rc): $stray_err" >&2
    exit 1
}
custom_marker=$(docker_local run --rm --pull=never --network=none \
    -v "${proxy_vol}:/run/cashpilot-docker:ro" \
    --entrypoint /bin/cat cashpilot-rust-socket-proxy:disposable /run/cashpilot-docker/policy.digest)
docker_local volume rm -f "$proxy_vol" >/dev/null 2>&1 || true
[[ $custom_marker == "custom policy" ]] || {
    echo "socket-proxy did not record 'custom policy' on SOCKGUARD_* override (got: $custom_marker)" >&2
    exit 1
}

# B18-pre packaging gate: server image carries catalog, themes, locales, static assets,
# and separate per-mode web dists, and runs check from / with no CARGO_MANIFEST_DIR.
script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=verify-server-assets.sh
source "$script_dir/verify-server-assets.sh"
verify_server_assets cashpilot-rust-server:disposable "cashpilot.smoke-run=$scratch"
