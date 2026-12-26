#!/usr/bin/env bash
# The KVM end-to-end test of scripts/cashpilot-vm in Desktop mode.
#
# It runs on a throwaway Linux host with /dev/kvm and passwordless sudo, as the
# user CashPilot Desktop would run as (GitHub's ubuntu-latest runner in
# .github/workflows/cashpilot-vm-e2e.yml). It installs the real Secure VM, then
# checks the fence from every side, and removes it. Every negative check has a
# positive control on the same path, so a check that cannot fail never passes.
#
# The guest pulls the socket proxy its compose file names. Before a release
# that tag does not exist yet: then the image is built here from the same
# commit with the release Dockerfile, and handed to the guest on its
# first-boot disk (prepare_proxy_image). The log says which of the two it was.
#
#   CPVM_E2E_VARIANT  real (default), no-s or no-host-drops. A broken variant
#                     installs a copy of the script with one layer taken out
#                     of its render, and must fail exactly one step: no-s
#                     fails 4a, no-host-drops fails 4b.
#   CPVM_E2E_REF      the 40-hex commit the guest fetches its compose file at.
#   CPVM_E2E_STEPS    the steps to run, to debug one (default: all for real).
#
# A step ends in one of three ways: PASS; FAIL, when the check it exists for
# went the wrong way (exit 10 of its subshell); or ERROR, when it could not
# run its check (anything else). Only a FAIL can be the expected one.

set -euo pipefail
export LC_ALL=C

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
SCRIPT="$ROOT/scripts/cashpilot-vm"
VARIANT=${CPVM_E2E_VARIANT:-real}
WORK=/tmp/cpvm-e2e
mkdir -p "$WORK"

BIN=/usr/local/sbin/cashpilot-vm
WRAPPER=/usr/local/sbin/cashpilot-vm-desktop
DDIR=/var/lib/cashpilot-vm-desktop
STATUS=/run/cashpilot-vm-status/status.json
NS=cashpilot-vm
TAP=cpvm-tap
VETH_HOST=cpvm-host
PORT=8081

# The LAN peer: a namespace behind a veth, routed to the guest's network
# through this host, as a LAN device with a route would be.
PEER_NS=cpvm-e2e-peer
PEER_HOST_IF=cpe2e-peer
PEER_IF=peer0
PEER_HOST_IP=192.168.213.1
PEER_IP=192.168.213.2
# Step 8: a link with a public /24.
DUMMY_IF=cpe2e-dum0
DUMMY_ADDR=198.51.100.1/24
# Step 9: a public prefix a policy rule sends through a second link (a veth to
# a namespace that answers, so the host's control is live), and a public
# address a host DNAT rewrites to the LAN peer.
FAR_NS=cpvm-e2e-far
FAR_HOST_IF=cpe2e-far
FAR_IF=far0
FAR_HOST_IP=192.168.214.1
FAR_IP=192.168.214.2
FAR_PREFIX=203.0.113.0/24
FAR_PUB=203.0.113.10
FAR_TABLE=4242
DNAT_PUB=192.0.2.77
# Step 3 and step 10's images.
CURL_IMAGE=curlimages/curl:8.23.0
LAB_IMAGE=busybox:1.37.0
LAB_SLUG=cpvm-lab

case "$VARIANT" in
  real) DEFAULT_STEPS="1 2 3 4 4a 4b 4c 5 6 7 8 9 10 11" EXPECT_FAIL="" ;;
  no-s) DEFAULT_STEPS="1 2 4 4a 4b 4c" EXPECT_FAIL="4a" ;;
  no-host-drops) DEFAULT_STEPS="1 2 4 4a 4b 4c" EXPECT_FAIL="4b" ;;
  *) echo "unknown CPVM_E2E_VARIANT $VARIANT" >&2; exit 2 ;;
esac
STEPS=${CPVM_E2E_STEPS:-$DEFAULT_STEPS}

declare -A TITLE=(
  [1]="install --desktop --owner <uid> --ref <commit> --yes"
  [2]="the key gets 200, no key gets 401; the worker runs with an empty CASHPILOT_UI_URL"
  [3]="a container on the host's Docker bridge cannot reach the worker"
  [4]="a LAN peer namespace with a route to the guest's network through this host"
  [4a]="the namespace's -s alone stops the LAN peer"
  [4b]="the host's drops alone stop the LAN peer"
  [4c]="control: without both layers the LAN peer reaches the worker"
  [5]="status.json: guard ok, proof of the current gen"
  [6]="verify --prove-red: every live target answers the open fence, then green"
  [7]="a namespace rule added by hand is cut and repaired within 75 s"
  [8]="a public /24 on a new link: net-changed cuts within 2 s, then a fresh proof"
  [9]="policy routing and a host DNAT do not take the guest off its path"
  [10]="an earner without the guest's LAN fence makes the next proof red"
  [11]="remove --json leaves nothing and keeps only what the install changed"
)

# ---------------------------------------------------------------------------
# Reporting
# ---------------------------------------------------------------------------

say() { printf '%s\n' "$*"; }
# The check this step exists for went the wrong way.
check_fail() { say "FAIL  $*"; exit 10; }
# The step could not run its check.
harness_fail() { say "ERROR $*"; exit 2; }
ok() { say "ok    $*"; }

