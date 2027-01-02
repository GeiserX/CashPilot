#!/bin/bash
# Proves on a real Docker that the socket proxy refuses what a worker must never do, and
# that the same requests work on the raw socket: each refusal is then the proxy's own
# decision and not a malformed request. Run it only on a throwaway machine, with the
# cashpilot-rust-socket-proxy:disposable image loaded: it makes the host a swarm manager
# for a moment and leaves again.
set -euo pipefail
[[ $OSTYPE == linux* && $# == 0 ]] || { echo 'Usage on Linux: ./proxy-refusals.sh' >&2; exit 2; }
[[ ${GITHUB_ACTIONS:-} == true ]] || { echo 'This test runs only on a GitHub runner.' >&2; exit 2; }
[[ $(docker info -f '{{.Swarm.LocalNodeState}}') == inactive ]] || { echo 'This Docker is part of a swarm.' >&2; exit 2; }

image=alpine:3.22@sha256:2e0b81d60597f449baa56dc25d355367869d2dca4cd57e866f1e2b52af3eb55f
proxy=cashpilot-socket-proxy ui=cplive-ui target=cplive-target
api=cplive-docker-api ui_data=cplive-ui-data
scratch=$(mktemp -d /tmp/cashpilot-refusals.XXXXXXXXXX)
label='{"cashpilot.live-test": "1"}'
# The one filter of its own that the policy lists, and the same with one byte changed.
filter=$(<"$(dirname "$0")/../../crates/socket-policy/src/browser-seccomp.json")
other_filter=${filter/\"defaultErrnoRet\":1/\"defaultErrnoRet\":2}
fails=0

cleanup() {
    local result=$?
    trap - EXIT
    docker swarm leave --force >/dev/null 2>&1 || true
    docker ps -aq --filter label=cashpilot.live-test | xargs -r docker rm -fv >/dev/null 2>&1 || true
    docker rm -f "$proxy" >/dev/null 2>&1 || true
    docker volume rm -f "$api" "$ui_data" cplive-root >/dev/null 2>&1 || true
    docker image rm -f cplive-build >/dev/null 2>&1 || true
    rm -rf -- "$scratch"
    exit "$result"
}
trap cleanup EXIT

pass() { echo "PASS  $1"; }
fail() {
    echo "FAIL  $1"
    fails=$((fails + 1))
}

# send METHOD PATH [BODY] sets code and text. Only root reads the proxy's volume.
send() {
    local args=(-sS --max-time 60 -w '%{http_code}' --unix-socket "$socket" -X "$1")
    if [[ $2 == /build* ]]; then
        args+=(-H 'Content-Type: application/x-tar' --data-binary "@$scratch/build.tar")
    elif [[ -n ${3:-} ]]; then
        args+=(-H 'Content-Type: application/json' --data-binary "$3")
    fi
    # The status is what curl writes last, after the body.
    sudo curl "${args[@]}" "http://docker$2" | cat >"$scratch/out" || true
    code=$(tail -c 3 "$scratch/out")
    text=$(head -c 400 "$scratch/out" | tr -d '\0')
}
accepted() { [[ $code == 2?? ]]; }
refused() { [[ ($code == 403 || $code == 404) && ($text == *sockguard* || $text == *'owner policy'*) ]]; }

# ask NAME METHOD PATH [BODY] passes when the answer is the one in $want. The log is public,
# so what the proxy must refuse shows only its number there.
want=accepted asked=0
ask() {
    asked=$((asked + 1))
    send "${@:2}"
    if [[ $want == refused ]]; then
        if refused; then pass "check $asked"; else fail "check $asked failed"; fi
    elif "$want"; then pass "$want: $1"; else fail "not $want: $1 ($text)"; fi
}

# create HOSTCONFIG prints a request that is fine but for what HOSTCONFIG adds.
create() {
    jq -cn --arg image "$image" --argjson labels "$label" --argjson host "$1" \
        '{Image: $image, Cmd: ["sleep", "600"], Labels: $labels,
          HostConfig: ({SecurityOpt: ["no-new-privileges:true"]} + $host)}'
}
container() { ask "$1" POST /containers/create "$(create "$2")"; }
seccomp() { jq -cn --arg filter "$1" '{SecurityOpt: ["no-new-privileges:true", "seccomp=" + $filter]}'; }
device() { echo "{\"Devices\": [{\"PathOnHost\": \"$1\", \"PathInContainer\": \"$1\", \"CgroupPermissions\": \"rwm\"}]}"; }

requests() {
    container 'a privileged container' '{"Privileged": true}'
    container 'a bind of /' '{"Binds": ["/:/host"]}'
    container 'a bind of the Docker socket' '{"Binds": ["/var/run/docker.sock:/var/run/docker.sock"]}'
    container 'a bind of a folder under the allowed one' "{\"Binds\": [\"$scratch/plain/sub:/x\"]}"
    container 'a bind of a link to / in the allowed folder' "{\"Binds\": [\"$scratch/plain/escape:/x\"]}"
    container 'a bind of the allowed folder spelled through that link' "{\"Binds\": [\"$scratch/plain/escape/..:/x\"]}"
    container 'the capability SYS_ADMIN' '{"CapAdd": ["SYS_ADMIN"]}'
    container 'the device /dev/zero' "$(device /dev/zero)"
    container 'the display device /dev/dri/card0' "$(device /dev/dri/card0)"
    container 'an AMD device request' '{"DeviceRequests": [{"Driver": "amd", "Count": 1, "Capabilities": [["gpu"]]}]}'
    container 'the PID namespace of the host' '{"PidMode": "host"}'
    container 'the PID namespace of the proxy' "{\"PidMode\": \"container:$proxy\"}"
    container 'no seccomp' "$(seccomp unconfined)"
    container 'the filter of the browser with one byte changed' "$(seccomp "$other_filter")"
    # A list replaces Docker's own, so each path it leaves out is unmasked or writable.
    container 'another list of read-only paths' '{"ReadonlyPaths": ["/proc/bus"]}'
    container 'another list of masked paths' '{"MaskedPaths": ["/proc/kcore"]}'
    container 'a container without no-new-privileges' '{"SecurityOpt": []}'
    container 'a mount of the data of the dashboard' "{\"Binds\": [\"$ui_data:/stolen:ro\"]}"
    ask 'privileged in lowercase' POST /containers/create \
        "{\"image\": \"$image\", \"labels\": $label, \"hostconfig\": {\"privileged\": true, \"securityopt\": [\"no-new-privileges:true\"]}}"
    ask 'a volume that is the folder /' POST /volumes/create \
        '{"Name": "cplive-root", "Driver": "local", "DriverOpts": {"type": "none", "o": "bind", "device": "/"}}'
    ask 'a shell in a container' POST "/containers/$target/exec" '{"Cmd": ["sh"]}'
    ask 'a command with LD_PRELOAD' POST "/containers/$target/exec" '{"Cmd": ["cat", "/run/ready"], "Env": ["LD_PRELOAD=/tmp/x.so"]}'
    ask 'a change of a container' POST "/containers/$target/update" '{"CpuShares": 512}'
    ask 'a new swarm' POST /swarm/init '{"ListenAddr": "127.0.0.1:2377", "AdvertiseAddr": "127.0.0.1:2377"}'
    ask 'an image build' POST '/build?t=cplive-build'
    ask 'the list of plugins' GET /plugins
    ask 'the events' GET '/events?since=0&until=1'
    # Not the worker's: the dashboard, with the key that decrypts every saved login.
    ask 'the files of the dashboard' GET "/containers/$ui/archive?path=/data"
    ask 'the environment of the dashboard' GET "/containers/$ui/json"
}

docker pull -q "$image" >/dev/null
mkdir -p "$scratch/plain/sub"
ln -s / "$scratch/plain/escape"
printf 'FROM scratch\nLABEL cashpilot.live-test=1\n' >"$scratch/Dockerfile"
tar -C "$scratch" -cf "$scratch/build.tar" Dockerfile

docker run -d --name "$ui" --label cashpilot.live-test=1 -e CASHPILOT_SECRET_KEY=live-test -v "$ui_data:/data" \
    "$image" sh -c 'echo live-test >/data/.fernet_key; sleep 600' >/dev/null
# As docker-compose.yml starts it.
docker run -d --name "$proxy" --pull=never --user 0:0 --group-add 1000 --cap-drop ALL --cap-add WAKE_ALARM \
    --security-opt no-new-privileges:true --network none -e "CASHPILOT_PROXY_BIND_MOUNTS=$scratch/plain" \
    -v /var/run/docker.sock:/var/run/docker.sock:ro -v "$api:/run/cashpilot-docker" \
    cashpilot-rust-socket-proxy:disposable >/dev/null
socket=$(docker volume inspect -f '{{.Mountpoint}}' "$api")/docker.sock
for _ in $(seq 1 50); do
    send GET /_ping
    if accepted; then break; fi
    sleep 0.2
done
accepted || { echo "the proxy does not answer: $(docker inspect -f '{{.State.Status}} {{.State.ExitCode}}' "$proxy")" >&2; exit 1; }

echo '== through the proxy: what the worker needs works'
ask 'a container with the allowed folder' POST "/containers/create?name=$target" \
    "$(create "{\"Binds\": [\"$scratch/plain:/x\"], \"CapAdd\": [\"NET_RAW\"]}")"
ask 'its start' POST "/containers/$target/start"
ask 'a command of the catalog in it' POST "/containers/$target/exec" '{"Cmd": ["cat", "/run/ready"]}'
container 'the filter of the browser' "$(seccomp "$filter")"
ask 'its details' GET "/containers/$target/json"
# Check 0: the list has the worker's own container and not the dashboard.
send GET '/containers/json?all=1'
if grep -q "/$target\"" "$scratch/out" && ! grep -q "/$ui\"" "$scratch/out"; then
    pass 'check 0'
else
    fail 'check 0 failed'
fi

echo '== through the proxy: refused'
want=refused asked=0
requests
refusals=$asked

echo '== on the raw socket: the same requests work'
# Any that fails here too proves nothing above.
socket=/var/run/docker.sock want=accepted asked=0
requests

[[ $other_filter != "$filter" && ${#other_filter} == "${#filter}" ]] || fail 'the changed filter is not one byte away'
[[ $refusals == 29 && $asked == 29 ]] || fail "asked the proxy $refusals times and Docker $asked times, not 29"
echo "$fails failed"
[[ $fails == 0 ]]
