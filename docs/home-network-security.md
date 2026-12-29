# Protecting your home network

On a new Docker install, CashPilotClub puts earners behind a [firewall on the
worker](isolation.md). Your router can enforce a second boundary for the whole machine.
Keep both in place. The router protects your other networks even if the
worker is offline. The worker protects the host from its own containers.

## The short version

| Goal | Where to start |
|---|---|
| Keep earners away from your NAS and other devices | [Give the machine its own VLAN or guest network](#1-give-it-its-own-network-segment). Then [test it from the machine](#test-the-vlan). |
| Check what the containers can reach | Review [what every deploy gets](#what-every-deploy-already-gets) and [test the worker's firewall](#2-firewall-the-containers-off-your-lan-and-the-host). |
| Manage the dashboard from another computer | [Use an SSH tunnel or a private VPN](#3-keep-cashpilots-control-plane-private). |
| Separate earners from personal files | [Use dedicated hardware or a VM](#4-dont-run-it-next-to-what-you-cannot-lose). Add [gVisor](#7-gvisor-optional) to compatible earners. |
| Control traffic leaving home | [Secure the router](#5-router-hygiene), [filter DNS](#filter-dns) and [choose an exit IP and traffic cap](#choose-an-exit-ip-and-traffic-cap). |
| Keep account access and payouts separate | [Protect credentials and wallets](#6-accounts-and-payouts). |

## 1. Give it its own network segment

Put the machine or VM that runs Docker on a network reserved for earners.
A VLAN separates devices at the switch. **The router firewall decides which
networks they can reach.** A VLAN alone can still route to the main LAN.

### Set up the earner VLAN

Keep a way to administer the router from the main LAN while you work.
Replace the example addresses with unused ones on your network.

1. Create VLAN `30` on the router with subnet `192.168.30.0/24` and gateway
   `192.168.30.1`. Enable DHCP and reserve `192.168.30.10` for the earner.
2. Carry VLAN 30 tagged between the router and switch. For a physical box,
   set its switch port to untagged access on VLAN 30 only. For Wi-Fi, map
   a separate SSID to VLAN 30.
3. Apply the rules below before moving the box. Remove its other connections
   to the main LAN, including saved Wi-Fi connections and extra VM adapters.
4. Renew the lease. Confirm the box has the reserved address and gateway.
   On a new install, leave `CASHPILOT_CONTAINER_NETWORK` unset for the
   [managed container firewall](isolation.md#lan-isolation-by-default).

Keep other devices off this segment. Traffic between peers on the same VLAN
can skip the router. If several boxes share it, enable switch port isolation
or Wi-Fi client isolation. Apply equivalent access rules to any VPN on the
box. A router cannot filter the destinations inside an encrypted tunnel.

### Router firewall rules

Use a stateful firewall. Apply each rule where the connection starts. Routers
often have separate rules for traffic to the router itself and traffic they
forward. Check both. Put narrow exceptions above broader drops.

| Order | Source and destination | Action |
|---|---|---|
| 1 | Replies to allowed connections, either direction | Allow `ESTABLISHED,RELATED`. Drop invalid traffic. |
| 2 | Earner VLAN to required network services | Allow DHCP to the DHCP server. Allow TCP and UDP 53 to the [chosen resolvers](#filter-dns). Block port 53 to all other destinations before allowing WAN traffic. |
| 3 | One management device on the main LAN to `192.168.30.10` | If needed, allow TCP 22 for the [SSH tunnel](#3-keep-cashpilots-control-plane-private). For a private dashboard listener, allow only its configured port from that device. Drop other new connections from the main LAN to this VLAN. |
| 4 | Earner VLAN to the router | Drop all other access to every router address, including SSH (22), HTTP (80), HTTPS (443) and DNS (53) unless explicitly allowed above. Keep DNS administration private. |
| 5 | Earner VLAN to local or routed private destinations | Drop `10.0.0.0/8`, `172.16.0.0/12` and `192.168.0.0/16` (RFC 1918), `100.64.0.0/10` (CGNAT and Tailscale), and `169.254.0.0/16` (link-local and metadata). Block all other internal, management and VPN networks too. |
| 6 | Earner VLAN to the internet | Allow outbound traffic via WAN. Block access through your own public IPs and NAT loopback before this allow rule. |
| 7 | Any other traffic between zones | Drop new connections by default. Add only the [service forwards](#forward-only-service-ports) you need. |

For a [remote worker](fleet.md#worker-communication), allow only the specific
worker and UI addresses and ports they use, in each required direction.
Place those exceptions before the private network drops. Skip them when the
UI and worker share the same Docker host.

If you route IPv6, apply the same policy to IPv6. Include your LAN's global
prefixes, `fc00::/7` and router management addresses. Preserve required
ICMPv6, including neighbor discovery, and DHCPv6 if used. Otherwise, leave
IPv6 routing off on this VLAN. IPv4 rules alone leave IPv6 unaffected.

### Router and hypervisor settings

| Platform | Apply the policy |
|---|---|
| [UniFi](https://help.ui.com/hc/en-us/articles/115003173168-Zone-Based-Firewalls-in-UniFi) | Put the VLAN in a separate zone. Restrict access to **Gateway** and **Internal** separately. Allow internet access to **External** and return traffic. Check the VPN zones too. |
| [OPNsense](https://docs.opnsense.org/manual/how-tos/guestnet.html) or [pfSense](https://docs.netgate.com/pfsense/en/latest/firewall/rule-list-intro.html) | Assign the VLAN to an interface. Under **Firewall > Rules**, block the firewall itself and an alias of internal networks on that interface before allowing internet access. On LAN, put the management exception and VLAN block above any broad LAN allow rule. |
| OpenWrt | Give the VLAN interface its own firewall zone. Set input and forward to `REJECT`, then allow DHCP and any required DNS. Add forwarding to `wan` only, with the destination blocks above. |
| [Proxmox VE](https://pve.proxmox.com/pve-docs/pve-admin-guide.pdf) | Carry VLAN 30 tagged on the uplink. Enable **VLAN aware** on `vmbr0` and set the guest network adapter's **VLAN Tag** to `30`. Keep Proxmox management on a separate network. Apply the routing rules on the router. |

If your router has no VLAN support, use **Guest Wi-Fi** or **Guest Network**.
Turn off access to the local network and enable client isolation. Some guest
networks also block SSH from the main LAN and inbound port forwards. Test
what yours allows before you deploy a service that needs either.

### Test the VLAN

First, confirm from a trusted computer that the router's admin page, NAS and
another LAN service respond on their usual ports. Use those same addresses
and ports below. Run these three checks **on the earner machine or inside
the worker VM**, outside Docker. The example uses HTTPS, SMB and SSH.

```sh
nc -vz -w 3 192.168.1.1 443
nc -vz -w 3 192.168.1.20 445
nc -vz -w 3 192.168.1.30 22
```

All three connections must time out or fail. Repeat the first check with
the VLAN gateway (`192.168.30.1`) to catch a router that listens there too.
Check the router's drop logs or counters for each attempt. A closed port or
offline NAS alone proves nothing. If a connection succeeds, check the VLAN
assignment, rule order and alternate routes before starting earners.

As a control, `curl --noproxy '*' -fsS --max-time 10 https://example.com/` must return a
page. If it fails, check DNS and WAN access. Repeat the private checks with
the devices' IPv6 addresses and `nc -6` where applicable. Test again after
router updates or changes to VPN routes.

### Forward only service ports

If your ISP allows inbound connections, point each required WAN forward
at the reserved earner address (`192.168.30.10` here). Match the port Docker
publishes on the host. Remove old forwards to the main LAN.

| Service | Default WAN ports |
|---|---|
| [Storj](guides/storj.md) | TCP and UDP 28967 |
| [Sia (hostd)](guides/sia-hostd.md) | TCP 9981, TCP and UDP 9984 |
| [Anyone Protocol](guides/anyone-protocol.md) | TCP 9001 |
| [Mysterium](guides/mysterium.md) | UDP 23000 through 23029, or your configured `UDP_PORTS` range. Recommended for direct sessions. |

Keep node dashboards and management APIs private. A forward on your router
alone cannot provide inbound IPv4 through an ISP's CGNAT.

## 2. Firewall the containers off your LAN and the host

On a new Docker install the worker puts earners on `cashpilot-isolated`.
It applies nftables or legacy iptables rules to block the host, private
networks, tailnet and cloud metadata. See [LAN isolation by default](isolation.md#lan-isolation-by-default)
for modes, upgrades and coverage. On a legacy install, review the mounts
and [back up node identities](backup.md) before using **Turn on isolation**.

Use **Fleet > Check isolation** on each worker after setup, periodically
and after Docker, VPN or firewall changes. [Read the results](isolation.md#check-it-from-the-dashboard)
alongside the [VLAN test](#test-the-vlan). A router block can make a LAN
target unreachable even from the host. The worker also checks its own drop
counters in managed mode.

### When you manage your own bridge

Skip the manual steps below if you use the default fence. Setting
`CASHPILOT_CONTAINER_NETWORK` replaces the managed drops with your own
rules. A VLAN does not require this setting.

On a host using [Docker's iptables backend](https://docs.docker.com/engine/network/firewall-iptables),
filter forwarded packets in `DOCKER-USER`. Filter traffic to services on
the host itself in `INPUT`. A Docker bridge alone leaves both paths open.
Apply the rules before attaching earners.
For a new manual bridge, create the bridge first, install the rules, then
configure the worker. Skip creation if the network already exists.
Include [your own public addresses](isolation.md#drop-your-own-public-ips-too)
and any local subnets outside the private ranges.

### Put the containers on their own bridge

Create a bridge whose interface name the rules can match. Linux limits interface
names to 15 characters, so the network is `cashpilot-isolated` and its interface
is `cp-isolated`:

```bash
docker network create --driver bridge \
  --label cashpilot.deployed-by=worker \
  -o com.docker.network.bridge.name=cp-isolated \
  cashpilot-isolated
```

Then tell the CashPilotClub worker to use it, by adding this to the worker's
environment and recreating the worker. This turns off CashPilotClub's own fence on
that worker:

```yaml
CASHPILOT_CONTAINER_NETWORK: cashpilot-isolated
```

The worker now uses `cashpilot-isolated` for new bridge deployments.
Host networking is unaffected. If the network is missing, the worker
refuses the deploy before touching the running container.

Already-deployed services move over on their next redeploy. To move one now
without recreating it, keeping its configuration and identity as they are:

```bash
docker network connect cashpilot-isolated cashpilot-honeygain
docker network disconnect bridge cashpilot-honeygain
```

Published ports move with it and survive a restart. A service that holds a
long-lived connection may keep trying the old one for a while. A restart with
`docker restart` fixed this for Bitping.

A container moved this way is still set up for Docker's default bridge
(`docker inspect` shows `"NetworkMode": "bridge"`). Docker puts it back on that
bridge if it ever starts with no network attached, and any tool that recreates it
from its own settings, such as a Docker data migration, lands it there too. So
treat the move as a stopgap and redeploy each service from CashPilotClub when you
can. Until then the worker's Fleet row names it, with every other earner not set
up on your network.

If you run the services from an exported compose file instead, add
`networks: [cashpilot-isolated]` to each service and declare the network as
`external: true` at the bottom of the file.

### The rules

```sh
#!/bin/sh
# Containers on the cp-isolated bridge may reach the internet, but not your
# private networks and not this host. Safe to run more than once.
BR=cp-isolated
iptables -N DOCKER-USER 2>/dev/null || true   # Docker keeps it if it exists
add() { iptables -C "$@" 2>/dev/null || iptables -I "$@"; }
for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 169.254.0.0/16 100.64.0.0/10; do
  add DOCKER-USER -i "$BR" -d "$net" -j REJECT
done
add DOCKER-USER -i "$BR" -m conntrack --ctstate ESTABLISHED,RELATED -j RETURN
add INPUT -i "$BR" -j REJECT
add INPUT -i "$BR" -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
```

What each part does:

- The five ranges are the private networks, link-local addresses (including
  the `169.254.169.254` metadata address a cloud VPS exposes), and
  `100.64.0.0/10`, which carrier-grade NAT and Tailscale use.
- The `ESTABLISHED,RELATED` rules let replies through. Without them a port you
  published, such as Storj's dashboard, stops answering: the request gets in and
  the reply is rejected on its way out.
- Each rule is inserted at the top, and the reply rules are inserted last, so
  they end up first. `iptables -C` skips a rule that already exists, so running
  the script again adds nothing.

We ran this script twice on a Docker host and checked the result:

| From a container on `cp-isolated` | Result |
|---|---|
| A web service on the host itself | blocked |
| Another machine on the LAN | blocked |
| The internet, by address and by name | works |
| A port published from the container, reached from the host | works |
| The same port with the reply rule removed | times out |

### Name lookups need a resolver the rules allow

Docker answers a container's lookups and forwards them to the DNS servers it was
given, **from inside the container's network**. On most home networks that
server is the router, which the rules above block. With a VPN such as Tailscale
on the host, it is often `100.100.100.100`, which the `100.64.0.0/10` rule
blocks. Every lookup then fails, or waits about four seconds for Docker to fall
through to the next server on its list.

The worker's built-in DNS servers for the isolated bridge and
`CASHPILOT_CONTAINER_NETWORK` are `1.1.1.1` and `9.9.9.9`. The host keeps its
own settings. To choose different resolvers, set their addresses on the
worker. Allow the same addresses on the router.

```yaml
CASHPILOT_CONTAINER_DNS: 9.9.9.9,149.112.112.112
```

Use a comma-separated list of IP addresses. The worker rejects invalid
values before it touches a running container. Existing containers keep
their DNS settings until the next deploy. If Docker supplies the resolvers,
check that the fence permits them.

Use the router as a resolver only if it provides a separate DNS view for
the earner VLAN. Set `CASHPILOT_CONTAINER_DNS` to its address. In the manual
script, allow only TCP and UDP port 53 to that address.

```sh
ROUTER=192.168.30.1
add DOCKER-USER -i "$BR" -d "$ROUTER" -p udp --dport 53 -j RETURN
add DOCKER-USER -i "$BR" -d "$ROUTER" -p tcp --dport 53 -j RETURN
```

We tested the exception: lookups through the router work and the router's web
interface stays blocked.

For an IPv6 bridge and resolver, add the same exception to the
[IPv6 script](#the-rules) with the router's IPv6 address. We tested the
exception only over IPv4.

```sh
ROUTER6=2001:db8:1:2::1   # replace with your routed IPv6 DNS address
add DOCKER-USER -i "$BR" -d "$ROUTER6" -p udp --dport 53 -j RETURN
add DOCKER-USER -i "$BR" -d "$ROUTER6" -p tcp --dport 53 -j RETURN
```

**When to run it.** The rules survive a Docker restart but not a reboot, so run
the script at every boot. It creates the `DOCKER-USER` chain if Docker has not
started yet, and Docker keeps an existing chain and its rules, so the order does
not matter. A systemd unit works, as does Unraid's User Scripts plugin set to
run at array start.

**IPv6.** Docker bridges have IPv6 off unless you enabled it. If you did, the
IPv6 rules need your LAN's own prefix as well as the private and link-local
ranges, because a home network with IPv6 usually has a globally routed prefix
that `fc00::/7` does not cover. Find it with `ip -6 route` and replace the
example `2001:db8:1:2::/64`.

```sh
#!/bin/sh
BR=cp-isolated
LAN6=2001:db8:1:2::/64   # replace with your LAN's prefix
ip6tables -N DOCKER-USER 2>/dev/null || true
add() { ip6tables -C "$@" 2>/dev/null || ip6tables -I "$@"; }
for net in fc00::/7 fe80::/10 "$LAN6"; do
  add DOCKER-USER -i "$BR" -d "$net" -j REJECT
done
add DOCKER-USER -i "$BR" -m conntrack --ctstate ESTABLISHED,RELATED -j RETURN
add INPUT -i "$BR" -j REJECT
add INPUT -i "$BR" -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
```

We checked that these rules load, but tested the blocking only for IPv4.

**What it cannot cover.** A service on host networking uses the host's own
interfaces, so a rule on a bridge does not apply to it. No catalog service runs
that way: after 2.0.6 Mysterium sits on the bridge in its own network
namespace, with its UDP range published
([Mysterium on the fenced bridge](isolation.md#mysterium-on-the-fenced-bridge)).
For a node you run yourself on host networking, use a separate segment, or
fence its session interfaces as in [Mysterium](isolation-check.md#mysterium).

!!! warning "Tailscale on the host can bypass these rules"

    `tailscaled` puts its own chain at the top of `FORWARD` when it starts, and
    that chain accepts everything bound for `tailscale0` before `DOCKER-USER`
    runs. Containers then reach your tailnet and its subnet routes despite the
    `100.64.0.0/10` rule above. [Test your isolation](isolation-check.md) shows
    how to check it and a version of the rules that holds in either order.

### Check it yourself

A fuller test, with a control that proves the test itself works, is in
[Test your isolation](isolation-check.md).

After applying the rules, from the host:

```bash
# should FAIL: another machine on your LAN (use a real address of yours)
docker run --rm --network cashpilot-isolated busybox wget -T3 -qO- http://192.168.1.1/
# should work: the internet, by name
docker run --rm --network cashpilot-isolated busybox wget -T5 -qO- http://example.com/ | head -3
```

If the first command succeeds, the rules are not in place. Check that
`iptables -S DOCKER-USER` shows them and that the interface really is
`cp-isolated` (`ip link show cp-isolated`). If the second fails with a name
error but `wget http://1.1.1.1/` works, it is DNS: see
[name lookups](#name-lookups-need-a-resolver-the-rules-allow).

## 3. Keep CashPilotClub's control plane private { #3-keep-cashpilots-control-plane-private }

The Quick Start publishes the dashboard at `127.0.0.1:8080`. The worker API
(`8081`) stays inside the Compose network. The worker-only file binds it to
loopback. The optional TLS [fleet port](fleet.md#the-fleet-port) (`8443`)
serves reports and stays unpublished by default. **Never forward ports
8080, 8081 or 8443 from the internet.**

From your management computer, open an SSH tunnel to the reserved address.
Replace `operator` with your account on the earner machine.

```sh
ssh -N -L 127.0.0.1:18080:127.0.0.1:8080 operator@192.168.30.10
```

Open `http://127.0.0.1:18080` on that computer. Close the tunnel with Ctrl+C.
Away from home, use Tailscale or WireGuard and the machine's VPN address for
SSH. This keeps the dashboard on loopback. If you need a private listener,
bind it to the VPN address and restrict access to trusted peers. For a
remote worker, set `CASHPILOT_WORKER_BIND_ADDR` to the one private address
the UI uses. See [security defaults](security-defaults.md) and check
[app-store settings](app-stores.md) if you installed from a template.

Keep node management pages private too. Mysterium publishes its WebUI on
`127.0.0.1` by default and keeps its API inside the node. Use an SSH tunnel
or add only the local address your reverse proxy connects to in `UI_ADDRESS`.
Use a Docker gateway such as `172.18.0.1` for a local proxy or the host's LAN
address for a remote proxy. Docker forwards published ports, so an `INPUT`
rule alone cannot restrict them. Limit the bind address or filter in
`DOCKER-USER` on the iptables backend.

## 4. Don't run it next to what you cannot lose

Keep earners off your NAS, backup server and personal workstation. Use a
dedicated mini PC, single-board computer such as a Raspberry Pi, or spare
laptop with no access to your personal files.

If you share hardware, run Docker and the worker in a dedicated Linux VM
on Proxmox, KVM or Unraid. Attach only the earner network. Leave NAS shares,
backup disks and host folders out of the guest. LXC separates files and
processes but shares the host kernel.

On x86_64 Linux with KVM, **Fleet** also offers a [Secure VM](secure-vm.md).
It runs a worker in a hardware-virtualized guest with its own kernel and a
separate firewall on the host. Deploy to the guest worker to use that
boundary. The guest shares the host's public IP unless you route its
traffic elsewhere.

### Limit resource use and disk writes

- Check `docker stats --no-stream` under normal load. The worker defaults to
  512 processes per earner (`CASHPILOT_PIDS_LIMIT`). Catalog entries can set
  a memory limit and CPU shares. Shares set priority under contention.
  Use VM limits for a hard CPU or memory ceiling across all earners.
- For a service you manage in Compose yourself, set [resource limits](https://docs.docker.com/engine/containers/resource_constraints/)
  with `cpus`, `mem_limit` and `pids_limit`. Test `read_only: true` on a
  compatible image. Keep identity and data volumes writable. Use `tmpfs`
  only for temporary files. Verify the node keeps its identity after restart.
- The socket proxy and tunnel have automatic log rotation. For containers
  that inherit Docker's defaults, configure [log rotation](https://docs.docker.com/engine/logging/configure/)
  on the daemon. For example, use `json-file` with `max-size` set to `"10m"`
  and `max-file` set to `"3"`. Changes apply to new containers. Check mounts
  and backups before recreating a stateful service.

## 5. Router hygiene

Disable UPnP and remote router administration. Set a unique router password
and install firmware updates. Check [traffic per container](activity.md)
when a service suddenly uses more bandwidth than usual.

### Filter DNS

Use a dedicated Pi-hole or AdGuard Home resolver for the earner VLAN, or a
filtered public upstream such as NextDNS. Keep the resolver's admin page on
the management network. Do not serve your private DNS zone or forward
internal names to your home resolver.

1. Advertise the resolver to the host through DHCP. For containers on the
   managed bridge, set `CASHPILOT_CONTAINER_DNS` on the worker to reachable
   **public resolver IPs**. The fence blocks private resolvers even when the
   router permits them. If you manage the bridge yourself, use a
   [narrow DNS exception](#name-lookups-need-a-resolver-the-rules-allow).
2. Check which DNS servers each running earner uses. Changing
   `CASHPILOT_CONTAINER_DNS` takes effect on the next deploy. Redeploy
   each affected earner before you change the router rules.
3. Confirm that lookups from each direct earner reach the chosen resolver.
   Check its query log. Only then block other outbound TCP and UDP port 53
   traffic from the VLAN.
4. Enable malware and command-and-control blocklists. Review the
   [query log](https://docs.pi-hole.net/main/pihole-command/) for repeated
   blocks and verify that each service can still connect.

DNS logs show only queries that reach that resolver. Direct IP connections,
encrypted DNS and [lookups inside proxy tunnels](proxies.md#dns) can bypass
this view. Keep the router and worker firewalls in place.

### Choose an exit IP and traffic cap

A VLAN can share the same public IP as your main LAN. When you run a
bandwidth service directly, other people's traffic can appear to come from
your home connection. Review the [deployment notice](isolation.md#before-you-deploy)
and check your ISP's terms. Some plans prohibit reselling bandwidth.

If the service permits proxies, select a dedicated residential proxy you
are authorized to use under [Route at deploy](proxies.md#route-a-service-at-deploy).
Check the exit IP on the routed row. Adding an extra proxied copy leaves
the original running directly. To require routes across a worker, review
[proxy-only mode](proxies.md#a-worker-that-runs-only-routed-services).
If neither route is acceptable, leave that service off.

In 4.0, set a [traffic cap per proxy](proxies.md#traffic-cap) in GB and
choose a monthly reset day from 1 to 28. For a 10 GB plan, the default 90%
threshold stops copies at the first report showing at least 9 GB. Leave
headroom for reporting delays and differences in provider accounting.
At reset, only copies stopped by the cap restart automatically.

## 6. Accounts and payouts

- Use a dedicated email address or alias and a unique password for each
  provider. Keep access to the inbox for recovery. Enable two-factor
  authentication where available.
- Back up the [encryption key](security-defaults.md#backing-up-the-encryption-key)
  separately. Set [`CASHPILOT_ENCRYPTION_KEY_FILE`](encryption-key.md) on the
  UI to keep the key outside `/data`. Check old backups for copies.
- Set [`CASHPILOT_EARNER_SECRETS=file`](earner-secrets.md) on the worker
  to keep supported catalog secrets out of `docker inspect` on the next
  deploy. The Quick Start installer sets this for fresh installs. Check the
  worker log for fallback warnings. Host root can still read these secrets.
  Custom services keep their own environment variables.
- For crypto payouts, use a receiving address you control. Verify the network
  and address on your hardware wallet if you use one. Keep the recovery
  phrase offline. Use an exchange deposit address only if the provider
  supports it.

## 7. gVisor, optional

[gVisor](https://gvisor.dev/) handles application system calls in a
[user-space kernel](https://gvisor.dev/docs/architecture_guide/intro/).
This reduces the host kernel surface each compatible earner can reach.
Choose it per earner on **Fleet**. Keep the network rules in place.
The runtime does not change the exit IP or set router policy.

### What it costs

We measured it on an x86_64 Ubuntu 24.04 server with kernel 6.8, running gVisor
`release-20260921.0` on its default platform. Each run downloaded the same 1 GiB
file in a container under each runtime:

| | runc (Docker's default) | runsc (gVisor) |
|---|---|---|
| Throughput, three runs | 64, 61, 57 MB/s | 53, 44, 45 MB/s |
| CPU time for 1 GiB | 3.3 s | 20 to 30 s |
| Connection setup, median of 10 | 10.8 ms | 11.4 ms |

gVisor reached about 78 % of runc's throughput and used six to nine times the CPU
for the same traffic. For a typical bandwidth-sharing service moving a few tens
of gigabytes a month, that is minutes of CPU a month. For a busy storage node,
or on a Raspberry Pi, it adds up.

With network passthrough, the setup that works on a CashPilotClub network (see
below), throughput matched runc's in two runs each, 38 to 44 MB/s on a link that
was the limit that day, and CPU stayed at about six times runc's: 19 to 20 s for
1 GiB against 3 s.

### What breaks

- **Docker's DNS on your own networks.** Plain `runsc` cannot resolve names on
  any network you create, `cashpilot-isolated` included. Docker answers lookups
  at `127.0.0.11` through firewall rules inside the container's network, and
  gVisor's own network stack does not apply them. This is
  [gVisor issue 7469](https://github.com/google/gvisor/issues/7469), still open.
  The fix that works is to register gVisor with `--network=host`, which, despite
  the name, uses the kernel network stack *inside the container's own network*:
  Docker's DNS works, and the container stays on the firewalled bridge. It
  weakens gVisor's network isolation, and every other system call is still
  handled by gVisor.
- **Raw sockets are off by default.** `ping` fails under gVisor even when the
  container is granted `NET_RAW`. Bitping declares `NET_RAW` to probe the
  network, so it needs gVisor registered with the `--net-raw` flag, which gives
  that capability back.
- **A service on host networking gains little.** gVisor's own documentation says
  network passthrough "decreases the isolation to the host", and a service that
  already shares the host's network has nothing left to confine it there.
- **Mysterium does not run under it.** gVisor gives it a TUN device, but not
  `iptables-nft` or kernel WireGuard, which the node uses for its customers.
  Its catalog entry requires `runc`, so `CASHPILOT_CONTAINER_RUNTIME=runsc`
  does not reach it.
- **Stock Unraid cannot run it at all.** Unraid runs from its initial RAM
  filesystem. That root has no parent mount, so gVisor cannot `pivot_root` out
  of it, and working around that with a chroot hits a second kernel rule: no new
  user namespace inside a chroot, which gVisor needs. We tested this on Unraid
  7.3.2. On Unraid, use [a VM](#4-dont-run-it-next-to-what-you-cannot-lose)
  instead.
- **Docker Desktop** on macOS and Windows already runs every container inside a
  Linux VM, so gVisor there adds a second layer rather than the first.

### Installing it on a standard Linux host

gVisor supports x86_64 and ARM64 on Linux 5.6 or newer. You install it, check
it and choose it from the Fleet page, in the worker's **Security layers** row.
Installing it needs root on the host. The worker does not have root and must
not get it, so the page gives you one command to run on the host:

1. **Install.** Copy the install command and run it on the host. It downloads
   the `cashpilot-gvisor` helper from this repository at your release's tag and
   checks its sha256 before anything runs with `sudo`. The helper shows what it
   will change and asks before it does it. It installs gVisor release
   `20261123.1`, checked against the sha512 pinned in the helper, in its own
   folder under `/usr/local/lib/cashpilot-gvisor`. It backs up
   `/etc/docker/daemon.json` and registers the two runtimes below. Then it
   reloads Docker, so running containers keep running. If a reload is not
   enough, it asks again before it restarts Docker, because a restart stops
   every container. If an install stops halfway, for example because the
   connection dropped, run the remove command, then install again.
2. **Check.** Press **Check gVisor**. The worker starts a short probe under each
   gVisor runtime, on the earners' network, as an unprivileged user with every
   capability dropped. Green needs gVisor's own kernel inside and a name lookup
   that works. Red says which of the two failed.
3. **Choose.** Pick **gVisor** as the runtime for earners you deploy on that
   worker from now on, or press **Run under gVisor** on one earner. The page
   asks before it redeploys a running earner. Each earner then shows the
   runtime it really got.
4. **Undo.** If a worker variable below pins gVisor, the page shows the choice
   locked, so start there: remove the variable from the worker's compose file
   and recreate the worker with that file named:
   `docker compose -f docker-compose.worker.yml up -d`,
   `docker compose -f docker-compose.fleet.yml up -d` on an existing 3.x fleet
   main server, or `docker compose up -d` on a 3.x Quick Start or 4.0 main
   server (on 4.0, uncomment the `8443` fleet TLS port if needed). Compose reads
   non-default files only when you name them. Then switch every
   earner back to Standard, and set the runtime for earners you deploy from now
   on to Standard if it says gVisor. Then run the remove command from the same
   row. It refuses while any container, running or stopped, still uses a gVisor
   runtime. Switching a stopped earner saves the choice only, so redeploy or
   remove each stopped one first. The remove command puts back your
   `daemon.json`, or keeps your own later edits and removes only its runtimes.
   Then it deletes gVisor, reloads Docker and checks that nothing of it is
   left.

The helper refuses Unraid, Docker Desktop, rootless Docker and the snap
package, and says why. It also refuses when `daemon.json` already holds a
runtime with one of its names that it did not register. A gVisor you
registered by hand under these names works with the Fleet page as it is, if
it uses the same arguments as below: `--network=host` on both, and
`--net-raw` too on `runsc-hostnet-raw`. The worker reads those arguments, and
a runtime without them is not offered.

The runtimes it registers, next to any you already have:

```json
"runtimes": {
  "runsc-hostnet": { "path": "/usr/local/lib/cashpilot-gvisor/20261123.1/runsc", "runtimeArgs": ["--network=host"] },
  "runsc-hostnet-raw": { "path": "/usr/local/lib/cashpilot-gvisor/20261123.1/runsc", "runtimeArgs": ["--network=host", "--net-raw"] }
}
```

When you set an earner to gVisor, the worker runs it under `runsc-hostnet-raw`
if it declares `NET_RAW`, such as Bitping, and under `runsc-hostnet` otherwise.
An earner set to Standard runs under `runc`. A worker without the
runtime an earner needs refuses that deploy and says what to install. A copy
routed through one of your proxies runs under Standard only, so an earner set
to gVisor is not routed: set it back to Standard first.

### What we ran under it

On an Ubuntu 24.04 host, each of these ran under `runsc-hostnet` on
`cashpilot-isolated` without restarting and without name-lookup errors: EarnApp, Earn.fm, Honeygain, IPRoyal Pawns, PacketStream, ProxyBase,
ProxyLite, ProxyRack, Repocket and Traffmonetizer, plus Bitping under
`runsc-hostnet-raw`. Mysterium cannot run under it (see above), and neither can
the GPU miners, because gVisor cannot pass the GPU in. The Fleet page shows
their choice locked, with that reason. We did not try Storj, whose disk traffic
would pay gVisor's overhead on every read and write.

You can also set the runtime on the worker. A variable wins over the Fleet page, and the page
shows the choice locked and names the variable:

```yaml
CASHPILOT_CONTAINER_RUNTIME: runsc-hostnet
CASHPILOT_CONTAINER_RUNTIME_OVERRIDES: bitping=runsc-hostnet-raw
```

The variables apply to containers on bridge networking when they are next
deployed. A service whose catalog entry names a runtime, such as Mysterium
(`runc`), keeps that one.
`slug=runc` in the overrides runs one service under `runc`, the runtime Docker ships with. Storj is a good candidate. If the
daemon does not provide a runtime you named, the deploy is refused and the running
container is left alone. Nothing selects gVisor unless you choose it
([container runtimes](security-defaults.md#container-runtimes-gvisor-where-it-works)).
Every layer, what it guards and what it costs:
[Security layers](security-layers.md).

## What every deploy already gets

The worker applies these [security defaults](security-defaults.md) to new
Linux earner containers.

- It sets `cap_drop: ALL`, adds back only approved catalog capabilities,
  sets `no-new-privileges` and limits processes. It refuses privileged
  containers and system mounts, including the Docker socket.
- A catalog entry must qualify for each device grant. Examples include
  `/dev/net/tun` for Mysterium, a single USB receiver for onocoy and a
  [GPU grant](gpu.md) for a supported miner.
- For a [proxied copy](proxies.md), the tunnel firewall blocks direct
  fallback to the host connection if the proxy fails.

The UI encrypts stored service credentials. The shipped Compose files route
Docker requests through the [Rust socket proxy](security-defaults.md#docker-socket-proxy).
Active and beta catalog images use digests. For CashPilotClub release images,
[verify the Cosign signature and build provenance and inspect the software bill of materials](https://github.com/GeiserX/CashPilot/blob/main/SECURITY.md#verify-an-image)
before deployment.