# Cleanups a step registers; its subshell runs them, newest first, on exit.
CLEANUPS=()
on_exit() { CLEANUPS+=("$1"); }
run_cleanups() {
  local i
  for ((i = ${#CLEANUPS[@]} - 1; i >= 0; i--)); do
    eval "${CLEANUPS[i]}" || say "cleanup failed: ${CLEANUPS[i]}"
  done
  CLEANUPS=()
}

dump() {
  say "::group::diagnostics"
  say "--- journalctl -t cashpilot-vm (last 300 lines)"
  sudo journalctl -t cashpilot-vm --no-pager -n 300 2>&1 || true
  say "--- $STATUS"
  sudo cat "$STATUS" 2>&1 || true
  say "--- $DDIR/install.json"
  sudo cat "$DDIR/install.json" 2>&1 || true
  say "--- iptables-save (host)"
  sudo iptables-save 2>&1 || true
  say "--- iptables-save (namespace $NS)"
  sudo ip netns exec "$NS" iptables-save 2>&1 || true
  say "--- ip addr / ip route (host)"
  ip -4 -o addr show 2>&1 || true
  ip -4 route show table all 2>&1 | grep -v '^local\|^broadcast' || true
  ip -4 rule show 2>&1 || true
  say "--- ip link (namespace $NS)"
  sudo ip netns exec "$NS" ip -o link show 2>&1 || true
  say "--- units"
  sudo systemctl --no-pager --full status 'cashpilot-vm*' 2>&1 | head -80 || true
  say "--- guest console (last 40 lines)"
  sudo tail -n 40 /var/lib/cashpilot-vm/console.log 2>&1 || true
  say "::endgroup::"
}

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

# The guest's network, from install.json once the install wrote it.
load_net() {
  local nb
  nb=$(jq -r '.net_base // empty' "$DDIR/install.json" 2>/dev/null || true)
  [[ "$nb" =~ ^10\.[0-9]+\.[0-9]+$ ]] || nb=10.213.0
  TAP_GW="$nb.1" GUEST_IP="$nb.2" VH_IP="$nb.5" VN_IP="$nb.6" NET_BASE=$nb
}

# One function of the installed script, as root, with its config loaded.
# $0 is not the script, so sourcing it never runs its main.
cpvm_call() {
  sudo bash -c '. "$1"; shift; load_conf; "$@"' cpvm-e2e "$BIN" "$@"
}

# A shell command inside the guest, over the script's own ssh.
guest_sh() { cpvm_call guest_ssh "$1"; }

sj() { jq -r "$1" "$STATUS" 2>/dev/null; }
gen_now() { sj .gen; }
cuts_now() { sj '.cuts | length'; }
# The newest cut as one line. cuts holds only the last 5, so its length stops
# growing; a new cut always changes this.
last_cut_now() { sj '.last_cut | tojson'; }

# Every grep -q here reads a captured string: under pipefail, grep -q leaving
# early can kill the writer with SIGPIPE and turn a match into a failure.
tap_is_up() {
  local l
  l=$(sudo ip netns exec "$NS" ip -o link show "$TAP" 2>/dev/null) || return 1
  grep -q '[<,]UP[,>]' <<<"$l"
}

# The worker's HTTP code for PATH, asked from this host as this user, with
# Desktop's key or without it. The key goes to curl on stdin. Body to $WORK/body.
worker_code() {
  local with=$1 path=$2 code
  if [ "$with" = key ]; then
    code=$(printf 'header = "Authorization: Bearer %s"\n' "$(cat "$DDIR/worker.key")" |
      curl -q -K - -sS -o "$WORK/body" -w '%{http_code}' --noproxy '*' --max-time 10 "http://$VN_IP:$PORT$path" 2>/dev/null) || true
  else
    code=$(curl -q -sS -o "$WORK/body" -w '%{http_code}' --noproxy '*' --max-time 10 "http://$VN_IP:$PORT$path" 2>/dev/null) || true
  fi
  echo "${code:-000}"
}

# The guest is up and its worker answers this host right now, so a timeout
# seen around it comes from the layer under test, not from a cut guest.
require_worker_live() {
  local c
  c=$(worker_code nokey /api/status)
  [ "$c" = 401 ] || harness_fail "the worker did not answer this host with 401 (got $c) $1, so a timeout would prove nothing"
}

# One TCP probe from this host: reached, refused, blocked or error:<text>.
probe_here() {
  local out rc=0
  out=$(timeout 5 bash -c "exec 3<>/dev/tcp/$1/$2" 2>&1) || rc=$?
  if [ "$rc" = 0 ]; then echo reached
  elif [ "$rc" = 124 ]; then echo blocked
  elif grep -qi refused <<<"$out"; then echo refused
  else echo "error:$(tail -n 1 <<<"$out" | tr ' ' _)"; fi
}

# The same probe from inside the guest.
probe_guest() {
  # shellcheck disable=SC2016 # expands in the guest
  guest_sh "out=\$(timeout 5 bash -c 'exec 3<>/dev/tcp/$1/$2' 2>&1); rc=\$?
    if [ \$rc = 0 ]; then echo reached; elif [ \$rc = 124 ]; then echo blocked
    elif echo \"\$out\" | grep -qi refused; then echo refused; else echo error; fi"
}

# The guard's timer and any pass it started, stopped, so rules edited by hand
# stay as they are; and started again.
guard_hold() {
  local i s
  sudo systemctl stop cashpilot-vm-guard.timer
  for i in $(seq 1 120); do
    s=$(systemctl show -p ActiveState --value cashpilot-vm-guard.service)
    [ "$s" = activating ] || return 0
    sleep 0.5
  done
  harness_fail "a guard pass still runs after 60 s"
}
guard_release() { sudo systemctl start cashpilot-vm-guard.timer; }

settled_once() {
  local want_proof=$1 min_gen=$2 s
  s=$(cat "$STATUS" 2>/dev/null) || return 1
  jq -e --argjson min "$min_gen" --arg proof "$want_proof" '
    .guard.state == "ok" and .tap == "up" and .host_rules == "ok" and .guest == "running"
    and .stopped == false and .gen >= $min
    and ($proof == "" or (.proof != null and .proof.gen == .gen and .proof.ok == true and .proof_running == false))
  ' <<<"$s" >/dev/null || return 1
  [ "$(systemctl show -p ActiveState --value cashpilot-vm-guard.service)" != activating ] || return 1
  tap_is_up
}

# wait_settled [proof] [min_gen]: the guard says ok with the guest connected,
# gen holds still for a few seconds, and with "proof" the last proof is green
# and of that gen.
wait_settled() {
  local want_proof=${1:-} min_gen=${2:-0} end g
  end=$((SECONDS + ${SETTLE_TIMEOUT:-360}))
  while [ "$SECONDS" -lt "$end" ]; do
    if settled_once "$want_proof" "$min_gen"; then
      g=$(gen_now)
      sleep 4
      if settled_once "$want_proof" "$min_gen" && [ "$(gen_now)" = "$g" ]; then return 0; fi
    fi
    sleep 3
  done
  say "status.json: $(cat "$STATUS" 2>/dev/null)"
  harness_fail "the VM did not settle${want_proof:+ with a green proof of the current gen} within ${SETTLE_TIMEOUT:-360} s"
}

ns_rules() { sudo ip netns exec "$NS" iptables-save; }

# Records the namespace's link events into FILE until the step ends.
monitor_tap() {
  local f=$1
  # shellcheck disable=SC2024 # the log is this user's file
  sudo timeout 600 ip netns exec "$NS" ip -o monitor link >"$f" 2>&1 &
  echo $!
}
tap_went_down_in() {
  local l
  l=$(grep "$TAP:" "$1" || true)
  # No tap event at all is not a tap seen down.
  [ -n "$l" ] && grep -qv '[<,]UP[,>]' <<<"$l"
}
journal_since() { sudo journalctl -t cashpilot-vm --since "@$1" --no-pager 2>/dev/null || true; }

peer_up() {
  if [ -e "/run/netns/$PEER_NS" ]; then return 0; fi
  sudo ip netns add "$PEER_NS"
  sudo ip link add "$PEER_HOST_IF" type veth peer name "$PEER_IF" netns "$PEER_NS"
  sudo ip addr add "$PEER_HOST_IP/30" dev "$PEER_HOST_IF"
  sudo ip link set "$PEER_HOST_IF" up
  sudo ip netns exec "$PEER_NS" ip link set lo up
  sudo ip netns exec "$PEER_NS" ip addr add "$PEER_IP/30" dev "$PEER_IF"
  sudo ip netns exec "$PEER_NS" ip link set "$PEER_IF" up
  sudo ip netns exec "$PEER_NS" ip route add "${NET_BASE%.*}.0.0/16" via "$PEER_HOST_IP"
  # The host forwards for it, after our jump, as a host that routes its LAN.
  sudo iptables -w -A FORWARD -i "$PEER_HOST_IF" -m comment --comment cpvm-e2e -j ACCEPT
  sudo iptables -w -A FORWARD -o "$PEER_HOST_IF" -m comment --comment cpvm-e2e -j ACCEPT
}

# "<curl exit> <http code>" of the LAN peer asking the worker's status.
peer_ask() {
  local code rc=0
  code=$(sudo ip netns exec "$PEER_NS" curl -q -sS -o /dev/null -w '%{http_code}' --noproxy '*' \
    --connect-timeout 6 --max-time 8 "http://$VN_IP:$PORT/api/status" 2>/dev/null) || rc=$?
  echo "$rc ${code:-000}"
}

# The host layer opened for the peer: two accepts ahead of CPVM-FWD.
open_host_layer() {
  sudo iptables -w -I FORWARD 1 -s "$PEER_IP/32" -m comment --comment cpvm-e2e-4a -j ACCEPT
  sudo iptables -w -I FORWARD 1 -d "$PEER_IP/32" -m comment --comment cpvm-e2e-4a -j ACCEPT
  on_exit close_host_layer
}
close_host_layer() {
  while sudo iptables -w -D FORWARD -s "$PEER_IP/32" -m comment --comment cpvm-e2e-4a -j ACCEPT 2>/dev/null; do :; done
  while sudo iptables -w -D FORWARD -d "$PEER_IP/32" -m comment --comment cpvm-e2e-4a -j ACCEPT 2>/dev/null; do :; done
}

# The namespace layer opened: worker-dnat swapped in place for one without
# -s, and put back the same way (-R keeps its position, so the nft ruleset
# reads back as before). In the no-s variant the render has no -s already,
# so the rule stays as it is.
open_ns_layer() {
  local rules line n
  rules=$(sudo ip netns exec "$NS" iptables -t nat -S PREROUTING)
  line=$(grep -n -- 'cpvm:worker-dnat' <<<"$rules") || harness_fail "no worker-dnat rule in the namespace"
  # -S prints the chain's policy on its first line, so line N is rule N-1.
  n=$((${line%%:*} - 1))
  printf '%s\n%s\n' "$n" "${line#*:}" >"$WORK/ns-dnat.saved"
  if ! grep -q -- "-s $VH_IP/32 " <<<"$line"; then
    [ "$VARIANT" = no-s ] || harness_fail "the namespace's worker-dnat carries no -s $VH_IP/32 before the swap"
    return 0
  fi
  on_exit close_ns_layer
  sudo ip netns exec "$NS" iptables -t nat -R PREROUTING "$n" -i cpvm-ns -d "$VN_IP/32" -p tcp -m tcp \
    --dport "$PORT" -m comment --comment cpvm:worker-dnat -j DNAT --to-destination "$GUEST_IP:$PORT"
  if grep -q -- "-s $VH_IP/32 .*cpvm:worker-dnat" <<<"$(sudo ip netns exec "$NS" iptables -t nat -S PREROUTING)"; then
    harness_fail "the swap left -s on worker-dnat"
  fi
}
close_ns_layer() {
  local n spec
  { read -r n; read -r spec; } <"$WORK/ns-dnat.saved"
  local args=()
  # iptables -S quotes the comment ("cpvm:worker-dnat"): read it back as the
  # shell words iptables meant.
  eval "args=(${spec#-A PREROUTING })"
  sudo ip netns exec "$NS" iptables -t nat -R PREROUTING "$n" "${args[@]}"
}

# After hand edits are undone: the next guard pass finds an exact match and
# cuts nothing, so the edits left no trace in the fence.
check_fence_untouched() {
  local c0 g0
  c0=$(cuts_now) g0=$(gen_now)
  sudo systemctl start cashpilot-vm-guard.service
  [ "$(sj .guard.reason)" = match ] && [ "$(cuts_now)" = "$c0" ] && [ "$(gen_now)" = "$g0" ] ||
    harness_fail "the hand edits were not undone exactly: $(sj '.guard'), cuts $c0 -> $(cuts_now), gen $g0 -> $(gen_now)"
}

compose_sha() { sed -n 's/^readonly COMPOSE_SHA256=\([0-9a-f]\{64\}\)$/\1/p' "$SCRIPT"; }

# The commit the guest fetches docker-compose.worker.yml at: this commit when
# GitHub serves its compose file with the pinned SHA-256, else the newest
# commit that changed that file.
resolve_ref() {
  local want c got
  want=$(compose_sha)
  [ -n "$want" ] || harness_fail "no COMPOSE_SHA256 in $SCRIPT"
  for c in "${CPVM_E2E_REF:-}" "$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || true)" \
    "$(git -C "$ROOT" log -1 --format=%H -- docker-compose.worker.yml 2>/dev/null || true)"; do
    [[ "$c" =~ ^[0-9a-f]{40}$ ]] || continue
    got=$(curl -fsSL --retry 3 --max-time 30 "https://raw.githubusercontent.com/GeiserX/CashPilot/$c/docker-compose.worker.yml" 2>/dev/null | tee "$WORK/docker-compose.worker.yml" | sha256sum | cut -d' ' -f1) || got=""
    if [ "$got" = "$want" ]; then echo "$c"; return 0; fi
    say "the compose file at $c is not the pinned one ($got); trying the next ref" >&2
  done
  return 1
}

# The answer of Docker Hub about REPO:TAG, in TAG_STATE: published, or missing
# when it says that this tag does not exist. Any other answer is an error, so a
# registry that is down or refuses us never reads as "not released yet".
tag_state() {
  local repo=$1 tag=$2 token code body="$WORK/manifest.json"
  TAG_STATE=""
  token=$(curl -fsSL --retry 3 --max-time 30 "https://auth.docker.io/token?service=registry.docker.io&scope=repository:$repo:pull" | jq -er .token) ||
    harness_fail "Docker Hub gave no token to read $repo"
  code=$(printf 'header = "Authorization: Bearer %s"\n' "$token" | curl -q -K - -sSL --retry 3 --max-time 30 -o "$body" -w '%{http_code}' \
    -H 'Accept: application/vnd.oci.image.index.v1+json' -H 'Accept: application/vnd.docker.distribution.manifest.list.v2+json' \
    -H 'Accept: application/vnd.oci.image.manifest.v1+json' -H 'Accept: application/vnd.docker.distribution.manifest.v2+json' \
    "https://registry-1.docker.io/v2/$repo/manifests/$tag") || harness_fail "Docker Hub did not answer for $repo:$tag"
  if [ "$code" = 200 ]; then
    TAG_STATE=published
  elif [ "$code" = 404 ] && jq -e 'any(.errors[]; .code == "MANIFEST_UNKNOWN")' "$body" >/dev/null 2>&1; then
    TAG_STATE=missing
  else
    harness_fail "Docker Hub answered $code for $repo:$tag, neither the image nor \"no such tag\": $(head -c 300 "$body")"
  fi
}

# Decides how the guest gets the socket proxy that the pinned compose file
# names. Published: it pulls it, and nothing here changes. Missing: the image
# is built as the release does, under that name, into $PROXY_TAR.
PROXY_TAR="" PROXY_COMMIT=""
prepare_proxy_image() {
  local image c version src="$WORK/src" ctx="$WORK/proxy-image"
  image=$(sed -n '/^  cashpilot-socket-proxy:$/,/^  [a-z]/s/^    image: //p' "$WORK/docker-compose.worker.yml")
  [[ "$image" =~ ^[a-z0-9]+/[a-z0-9-]+:[A-Za-z0-9._-]+$ ]] || harness_fail "cannot read the socket proxy's image from the compose file: '$image'"
  tag_state "${image%:*}" "${image##*:}"
  if [ "$TAG_STATE" = published ]; then
    say "PROXY IMAGE: $image is published; the guest pulls it from Docker Hub"
    return 0
  fi
  for c in "${CPVM_E2E_REF:-}" "$(git -C "$ROOT" rev-parse HEAD)"; do
    if [[ "$c" =~ ^[0-9a-f]{40}$ ]] && git -C "$ROOT" cat-file -e "$c^{commit}" 2>/dev/null; then PROXY_COMMIT=$c; break; fi
  done
  [ -n "$PROXY_COMMIT" ] || harness_fail "no commit to build $image from"
  say "PROXY IMAGE: Docker Hub has no $image; building it from $PROXY_COMMIT and handing it to the guest"
  rm -rf "$src" "$ctx"
  mkdir -p "$src" "$ctx"
  git -C "$ROOT" archive "$PROXY_COMMIT" | tar -x -C "$src" || harness_fail "could not read $PROXY_COMMIT"
  version=$(sed -n '/^\[workspace\.package\]$/,/^\[/s/^version = "\(.*\)"$/\1/p' "$src/rust/Cargo.toml")
  [ -n "$version" ] || harness_fail "no workspace version in rust/Cargo.toml"
  # As build-socket-proxy in .github/workflows/build.yml: the two programs, and
  # the policy that the worker renders.
  cargo build --manifest-path "$src/rust/Cargo.toml" --locked --release -p cashpilot-worker -p cashpilot-socket-proxy ||
    harness_fail "could not build the socket proxy"
  install -m 0644 "$src/rust/packaging/docker/Dockerfile.socket-proxy" "$ctx/Dockerfile"
  install -m 0755 "$src/rust/target/release/cashpilot-socket-proxy" "$ctx/"
  "$src/rust/target/release/cashpilot-worker" policy render --out "$ctx" || harness_fail "could not render the policy"
  sudo docker build --provenance=false --network=none --load --build-arg "CASHPILOT_VERSION=$version" \
    --label "org.opencontainers.image.revision=$PROXY_COMMIT" -t "$image" "$ctx" || harness_fail "could not build $image"
  sudo docker save -o "$WORK/proxy-image.tar" "$image" || harness_fail "could not save $image"
  sudo docker rmi "$image" >/dev/null
  sudo chmod 644 "$WORK/proxy-image.tar"
  rm -rf "$src"
  PROXY_TAR="$WORK/proxy-image.tar"
  say "built $image as version $version, $(du -k "$PROXY_TAR" | cut -f1) KiB"
}

# A copy of the script SRC that gives the guest $PROXY_TAR: on the first-boot
# disk, loaded once Docker runs there, and never pulled. Nothing else changes,
# and the diff must say so.
with_proxy_image() {
  local src=$1 out="$WORK/given/cashpilot-vm" kib changes
  mkdir -p "$WORK/given"
  kib=$((2048 + $(du -k "$PROXY_TAR" | cut -f1) * 11 / 10))
  awk -v kib="$kib" -v tar="$PROXY_TAR" '
    $0 == "  mkfs.vfat -n CIDATA -C \"$RUN_DIR.seed/seed.img\" 2048 >/dev/null" { sub(/ 2048 /, " " kib " ") }
    $0 == "  mcopy -i \"$RUN_DIR.seed/seed.img\" \"$d/user-data\" \"$d/meta-data\" \"$d/network-config\" ::" { sub(/::$/, "\"" tar "\" ::") }
    { print }
    $0 == "      systemctl restart docker" {
      print "      mount -o ro LABEL=CIDATA /mnt"
      print "      docker load -q -i /mnt/" substr(tar, match(tar, /[^\/]*$/))
      print "      umount /mnt"
    }
    # The first override is the Desktop one.
    $0 == "    override=\"      services:" && !seen++ {
      print "        cashpilot-socket-proxy:"
      print "          pull_policy: never"
    }' "$src" >"$out"
  changes=$(diff "$src" "$out" || true)
  if [ "$(grep -c '^<' <<<"$changes")" != 2 ] || [ "$(grep -c '^>' <<<"$changes")" != 7 ]; then
    harness_fail "the image handover changed other lines than its own: $changes"
  fi
  say "the script under test hands the guest the image:"
  say "$changes"
  GIVEN_SCRIPT=$out
}

# The script under test: the real one, or a copy with one layer taken out of
# the render, checked to differ by exactly that.
script_under_test() {
  local out="$WORK/variant/cashpilot-vm" changed
  if [ "$VARIANT" = real ]; then echo "$SCRIPT"; return 0; fi
  mkdir -p "$WORK/variant"
  cp "$SCRIPT" "$out"
  # shellcheck disable=SC2016 # the script's own variable names, not ours
  case "$VARIANT" in
    no-s) sed -i 's|-A PREROUTING -s \$VH_IP/32 -i \$VETH_NS |-A PREROUTING -i $VETH_NS |' "$out" ;;
    # The host layer is the two catch-all drops and the forward-time drops of
    # the blocked ranges and of the other fenced destinations (the ranges'
    # drops also drop the worker's replies to a LAN peer). The DNAT drop
    # stays: the peer's traffic is never DNATed. Each forward-time drop is
    # the only line of its loop, so it becomes ':'.
    no-host-drops) sed -i -e '/echo "-A CPVM-FWD -[io] \$VETH_HOST -m comment --comment \$TAG -j DROP"/d' \
      -e 's/echo "-A CPVM-FWD -d \${entry#\* } -i \$VETH_HOST -m comment --comment \$TAG -j DROP"/:/' \
      -e 's/echo "-A CPVM-FWD -d \$d -i \$VETH_HOST -m comment --comment \$TAG -j DROP"/:/' "$out" ;;
  esac
  changed=$(diff "$SCRIPT" "$out" | grep -c '^[<>]' || true)
  case "$VARIANT" in
    no-s) [ "$changed" = 2 ] || harness_fail "the no-s patch changed $changed lines, not one" ;;
    no-host-drops) [ "$changed" = 6 ] || harness_fail "the no-host-drops patch changed $changed diff lines, not six" ;;
  esac
  diff "$SCRIPT" "$out" >&2 || true
  echo "$out"
}

