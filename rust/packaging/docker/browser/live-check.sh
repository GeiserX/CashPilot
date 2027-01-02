#!/usr/bin/env bash
# Starts a browser image the way the worker does, from the worker's own create body, and checks
# that its display, its sandbox, its viewer and its clean stop work.
#
# live-check.sh <image> <create_body program>
#
# The program is the `create_body` example of rust/crates/browser-runtime. Needs Docker, curl
# and jq. It makes one container, two volumes and one network, and removes them.
set -euo pipefail
image=$1 create_body=$2
name=cashpilot-browser-livecheck
network=cashpilot-browser-livecheck
profile=cashpilot-browser-profile-livecheck
socket=${DOCKER_SOCKET:-/var/run/docker.sock}
# The same Docker for the commands and for the one call that goes to the socket itself.
export DOCKER_HOST="unix://$socket"
work=$(mktemp -d)

fail() {
    echo "::error::$image: $1" >&2
    docker logs --tail 60 "$name" >&2 2>/dev/null || true
    exit 1
}
clean() {
    docker rm -f -v "$name" >/dev/null 2>&1 || true
    docker volume rm "$profile" >/dev/null 2>&1 || true
    docker network rm "$network" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap clean EXIT
if docker inspect "$name" >/dev/null 2>&1; then
    trap - EXIT
    echo "::error::$name exists already" >&2
    exit 1
fi
docker network create "$network" >/dev/null

# In a file: the body holds the whole system call filter.
"$create_body" "$image" "$network" https://example.com/ >"$work/body.json"
created=$(curl -sS --unix-socket "$socket" -H 'Content-Type: application/json' \
    --data-binary "@$work/body.json" "http://docker/containers/create?name=$name")
jq -e .Id <<<"$created" >/dev/null || fail "Docker refused the worker's create body: $created"
mkdir "$work/policy"
echo '{"ExtensionInstallForcelist":[]}' >"$work/policy/extensions-policy.json"
docker cp "$work/policy/extensions-policy.json" "$name:/run/cashpilot-secret/extensions-policy.json" >/dev/null
docker start "$name" >/dev/null

line=
for _ in $(seq 60); do
    line=$(docker exec "$name" /usr/local/bin/cashpilot-browser-check 2>&1) && [[ "$line" != *"renderers=0"* ]] && break
    [ "$(docker inspect -f '{{.State.Running}}' "$name")" = true ] || fail "it stopped by itself"
    line=
    sleep 2
done
[ -n "$line" ] || fail "no healthy browser after two minutes: $(docker exec "$name" /usr/local/bin/cashpilot-browser-check 2>&1)"
[[ "$line" =~ ^cashpilot-browser\ display=1\ browser=[1-9][0-9]*\ renderers=[1-9][0-9]*\ unsandboxed=0\ debugging=0\ listeners=0$ ]] ||
    fail "unexpected health line: $line"
echo "ok      $line"

# One ping, then the end of the input. The relay prints the display's greeting and exits.
greeting=$( (printf '\0\0'; sleep 2) | timeout 20 docker exec -i "$name" /usr/local/bin/cashpilot-vnc-stdio | head -c 11 | tr -d '\0') || true
[ "$greeting" = "RFB 003.008" ] || fail "the viewer relay did not answer: $greeting"
echo "ok      the viewer relay answers"

if docker exec "$name" sh -c 'echo x >>/etc/opt/chrome/policies/managed/00-cashpilot-static.json' 2>/dev/null ||
    docker exec "$name" sh -c 'echo x >>/run/cashpilot-secret/extensions-policy.json' 2>/dev/null; then
    fail "the browser's user can change its policy"
fi
echo "ok      the browser's user cannot change its policy"

docker stop -t 20 "$name" >/dev/null
code=$(docker inspect -f '{{.State.ExitCode}}' "$name")
[ "$code" = 0 ] || fail "it did not stop cleanly: exit $code"
echo "ok      stops cleanly"
