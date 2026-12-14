#!/bin/bash
# Run on an isolated Linux host with the two candidate images already loaded.
set -euo pipefail
[[ $OSTYPE == linux* && $# == 0 ]] || { echo 'Usage on Linux: ./smoke.sh' >&2; exit 2; }
umask 077
scratch=$(mktemp -d /tmp/cashpilot-smoke.XXXXXXXXXX)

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
        "$image" "$@")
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