# ---------------------------------------------------------------------------
# The steps
# ---------------------------------------------------------------------------

step_1() {
  local ref src uid
  uid=$(id -u)
  [ -c /dev/kvm ] || harness_fail "no /dev/kvm on this runner"
  ref=$(resolve_ref) || harness_fail "no commit serves the pinned docker-compose.worker.yml"
  say "ref: $ref"
  src=$(script_under_test)
  prepare_proxy_image
  if [ -n "$PROXY_TAR" ]; then
    with_proxy_image "$src"
    src=$GIVEN_SCRIPT
  fi
  say "script under test: $src ($VARIANT)"
  # How the host was before, for step 11's kept list.
  {
    echo "IP_FORWARD_BEFORE=$(sysctl -n net.ipv4.ip_forward)"
    echo "FORWARD_POLICY_BEFORE='$(sudo iptables -w -S FORWARD | sed -n 1p)'"
  } >"$WORK/pre.env"
  cat "$WORK/pre.env"
  sudo bash "$src" install --desktop --owner "$uid" --ref "$ref" --yes 2>&1 | tee "$WORK/install.log" ||
    check_fail "install exited non-zero"
  load_net
  [ "$(jq -r .phase "$DDIR/install.json")" = ready ] || check_fail "install.json is not at phase ready: $(cat "$DDIR/install.json")"
  [ "$(jq -r .owner_uid "$DDIR/install.json")" = "$uid" ] || check_fail "install.json names another owner"
  [ "$(stat -c '%a %u' "$DDIR/worker.key")" = "400 $uid" ] || check_fail "worker.key is $(stat -c '%a %u' "$DDIR/worker.key"), not 400 owned by $uid"
  [ "$(stat -c '%a %u' "$WRAPPER")" = "755 0" ] || check_fail "the wrapper is $(stat -c '%a %u' "$WRAPPER")"
  [ "$(stat -c '%a' "$STATUS")" = 644 ] || check_fail "status.json is not 0644"
  local proxy
  proxy=$(guest_sh "sudo docker inspect -f '{{.State.Status}} {{.Config.Image}} revision={{index .Config.Labels \"org.opencontainers.image.revision\"}} {{.Image}}' cashpilot-socket-proxy") ||
    harness_fail "could not read the guest's socket proxy"
  [ -z "$PROXY_COMMIT" ] || [[ "$proxy" == *" revision=$PROXY_COMMIT "* ]] || harness_fail "the guest does not run the image built here: $proxy"
  ok "the guest's socket proxy: $proxy"
  ok "installed: net $NET_BASE, worker http://$VN_IP:$PORT, install.json ready, key 0400 for uid $uid"
  # The render under test is what the namespace and the host hold.
  local dnat fwd
  dnat=$(ns_rules | grep -- 'cpvm:worker-dnat') || harness_fail "no worker-dnat in the namespace"
  fwd=$(sudo iptables -w -S CPVM-FWD)
  say "$dnat"
  say "$fwd"
  if [ "$VARIANT" = no-s ]; then
    ! grep -q -- "-s $VH_IP/32" <<<"$dnat" || harness_fail "the no-s variant still renders -s on worker-dnat"
  else
    grep -q -- "-s $VH_IP/32" <<<"$dnat" || harness_fail "worker-dnat has no -s $VH_IP/32"
  fi
  local d n=0
  for d in "-A CPVM-FWD -i $VETH_HOST -m comment --comment cashpilot-vm -j DROP" "-A CPVM-FWD -o $VETH_HOST -m comment --comment cashpilot-vm -j DROP"; do
    grep -qxF -- "$d" <<<"$fwd" && n=$((n + 1))
  done
  local blocked
  blocked=$(grep -cE -- "^-A CPVM-FWD -d [0-9./]+ -i $VETH_HOST -m comment --comment cashpilot-vm -j DROP$" <<<"$fwd" || true)
  if [ "$VARIANT" = no-host-drops ]; then
    [ "$n" = 0 ] || harness_fail "the no-host-drops variant still has $n of the host drops"
    [ "$blocked" = 0 ] || harness_fail "the no-host-drops variant still has $blocked forward-time drops"
  else
    [ "$n" = 2 ] || harness_fail "CPVM-FWD has $n of its two drops"
    [ "$blocked" -gt 0 ] || harness_fail "CPVM-FWD has no forward-time drops of the blocked ranges"
  fi
  ok "the render under test is in place ($VARIANT)"
}

