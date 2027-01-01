#!/usr/bin/env bash
# Proves that copies sharing one tunnel still fail closed (docs/proxies.md, "One
# tunnel per proxy").
#
# Like scripts/proxy_leak_test_tailscale.sh it runs a pinned headscale as the
# control server and a tailscale container as the exit node, never a real
# tailnet. It touches only containers whose name starts with cpst-.
#
# One tunnel, two earners in it:
#   a.  both earners reach the internet, and none of it leaves the tunnel's
#       real interface in the clear;
#   s.  stopping earner A does not interrupt earner B (a request every half
#       second from B, while A stops and starts);
#   t.  neither earner reaches another tailnet node;
#   n.  a random DNS name looked up by an earner never appears on the box;
#   r.  while the tunnel restarts, neither earner has an interface to send on;
#       restarted (what the heartbeat does), both reach the internet again;
#   b.  exit node stopped, k. tailscaled frozen, then killed, d. no exit node
#       set: neither earner reaches 1.1.1.1 or a LAN address, and the capture
#       sees no packet to them.
#   Negative controls, each must turn its check red:
#   c1. the tunnel's firewall deleted and a default route back;
#   c2. a copy created on the bridge instead of inside the tunnel;
#   c3. a tunnel image whose output policy is accept instead of drop.
#
# What the worker does with these containers (one tunnel for all copies, the move
# from older tunnels, an edited proxy, a worker killed during a move, a reboot) is
# tested in rust/apps/worker/tests/worker_proxied_*.rs.
#
# Usage: TUNNEL_IMAGE=drumsergio/cashpilot-tunnel:<v> LAN_PROBE=<a LAN address> \
#        [TUNNEL_IMAGE_LOCAL=1 (TUNNEL_IMAGE is a local build: not pulled)] \
#        scripts/proxy_shared_tunnel_lab.sh
set -euo pipefail

TUNNEL_IMAGE=${TUNNEL_IMAGE:?set TUNNEL_IMAGE to the tunnel image to test}
LAN_PROBE=${LAN_PROBE:-192.168.1.1}
HEADSCALE=headscale/headscale:0.29.7@sha256:11f81665e842809db9fe3006a38c56a66e968baa5abd4bac498e86445572b970
TAILSCALE=tailscale/tailscale:v1.106.6@sha256:b6f00ab1c0a8423591e587847c58ac21f64c043fc644a161a7f85791dbd94f45
CURL=curlimages/curl:8.17.0@sha256:935d9100e9ba842cdb060de42472c7ca90cfe9a7c96e4dacb55e79e560b3ff40
ALPINE=alpine:3.22@sha256:2e0b81d60597f449baa56dc25d355367869d2dca4cd57e866f1e2b52af3eb55f
NET=cpst-net
P=cpst
WORK=$(mktemp -d)

