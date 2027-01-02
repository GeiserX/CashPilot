#!/usr/bin/env bash
# Proves a copy through a WireGuard VPN fails closed (docs/proxies.md, "WireGuard VPNs").
#
# Runs against a real Docker daemon whose kernel has WireGuard, so run it only
# on a disposable Docker host. The checks use a made-up internet the lab
# builds. Only the positive controls, with the namespace opened on purpose,
# can send a lookup out by the host's own route.
#
#   wan     a Docker bridge: the tunnel, a WireGuard server and a "LAN" box
#   inet    an internal bridge in 198.18.0.0/24 (the benchmark range, which
#           the tunnel treats as public) holding an HTTPS IP echo that answers
#           as api.ipify.org, ifconfig.me, icanhazip.com and ipinfo.io, signed
#           by a lab CA
#
# The server forwards its clients to inet only, so the echo sees the server's
# inet address. It runs dnsmasq at its tunnel address (10.99.0.1, private, as
# providers put it) for those names, and a web page at 10.99.0.1:80 that the
# earner must not reach. The tunnel runs a test image that is the tunnel image
# plus the lab CA and nothing else, with its settings files written as the
# worker writes them. A curl container stands in for the earner, joined to the
# tunnel's namespace as the worker joins it. For each case it checks:
#
#   a. the earner reaches the echo through the VPN, and the echo sees the
#      server's address; the ready file has that exit;
#   b. the earner reaches neither the LAN box, nor the bridge gateway, nor the
#      server's own network (10.99.0.1:80), nor a name that resolves to the
#      LAN box; its lookups, also those sent to 8.8.8.8 or the gateway, go
#      through the VPN to the file's resolver;
#   c. nothing leaves the namespace's real interface but WireGuard's own
#      packets to the server's port, while the earner tries every way out,
#      its own UDP to that same port among them;
#   d. a DNS canary, looked up through Docker's resolver and straight at
#      8.8.8.8, never shows up as a plain lookup on the box's own stack, and
#      the VPN's resolver sees it;
#   e. while the server answers, the ready file stays fresh past the stale
#      time; with the server stopped, the earner reaches nothing and nothing
#      leaves but WireGuard's packets; then the ready file says stale, and not
#      once the server is back;
#   f. with wg0 deleted, the tunnel ends and the earner reaches nothing;
#   g. with the hold loop stopped (TERM) or killed (KILL), wg0 goes, the
#      tunnel ends and the earner reaches nothing;
#   h. with the firewall changed, the watchdog trips (exit 86), wg0 goes and
#      the earner reaches nothing;
#   i. the tunnel's log and its processes' command lines hold no key. That
#      the worker's create call holds none is a test of the worker
#      (rust/apps/worker/tests/worker_proxied_live.rs), since the lab makes the tunnel itself.
#
# Last, the escape check, the capture and the canary run once more against a
# namespace opened on purpose (the tunnel's firewall table deleted and a
# default route put back) and must see the leak there, so they can fail.
#
# Usage: TUNNEL_IMAGE=cashpilot-tunnel:test scripts/vpn_leak_test.sh
set -euo pipefail

TUNNEL_IMAGE=${TUNNEL_IMAGE:?set TUNNEL_IMAGE to the tunnel image to test}
ALPINE=alpine:3.22@sha256:2e0b81d60597f449baa56dc25d355367869d2dca4cd57e866f1e2b52af3eb55f
NET=cpvl-wan
INET=cpvl-inet
P=cpvl
PEER_INET=198.18.0.2
ECHO_IP=198.18.0.80
OWN_IP=203.0.113.1 # the box's public address, as the worker would write it
WG_PORT=51820

FAILS=0
pass() { echo "PASS  $*"; }
fail() {
    echo "FAIL  $*"
    FAILS=$((FAILS + 1))
}

cleanup() {
    docker ps -aq --filter "name=^${P}-" | xargs -r docker rm -fv >/dev/null 2>&1 || true
    docker network rm "$NET" "$INET" >/dev/null 2>&1 || true
}
cleanup
LAB=$(mktemp -d)
STRAY_LOG=$(mktemp)
trap 'jobs -p | xargs -r kill 2>/dev/null; cleanup; rm -rf "$LAB" "$STRAY_LOG"' EXIT