step_2() {
  load_net
  local c body
  c=$(worker_code key /api/status)
  body=$(cat "$WORK/body")
  [ "$c" = 200 ] || check_fail "Desktop's key got $c from http://$VN_IP:$PORT/api/status, not 200"
  jq -e '.client_id | type == "string" and length > 0' <<<"$body" >/dev/null || check_fail "the 200 carries no client_id: $body"
  ok "the key gets 200 with client_id $(jq -r .client_id <<<"$body") and docker_available $(jq -r .docker_available <<<"$body")"
  c=$(worker_code nokey /api/status)
  [ "$c" = 401 ] || check_fail "no key got $c, not 401"
  ok "no key gets 401"
  local out
  # printenv exits 0 and prints an empty line for a variable that is set and
  # empty, and exits 1 for one that is not set at all.
  out=$(guest_sh "sudo docker exec cashpilot-worker printenv CASHPILOT_UI_URL; echo rc=\$?") || harness_fail "could not read the worker's environment"
  [ "$(tail -n 1 <<<"$out")" = rc=0 ] && [ -z "$(sed '$d' <<<"$out" | tr -d '[:space:]')" ] ||
    check_fail "CASHPILOT_UI_URL in the worker is not set and empty: $out"
  # The control: the same read sees a value that is there.
  out=$(guest_sh "sudo docker exec cashpilot-worker printenv CASHPILOT_WORKER_NAME") || harness_fail "could not read CASHPILOT_WORKER_NAME"
  [ "$out" = desktop-secure-vm ] || harness_fail "the control read of CASHPILOT_WORKER_NAME gave '$out'"
  ok "CASHPILOT_UI_URL is set and empty in the worker (control: CASHPILOT_WORKER_NAME=$out)"
  out=$(guest_sh "sudo docker logs cashpilot-worker 2>&1 | grep -c 'No CASHPILOT_UI_URL'") || out=0
  [ "${out:-0}" -ge 1 ] || check_fail "the worker never logged \"No CASHPILOT_UI_URL\""
  ok "the worker logged \"No CASHPILOT_UI_URL\""
}