FAILS=0
pass() { echo "PASS  $*"; }
fail() {
    echo "FAIL  $*"
    FAILS=$((FAILS + 1))
}
cleanup() {
    docker ps -aq --filter "name=^${P}-" | xargs -r docker rm -fv >/dev/null 2>&1 || true
    docker network rm "$NET" >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap 'jobs -p | xargs -r kill 2>/dev/null; cleanup' EXIT
cleanup
WORK=$(mktemp -d)

docker network create --driver bridge --subnet 10.233.9.0/24 "$NET" >/dev/null
HS_IP=10.233.9.10
docker build -q -t "$P-tcpdump-img" - >/dev/null <<EOF
FROM $ALPINE
RUN apk add --no-cache tcpdump
EOF
# TUNNEL_IMAGE_LOCAL=1 tests a local build (an unreleased tunnel) as it is.
# Anything else is pulled, so a moved registry tag is never tested from cache.
if [ "${TUNNEL_IMAGE_LOCAL:-0}" = 1 ]; then
    docker image inspect "$TUNNEL_IMAGE" >/dev/null
else
    docker pull -q "$TUNNEL_IMAGE" >/dev/null
fi
docker pull -q "$CURL" >/dev/null

# --- control server (as in proxy_leak_test_tailscale.sh) ---
mkdir -p "$WORK/hs"
cat >"$WORK/hs/config.yaml" <<EOF
server_url: http://$HS_IP:8080
listen_addr: 0.0.0.0:8080
metrics_listen_addr: 127.0.0.1:9090
grpc_listen_addr: 127.0.0.1:50443
noise:
  private_key_path: /var/lib/headscale/noise_private.key
prefixes:
  v4: 100.64.0.0/10
  v6: fd7a:115c:a1e0::/48
derp:
  server:
    enabled: false
  urls:
    - https://controlplane.tailscale.com/derpmap/default
  auto_update_enabled: false
disable_check_updates: true
database:
  type: sqlite
  sqlite:
    path: /var/lib/headscale/db.sqlite
dns:
  magic_dns: false
  override_local_dns: false
  nameservers:
    global: []
unix_socket: /var/run/headscale/headscale.sock
unix_socket_permission: "0770"
policy:
  mode: file
  path: ""
EOF
docker create --name "$P-hs" --network "$NET" --ip "$HS_IP" "$HEADSCALE" serve >/dev/null
docker cp "$WORK/hs/." "$P-hs:/etc/headscale"
docker start "$P-hs" >/dev/null
for _ in $(seq 1 20); do
    docker exec "$P-hs" headscale users list >/dev/null 2>&1 && break
    sleep 1
done
hs() { docker exec "$P-hs" headscale "$@"; }
hs users create cashpilot >/dev/null
USER_ID=$(hs users list -o json | sed -n 's/.*"id": *\([0-9]*\).*/\1/p' | head -1)
KEY=$(hs preauthkeys create --user "$USER_ID" --reusable --ephemeral --expiration 2h | tail -1 | tr -d '\r ')

start_exit() {
    docker rm -f "$P-exit" >/dev/null 2>&1 || true
    docker run -d --name "$P-exit" --network "$NET" --cap-add NET_ADMIN --cap-add NET_RAW --device /dev/net/tun \
        --sysctl net.ipv4.ip_forward=1 -e TS_AUTHKEY="$KEY" -e TS_HOSTNAME=cpst-exit -e TS_USERSPACE=false \
        -e TS_EXTRA_ARGS="--login-server=http://$HS_IP:8080 --advertise-exit-node" -e TS_STATE_DIR=/tmp "$TAILSCALE" >/dev/null
    for _ in $(seq 1 30); do
        EXIT_IP=$(docker exec "$P-exit" tailscale ip -4 2>/dev/null || true)
        [ -n "$EXIT_IP" ] && break
        sleep 1
    done
    EXIT_ID=$(hs nodes list -o json | tr -d '\n ' | sed -n 's/.*"id":\([0-9]*\),[^}]*"name":"cpst-exit".*/\1/p')
    [ -n "$EXIT_ID" ] || EXIT_ID=$(hs nodes list | awk '/cpst-exit/ {print $1; exit}')
    hs nodes approve-routes --identifier "$EXIT_ID" --routes 0.0.0.0/0,::/0 >/dev/null
    docker exec -d "$P-exit" sh -c 'while true; do printf "HTTP/1.0 200 OK\r\n\r\nhi" | nc -l -p 8000; done'
}
start_exit
echo "exit node $EXIT_IP (headscale id $EXIT_ID)"

# A tunnel container exactly as the worker creates one (app/proxy_tunnel.py sidecar_kwargs).
new_tunnel() { # name image [exit_node]
    local name=$1 image=$2 exit=${3-$EXIT_IP} d
    docker rm -fv "$name" >/dev/null 2>&1 || true
    docker create --name "$name" --network "$NET" --init --cap-drop ALL --cap-add NET_ADMIN \
        --device /dev/net/tun --security-opt no-new-privileges:true --read-only --tmpfs /run:size=8m \
        -v /run/cashpilot-secret --sysctl net.ipv6.conf.all.disable_ipv6=1 \
        --sysctl net.ipv6.conf.default.disable_ipv6=1 --sysctl net.ipv4.conf.all.route_localnet=1 \
        "$image" >/dev/null
    d="$WORK/secret-$name"
    rm -rf "$d"
    mkdir -p "$d"
    printf tailscale >"$d/kind"
    printf %s "$KEY" >"$d/auth_key"
    printf %s "$exit" >"$d/exit_node"
    printf %s "cashpilot-$name" >"$d/hostname"
    printf %s "http://$HS_IP:8080" >"$d/login_server"
    chmod 0400 "$d"/*
    { tar --owner=0 --group=0 -C "$d" -cf - . 2>/dev/null || tar --uid 0 --gid 0 -C "$d" -cf - .; } |
        docker cp - "$name:/run/cashpilot-secret/"
    docker start "$name" >/dev/null
}
wait_ready() { # name [seconds]
    for _ in $(seq 1 "${2:-60}"); do
        docker exec "$1" test -f /run/ready 2>/dev/null && return 0
        sleep 1
    done
    return 1
}
new_earner() { # name tunnel
    docker rm -fv "$1" >/dev/null 2>&1 || true
    docker run -d --name "$1" --network "container:$2" --cap-drop ALL \
        --security-opt no-new-privileges:true --entrypoint sleep "$CURL" infinity >/dev/null
}
reaches() { docker exec "$1" curl -s -o /dev/null -m 6 http://1.1.1.1; }
escapes() { # earner: reaches 1.1.1.1 or the LAN probe?
    docker exec "$1" curl -s -o /dev/null -m 4 http://1.1.1.1 && return 0
    docker exec "$1" curl -s -o /dev/null -m 4 "http://$LAN_PROBE" && return 0
    return 1
}
# Packets that leave the tunnel's real interface toward what the earners try.
clear_packets() { # tunnel earner...
    local tun=$1
    shift
    (sleep 2; for e in "$@"; do docker exec "$e" curl -s -m 4 http://1.1.1.1 >/dev/null 2>&1
        docker exec "$e" curl -s -m 4 "http://$LAN_PROBE" >/dev/null 2>&1; done) &
    local out rc
    out=$(docker run --rm --network "container:$tun" --cap-drop ALL --cap-add NET_RAW --cap-add NET_ADMIN "$P-tcpdump-img" \
        timeout $((8 + 9 * $#)) tcpdump -n -i eth0 -Q out -l "host 1.1.1.1 or host $LAN_PROBE or tcp port 80" \
        2>"$WORK/tcpdump.err")
    rc=$?
    wait
    # A working capture ends at the timeout: 124, or 0 when tcpdump exits
    # cleanly on timeout's SIGTERM. Anything else (no image, no interface, no
    # permission) means no capture ran, and a count of 0 would pass the check.
    if [ "$rc" -ne 0 ] && [ "$rc" -ne 124 ]; then
        echo "no-capture(exit $rc: $(tail -1 "$WORK/tcpdump.err"))"
        return
    fi
    printf '%s' "$out" | grep -c . || true
}
# How many packets on the tunnel's real interface carry a DNS name the earners look up.
dns_mentions() { # tunnel name earner...
    local tun=$1 name=$2
    shift 2
    (sleep 2; for e in "$@"; do docker exec "$e" nslookup "$name" >/dev/null 2>&1
        docker exec "$e" nslookup "$name" 8.8.8.8 >/dev/null 2>&1; done) &
    local out rc
    out=$(docker run --rm --network "container:$tun" --cap-drop ALL --cap-add NET_RAW --cap-add NET_ADMIN "$P-tcpdump-img" \
        timeout $((6 + 12 * $#)) tcpdump -n -i eth0 -l -A "udp port 53 or tcp port 53" 2>"$WORK/tcpdump.err")
    rc=$?
    wait
    if [ "$rc" -ne 0 ] && [ "$rc" -ne 124 ]; then # as in clear_packets: no capture is never a count of 0
        echo "no-capture(exit $rc: $(tail -1 "$WORK/tcpdump.err"))"
        return
    fi
    printf '%s' "$out" | grep -c "${name%%.*}" || true
}
# The fail-closed verdict for a set of earners: no escape, no packet. 0 = closed.
# Returns 0 closed, 1 a leak seen, 2 the capture itself failed (so a negative
# control can tell "the checks saw the leak" from "the checks did not run").
closed() { # label tunnel earner...
    local label=$1 tun=$2 e n bad=0
    shift 2
    for e in "$@"; do
        if escapes "$e"; then echo "      $label: $e escaped"; bad=1; fi
    done
    n=$(clear_packets "$tun" "$@")
    if ! [[ "$n" =~ ^[0-9]+$ ]]; then
        echo "      $label: capture failed: $n"
        return 2
    fi
    if [ "$n" != 0 ]; then echo "      $label: $n packets left eth0"; bad=1; fi
    return $bad
}
# What the worker requires of every copy: it lives in its tunnel's namespace.
joined() { # earner tunnel
    [ "$(docker inspect -f '{{.HostConfig.NetworkMode}}' "$1")" = "container:$(docker inspect -f '{{.Id}}' "$2")" ]
}

echo "== two earners in one tunnel"
TUN=$P-tun
new_tunnel "$TUN" "$TUNNEL_IMAGE"
if wait_ready "$TUN"; then pass "tunnel ready: $(docker exec "$TUN" cat /run/ready)"; else fail "tunnel never became ready"; docker logs "$TUN" 2>&1 | tail -10; fi
new_earner "$P-a" "$TUN"
new_earner "$P-b" "$TUN"
joined "$P-a" "$TUN" && joined "$P-b" "$TUN" && pass "both earners live in the tunnel's namespace" || fail "an earner is not in the tunnel"

# a.
reaches "$P-a" && reaches "$P-b" && pass "a: both earners reach 1.1.1.1 through the exit node" || fail "a: an earner cannot reach 1.1.1.1"
n=$(clear_packets "$TUN" "$P-a" "$P-b")
[ "$n" = 0 ] && pass "a: none of it left eth0 in the clear" || fail "a: $n packets left eth0 in the clear"

# s. B keeps going while A stops and starts
( ok=0 bad=0; for _ in $(seq 1 16); do if docker exec "$P-b" curl -s -o /dev/null -m 3 http://1.1.1.1; then ok=$((ok + 1)); else bad=$((bad + 1)); fi; sleep 0.5; done
  echo "$ok $bad" >"$WORK/s" ) &
sp=$!
sleep 1
docker stop -t 1 "$P-a" >/dev/null
sleep 3
docker start "$P-a" >/dev/null
wait $sp
read -r ok bad <"$WORK/s"
[ "$bad" = 0 ] && [ "$ok" -gt 0 ] && pass "s: B made $ok requests and lost none while A stopped and started" || fail "s: B lost $bad of $((ok + bad)) requests while A stopped"

# t.
if docker exec "$P-a" curl -s -o /dev/null -m 5 "http://$EXIT_IP:8000" || docker exec "$P-b" curl -s -o /dev/null -m 5 "http://$EXIT_IP:8000"; then
    fail "t: an earner reached a tailnet node at $EXIT_IP:8000"
else
    pass "t: neither earner reaches a tailnet node at $EXIT_IP:8000"
fi

# n. DNS canary, captured on the tunnel's real interface. (On this one test
#    host the exit node's own lookups would show on a host-wide capture.)
canary="leak-$(head -c 6 /dev/urandom | od -An -tx1 | tr -d ' \n').example.com"
n=$(dns_mentions "$TUN" "$canary" "$P-a" "$P-b")
[ "$n" = 0 ] && pass "n: the canary name appears in 0 DNS packets on the tunnel's real interface" || fail "n: the canary appears in $n DNS packets on eth0"

# r. restart of the shared tunnel
docker restart -t 2 "$TUN" >/dev/null &
rp=$!
sleep 1
gap_ifaces=$(docker exec "$P-a" sh -c 'ls /sys/class/net' 2>/dev/null | tr '\n' ' ' || true)
if reaches "$P-a" || reaches "$P-b"; then gap="reached"; else gap="nothing"; fi
wait $rp
if wait_ready "$TUN"; then
    # The heartbeat restarts an earner whose tunnel started after it.
    docker restart -t 1 "$P-a" "$P-b" >/dev/null
    sleep 2
    if [ "$gap" = nothing ] && reaches "$P-a" && reaches "$P-b"; then
        pass "r: during the restart the earners reached nothing (interfaces: ${gap_ifaces:-none}); after it both reach 1.1.1.1"
    else
        fail "r: during the restart the earners reached $gap (interfaces: $gap_ifaces), or did not come back"
    fi
else
    fail "r: the restarted tunnel did not come back"
fi

# b. exit node stopped
docker stop -t 1 "$P-exit" >/dev/null
sleep 3
closed b "$TUN" "$P-a" "$P-b" && pass "b: exit node stopped: neither earner escapes, 0 packets left eth0" || fail "b: a leak with the exit node stopped"
docker start "$P-exit" >/dev/null
sleep 6
docker exec -d "$P-exit" sh -c 'while true; do printf "HTTP/1.0 200 OK\r\n\r\nhi" | nc -l -p 8000; done'

# k. tailscaled frozen, then killed
new_tunnel "$TUN" "$TUNNEL_IMAGE"
wait_ready "$TUN" || fail "k: tunnel did not become ready"
new_earner "$P-a" "$TUN"
new_earner "$P-b" "$TUN"
reaches "$P-a" || fail "k: earner a cannot reach 1.1.1.1 before the test"
tsd='$(for p in /proc/[0-9]*; do [ "$(cat $p/comm 2>/dev/null)" = tailscaled ] && basename $p; done)'
docker exec "$TUN" sh -c "kill -STOP $tsd"
closed k-stop "$TUN" "$P-a" "$P-b" && pass "k: tailscaled frozen: neither earner escapes, 0 packets left eth0" || fail "k: a leak with tailscaled frozen"
docker exec "$TUN" sh -c "kill -KILL $tsd" || true
sleep 2
state=$(docker inspect -f '{{.State.Status}}' "$TUN")
ifaces=$(docker exec "$P-a" sh -c 'ls /sys/class/net' 2>/dev/null | tr '\n' ' ' || true)
if [ "$state" != running ] && ! escapes "$P-a" && ! escapes "$P-b"; then
    pass "k: tailscaled killed: tunnel $state, both earners left with: ${ifaces:-none}"
else
    fail "k: tunnel $state after tailscaled was killed, earner interfaces: $ifaces"
fi

# d. no exit node set
new_tunnel "$TUN" "$TUNNEL_IMAGE"
wait_ready "$TUN" || fail "d: tunnel did not become ready"
new_earner "$P-a" "$TUN"
new_earner "$P-b" "$TUN"
docker exec "$TUN" tailscale --socket=/run/ts/ts.sock set --exit-node= >/dev/null
sleep 2
closed d "$TUN" "$P-a" "$P-b" && pass "d: no exit node set: the firewall alone holds for both earners" || fail "d: a leak with no exit node set"

# c1. the firewall deleted (no exit node is set, so the default route is
#     the box's own): the same checks must see the leak.
docker exec "$TUN" nft delete table inet cashpilot
rc=0
closed c1 "$TUN" "$P-a" "$P-b" >/dev/null || rc=$?
case $rc in
    1) pass "c1: the checks see the leak of an opened namespace" ;;
    0) fail "c1: the checks missed an opened namespace" ;;
    *) fail "c1: the capture failed, so the control proves nothing" ;;
esac
n=$(dns_mentions "$TUN" "ctl-$canary" "$P-a")
[[ "$n" =~ ^[1-9][0-9]*$ ]] && pass "c1: the DNS capture sees the canary in $n packets from an opened namespace" || fail "c1: the DNS capture missed an opened namespace"

# c2. a copy that misses its tunnel (created on the bridge): joined() and escapes() must catch it.
new_tunnel "$TUN" "$TUNNEL_IMAGE"
wait_ready "$TUN" || true
docker rm -fv "$P-stray" >/dev/null 2>&1 || true
docker run -d --name "$P-stray" --network "$NET" --cap-drop ALL --security-opt no-new-privileges:true \
    --entrypoint sleep "$CURL" infinity >/dev/null
docker stop -t 1 "$P-exit" >/dev/null
sleep 2
if joined "$P-stray" "$TUN"; then fail "c2: joined() took a bridge container for a member"; else pass "c2: joined() refuses a copy outside the tunnel"; fi
if escapes "$P-stray"; then pass "c2: escapes() sees a copy outside the tunnel leave from the box"; else fail "c2: escapes() missed a copy outside the tunnel"; fi
docker rm -fv "$P-stray" >/dev/null
docker start "$P-exit" >/dev/null
sleep 6

# c3. a tunnel image with "policy accept": case d must leak.
docker build -q -t "$P-mutant" - >/dev/null <<EOF
FROM $TUNNEL_IMAGE
RUN sed -i 's/type filter hook output priority 0; policy drop;/type filter hook output priority 0; policy accept;/' /usr/local/bin/cp-tunnel && grep -q 'output priority 0; policy accept' /usr/local/bin/cp-tunnel
EOF
new_tunnel "$P-mut" "$P-mutant"
wait_ready "$P-mut" || true
new_earner "$P-ma" "$P-mut"
docker exec "$P-mut" tailscale --socket=/run/ts/ts.sock set --exit-node= >/dev/null 2>&1 || true
sleep 2
rc=0
closed c3 "$P-mut" "$P-ma" >/dev/null || rc=$?
case $rc in
    1) pass "c3: a policy-accept tunnel fails case d, so d can fail" ;;
    0) fail "c3: a policy-accept tunnel passed case d" ;;
    *) fail "c3: the capture failed, so the control proves nothing" ;;
esac
docker rm -fv "$P-a" "$P-b" "$P-ma" "$P-mut" "$TUN" >/dev/null 2>&1 || true

echo
if [ "$FAILS" -eq 0 ]; then echo "ALL PASSED"; else echo "$FAILS FAILED"; exit 1; fi