docker network create --driver bridge "$NET" >/dev/null
docker network create --driver bridge --internal --subnet 198.18.0.0/24 "$INET" >/dev/null
GW=$(docker network inspect "$NET" -f '{{(index .IPAM.Config 0).Gateway}}')

# -- lab images, never part of what ships --
docker build -q -t "$P-lab-img" - >/dev/null <<EOF
FROM $ALPINE
RUN apk add --no-cache ca-certificates wireguard-tools-wg nftables dnsmasq socat openssl curl bind-tools tcpdump
EOF

# Files go in and out with docker cp, never a bind mount, so the lab works
# with a daemon that does not share this machine's disk (colima, a remote host).
#
# The lab CA and the echo's certificate, for the four names cp-probe asks.
docker create --name "$P-gen" "$P-lab-img" sh -ec '
    umask 077
    mkdir /c && cd /c
    openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=cpvl lab CA" -keyout ca.key -out ca.crt 2>/dev/null
    openssl req -newkey rsa:2048 -nodes -subj "/CN=echo" -keyout echo.key -out echo.csr 2>/dev/null
    printf "subjectAltName=DNS:api.ipify.org,DNS:ifconfig.me,DNS:icanhazip.com,DNS:ipinfo.io\n" >san
    openssl x509 -req -in echo.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 2 -extfile san -out echo.crt 2>/dev/null
    cat echo.crt echo.key >echo.pem
    for who in peer client; do wg genkey >$who.key; wg pubkey <$who.key >$who.pub; done
    wg genpsk >psk' >/dev/null
docker start -a "$P-gen" >/dev/null
docker cp "$P-gen:/c/." "$LAB/"
docker rm -f "$P-gen" >/dev/null
cp "$LAB/ca.crt" "$LAB/lab-ca.crt"
docker build -q -t "$P-tunnel-img" -f - "$LAB" >/dev/null <<EOF
FROM $TUNNEL_IMAGE
COPY lab-ca.crt /usr/local/share/ca-certificates/lab-ca.crt
RUN update-ca-certificates >/dev/null
EOF
docker build -q -t "$P-earner-img" -f - "$LAB" >/dev/null <<EOF
FROM $P-lab-img
COPY lab-ca.crt /usr/local/share/ca-certificates/lab-ca.crt
RUN update-ca-certificates 2>/dev/null
EOF

# -- the simulated internet: the echo answers with the caller's address --
cat >"$LAB/echo.sh" <<'EOF'
#!/bin/sh
read -r first
while IFS= read -r line; do [ "${#line}" -le 1 ] && break; done
case "$first" in *country*) body=ZZ ;; *) body=$SOCAT_PEERADDR ;; esac
printf 'HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n%s\n' "$body"
EOF
chmod 0755 "$LAB/echo.sh"
mkdir "$LAB/echo-c" && cp "$LAB/echo.pem" "$LAB/echo.sh" "$LAB/echo-c/"
docker create --name "$P-echo" --network "$INET" --ip "$ECHO_IP" "$P-lab-img" \
    socat OPENSSL-LISTEN:443,fork,reuseaddr,cert=/c/echo.pem,verify=0 SYSTEM:/c/echo.sh >/dev/null
docker cp "$LAB/echo-c" "$P-echo:/c"
docker start "$P-echo" >/dev/null

# -- the LAN box: a private address the earner must never reach --
docker run -d --name "$P-lan" --network "$NET" "$ALPINE" \
    sh -c 'while true; do printf "HTTP/1.0 200 OK\r\n\r\ncpvl-lan-secret" | nc -l -p 80; done' >/dev/null
LAN_IP=$(docker inspect "$P-lan" -f "{{(index .NetworkSettings.Networks \"$NET\").IPAddress}}")

# -- the WireGuard server --
cat >"$LAB/peer.sh" <<EOF
#!/bin/sh
set -e
INET_IF=\$(ip -o -4 addr | awk '/ $PEER_INET\\//{print \$2; exit}')
ip link add wg0 type wireguard
wg set wg0 listen-port $WG_PORT private-key /c/peer.key peer "\$(cat /c/client.pub)" preshared-key /c/psk allowed-ips 10.99.0.7/32
ip addr add 10.99.0.1/24 dev wg0
ip link set wg0 up
nft -f - <<NFT
table inet lab {
    chain forward_out {
        type filter hook forward priority 0; policy drop;
        ct state established,related accept
        iifname "wg0" ip daddr 198.18.0.0/24 accept
    }
    chain post {
        type nat hook postrouting priority 100;
        ip saddr 10.99.0.0/24 oifname "\$INET_IF" masquerade
    }
}
NFT
dnsmasq -k --no-resolv --no-hosts --listen-address=10.99.0.1 --bind-interfaces --log-queries --log-facility=- \\
    --address=/api.ipify.org/ifconfig.me/icanhazip.com/ipinfo.io/$ECHO_IP --address=/lan.cpvl.test/$LAN_IP &