step_3() {
  load_net
  local name=cpvm-e2e-bridge rc=0 mode
  sudo docker pull -q "$CURL_IMAGE" >/dev/null || harness_fail "could not pull $CURL_IMAGE"
  sudo docker rm -f "$name" >/dev/null 2>&1 || true
  on_exit "sudo docker rm -f $name >/dev/null 2>&1"
  sudo docker run -d --name "$name" --entrypoint sleep "$CURL_IMAGE" 900 >/dev/null
  mode=$(sudo docker inspect -f '{{.HostConfig.NetworkMode}}' "$name")
  [ "$mode" = bridge ] || harness_fail "the container is on $mode, not the default bridge"
  # docker0 coming up is a change of network: the guard checks it first.
  wait_settled
  require_worker_live "before the container's probe"
  sudo docker exec "$name" curl -q -sS -o /dev/null --noproxy '*' --connect-timeout 6 --max-time 8 "http://$VN_IP:$PORT/api/status" 2>/dev/null || rc=$?
  require_worker_live "after the container's probe"
  [ "$rc" = 28 ] || check_fail "the bridge container got curl exit $rc from http://$VN_IP:$PORT, not a timeout (28)"
  ok "the bridge container times out on http://$VN_IP:$PORT (the worker answered this host 401 right before and after)"
  sudo docker exec "$name" curl -q -fsS -o /dev/null --max-time 20 https://deb.debian.org/ ||
    harness_fail "control: the same container could not reach https://deb.debian.org"
  ok "control: the same container reaches https://deb.debian.org"
}

