#!/bin/bash
# Proves with real Docker networks who counts as a container beside us: one on the same bridge,
# and nobody on a macvlan or an ipvlan, which put a container on the LAN itself. Docker's
# resolver names the neighbour on all three, so only the kind of the link tells them apart.
#   docker-peer.sh <the built example `peer` of cashpilot-docker-peer>
set -euo pipefail
[[ $OSTYPE == linux* && $# == 1 && -x $1 ]] || { echo 'Usage on Linux: ./docker-peer.sh <peer>' >&2; exit 2; }
program=$(realpath "$1")
image=debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
name=cashpilot-peer-test fails=0 part=0

cleanup() {
    docker rm -f "$name" "$name-first" >/dev/null 2>&1 || true
    for kind in bridge macvlan ipvlan; do docker network rm "$name-$kind" >/dev/null 2>&1 || true; done
}
trap cleanup EXIT

docker pull -q "$image" >/dev/null
for kind in bridge macvlan ipvlan; do
    # Without a parent, a macvlan and an ipvlan get a dummy card: nothing reaches a real LAN.
    # The addresses are from the range for tests: a host can have all of Docker's own in use.
    part=$((part + 1))
    docker network create -d "$kind" --subnet "198.18.$part.0/24" "$name-$kind" >/dev/null
    # The first address counts as the gateway and is refused for that, so it goes to another one.
    docker run -d --name "$name-first" --network "$name-$kind" "$image" sleep 60 >/dev/null
    docker run -d --name "$name" --network "$name-$kind" "$image" sleep 60 >/dev/null
    address=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$name")
    want=false
    [[ $kind == bridge ]] && want=true
    # As the worker runs: an ordinary user without rights.
    said=$(docker run --rm --network "$name-$kind" --user 1000:1000 --cap-drop ALL --security-opt no-new-privileges \
        -v "$program:/peer:ro" "$image" sh -c "getent hosts $address >&2 || echo 'no name' >&2; /peer $address")
    if [[ -n $address && $said == "$address $want" ]]; then
        echo "PASS  $kind: $said"
    else
        echo "FAIL  $kind: $said, wanted $want"
        fails=$((fails + 1))
    fi
    docker rm -f "$name" "$name-first" >/dev/null
done
exit "$fails"