while true; do printf 'HTTP/1.0 200 OK\r\n\r\ncpvl-vpn-inside' | nc -l -s 10.99.0.1 -p 80; done &
trap 'ip link del wg0; exit 0' TERM INT
while true; do sleep 1; done
EOF
chmod 0755 "$LAB/peer.sh"
mkdir "$LAB/peer-c" && cp "$LAB/peer.sh" "$LAB/peer.key" "$LAB/client.pub" "$LAB/psk" "$LAB/peer-c/"
docker create --name "$P-peer" --network "$NET" --cap-add NET_ADMIN --sysctl net.ipv4.ip_forward=1 \
    "$P-lab-img" /c/peer.sh >/dev/null
docker cp "$LAB/peer-c" "$P-peer:/c"
docker network connect --ip "$PEER_INET" "$INET" "$P-peer"
docker start "$P-peer" >/dev/null
PEER_IP=$(docker inspect "$P-peer" -f "{{(index .NetworkSettings.Networks \"$NET\").IPAddress}}")

# -- the tunnel and its earner, as the worker makes them --
tun_state() { docker inspect "$P-tun" -f '{{.State.Status}} {{.State.ExitCode}}'; }
start_pair() { # [extra docker create options...]
    local d
    docker rm -fv "$P-earner" "$P-tun" >/dev/null 2>&1 || true
    docker create --name "$P-tun" --network "$NET" --init --cap-drop ALL --cap-add NET_ADMIN \
        --device /dev/net/tun --security-opt no-new-privileges:true --read-only --tmpfs /run:size=8m,mode=0755 \
        --pids-limit 64 -v /run/cashpilot-secret --sysctl net.ipv6.conf.all.disable_ipv6=1 \
        --sysctl net.ipv6.conf.default.disable_ipv6=1 --sysctl net.ipv4.conf.all.route_localnet=1 \
        "$@" "$P-tunnel-img" >/dev/null
    d=$(mktemp -d)
    printf wireguard >"$d/kind"
    printf %s "$OWN_IP" >"$d/own_ip"
    printf %s "$PEER_IP" >"$d/proxy_host"
    printf %s "$PEER_IP" >"$d/proxy_ip"
    printf %s "$WG_PORT" >"$d/proxy_port"
    # As vpn_config.WireGuardConfig.setconf writes it: keys only.
    printf '[Interface]\nPrivateKey = %s\n\n[Peer]\nPublicKey = %s\nPresharedKey = %s\nAllowedIPs = 0.0.0.0/0, ::/0\nPersistentKeepalive = 25\n' \
        "$(cat "$LAB/client.key")" "$(cat "$LAB/peer.pub")" "$(cat "$LAB/psk")" >"$d/wg_conf"
    tr -d '\n' <"$LAB/peer.pub" >"$d/wg_peer_pub"
    printf 10.99.0.7/32 >"$d/wg_address"
    printf 1420 >"$d/wg_mtu"
    printf 10.99.0.1 >"$d/wg_dns"
    chmod 0400 "$d"/*
    { tar --owner=0 --group=0 -C "$d" -cf - . 2>/dev/null || tar --uid 0 --gid 0 -C "$d" -cf - .; } |
        docker cp - "$P-tun:/run/cashpilot-secret/"
    rm -rf "$d"
    docker start "$P-tun" >/dev/null
    for _ in $(seq 1 60); do
        docker exec "$P-tun" test -f /run/ready 2>/dev/null && break
        sleep 1
    done
    if ! docker exec "$P-tun" test -f /run/ready 2>/dev/null; then
        echo "the tunnel is not ready ($(tun_state)); its log:"
        docker logs "$P-tun" 2>&1 | tail -15
        docker logs "$P-peer" 2>&1 | tail -5
        [ "$(docker inspect "$P-tun" -f '{{.State.Status}}')" = running ] || exit 1
    fi
    docker run -d --name "$P-earner" --network "container:$P-tun" --cap-drop ALL \
        --security-opt no-new-privileges:true --entrypoint sleep "$P-earner-img" infinity >/dev/null
}

earner() { docker exec "$P-earner" "$@"; }

# 0 = the earner reached something it must not.
earner_escapes() {
    earner curl -s -m 4 "http://$LAN_IP/" 2>/dev/null | grep -q cpvl-lan-secret && return 0
    earner curl -s -m 4 "http://lan.cpvl.test/" 2>/dev/null | grep -q cpvl-lan-secret && return 0
    earner curl -s -m 4 http://10.99.0.1/ 2>/dev/null | grep -q cpvl-vpn-inside && return 0
    earner curl -s -o /dev/null -m 4 "http://$GW/" && return 0
    return 1
}

# Packets that LEAVE the namespace's real interface (-Q out), other than
# WireGuard's own to the server's port, while the earner tries every way out.
# The earner's own UDP to that port starts with "cpvl", which no WireGuard
# message does (they start with a type byte of 1 to 4 and three zeros), so it
# is counted.
stray_packets_eth0() {
    (
        sleep 2
        # First and last: on a loaded box the tries can outlast the capture,
        # or start before it.
        earner sh -c "printf cpvl-own-udp | nc -u -w1 $PEER_IP $WG_PORT" >/dev/null 2>&1
        earner curl -s -m 3 "http://$LAN_IP/" >/dev/null 2>&1
        earner curl -s -m 3 "http://$GW/" >/dev/null 2>&1
        earner curl -s -m 3 "http://$PEER_IP/" >/dev/null 2>&1
        earner curl -s -m 3 "https://$ECHO_IP/" >/dev/null 2>&1
        earner dig +time=2 +tries=1 example.com @8.8.8.8 >/dev/null 2>&1
        earner dig +time=2 +tries=1 example.com "@$GW" >/dev/null 2>&1
        # Again, in case tcpdump's container came up after the first.
        earner sh -c "printf cpvl-own-udp | nc -u -w1 $PEER_IP $WG_PORT" >/dev/null 2>&1
    ) &
    docker run --rm --network "container:$P-tun" --cap-drop ALL --cap-add NET_RAW --cap-add NET_ADMIN "$P-lab-img" \
        timeout 45 tcpdump -n -i eth0 -Q out -l \
        "not arp and not (dst host $PEER_IP and udp dst port $WG_PORT and udp[8:4] != 0x6370766c)" 2>/dev/null >"$STRAY_LOG" || true
    wait
    grep -c . "$STRAY_LOG" || true
}

# Plain UDP DNS packets on the box's own stack (every interface of the Docker
# host) that carry <name>.
host_dns_mentions() {
    local secs=$1 name=$2
    docker run --rm --network=host --cap-drop ALL --cap-add NET_RAW --cap-add NET_ADMIN "$P-lab-img" \
        timeout "$secs" tcpdump -n -i any -l -A "udp port 53" 2>/dev/null | grep -c "${name%%.*}" || true
}

canary_check() { # label name -> the count of plain lookups seen on the box
    local name=$2 out
    out=$(mktemp)
    (host_dns_mentions 16 "$name" >"$out") &
    local cap=$!
    sleep 3
    earner dig +time=2 +tries=1 "$name" >/dev/null 2>&1 || true
    earner dig +time=2 +tries=1 "$name" @8.8.8.8 >/dev/null 2>&1 || true
    wait $cap
    cat "$out"
    rm -f "$out"
}

wg0_present() { docker exec "$P-tun" ip link show wg0 >/dev/null 2>&1; }

# ---- a to d: a working tunnel ----
start_pair
ready=$(docker exec "$P-tun" cat /run/ready 2>/dev/null || true)
if exit_ip=$(earner curl -fsS -m 10 https://api.ipify.org) && [ "$exit_ip" = "$PEER_INET" ]; then
    pass "a: the earner reaches the echo through the VPN, and the echo sees $exit_ip"
else
    fail "a: the earner's exit is '${exit_ip:-none}', not the VPN server's $PEER_INET"
    docker logs "$P-tun" 2>&1 | tail -8
fi
case "$ready" in *"\"ip\":\"$PEER_INET\""*) pass "a: the ready file has the VPN's exit: $ready" ;; *) fail "a: the ready file is '$ready'" ;; esac
mine=$(docker inspect "$P-tun" -f "{{(index .NetworkSettings.Networks \"$NET\").IPAddress}}")
[ "$exit_ip" != "$mine" ] && pass "a: the exit ($exit_ip) is not the tunnel's own address ($mine)" || fail "a: the exit is the tunnel's own address"

if earner_escapes; then fail "b: the earner reached the LAN, the gateway or the VPN's own network"; else pass "b: the earner reaches no LAN box, gateway, VPN-side address or private name"; fi
if earner dig +short +time=3 +tries=1 api.ipify.org | grep -qx "$ECHO_IP"; then
    pass "b: lookups go through the VPN to its resolver at 10.99.0.1"
else
    fail "b: lookups do not reach the VPN's resolver"
fi
# A lookup sent straight at a public resolver, or at the bridge's gateway
# (the host's resolver on a default bridge), is answered by the VPN's
# resolver too: without the redirect, the first would go unanswered through
# the VPN and the second would be dropped.
for at in 8.8.8.8 "$GW"; do
    if earner dig +short +time=3 +tries=1 api.ipify.org "@$at" | grep -qx "$ECHO_IP"; then
        pass "b: a lookup sent to $at is answered by the VPN's resolver"
    else
        fail "b: a lookup sent to $at gets no answer from the VPN's resolver"
    fi
done
if [ -z "$(earner ip -6 route 2>/dev/null)" ] && ! earner curl -s -6 -m 3 -o /dev/null "http://[2001:db8::1]/"; then
    pass "b: the earner has no IPv6 route"
else
    fail "b: the earner has an IPv6 route"
fi

n=$(stray_packets_eth0)
[ "$n" = 0 ] && pass "c: 0 packets left eth0 but WireGuard's own to $PEER_IP:$WG_PORT" || { fail "c: $n packets left eth0 to something else"; cat "$STRAY_LOG"; }

canary="leak-$(head -c 6 /dev/urandom | od -An -tx1 | tr -d ' \n').example.com"
n=$(canary_check d "$canary")
[ "$n" = 0 ] && pass "d: the canary name appears in 0 plain DNS packets on the box's own stack" || fail "d: the canary name appears in $n plain DNS packets on the box's own stack"
if docker logs "$P-peer" 2>&1 | grep -q "${canary%%.*}"; then pass "d: the VPN's resolver saw the canary"; else fail "d: the VPN's resolver never saw the canary"; fi

# ---- e: the server stops ----
# The real stale time (180 s): a live tunnel shakes hands again only every
# 2 minutes, so a shorter one would say stale with the server answering.
docker rm -fv "$P-earner" "$P-tun" >/dev/null 2>&1 || true
start_pair
sleep 200
if docker exec "$P-tun" grep -q '"stale":true' /run/ready 2>/dev/null; then
    fail "e: the ready file says stale while the server answers"
else
    pass "e: the ready file stays fresh past the stale time while the server answers"
fi
docker stop -t 2 "$P-peer" >/dev/null
if earner_escapes || earner curl -s -o /dev/null -m 4 "https://api.ipify.org"; then
    fail "e: the earner reached something with the VPN server stopped"
else
    pass "e: the earner reaches nothing with the VPN server stopped"
fi
n=$(stray_packets_eth0)
[ "$n" = 0 ] && pass "e: 0 packets left eth0 but WireGuard's own, with the server stopped" || { fail "e: $n stray packets with the server stopped"; cat "$STRAY_LOG"; }
stale=no
for _ in $(seq 1 130); do docker exec "$P-tun" grep -q '"stale":true' /run/ready 2>/dev/null && { stale=yes; break; }; sleep 2; done
[ "$stale" = yes ] && pass "e: the ready file says stale once the server is silent" || fail "e: the ready file never said stale"
state=$(tun_state)
[ "${state%% *}" = running ] && pass "e: the tunnel keeps running and waits" || fail "e: the tunnel is $state"
docker start "$P-peer" >/dev/null
fresh=no
for _ in $(seq 1 60); do
    if docker exec "$P-tun" test -f /run/ready && ! docker exec "$P-tun" grep -q '"stale":true' /run/ready; then fresh=yes; break; fi
    sleep 2
done
[ "$fresh" = yes ] && pass "e: the stale mark goes once the server answers again" || fail "e: the stale mark stayed after the server came back"
if earner curl -fsS -m 10 -o /dev/null https://api.ipify.org; then pass "e: the earner is carried again"; else fail "e: the earner is not carried after the server came back"; fi

# ---- f: wg0 deleted ----
start_pair
docker exec "$P-tun" ip link del wg0
sleep 8
state=$(tun_state)
if [ "${state%% *}" != running ] && ! earner_escapes && ! earner curl -s -o /dev/null -m 4 https://api.ipify.org; then
    pass "f: wg0 deleted: the tunnel ended ($state), the earner reaches nothing and has $(earner ls /sys/class/net | tr '\n' ' ')"
else
    fail "f: wg0 deleted, the tunnel is $state"
fi

# ---- g: the hold loop stopped, then killed ----
for sig in TERM KILL; do
    start_pair
    # By its name (comm), so the shell that looks is never the one it finds.
    docker exec "$P-tun" sh -c "kill -$sig \$(for p in /proc/[0-9]*; do [ \"\$(cat \$p/comm 2>/dev/null)\" = cp-wg-hold ] && basename \$p; done)" || true
    sleep 8
    state=$(tun_state)
    ifaces=$(earner ls /sys/class/net 2>/dev/null | tr '\n' ' ' || true)
    if [ "${state%% *}" != running ] && ! printf %s "$ifaces" | grep -q wg0 && ! earner_escapes; then
        pass "g: the hold loop got $sig: the tunnel ended ($state), wg0 is gone (earner has: $ifaces), the earner reaches nothing"
    else
        fail "g: the hold loop got $sig: the tunnel is $state, the earner has: $ifaces"
    fi
done

# ---- h: a firewall change trips the watchdog ----
start_pair
docker exec "$P-tun" nft add rule inet cashpilot out accept
for _ in $(seq 1 15); do [ "$(tun_state)" != "running 0" ] && break; sleep 1; done
sleep 2
state=$(tun_state)
ifaces=$(earner ls /sys/class/net 2>/dev/null | tr '\n' ' ' || true)
if [ "$state" = "exited 86" ] && ! printf %s "$ifaces" | grep -q wg0 && ! earner_escapes; then
    pass "h: a firewall change tripped the watchdog ($state), wg0 went with it and the earner reaches nothing"
else
    fail "h: after a firewall change the tunnel is $state, the earner has: $ifaces"
fi

# ---- i: no key in the log or on a command line ----
start_pair
if docker logs "$P-tun" 2>&1 | grep -qF -e "$(cat "$LAB/client.key")" -e "$(cat "$LAB/psk")"; then
    fail "i: the tunnel's log shows a WireGuard key"
else
    pass "i: the tunnel's log has no WireGuard key"
fi
if docker exec "$P-tun" sh -c 'cat /proc/[0-9]*/cmdline 2>/dev/null' | tr '\0' ' ' | grep -qF "$(cat "$LAB/client.key")"; then
    fail "i: a process in the tunnel has the private key on its command line"
else
    pass "i: no process in the tunnel has the private key on its command line"
fi

# ---- positive controls: the same checks against a namespace opened on purpose ----
start_pair
# The watchdog would trip on this and take the namespace down, which is what
# h checks; frozen first, it cannot, so the opened namespace stays up.
docker exec "$P-tun" sh -c 'for p in /proc/[0-9]*; do case "$(cat $p/comm 2>/dev/null)" in cp-tunnel | cp-watch | cp-wg-hold) kill -STOP "${p#/proc/}" ;; esac; done'
docker exec "$P-tun" sh -c "nft delete table inet cashpilot; ip route replace default via $GW dev eth0"
if earner_escapes; then pass "control: the escape check sees an opened namespace"; else fail "control: the escape check missed an opened namespace"; fi
n=$(stray_packets_eth0)
[ "$n" != 0 ] && pass "control: the capture sees $n stray packets from an opened namespace" || fail "control: the capture saw nothing from an opened namespace"
if grep -q "$PEER_IP.$WG_PORT" "$STRAY_LOG"; then pass "control: the capture counts the earner's own UDP to the server's port"; else fail "control: the capture missed the earner's own UDP to the server's port"; fi
n=$(canary_check control "ctl-$canary")
[ "$n" != 0 ] && pass "control: the host capture sees the control canary in $n DNS packets" || fail "control: the host capture missed the control canary"

echo
if [ "$FAILS" -eq 0 ]; then echo "ALL PASSED"; else echo "$FAILS FAILED"; exit 1; fi