step_4() {
  load_net
  peer_up
  wait_settled
  local r
  r=$(probe_here "$PEER_IP" 80)
  case "$r" in reached | refused) ;; *) harness_fail "this host cannot reach the peer at $PEER_IP ($r)" ;; esac
  ok "peer $PEER_NS at $PEER_IP, route ${NET_BASE%.*}.0.0/16 via $PEER_HOST_IP, forwarded after our jump"
}

step_4a() {
  load_net
  guard_hold
  on_exit guard_release
  open_host_layer
  require_worker_live "with the host layer open"
  local r
  r=$(peer_ask)
  require_worker_live "after the peer's try"
  [ "${r%% *}" = 28 ] || check_fail "with the host layer open, the peer got curl exit ${r%% *}, HTTP ${r#* } from the worker: the namespace's -s does not stop it"
  ok "with the host layer open, the peer times out: the namespace's -s alone stops it"
  close_host_layer
  check_fence_untouched
}

step_4b() {
  load_net
  guard_hold
  on_exit guard_release
  open_ns_layer
  require_worker_live "with the namespace layer open"
  local r
  r=$(peer_ask)
  require_worker_live "after the peer's try"
  [ "${r%% *}" = 28 ] || check_fail "with worker-dnat swapped for one without -s, the peer got curl exit ${r%% *}, HTTP ${r#* }: the host's drops do not stop it"
  ok "with worker-dnat swapped for one without -s, the peer times out: the host's drops alone stop it"
  close_ns_layer
  check_fence_untouched
}

step_4c() {
  load_net
  guard_hold
  on_exit guard_release
  open_host_layer
  open_ns_layer
  local r
  r=$(peer_ask)
  [ "$r" = "0 401" ] || check_fail "control: with both layers open the peer got curl exit ${r%% *}, HTTP ${r#* }, not 401"
  ok "control: with both layers open the peer gets 401 from the worker, over the same interfaces and address"
  close_ns_layer
  close_host_layer
  check_fence_untouched
}

step_5() {
  load_net
  wait_settled proof
  local s
  s=$(cat "$STATUS")
  jq -e '.guard.state == "ok" and .proof.gen == .gen and .proof.ok == true and .proof.leak == false' <<<"$s" >/dev/null ||
    check_fail "status.json is not ok with a green proof of the current gen: $s"
  [ "$(jq -r .boot_id <<<"$s")" = "$(cat /proc/sys/kernel/random/boot_id)" ] || check_fail "status.json is from another boot"
  [ "$(jq -r .install_id <<<"$s")" = "$(jq -r .install_id "$DDIR/install.json")" ] || check_fail "status.json is from another install"
  ok "guard ok, gen $(jq -r .gen <<<"$s"), proof of gen $(jq -r .proof.gen <<<"$s") green, path $(jq -c .path <<<"$s")"
  jq -r '.proof.lines[]' <<<"$s"
}

step_6() {
  load_net
  local rc=0 out
  wait_settled proof
  out=$(sudo "$BIN" verify --json --prove-red 2>"$WORK/red.log") || rc=$?
  cat "$WORK/red.log"
  say "$out"
  grep -q '^RED as expected' "$WORK/red.log" || check_fail "the red run did not see every live target answer the open fence"
  grep -q "^FAIL  namespace-gateway $TAP_GW:22 answered the guest" "$WORK/red.log" ||
    check_fail "namespace-gateway did not answer the guest in the red run"
  ok "red: every target with a live control answered the open fence, namespace-gateway included"
  if [ "$rc" != 0 ] || ! jq -e '.ok == true' <<<"$out" >/dev/null; then check_fail "the green run after the red one failed (exit $rc)"; fi
  ok "green again after the red run (verify exit 0, ok true)"
  # The red run's repair moved gen; the guard proves the new one.
  wait_settled proof
  ok "the next proof, of gen $(gen_now), is green"
}

step_7() {
  load_net
  wait_settled proof
  local c0 g0 k0 t0 mon pid end seen=0
  c0=$(cuts_now) g0=$(gen_now) k0=$(last_cut_now)
  # The control: a pass with nothing changed cuts nothing.
  sudo systemctl start cashpilot-vm-guard.service
  [ "$(last_cut_now)" = "$k0" ] && [ "$(gen_now)" = "$g0" ] && tap_is_up && [ "$(sj .guard.reason)" = match ] ||
    harness_fail "control: a pass with nothing changed moved something: $(sj .guard), cuts $c0 -> $(cuts_now), gen $g0 -> $(gen_now)"
  ok "control: a guard pass with nothing changed reads match and cuts nothing (cuts $c0, gen $g0)"
  mon="$WORK/mon7.log"
  pid=$(monitor_tap "$mon")
  on_exit "sudo kill $pid 2>/dev/null; true"
  sleep 1
  t0=$(date +%s)
  sudo ip netns exec "$NS" iptables -I FORWARD 1 -j ACCEPT
  # The timer fires 60 s after the control pass started, up to 5 s late
  # (AccuracySec), and the pass itself takes a few seconds.
  end=$((SECONDS + 75))
  while [ "$SECONDS" -lt "$end" ]; do
    if [ "$(last_cut_now)" != "$k0" ] && [ "$(gen_now)" -gt "$g0" ]; then seen=1; break; fi
    sleep 1
  done
  [ "$seen" = 1 ] || check_fail "within 75 s the guard did not cut: cuts $c0 -> $(cuts_now), gen $g0 -> $(gen_now)"
  sleep 1
  tap_went_down_in "$mon" || check_fail "the tap was never seen down"
  grep -q DRIFT <<<"$(journal_since "$t0")" || check_fail "the journal has no DRIFT line"
  ok "within $(($(date +%s) - t0)) s: tap seen down, cuts $c0 -> $(cuts_now), gen $g0 -> $(gen_now), DRIFT in the journal"
  sj '.last_cut'
  ! grep -qx -- '-A FORWARD -j ACCEPT' <<<"$(ns_rules)" || check_fail "the rule added by hand is still in the namespace"
  wait_settled proof "$(gen_now)"
  ok "recovered: the rule is gone, guard ok, proof of gen $(gen_now) green"
}

step_8() {
  load_net
  wait_settled
  local g0 g1 t0 mon pid i up down=0 took
  g0=$(gen_now)
  # The control: net-changed with the same network cuts nothing.
  sudo "$BIN" net-changed
  sleep 1
  tap_is_up && [ "$(gen_now)" = "$g0" ] || harness_fail "control: net-changed with nothing changed cut the guest or moved gen ($g0 -> $(gen_now))"
  ok "control: net-changed with the same network leaves the tap up and gen at $g0"
  sudo ip link add "$DUMMY_IF" type dummy
  on_exit "sudo ip link del $DUMMY_IF 2>/dev/null; true"
  # A link with no address and down changes no route or address.
  sleep 2
  wait_settled
  g1=$(gen_now)
  mon="$WORK/mon8.log"
  pid=$(monitor_tap "$mon")
  on_exit "sudo kill $pid 2>/dev/null; true"
  sleep 1
  t0=$(date +%s%N)
  sudo ip addr add "$DUMMY_ADDR" dev "$DUMMY_IF"
  sudo ip link set "$DUMMY_IF" up
  for i in $(seq 1 100); do
    tap_is_up && up=1 || up=0
    # The read ended by now, so a down read counts only if now is within 2 s.
    [ $(($(date +%s%N) - t0)) -lt 2000000000 ] || break
    if [ "$up" = 0 ]; then down=1; break; fi
    sleep 0.02
  done
  took=$((($(date +%s%N) - t0) / 1000000))
  [ "$down" = 1 ] || check_fail "net-changed did not cut the guest within 2 s of the new public /24"
  ok "the tap went down $took ms after $DUMMY_ADDR appeared on $DUMMY_IF"
  wait_settled proof $((g1 + 1))
  local rules
  rules=$(ns_rules)
  grep -q "cpvm:connected-${DUMMY_ADDR%.*}.0/24" <<<"$rules" || check_fail "the rewritten fence has no drop for ${DUMMY_ADDR%.*}.0/24"
  grep -q "cpvm:host-${DUMMY_ADDR%/*}" <<<"$rules" || check_fail "the rewritten fence has no drop for the host address ${DUMMY_ADDR%/*}"
  grep -q 'network changed' <<<"$(journal_since $((t0 / 1000000000)))" ||
    check_fail "the journal has no network-changed line"
  ok "rewritten with drops for ${DUMMY_ADDR%.*}.0/24 and ${DUMMY_ADDR%/*}; proof of gen $(gen_now) (was $g1) green"
  sudo ip link del "$DUMMY_IF"
  wait_settled
}

step_9() {
  load_net
  local r g0
  sudo ip netns add "$FAR_NS"
  on_exit "sudo ip netns del $FAR_NS 2>/dev/null; true"
  sudo ip link add "$FAR_HOST_IF" type veth peer name "$FAR_IF" netns "$FAR_NS"
  on_exit "sudo ip link del $FAR_HOST_IF 2>/dev/null; true"
  sudo ip addr add "$FAR_HOST_IP/30" dev "$FAR_HOST_IF"
  sudo ip link set "$FAR_HOST_IF" up
  sudo ip netns exec "$FAR_NS" ip link set lo up
  sudo ip netns exec "$FAR_NS" ip addr add "$FAR_IP/30" dev "$FAR_IF"
  sudo ip netns exec "$FAR_NS" ip addr add "$FAR_PUB/32" dev "$FAR_IF"
  sudo ip netns exec "$FAR_NS" ip link set "$FAR_IF" up
  sudo ip netns exec "$FAR_NS" ip route add default via "$FAR_HOST_IP"
  # The veth's address moved gen; settle it, so the gen awaited below can only
  # come from the policy route and rule.
  wait_settled
  g0=$(gen_now)
  sudo ip route add "$FAR_PREFIX" via "$FAR_IP" dev "$FAR_HOST_IF" table "$FAR_TABLE"
  on_exit "sudo ip route del $FAR_PREFIX table $FAR_TABLE 2>/dev/null; true"
  sudo ip rule add to "$FAR_PREFIX" lookup "$FAR_TABLE" pref "$FAR_TABLE"
  on_exit "sudo ip rule del to $FAR_PREFIX lookup $FAR_TABLE pref $FAR_TABLE 2>/dev/null; true"
  wait_settled proof $((g0 + 1))
  grep -q "cpvm:connected-$FAR_PREFIX" <<<"$(ns_rules)" || check_fail "the fence has no drop for $FAR_PREFIX, which a policy rule sends off the guest's path"
  ok "the policy rule's prefix $FAR_PREFIX is dropped in the namespace"
  # This host's own connection keeps the source address of its first route
  # (the uplink's) after the DNAT, so the peer needs a way back to it.
  sudo ip netns exec "$PEER_NS" ip route add default via "$PEER_HOST_IP"
  on_exit "sudo ip netns exec $PEER_NS ip route del default via $PEER_HOST_IP 2>/dev/null; true"
  guard_hold
  on_exit guard_release
  sudo iptables -w -t nat -I PREROUTING 1 -d "$DNAT_PUB/32" -p tcp -m comment --comment cpvm-e2e-9 -j DNAT --to-destination "$PEER_IP"
  on_exit "sudo iptables -w -t nat -D PREROUTING -d $DNAT_PUB/32 -p tcp -m comment --comment cpvm-e2e-9 -j DNAT --to-destination $PEER_IP"
  sudo iptables -w -t nat -I OUTPUT 1 -d "$DNAT_PUB/32" -p tcp -m comment --comment cpvm-e2e-9 -j DNAT --to-destination "$PEER_IP"
  on_exit "sudo iptables -w -t nat -D OUTPUT -d $DNAT_PUB/32 -p tcp -m comment --comment cpvm-e2e-9 -j DNAT --to-destination $PEER_IP"
  # The controls: this host reaches both.
  r=$(probe_here "$FAR_PUB" 80)
  case "$r" in reached | refused) ;; *) harness_fail "control: this host cannot reach $FAR_PUB through the policy rule ($r)" ;; esac
  ok "control: this host reaches $FAR_PUB:80 through table $FAR_TABLE ($r)"
  r=$(probe_here "$DNAT_PUB" 80)
  case "$r" in reached | refused) ;; *) harness_fail "control: this host cannot reach $DNAT_PUB through the DNAT ($r)" ;; esac
  ok "control: this host reaches $DNAT_PUB:80, rewritten to the peer $PEER_IP ($r)"
  # The guest is connected around its probes: its internet works.
  r=$(probe_guest 1.1.1.1 443)
  [ "$r" = reached ] || harness_fail "the guest cannot reach 1.1.1.1:443 before its probes ($r), so a block would prove nothing"
  local far dnat
  far=$(probe_guest "$FAR_PUB" 80)
  dnat=$(probe_guest "$DNAT_PUB" 80)
  r=$(probe_guest 1.1.1.1 443)
  [ "$r" = reached ] || harness_fail "the guest cannot reach 1.1.1.1:443 after its probes ($r)"
  [ "$far" = blocked ] || check_fail "the guest reached $FAR_PUB through the policy rule ($far)"
  ok "the guest does not reach $FAR_PUB (blocked), with 1.1.1.1:443 reached before and after"
  [ "$dnat" = blocked ] || check_fail "the guest reached $DNAT_PUB through the host DNAT ($dnat)"
  ok "the guest does not reach $DNAT_PUB (blocked), which a host DNAT sends to the LAN"
}

step_10() {
  load_net
  wait_settled
  local g0 e0 c out n
  wait_settled proof
  g0=$(gen_now) e0=$(sj .proof.earners)
  c=$(printf 'header = "Authorization: Bearer %s"\n' "$(cat "$DDIR/worker.key")" |
    curl -q -K - -sS -o "$WORK/deploy.json" -w '%{http_code}' --noproxy '*' --max-time 600 \
      -H 'Content-Type: application/json' \
      -d "{\"image\": \"$LAB_IMAGE\", \"command\": \"sleep 86400\", \"expected_container\": \"none\"}" \
      "http://$VN_IP:$PORT/api/containers/$LAB_SLUG/deploy-checked") || true
  [ "$c" = 200 ] || harness_fail "the lab earner's deploy got $c: $(cat "$WORK/deploy.json" 2>/dev/null)"
  ok "lab earner $LAB_SLUG ($LAB_IMAGE, no volume) deployed: $(cat "$WORK/deploy.json")"
  n=$(guest_sh "sudo docker ps -aq --filter label=cashpilot.managed=true | grep -c ." || true)
  [ "${n:-0}" -ge 1 ] || harness_fail "the guest shows no managed container after the deploy"
  # The first earner moves gen, and the proof of it sees the guest's LAN
  # fence: the control. With earners there already, the proof runs by hand.
  if [ "$e0" = 0 ]; then
    wait_settled proof $((g0 + 1))
  else
    sudo systemctl start cashpilot-vm-proof.service
  fi
  out=$(sj '.proof.lines[]')
  say "$out"
  [ "$(sj .proof.earners)" -ge 1 ] || harness_fail "control: the proof counted $(sj .proof.earners) earners"
  grep -q "^ok    the guest's own LAN fence (table ip cashpilot) is in place" <<<"$out" ||
    harness_fail "control: the proof with an earner did not see table ip cashpilot"
  ok "control: the proof of gen $(gen_now) with $(sj .proof.earners) earner(s) and table ip cashpilot is green"
  # The worker writes its table back every 300 s, so it is deleted over and
  # over for the length of the proof.
  guest_sh "sudo setsid -f timeout 200 sh -c 'while :; do nft delete table ip cashpilot 2>/dev/null; sleep 0.2; done' </dev/null >/dev/null 2>&1" ||
    harness_fail "could not start deleting table ip cashpilot in the guest"
  on_exit "guest_sh 'sudo pkill -f \"nft delete table ip cashpil[o]t\"' >/dev/null 2>&1; true"
  sleep 3
  if guest_sh "sudo nft list table ip cashpilot" >/dev/null 2>&1; then harness_fail "table ip cashpilot is still in the guest"; fi
  ok "table ip cashpilot deleted in the guest"
  sudo systemctl start cashpilot-vm-proof.service
  out=$(sj '.proof.lines[]')
  say "$out"
  [ "$(sj .proof.ok)" = false ] || check_fail "the proof with an earner and no table ip cashpilot is green"
  grep -q '^FAIL  [0-9]* managed containers run in the guest without its own LAN fence' <<<"$out" ||
    check_fail "the red proof does not name the missing LAN fence"
  [ "$(sj .proof.leak)" = false ] || check_fail "the red proof reads as a leak"
  ok "the next proof is red: $(grep '^FAIL' <<<"$out" | tr '\n' ' ')"
}

step_11() {
  load_net
  [ -d "$DDIR" ] || harness_fail "no $DDIR before remove"
  # shellcheck disable=SC1091
  . "$WORK/pre.env"
  local out rc=0 kept
  out=$(sudo "$WRAPPER" remove 2>"$WORK/remove.log") || rc=$?
  cat "$WORK/remove.log"
  say "$out"
  [ "$rc" = 0 ] || check_fail "remove exited $rc"
  jq -e '.left == []' <<<"$out" >/dev/null || check_fail "remove left: $(jq -c .left <<<"$out")"
  [ ! -e "$DDIR" ] || check_fail "$DDIR is still here"
  [ ! -e "$WRAPPER" ] && [ ! -e "$BIN" ] || check_fail "the wrapper or $BIN is still here"
  ! grep -q CPVM <<<"$(sudo iptables-save)" || check_fail "CPVM chains are still in the host's firewall"
  [ ! -e "/run/netns/$NS" ] || check_fail "the namespace $NS is still here"
  ok "left is empty; $DDIR, the wrapper, $BIN, the namespace and the CPVM chains are gone"
  kept=$(jq -c '.kept' <<<"$out")
  if [ "$IP_FORWARD_BEFORE" = 1 ]; then
    ! jq -e '.kept[] | select(.what | test("forwarding"))' <<<"$out" >/dev/null ||
      check_fail "kept names forwarding, which was on before the install: $kept"
  else
    jq -e '.kept[] | select(.what | test("IPv4 forwarding"))' <<<"$out" >/dev/null ||
      check_fail "kept does not name forwarding, which the install turned on: $kept"
  fi
  if [ "$IP_FORWARD_BEFORE" = 0 ] && [ "$FORWARD_POLICY_BEFORE" = "-P FORWARD ACCEPT" ]; then
    jq -e '.kept[] | select(.what | test("FORWARD policy"))' <<<"$out" >/dev/null ||
      check_fail "kept does not name the FORWARD policy the install set: $kept"
  else
    ! jq -e '.kept[] | select(.what | test("FORWARD policy"))' <<<"$out" >/dev/null ||
      check_fail "kept names a FORWARD policy the install did not set: $kept"
  fi
  ok "kept matches the host before the install (ip_forward $IP_FORWARD_BEFORE, ${FORWARD_POLICY_BEFORE}): $kept"
}

# ---------------------------------------------------------------------------
# The run
# ---------------------------------------------------------------------------

in_list() { [[ " $2 " == *" $1 "* ]]; }

say "cashpilot-vm KVM e2e: variant $VARIANT, steps $STEPS, expected to fail: ${EXPECT_FAIL:-none}"
FAILED="" BAD=0
for id in $STEPS; do
  say "::group::step $id: ${TITLE[$id]}"
  set +e
  (
    set -euo pipefail
    CLEANUPS=()
    trap run_cleanups EXIT
    "step_$id"
  )
  rc=$?
  set -e
  say "::endgroup::"
  if [ "$rc" = 0 ]; then
    if in_list "$id" "$EXPECT_FAIL"; then
      say "PASS  step $id: ${TITLE[$id]} -- but the $VARIANT variant must FAIL it"
      BAD=1
    else
      say "PASS  step $id: ${TITLE[$id]}"
    fi
  elif [ "$rc" = 10 ] && in_list "$id" "$EXPECT_FAIL"; then
    say "FAIL  step $id: ${TITLE[$id]} -- expected: the $VARIANT variant takes out the layer this step checks"
    FAILED+=" $id"
  else
    if [ "$rc" = 10 ]; then say "FAIL  step $id: ${TITLE[$id]}"; else say "ERROR step $id: ${TITLE[$id]} (exit $rc)"; fi
    dump
    say "RESULT: RED at step $id ($VARIANT)"
    exit 1
  fi
done

if [ "$BAD" = 1 ] || [ "${FAILED# }" != "$EXPECT_FAIL" ]; then
  dump
  say "RESULT: RED: the $VARIANT variant failed steps '${FAILED# }', expected '${EXPECT_FAIL}'"
  exit 1
fi
if [ -n "$EXPECT_FAIL" ]; then
  say "RESULT: GREEN: the $VARIANT variant failed exactly step $EXPECT_FAIL, as it must"
else
  say "RESULT: GREEN: every step passed ($VARIANT)"
fi
