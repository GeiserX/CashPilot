# Proxied copies

A proxied copy is an extra copy of a service that leaves through a proxy
instead of your box's own internet connection. Providers count devices per
public IP, so one box can earn on several IPs: its own, plus one per proxy.

You add a proxy once, then pick a box, a service already deployed on it, and
the proxy. The copy runs with the same settings as the service on that box,
under its own device name (`cashpilot-box-p3` for proxy 3).

A service can also run only through a proxy, from its first start: see
[Route a service at deploy](#route-a-service-at-deploy).

## Route a service at deploy

A proxied copy runs beside the service, so the service itself still starts once
from the box's own IP. When you do not want the provider to see that IP at
all, pick a **Route** on the deploy form: the box's own IP (the default), or
one of your proxies. With a proxy, the service never runs outside the tunnel:
its first and every later start is inside it.

- **Only services that can run through a proxy get the choice.** The catalog
  decides, by the rules in
  [What runs through a proxy](#what-runs-through-a-proxy). A service that
  uses the host's network, publishes a port or needs a GPU, or whose terms
  forbid proxies, has no Route box, and the form says why. A service that
  lowers its isolation behind a proxy (`NET_ADMIN`, `NET_RAW`,
  `/dev/net/tun`, inbound UDP) shows one checkbox for each of those needs.
  The deploy is refused until you tick all of them.
- **It runs with the settings you deploy it with,** under the device name you
  give it. There is no second device: the routed service is the only copy of
  it on that box.
- **One route per box, one copy.** A routed service runs one instance. To
  route a service that already runs from the box's own IP, remove it first,
  then deploy it with the route; the box's IP was already seen once. To move it
  to another proxy, remove it and deploy it again through the new one: the
  worker refuses a route through a second proxy while a routed copy through
  the first still exists.
- **Its own tunnel.** A routed service gets a tunnel of its own
  (`cashpilot-tunnel-p<id>-<service>`), so it never shares a namespace with
  another provider's software. Proxied copies keep sharing one tunnel per
  proxy, as in [One tunnel per proxy](#one-tunnel-per-proxy).
- **Stop, Start, Restart, Logs and Remove act on it** from the dashboard and
  the service page, as they do on any service. A routed row shows the exit IP
  and country it leaves from.
- **Leaving the route asks for your password.** The worker remembers every
  service routed on it, in its data folder (`.routed`), and refuses to start
  it from its own IP without your confirmation, even after you remove it, and
  whichever way the deploy arrives (the form, a redeploy, the API, an agent).
  The confirmation is the same password prompt as for a wallet change, and it
  names the IP the provider would then see. On the deploy form of a routed
  service, the Route box keeps the route by default, and a box that already
  runs it is ticked and locked like any deployed box. Pick **Direct** to leave
  the route: the boxes where it runs routed unlock, and you tick the ones to
  switch. Back on the default they lock again, so a plain redeploy never asks
  for the password. Another proxy keeps them locked: to move a box to another
  proxy, remove the service there first, then deploy it through the new one. The worker also refuses to leave the route while a routed
  copy of the service still runs through any proxy on it.

The usual route is a Tailscale exit node at another site you own (a
relative's house, a second line): set it up with the steps in
[Tailscale exit nodes](#tailscale-exit-nodes). In short, an auth key that is
reusable, ephemeral, pre-approved and tagged `tag:cashpilot-proxy`, and a
tailnet policy that lets that tag reach `autogroup:internet` through the exit
node and nothing else. A SOCKS5 or HTTP proxy works the same way, but it is not
encrypted (see [What a proxy can be](#what-a-proxy-can-be)).

Routing hides the box's IP from the service's own traffic: its connections,
its name lookups and its registration with the provider's servers. It does not
hide it from what you do outside the container. Your login to the provider's
website, an earnings collector CashPilotClub runs from the UI's own connection, and
a referral or payout page you open in your browser all come from wherever they
run. If the provider must never link the account to your home IP, open its
website through the same exit too.

### A worker that runs only routed services

Set `CASHPILOT_PROXIED_ONLY=true` in a worker's environment and it refuses to
start any earner outside one of its tunnels. A deploy without a route, a
redeploy of an old direct service, an extra copy, and Start or Restart of a
direct service all fail with a message naming the setting. A direct service
that was already running when you set it is stopped when the worker starts and
checked again every 30 seconds; Docker would otherwise start it after each
reboot. After a reboot it can run for the few seconds before the worker is up,
so remove direct services from the box (or redeploy them with a route) rather
than leave them stopped. Proxied copies and routed services still run. Picking
**Direct** for a routed service on such a box is refused before anything
changes: its routed copy and its route stay. The UI cannot change it: only whoever edits the worker's
compose file can. The deploy form marks such a box **proxy only**.

## What a proxy can be

| Type | What you give it | Notes |
|---|---|---|
| SOCKS5 | host, port, optional user and password | TCP only: the tunnel lets out only TCP to the proxy's port, so SOCKS5 UDP relays are dropped. Name lookups still work (see [DNS](#dns)). Not encrypted: the user, the password and any plain-HTTP traffic cross the network in the clear. |
| HTTP CONNECT | host, port, optional user and password | TCP only. Name lookups still work (see [DNS](#dns)). Not encrypted, as SOCKS5. |
| Tailscale exit node | an auth key and the exit node's 100.x address | Traffic leaves from the exit node's connection, UDP included. See [Tailscale exit nodes](#tailscale-exit-nodes). |
| WireGuard VPN | the `.conf` file your VPN provider gives you | Traffic leaves from the VPN server, UDP included, encrypted to it. See [WireGuard VPNs](#wireguard-vpns). |

Any provider works. Nothing in CashPilotClub is specific to one.

Credentials are encrypted at rest like every other secret. The API and the
page never send them back: an edit form leaves those boxes empty, and leaving
one empty keeps what is stored. To drop a stored user or password (for example
when you move to IP allowlisting), tick **Remove the stored user** or **Remove
the stored password** and save.

A stored secret is kept only while the proxy points at the same server. When
you change a SOCKS5 or HTTP proxy's host or port, or a Tailscale proxy's login
server, type the user, password or auth key again (or tick **Remove** to save
without it); the save is refused otherwise. So an edit can never send a stored
credential to a server it was not entered for. A new name, cap or exit node
keeps the stored secret.

The **Test** button starts a throwaway tunnel on the box picked next to it in
**Test on**, reports the exit IP and country it gets, and removes it. It
passes only when the exit IP is public and, when the worker knows its own
public IP, is not the box's own. A failed test
stays on the proxy's row, with the box and the reason, until the next test.

### Filling in a provider's details

Use the host and port your provider gives for SOCKS5 or HTTP proxies, and the
proxy user and password, not your dashboard login. Two common shapes:

| You have | Type | Host and port | User and password |
|---|---|---|---|
| A SOCKS5 endpoint with a login | SOCKS5 | `gate.example.net`, `7000` | the proxy user and password |
| An HTTP proxy that allowlists your IP | HTTP CONNECT | `203.0.113.10`, `8080` | empty |

Many residential providers rotate the exit IP on every connection unless you
ask for a sticky session, and the session or country options usually go inside
the user name (for example `user-session-abc123`). Check your provider's
documentation for the exact format. If you leave rotation on, tick **Rotating
exit IP**, because the exit IP CashPilotClub shows is sampled once when the tunnel
starts.

### Add many at once

**Paste a list** on the Fleet page takes the list your proxy seller gives
you, or the `proxies.txt` of another tool, one proxy per line:

| Shape | Example |
|---|---|
| URL | `socks5://user:password@gate.example.net:7000`, `http://203.0.113.20:8080` |
| user and password first | `user:password@gate.example.net:7000` |
| host and port only | `gate.example.net:7000` |
| host, port, user, password | `gate.example.net:7000:user:password` |
| user, password, host, port | `user:password:gate.example.net:7000` |
| separated by commas or tabs | `gate.example.net,7000,user,password` |

`socks5h://` and `socks://` are read as SOCKS5, since the tunnel always
resolves names through the proxy. A line with no scheme takes the type you
pick for the list. Lines that start with `#` are skipped. `https://` and
`socks4://` proxies, and IPv6 addresses, are refused: the tunnel speaks
SOCKS5 and HTTP CONNECT over IPv4.

A password may hold `:`, `@`, `/`, `'`, `"`, `$`, a comma or a space. In a
URL, write the user and password percent-encoded, as URLs need. The other
shapes have limits:

- `host:port:user:password`: the password is the last field and keeps every
  character, `:` too.
- `user:password@host:port`: the user name ends at the first `:` and the
  password runs to the last `@`, so the password may hold `:` and `@`. The
  user name cannot hold `:`.
- `user:password:host:port`: exactly four fields, so the password cannot
  hold `:`.
- Separated by commas, tabs or spaces: the line splits at its first three
  separators, so the password keeps any after them, but spaces at its start
  and end are dropped.

The preview shows only that a line has a password, never the password, so it
cannot show where one was cut. For a password with spaces at either end, or
with `:` in the `user:password:host:port` shape, use a URL with the password
percent-encoded. In the four-field
shapes the host must be an IPv4 address or a name with a dot. A line that
still fits two shapes, such as `user.name:1234:gate.example.net:8080` or
`alice.example:1234:pw@gate.example.net:8080`, is refused rather than
guessed: write it as a URL.

**Check the list** reads every line and adds nothing. The table shows the
type, host and port of each line, whether it has a user and a password (never
their values), and why a line is refused. A line with the same host, port,
user and password as an earlier line, or as a proxy you already added, is
marked as such and skipped. Another user or another password on the same
server is another proxy: sellers put a sticky session or a country in either.
**Add** then adds every ready line in one step, with the cap, stop
percentage, reset day and **Rotating exit IP** you set for the list. If
adding fails part way, none are added.

![The Add many proxies box after Check the list: ten pasted lines, four ready, one already added as isp-west 1, one the same as an earlier line, and three refused with the reason: an https proxy, a line that fits two shapes, and an IPv6 address](images/screenshots/proxy-paste-list.png)

Each proxy is named after the **Name** you give, with a number, or after its
host and port. A number a proxy you already have uses is skipped. A name never holds the user, since a seller's user name can
carry your account or session id.

Nothing is tested or started by the import. Test each proxy from its row
before you run copies through it.

From the API: `POST /api/proxies/import` with `{"text": "...",
"default_kind": "socks5", "dry_run": true}` returns the same table as JSON;
`"dry_run": false` adds the ready lines. A request without `dry_run` is a
check only.

## How it works

Every copy through one proxy on one box shares a single tunnel:

1. A **tunnel** container from `drumsergio/cashpilot-tunnel`, created at the
   same exact version as the worker (it keeps that image until it is replaced,
   see below), named `cashpilot-tunnel-p<id>` for proxy
   `<id>`. It owns a network namespace and makes the proxy the only way out
   of it.
2. One **earner** per copy, started with `network_mode: container:<tunnel>`.
   It has no network interface of its own.

So seven copies through one proxy on a box are eight containers, not
fourteen. See [One tunnel per proxy](#one-tunnel-per-proxy) for why and what it
changes.

The tunnel sets things up in this order:

1. Firewall rules first (nftables, inside its own namespace only). Before
   the tunnel reads its settings, it drops every packet in or out. Then the
   real rules replace that in one step: every outgoing packet is dropped unless it goes into the
   tunnel, or it is the tunnel's own connection to the proxy (for Tailscale:
   a packet tailscaled marked as its own). Packets into the tunnel addressed
   to a private or tailnet range are dropped too, so the earner cannot ask
   the proxy to connect to the proxy's own LAN by address. The rule checks
   addresses only. A name the proxy resolves to a private address, or a
   request sent straight to the proxy's port, is up to the proxy's own
   rules, so use a proxy that refuses private destinations.
2. Name lookups sent to Docker's resolver are redirected into the tunnel, and
   anything else sent to that resolver is dropped.
3. The routes and the tunnel process: [tun2proxy](https://github.com/tun2proxy/tun2proxy)
   v0.8.7 for SOCKS5 and HTTP, tailscaled v1.106.3 for Tailscale.
4. A probe through the tunnel. The earner is started only after the probe sees
   an exit IP within 45 seconds, and, when the worker knows its own public IP,
   one that is not the box's own. Otherwise the copy is refused and the tunnel
   removed. When the worker cannot tell its own IP (the lookup failed, or
   `CASHPILOT_EGRESS_DETECT=off`), the tunnel keeps the IP it recorded
   before, and a new tunnel that replaces it (a new tunnel image) carries
   it over. If that IP cannot be read, the start or deploy is refused and
   the old tunnel kept, so try again in a few minutes. One exception: a
   tunnel Docker can no longer start or read, on a worker with
   `CASHPILOT_EGRESS_DETECT=off`, is replaced with no IP to compare, since
   no later try would ever know it. With none recorded (that case, or a
   first deploy), nothing compares the exit with the box's own IP: the
   firewall forces traffic through the proxy, but it cannot see a proxy
   whose exit is your own IP. A later start that knows the IP restarts the
   tunnel with the check. A copy added through a proxy whose
   tunnel already runs on the same settings skips all four steps: its
   earner is created inside the running tunnel, and no other copy is
   touched.

The tunnel joins the same network as every other earner. With
[LAN isolation](isolation.md#lan-isolation-by-default) on, that network is fenced
off private and tailnet ranges, so the proxy must be reachable at a public
address: a proxy on your LAN or at a tailnet address is dropped by the fence and
the probe fails. A Tailscale exit node still works, over its public endpoints or
DERP relays rather than a direct LAN path.

### It fails closed

If the proxy goes down, the tunnel process dies or the tunnel container stops,
no earner in that tunnel has a way to send a packet anywhere: not to the
internet from your own IP, not to your LAN, not to the Docker bridge. They stop
earning; they never leak. Copies in one tunnel still share its loopback, so one
can reach a listener another opened on 127.0.0.1; that never leaves the tunnel.

`scripts/proxy_leak_test.sh` proves this against a real Docker daemon, for
SOCKS5 and HTTP, each with and without a password:

- with the proxy stopped, and with tun2proxy frozen, the earner reaches
  nothing (not 1.1.1.1, not the bridge gateway, not a LAN address), and a
  packet capture on the namespace's only real interface sees zero packets to
  anything but the proxy;
- with tun2proxy killed, the tunnel container exits and the earner is left
  with no route out;
- a DNS lookup of a random name, through Docker's resolver and straight at
  8.8.8.8, never appears in a capture of the box's own network stack;
- the tunnel's log names no session or destination the earner reached;
- a name that resolves to a private address on the proxy's own network
  (`172-25-0-4.nip.io`) does not reach that address;
- an address in `100.64.0.0/10` on the tunnel's own loopback is not reachable;
- `docker inspect` of the tunnel shows no proxy password.

`scripts/proxy_shared_tunnel_lab.sh` runs the same kind of checks with two
earners in one tunnel, and drives the worker's own code with 1 and 7 copies;
see [One tunnel per proxy](#one-tunnel-per-proxy).

Docker never starts a tunnel or an earner on its own: neither has a restart
policy (an older worker's tunnel is replaced, see below). When Docker starts a container, its namespace already has an
interface and a default route before the container's first command runs, so
an earner that joined a tunnel Docker had just restarted could send from your
own IP before the drop-all table is in. So only the worker starts a tunnel,
and every start of a tunnel or an earner through a proxy holds that proxy's
lock. An earner starts only after the worker has read the tunnel's ready
file in that same lock, which the tunnel writes only after its firewall is in
and an exit through it was seen. Nothing can start a new tunnel run between
that read and the earner's start, so no earner ever joins a run that has not
proved its exit. The worker still reads the tunnel's run again after each
start, and stops the earner if it changed.

After a reboot, a Docker restart or a crash of the tunnel process, the
worker's next heartbeat starts the tunnel again when a copy in it should run,
and the heartbeat after it starts the earners, once the ready file is there.
That is up to a minute more than Docker's own restart took. The same happens
when an earner itself crashes. A copy you stopped, or the traffic cap
stopped, stays stopped: the worker writes each stop down in its data folder
(`.proxied_held`), because the tunnel keeps running for the other copies.

Older workers gave every tunnel Docker's `unless-stopped` restart policy. The
worker cannot take it away: the socket proxy refuses a container update on
purpose (see [security defaults](security-defaults.md)). So a shared tunnel
that still has the policy is replaced once, by the first deploy or start
through its proxy, or by the first heartbeat while a copy in it should run.
The heartbeat does this in the background. While copies move, the heartbeat
waits up to 20 seconds to read them; if the move still runs then, it goes out
with the copies marked as not known, which the UI never takes for gone. The new tunnel uses the same settings and the
current tunnel image. It proves its exit and takes the final name before
the worker stops any copy for the move. Then each copy is recreated
inside it under its own name, with its settings and its volumes, and starts
again only once the new tunnel is ready. A copy that is stopped (by you, the
traffic cap or a watchdog trip) is not moved: it stays in the old tunnel, and
that tunnel stays with it, until its own Start moves it. So the old tunnel can
still be listed after a replacement that worked. Host devices and the capabilities
that reach a tunnel's firewall (`NET_ADMIN`, `NET_RAW`, `SYS_ADMIN`) are never
carried into a shared tunnel: a copy in one gets none, so a copy there that has
one was not made by CashPilotClub. Into an
[isolated tunnel](#copies-that-need-net_admin-or-net_raw), only `NET_ADMIN`,
`NET_RAW` and `/dev/net/tun` are carried. Its move is refused before a new tunnel is built, and the error
names that copy. The other copies in its tunnel stay as they were too, because
they move only together. To unblock them, remove the copy the error names,
then deploy it again from CashPilotClub if you want it. The new container gets
every capability dropped except the ones the old one added, and
`no-new-privileges`, as every proxied copy does, whatever the old one had.
Recreating a
copy loses its writable layer, as moving a legacy pair does, so a provider
that keeps its device id there sees a new device once. No earner starts in
the old tunnel meanwhile. Each copy stops before its new container is given
its name, so two of one copy never run at once, also when the worker dies
mid-move. If one copy cannot move, the copies already moved keep running in
the new tunnel. The worker keeps the original container for the copy that
failed. If the worker already stopped it for the move, it stays stopped
until a retry can move it and the heartbeat can start it in the new tunnel.
The worker waits at least five minutes before retrying a failed replacement
and gives tunnels still waiting for their first attempt priority. The
Fleet page, notification, and worker log show the reason for a failure. A
copy left in such a tunnel
by a redeploy that did not finish (`cashpilot-tunnel-p<id>.old`) moves into
the proxy's current tunnel.

Since 3.0 the worker recreates a copy only while the copy still has the
container ID the worker saved for it. A copy with no saved ID, which is every
copy made before 3.0, asks you to approve its containers the first time a
Start must move or recreate it. A copy in a healthy shared tunnel starts
without asking. The heartbeat does not replace the tunnel of a copy with no
saved ID. It skips that tunnel, and the Fleet page shows a "skipped recovery"
alert
([UPGRADING.md](upgrading.md#a-proxied-copy-may-ask-you-to-approve-its-containers-once)).

A copy still in a legacy one-tunnel-per-copy pair never starts in its old
tunnel either. The worker does not move these pairs when it starts. The
heartbeat leaves a running pair where it is: an older worker wrote no stop
down, so only Docker knows whether its owner stopped it. An older worker
also saved no container ID for the pair, so a 3.0 worker never moves it by
itself. After the copy's own crash, the heartbeat leaves it stopped and the
Fleet page shows a "Recovery skipped" alert. A Start from a 2.x UI, which
sends no settings, is refused with a message that says to update the UI. The
pair moves only on a Start from a 3.0 UI, after you approve its containers.
It then moves into the shared tunnel, and the earner starts there. A routed
service's pair moves into that service's own tunnel through the proxy
instead, never the shared one. Either move recreates the copy, so a provider
that keeps its device id inside the container sees a new device once.

What this cannot cover: someone who starts a tunnel container by hand
(`docker start`), or a second CashPilotClub worker on the same Docker daemon,
which does not share the lock. The check after the start then stops an
earner that joined the new run, but packets it sent before that check have
left. The tests in `tests/test_proxy_tunnel_real_docker.py` show the rest on
a real daemon: a tunnel killed while an earner starts many times over, with
no packet leaving outside a proved run, and the same test with Docker's
restart policy back on, and the worker's refusal to start an earner in such
a tunnel taken away, must see packets leave.

Every leak check is first run against a namespace opened on purpose (the
firewall table deleted and a default route put back) and must see the leak
there, so a check that cannot fail is caught.

### Hardening

The tunnel container gets `NET_ADMIN` and `/dev/net/tun` and nothing else:
every other capability dropped, never privileged, `no-new-privileges`, a
read-only root filesystem, a process limit, no Docker socket and no published
ports. It joins `CASHPILOT_CONTAINER_NETWORK` like every other earner, so your
host firewall rules for that bridge still apply.

The tunnel runs as root inside its own container, because cp-tunnel loads the
firewall, sets the routes and creates the tun device, and the settings files
are readable by root only. That root holds `NET_ADMIN` over the tunnel's own
namespace and nothing else; the earner runs in a separate process namespace and
cannot reach it.

The earner keeps the hardening every deploy gets. The worker API refuses
`network_mode: container:` from any caller; only the worker itself sets it for
a proxied copy. An earner in a tunnel's namespace never holds `NET_ADMIN`,
`NET_RAW` or `SYS_ADMIN`, or any host device: those would let it rewrite the
firewall or send packets past it. An earner that needs `NET_ADMIN`, `NET_RAW`
or `/dev/net/tun` runs in a namespace of its own instead, behind a gate (see
[Copies that need NET_ADMIN or NET_RAW](#copies-that-need-net_admin-or-net_raw)).
It runs there only when its owner acknowledged each of them. `SYS_ADMIN`, `ALL` and any
other host device are refused everywhere. The worker checks all of this
itself, whatever the catalog or the UI says.

tun2proxy runs at the `warn` log level, so the tunnel's log holds errors and
never the sites the earner's sessions reach. The log is capped at two files of
1 MB.

The proxy URL or auth key reaches the tunnel as root-only files written into
an anonymous volume before the container starts. It is not in a label, the
environment or the recorded command. tun2proxy takes the URL on its command
line, which is visible inside the tunnel container's own process list; the
earner has a separate process namespace and cannot see it. Anyone with the
host's Docker socket can, as they can see every earner's credentials today.

A WireGuard file reaches the tunnel the same way, as root-only files. The keys
go to the kernel with `wg setconf` from a file, never on a command line, so
they are not in the tunnel's process list either. The file the tunnel gets
holds only the keys: the worker takes out the address, the resolver and the
server, and sends those as files of their own.

### One tunnel per proxy

Copies through the same proxy already leave from the same exit IP, so a tunnel
each bought them nothing, and a tunnel costs more memory than most earners: a
Tailscale tunnel holds about 20 MB of heap in tailscaled whatever the traffic,
plus its own copy of the binaries on storage drivers that do not share page
cache between containers (btrfs). With seven copies through one exit node we
measured the seven tunnels at 339 MB of cgroup memory, carrying 190 MB of
earners. One tunnel per proxy per box costs what one of those tunnels cost,
however many copies it carries, and is one tailnet device instead of seven.

What stays the same: the firewall, the ready file, the heartbeat gate, the
hardening of both containers and everything you set up. What changes:

- **The traffic shown and capped is per proxy per box**, not per copy. Every
  copy in a tunnel moves its bytes over the same interface, so the counters
  cannot be split between them. The cap counts each tunnel once.
- **Copies in one tunnel share a network namespace.** Each can see the other
  copies' sockets in `/proc/net` and reach anything another copy listens on at
  `127.0.0.1`. None of them can read another's traffic or change the firewall:
  no earner in a shared tunnel gets `NET_ADMIN`, `NET_RAW` or `SYS_ADMIN`. A
  copy that needs `NET_ADMIN` or `NET_RAW` gets a tunnel of its own and shares
  nothing. A copy that needs `SYS_ADMIN` is always refused. If you do not
  want two providers' software side by side like that, run them through
  different proxies.
- **One tunnel failure stops every copy on that proxy on that box.** It fails
  closed, as above. They already depended on the same proxy.
- **An edited proxy restarts the tunnel in place.** A start with new settings
  (see [Editing a proxy](#editing-a-proxy)) first proves them in a throwaway
  Test tunnel. Only once that tunnel reaches the internet are they written into
  the proxy's tunnel, which restarts; its copies restart inside it. Settings
  that cannot reach the internet cost the running copies nothing. If the new
  settings pass the test and then fail in the tunnel, the old ones go back.
- **Copies are recreated as rarely as possible.** A copy keeps whatever its
  provider wrote inside the container (several write a device id there), and a
  recreated container starts without it, so the provider sees a new device. An
  edit or a reboot by itself never recreates a copy. A worker update does so
  once, on the first update from a worker that gave its tunnels a restart
  policy (see [It fails closed](#it-fails-closed)): the first heartbeat,
  start or deploy that finds such a tunnel replaces it and recreates its
  copies. That can be the first heartbeat after a reboot, or the start that
  carries an edit, when the tunnel was not replaced before. The tunnel keeps
  the image it was created with until it is replaced, which happens only when
  you redeploy the only copy in it, when Docker can no longer start it at
  all, or once when an older worker made it with a restart policy. In the
  last two cases a new tunnel proves its exit first, then every copy is
  recreated inside it (same image, environment, labels and limits, from what
  Docker recorded), because a container's network namespace is fixed when it
  is created.
- **A copy stuck in a state a restart clears restarts in place.** A health
  signal in the service's catalog entry that asks for a restart
  (`restart: true`) covers copies through a proxy too. CashPilotClub reads the
  copy's logs over the signal's window and, while the signal holds, restarts
  that container inside its tunnel, at most once every 6 hours. It never stops
  and starts the copy, so the copy keeps its device id, and a copy you or the
  traffic cap stopped stays stopped.
- **A move never loses a copy.** While a copy is recreated, its old container
  is kept under `<name>-moving` until the new one holds the name and runs. A
  move that fails puts the old container back. If the worker stops in the
  middle, it finishes or undoes the move when it starts again or, at the
  latest, at a heartbeat about five minutes later.
- **The tunnel stops when the last copy that should run stops**, and is
  removed with its settings volume when the last copy is removed.

A worker older than 2.2.0 ran one tunnel per copy. Since 3.0 the worker no
longer moves those pairs into one tunnel when it starts. Each pair keeps
working as before until the next start of its copy. That start moves the pair
into the proxy's shared tunnel. The Fleet page first asks you to approve the
containers, because an older worker saved no container ID for them. The
Start builds the proxy's shared tunnel from the proxy's saved settings, or
reuses it, then recreates the copy in it and removes the old tunnel. The copy
is down for a few seconds, once. So a provider that keeps its device id inside
the container sees a new device once, and the old one goes offline. A worker
on 2.2.0 to 2.10.2 moves the pairs of each proxy that has a running tunnel
when it starts. So upgrading through 2.10.2 first does most moves without a
start ([UPGRADING.md](upgrading.md)).
A proxy with no running tunnel keeps its pairs until the next start of a copy.
So does a proxy with an older worker's shared tunnel whose copies are not
settled.

`scripts/proxy_shared_tunnel_lab.sh` proves this against a local headscale
tailnet. With two earners in one tunnel: both reach the internet and none of it
leaves the tunnel's interface in the clear; stopping one earner does not
interrupt the other; neither reaches another tailnet node; a lookup of a random
name never shows on the tunnel's interface; while the tunnel restarts neither
has an interface to send on; and with the exit node stopped, tailscaled frozen
or killed, or no exit node set, neither reaches the internet or the LAN and a
capture sees no packet. Three negative controls must turn those checks red: the
firewall deleted, a copy created on the bridge instead of inside the tunnel,
and a tunnel image whose output policy is accept. It then drives the worker's
own code with 1 and 7 copies, checks there is one tunnel, that every copy
reaches the internet and none does with the exit node stopped, measures the
memory, and moves copies deployed by the previous release into one tunnel.

## DNS

Name lookups from the earner never leave the box directly. tun2proxy sends
each one as DNS over TCP, port 53, through the proxy, so the name is resolved
from the proxy's side and the answer is a real address. The tunnel's firewall
then judges that address like any other: a name that points at a private,
loopback or tailnet address is dropped before it leaves the tunnel, so a
name cannot be used to reach your LAN or the proxy's own network.

Many HTTP proxies allow connections to port 443 only, and some SOCKS5
providers block port 53, by refusing it or by letting it time out. The tunnel checks this when it starts: when names do
not resolve but the proxy carries a connection to an address, it lets the
proxy resolve names instead, as before, and says so in its log. The earner
keeps earning, but a name that points at the proxy's own network is then not
filtered. Allow TCP port 53 on the proxy, or use another proxy, to close that.

The earner cannot talk to the proxy itself either. It shares the tunnel's
network, but the firewall lets out to the proxy only the tunnel's own
connections, told apart by their cgroup. Otherwise an earner could open its
own session to a proxy that trusts the box's IP and ask for the proxy's own
network. A host without cgroup v2, or a kernel that cannot match on it, keeps
the older rule and the tunnel's log says so.

A WireGuard tunnel has no tun2proxy, and needs none of this. Lookups go
through the VPN to the resolver from the file's `DNS` line, or to 1.1.1.1
when the file names none, so the VPN server answers them and your own
resolver never sees them. Two resolvers cannot be reached through the VPN:
the VPN server's own address, and an address on the box's own network, such
as Docker's bridge gateway. For those, lookups go to 1.1.1.1 through the VPN
instead, and the tunnel's log says so. An isolated copy's lookups go to
the same resolver as its gate's. The firewall judges each answer's address as above.
An earner cannot reach the WireGuard server outside the VPN either: only
WireGuard's marked packets go to it ([WireGuard VPNs](#wireguard-vpns)).

<a id="what-cannot-run-through-a-proxy"></a>

## What runs through a proxy

A copy, or a routed service, runs in a tunnel's network namespace. Some needs
follow it there. Others cannot, and the form says why before anything starts.

| The service needs | Behind a proxy |
| --- | --- |
| Terms that forbid proxies or VPNs (`requirements.proxy_prohibited`), or forbid Docker, VMs or hosting (`requirements.container_prohibited`) | Refused. The form shows the reason, with a link to the provider's terms where the catalog names them. |
| Terms that forbid VPNs and can suspend the account, where the owner may still choose that risk (`requirements.proxy_risk`) | Runs after you tick that the provider may suspend your account. The tick cites the provider's terms. |
| The host's own network | Refused. The form offers the closest option: run it directly on the box. |
| A published port (inbound connections) | Refused. Those connections reach the box, never the proxy's address. Run it directly on the box. |
| A browser on your server ([Browser desktops](browser-desktops.md)) | Refused in 4.1.0. The browser uses the worker's own connection. |
| A GPU, or a host device other than `/dev/net/tun` | Refused. |
| `SYS_ADMIN` or `ALL` | Refused. They reach past any network namespace. |
| UDP | Refused through SOCKS5 or HTTP CONNECT: the tunnel lets out only TCP to the proxy. A Tailscale exit node or a WireGuard VPN carries it. |
| A named volume | Runs. A copy gets a fresh volume of its own (below). |
| A host folder | A copy is refused: it would share the folder with the original. A routed service keeps its folder, as it is the same service. |
| `NET_ADMIN`, `NET_RAW` or `/dev/net/tun` | Runs in an isolated tunnel, after you tick each one (below). |
| Inbound UDP ports (Mysterium) | Runs through a Tailscale exit node or a WireGuard VPN, after you tick that nobody can reach it there. It can earn less or nothing. The worker refuses it through a SOCKS5 or HTTP proxy, or without the tick. |

What this means for each Docker earner the catalog had refused before:

| Service | Behind a proxy |
| --- | --- |
| URnetwork, ProxyBase | Runs. Each copy gets its own data volume. |
| Bitping | Runs after you tick `NET_RAW`. |
| Mysterium | Runs through a Tailscale exit node or a WireGuard VPN, after you tick `NET_ADMIN`, `/dev/net/tun` and no inbound connections. |
| Storj, Sia, Anyone Protocol | Refused: each needs a published port for inbound connections. |
| SRBMiner-Multi and every Kryptex Pool entry (Ergo, Pearl, Quai, Quantus, Ravencoin, Xelis) | Refused: they need the GPU. |
| EarnApp | Refused: its terms forbid running it in Docker, a VM or hosting. |

Honeygain was never refused, but its copies and routes now need a tick.
Its help centre strictly prohibits VPNs. It wants your regular home or mobile
connection, and it does not support data-center IPs. It can suspend the
account, and one shared IP can get several accounts suspended at once:
https://support.honeygain.com/hc/en-us/articles/30688484350492-Does-Honeygain-work-with-VPNs

So a Honeygain copy or route runs only after you tick that your Honeygain
account may be suspended. A copy that already runs keeps running. Its next
rebuild asks you to add it again with the tick. A route made before the tick
runs on too. Its next deploy, identity change or restore asks for the tick:
on the service's page, leave the Route field on **Keep**, tick the line under
it and the box it runs on, and deploy again. The tick needs no worker update. The UI checks it, and
an updated worker checks it too. A dashboard older than the worker cannot ask
for the tick, so update the dashboard first.

### Volumes of its own

A volume holds the device's identity: a key, a wallet, a session. A copy that
shared the original's volume would be the same device on two addresses. So
each named volume of a copy gets its own name, `<volume>-p<proxy id>`. The new
volume starts empty, so the provider sees a new device, as it does for the
copy's new device name. The deploy form lists those names. The worker refuses a copy
whose volume is not named that way.

Removing a copy keeps its volumes, so the copy has the same identity if you
add it again. Delete them by hand (`docker volume rm`) when you are done with
the copy for good. A copy's volume of a service that marks it critical (a
wallet, a node identity) is protected from deletion like the original's. Its
name says whose it is, so no other service can mount it, also once the copy is
gone. It is not in the state backups: those read the service's own container only, so a
routed service's volumes are not in them either. Write
down what it holds (Mysterium's beneficiary wallet, for example) before you
rely on the copy.

The worker reads a Mysterium node's balance from the node itself only for the
service's own containers. A Mysterium copy, or a routed Mysterium, adds no
balance to the dashboard. The node appears in your MystNodes dashboard.

### Copies that need NET_ADMIN or NET_RAW

An earner with `NET_ADMIN` can rewrite the firewall of its namespace. One with
`NET_RAW` can send raw packets past it. In a shared tunnel, that firewall is
the only thing that keeps traffic in the proxy. So such an earner never joins
a namespace that holds a tunnel's firewall. It gets an **isolated tunnel** of
its own, made of two containers:

- **The tunnel the copy joins** (`cashpilot-tunnel-p<id>-<service>.own`). It
  runs `cp-inner` and sits only on an internal Docker network with no parent
  interface. Docker gives that network a dummy interface, which drops
  everything sent to it, so the network reaches neither the host, nor your
  LAN, nor any other container. Its only route is to the gate.
- **The gate** (`cashpilot-tunnel-gate-<tag>`). A normal `cp-tunnel` with the
  proxy's settings, on the box's bridge and on that internal network. Its
  firewall forwards what comes from the copy into the tunnel and nowhere
  else: never to the box's real interface, never to a private or tailnet
  range. Replies come back only for connections the copy opened. The copy
  cannot open a connection to the gate itself.

The copy can do what it likes to its own namespace: flush its rules, change
its routes, send raw frames. Every packet still reaches the gate or nothing,
and the gate's firewall is in the gate's namespace, out of the copy's reach.
The gate is made new, from the tunnel's settings, every time the tunnel
starts, and is removed with it. If the gate goes down, the worker stops the
tunnel, and the next heartbeat starts both again.

The one other way out is Docker's own resolver at `127.0.0.11`, which the
Docker daemon answers from outside the namespace. Docker engines before 25.0.5
(and before 23.0.11 on the 23 line) send a lookup from an internal network out
through the host when the host's own resolver is a loopback address, such as
a Pi-hole or dnsmasq on `127.0.0.1` ([CVE-2024-29018](https://github.com/moby/moby/security/advisories/GHSA-mq39-4gv4-mvpx)).
That lookup, or a DNS tunnel, would leave from your own IP. So the worker
creates the tunnel the copy joins with a resolver of its own (`1.1.1.1`). With
one set, an older engine sends the lookup from the copy's namespace, which
leads only to the gate, even after the copy flushed its rules. A fixed engine
(25.0.5, 26.0.0 and later, 23.0.11) does not forward a lookup for a container
on an internal network at all. `cp-inner` also sends lookups on port 53 to that
resolver through the gate, and drops anything else sent to `127.0.0.11`, so a
copy that holds `NET_RAW` but not `NET_ADMIN` cannot reach Docker's resolver
at all.

An isolated copy made by v3.2.1 has no resolver of its own. The worker treats
its tunnel as an older worker's tunnel with a restart policy (see
[It fails closed](#it-fails-closed)). It never starts that tunnel, or the copy in it, as it
is. It replaces the tunnel once: at the copy's next start or deploy, or by the
heartbeat once the copy is settled. That recreates the copy too, so a provider
that keeps its device id inside the container, not in a volume, sees a new
device. A copy that runs when the worker is upgraded keeps running in the old
tunnel until then. If the replacement fails before the move, the old tunnel
and copy stay as they were. This includes an image pull failure or a refused
rename. If Docker refuses the new copy's start during the move, the original
copy stays stopped in the old tunnel with its writable layer intact. A
tunnel that is down after a reboot stays down with its copy until replacement
succeeds. A copy the owner or watchdog stopped stays in its original container
until its own Start. These failures follow the same heartbeat retry schedule.

What you accept when you tick these:

- `NET_ADMIN`: the copy can change the network of its own namespace.
- `NET_RAW`: the copy can send raw packets. They reach only its gate.
- `/dev/net/tun`: the copy gets the box's tun device, to build tunnels inside
  its own namespace.

Each is less contained than a copy without it, even with the gate. A kernel
bug reachable with `NET_ADMIN` or `NET_RAW` is still reachable. The ticks are
stored with the copy (or with the routed service's route) and sent again on
every rebuild. If the catalog later asks for one more, the rebuild is refused
until you add the copy again and tick it. The copy row on the Fleet page shows
a **reduced isolation** flag with the reasons. **Withdraw** removes the copy,
and its volumes stay. For a routed service, deploy it again with the box's own
IP as its route.

An older worker cannot run these copies. The UI sends a copy that needs a
`NET_ADMIN`, `NET_RAW`, `/dev/net/tun` or inbound tick, or any copy with a
volume, only to a worker that reports `proxied_isolation`. For any other worker,
it asks you to update the worker first. The Honeygain account-risk tick alone
needs no worker update.

### The tunnel watchdog

Every tunnel and every gate runs `cp-watch` for as long as it runs:

- Every 5 seconds, it compares the tunnel's firewall with the one it loaded.
  A firewall it cannot read counts as a change.
- Every 10 minutes, it sends a probe through the tunnel and checks that the
  probe does not leave from the box's own IP.

An isolated copy may change the firewall of its own tunnel (`cp-inner`), so
`cp-watch` there runs only the exit check. The firewall check runs in its gate.

`cp-watch` compares with the IP the box had when the tunnel started. The worker
covers a box whose public IP changes later. Every 10 minutes while a proxied
copy runs, it looks up the box's IP again. For each running tunnel that started
with another IP, or with none recorded, it asks the tunnel for its exit at that
moment. An exit equal to the box's IP counts as a failed check: the worker stops
the tunnel and its copies as described below. When the lookup or the tunnel
gives no answer, nothing changes and the next check tries again.
A Docker socket proxy from an older release refuses the question. The worker's
log then says so and nothing changes: give both images the same version.

`CASHPILOT_OWN_IP_CHECK_SECONDS` sets the time between two checks, from 10 to
3600 seconds. To change it, add the variable to the worker's own environment. In
Compose, add this line under `environment:` of the worker service:

```yaml
- CASHPILOT_OWN_IP_CHECK_SECONDS=300
```

On Unraid, add a variable with this name to the worker container. In a Compose
file that runs the UI and the worker together, a value in `.env` alone does not
reach the worker.

With `CASHPILOT_EGRESS_IP` set, the worker looks nothing up and compares with
that IP. With `CASHPILOT_EGRESS_DETECT=off` it does not know its IP, so this
check changes nothing.

When either check of `cp-watch` fails, it stops the tunnel with exit status 86.
The worker reads that status on the next heartbeat. It stops every copy in that tunnel
and records each one as stopped, so nothing starts them again. A redeploy of
one copy before that heartbeat records the others as stopped too. The Fleet page
says the watchdog stopped the copy, and the gate stops with it. It runs again
only when you start it, on a fresh tunnel and a fresh gate.

### Commercial proxy services

A copy that CashPilotClub starts can still earn nothing, because the proxy
service decides what it will carry. Many commercial residential and ISP
proxy services refuse to connect to other bandwidth-sharing services, so
the earner never reaches its own servers. Some also connect only to ports 80
and 443, and several earners talk to their servers on other ports.

**Test** checks that the tunnel reaches the internet through the proxy with a
public exit IP that is not the worker's own. It does not check that a given
earner's servers can be reached. After you start a copy, read its logs. An
earner that keeps retrying its login or connection earns nothing: the proxy
refusing it is one cause, wrong earner credentials are another, so read the
error before blaming either.

A Tailscale exit node on a connection you own has none of the proxy service's
limits: it carries any port, UDP included. The exit's own network can still
block a port, the same as for an earner running there.

#### Probe an earner's servers through the proxy

Do this before you rely on a copy, and again whenever one earns nothing. You
need the host and port the earner connects to. Its log usually names them
(`docker logs cashpilot-<service>-p<proxy id>`), or the provider's docs do.

**Before you deploy, from any machine.** Ask the proxy directly. curl prints
the proxy's answer to its `CONNECT` request. An `http://` proxy and a
`socks5h://` proxy both receive your user and password unencrypted (only the
connection to the earner's server is TLS), exactly as they do from the
tunnel, so probe from a network you trust.

```bash
# HTTP CONNECT proxy; curl asks for the password, so it stays out of your shell history
curl -v -m 15 -o /dev/null --noproxy '' -x 'http://gate.example.net:8080' --proxy-user USER https://earner-host.example:443/
# SOCKS5 proxy, name resolved by the proxy
curl -v -m 15 -o /dev/null --noproxy '' -x 'socks5h://gate.example.net:7000' --proxy-user USER https://earner-host.example:443/
```

For an HTTP proxy, `-v` makes curl print the `Proxy-Authorization` header it
sends, and that header holds your user and password in Base64, which anyone
can decode. Delete that line before you share the output.

A `403`, `Access violation`, `connection not allowed by ruleset` or a closed
connection right after the `CONNECT` means the proxy refuses that host or
port. A `200` to the `CONNECT` means the proxy let it through, so a TLS
error after that comes from the far server or the protocol, not the proxy.
Try the earner's real port, not only 443: a proxy that allows 443 and nothing
else passes a 443 test. These probes speak HTTPS; for an earner whose server
speaks something else, curl fails on both paths below whatever the proxy does,
so use a client for that protocol that needs an answer from the server.

**After you deploy, through the proxy's tunnel.** Join the tunnel's
network namespace with a throwaway container. Run the same probe once from
the box's own network as the control, so you know what an answer looks like:

```bash
TUN=cashpilot-tunnel-p<proxy id>
URL=https://earner-host.example:443/

# Control: straight from the box
docker run --rm --cap-drop ALL curlimages/curl:8.10.1 --noproxy '*' -sS -m 10 -o /dev/null -w '%{http_code}\n' "$URL"
# Through the proxy
docker run --rm --cap-drop ALL --network "container:$TUN" curlimages/curl:8.10.1 --noproxy '*' -sS -m 10 -o /dev/null -w '%{http_code}\n' "$URL"

# What the proxy answered, if it refused, in the last minute only
docker logs --since 1m "$TUN" 2>&1 | grep -i 'replied with\|failed\|error'
```

Any HTTP status from the far server, even `404`, means the path works. A
TLS error such as `SSL_ERROR_SYSCALL`, `Connection reset by peer` or `Empty
reply from server` through the tunnel, where the control got a status, means
something closed the connection. If the proxy refused it, the tunnel's log has
a line such as `Server replied with 403 [Reason: Access violation]`, naming the
port, for an HTTP proxy, or `SOCKS connection failed: ...` for a SOCKS5 proxy.
The address in it is a placeholder from the tunnel's DNS, not the real
one. The earner's own traffic shares this log, so match the port and the time
of your probe. With no such line, the earner's server may be refusing the proxy's exit
IP rather than the proxy refusing the server, since the control and the
tunnel leave from different addresses.

!!! warning "A plain port check proves nothing through the tunnel"

    `nc -z` and other connect-only checks report the port open through a
    tunnel even when the proxy refused, and even for an address where nothing
    exists. The tunnel accepts the connection locally first, then asks the
    proxy. Use a probe that needs an answer from the far server, as above.

#### A new device the provider accepts only later

Some providers add a new device to your account only after its client has
been connecting for a while. [ProxyRack](https://peer.proxyrack.com/ref/mpwiok3xlaxeycnn5znqlg7ipjeutxyxr6xl7vmn)
knows a new device about five minutes after it first connects, so an add
right at deploy is refused. This holds for a proxied copy as much as for a
deploy on the box. When the provider says "not yet", CashPilotClub keeps the
device and tries again: first after 6 minutes, then at doubling intervals up
to 4 hours apart. After 24 hours without success it stops and sends a notice,
to the bell and to your notification channel, with the manual step. It needs that provider's credentials saved in CashPilotClub.
While it is still trying, the dashboard does not ask you to add the device by
hand. A redeploy after CashPilotClub gave up starts a new 24 hours; a redeploy
while it is still trying keeps the current window.

## Exit IPs and grouping

The exit IP a copy shows is the one the tunnel saw when it came up. Copies are
grouped by that IP, not by the box's. The rules are the ones the fleet page
uses for boxes:

- an exit not seen yet, or a private address, is never grouped with anything;
- a proxy you mark as **rotating** changes its exit per connection, so its
  copies are listed as rotating and not grouped;
- when a new copy would leave from an IP where the same service already runs,
  on a box or through another proxy, the copy form warns before you press
  **Run**. If the provider allows one device per IP, the warning says the copy
  earns nothing there. The warning never blocks the copy. The table under
  the proxies, **Proxied copies by the exit IP providers see**, lists each IP
  with the copies and the boxes' own lines behind it, and names every service
  that leaves from one IP twice.

Some providers treat a changing IP as abuse. Use sticky sessions where your
proxy provider offers them (see [Filling in a provider's details](#filling-in-a-providers-details)).

The proxy's host name is looked up on the worker when a copy is deployed, and
again each time it is started from the page or by a cap reset, so a provider
that moves its gateway to a new address needs only a Stop and Start. A host
that no longer resolves stops the start, rather than sending the proxy login
to the old address.

## Editing a proxy

The copies on a box keep the settings their tunnel was last started with. An
edit (a new password, host, port, type, auth key, exit node or WireGuard file) reaches them the
next time any copy through that proxy on that box is started from the page or
by a cap reset. If the tunnel is stopped, the worker writes the proxy's current
settings into it and starts it. If it is running for other copies, the worker
tests the new settings in a throwaway tunnel, then writes them into the running
one and restarts it with its copies (see
[One tunnel per proxy](#one-tunnel-per-proxy)). To apply an edit now, press
**Stop**, then **Start** on one copy on each box. A restart the heartbeat does,
after a reboot or a Docker restart, uses the settings of the last start.

A WireGuard proxy with copies takes only edits that keep its private key: a
new name, cap or other settings, or a file for the same key with a new server
address, resolver or MTU. A file with another private key, or another type,
is refused while the proxy has copies, stopped ones included, because their
tunnels still run the old key. Remove the copies first, or add the new file
as a new proxy. A file with the same key is applied as above, but without the
throwaway tunnel: a second tunnel with the same key would knock the running
one off the VPN server, so a failed start puts the old file back instead.

This needs a worker at least as new as the UI; an older worker only looks the
host name up again, and a copy on it keeps the rest until you remove it and run
it again.

## Traffic cap

Optional, off by default. Set a cap in GB (10^9 bytes, the unit providers
sell), the percentage to stop at (90 by default), and a reset day (1 to 28) or
none for resetting by hand.

Traffic is counted from the tunnel container's own interface, which every byte
of every earner in it crosses, so on each box it is one count for all the copies
through that proxy. That count includes TCP, TLS and WireGuard overhead, so
it can differ from your provider's. The tunnel's counters run for the
container's whole life, so a gap in reports (the UI down for hours, a worker
that could not reach it) is counted in full when reports come back.

At the threshold every copy through that proxy is stopped, the page shows
"Stopped: <proxy> reached 90% of its 10 GB cap on <date>", and an alert goes
to the bell and to your notification channel. New copies and starts are
refused until the reset. While the cap holds, every report that still shows a
copy through that proxy running stops it again, so a box that was offline at
the moment of the stop is stopped when it comes back. If a stop fails, the
alert says which copy is still running.

A reset, on the day or by hand, starts only the copies the cap stopped; a copy
you stopped yourself stays stopped. The reset day is checked every hour and
each time the app starts. If a copy cannot be started at the reset, for example
because its box is offline, every report from that box tries again until it
starts or the cap holds again. Turning a cap on starts a fresh period, so
traffic from before it existed does not count. Turning it off, or raising it
above what this period has used, lifts the stop and starts those copies again.

Workers report every 60 seconds, so the copies can run up to a minute past the
threshold. That is why the default is 90%, not 100%.

## Tailscale exit nodes

The tunnel runs tailscaled in kernel mode, not userspace mode. In userspace
mode tailscaled's own proxy dials destinations straight from the box when the
exit node's route is missing (an exit node that went offline, lost its
approval, or a netmap that has not loaded yet), so the copy would leak from
your own IP. In kernel mode the firewall rules above let only tailscaled's own
marked packets out, so a missing exit node means no traffic, not a leak.

`scripts/proxy_leak_test_tailscale.sh` proves it against a local
[headscale](https://github.com/juanfont/headscale) control server and a
throwaway exit node, never a real tailnet. With the exit node stopped, deleted
from the control server, or not set at all, the earner reaches nothing and a
capture on the namespace's real interface sees no packet to the targets it
tried. The same checks against a namespace opened on purpose see the leak.

The tunnel keeps the earner off the tailnet itself: packets to `100.64.0.0/10`,
`fd7a:115c:a1e0::/48` and private ranges are dropped before they reach
tailscaled, and nothing on the tailnet can open a connection into the earner.
The script checks this against a test tailnet that allows everything.

Before you add one, in this order:

1. In your tailnet policy, declare the tag in `tagOwners` (for example
   `"tag:cashpilot-proxy": ["autogroup:admin"]`) and allow it to use the exit
   node, for example a grant from `tag:cashpilot-proxy` to
   `autogroup:internet`. Check that no other rule matches the tag (a default
   allow-all policy does); the tunnel blocks the tailnet anyway, but the
   policy should not offer it.
2. Create an auth key that is **reusable**, **ephemeral** and tagged with
   `tag:cashpilot-proxy`. It must be reusable: the tunnel keeps no state, so
   every Test, every copy and every restart of a copy (a reboot, a worker
   update, a cap reset) joins as a new ephemeral node with the same key. A
   one-off key works once and then every start fails with "the auth key was
   refused". If your tailnet has device approval turned on, make the key
   **pre-approved** too, or every start waits for you in the admin console.
3. On the exit node's machine, turn on **Run as exit node**, and approve it in
   the admin console.
4. Add the proxy here with the key and the exit node's 100.x address. Not its
   name: the tunnel sets the exit node while Tailscale is still starting, when
   names do not resolve yet, and the start then fails with "the auth key was
   refused".

Each box joins your tailnet once per proxy, as one ephemeral node that asks
for the name `cashpilot-p<id>`, however many copies it carries. Tailscale
gives each device a name of its own, so when two boxes carry copies through
the same proxy, the second one shows as `cashpilot-p<id>-1`. A Test joins as
a node of its own for the length of the test. When a tunnel stops (a removal,
a restart, the end of a Test, the box shutting down cleanly) it logs out
first, which deletes its device at once and frees its name. It usually comes
back under that name, unless another box on the same proxy took it meanwhile.
The logout needs nothing more from the key, but it needs to reach Tailscale:
a tunnel killed without a stop (a power cut, an out-of-memory kill), or one
that cannot reach Tailscale as it stops, leaves its device behind. Tailscale
removes an ephemeral device once it has been offline a while, and until then
the next start gets a `-1` name. Keys expire (90 days at most). A copy still
starts in a tunnel that is already running, but a tunnel that has to join
the tailnet again (after a stop, a restart or a settings change) fails the
same way as a wrong key. Create a new key, paste it into the proxy's
settings, then press **Start** on each copy (see [Editing a proxy](#editing-a-proxy)).
A leaked reusable key lets anyone join your tailnet as that tag,
which is why it must be ephemeral, tagged and used for nothing else.

### A second site as an exit node instead of a worker

If you have a machine at a second site (a relative's house, a holiday flat)
you can run a worker and earners there, or only make it a Tailscale exit node
and run the earners elsewhere as proxied copies that leave through it. The
second way suits a small box: an exit node only forwards packets, while each
earner is a container with its own memory and CPU.

It makes sense when:

- the box is short on memory or CPU, or does other work you do not want to
  slow down;
- what you want from that site is its residential IP, not its hardware;
- you would rather keep containers and updates on one machine you look after.

What changes:

- **Only services that can run as a proxied copy move.** Anything that needs
  published ports, the host's network, a host folder or a GPU stays where it
  runs ([What runs through a proxy](#what-runs-through-a-proxy)). That rules
  out the storage nodes, for example. Mysterium moves only after you tick what
  it lowers. Earners whose terms forbid proxies or VPNs outright
  (`proxy_prohibited`) are refused too; Honeygain, whose terms can suspend the
  account, moves only after you tick that risk.
- **The per-IP limits move with the IP.** A copy through the exit node counts
  against that site's public IP. If the box there still runs a service with a
  limit of one device per IP, a copy of the same service through its exit
  earns nothing. The page warns only once the copy is running, since that is
  when it learns the exit IP
  ([Exit IPs and grouping](#exit-ips-and-grouping)). Move each service, do
  not double it: stop it on the second site's worker before you start its
  copy.
- **The traffic crosses both connections.** The earner's traffic goes from
  the box running the copy, over the tailnet, to the exit node, and out from
  there. The exit's connection carries it in both directions, and the copy's
  own box carries it too, encrypted. Check both upload allowances.
- **The exit node still does work.** It encrypts and forwards every packet, so
  its CPU rises with the traffic. Measure it under load (see
  [Budgeting a small box](fleet.md#budgeting-a-small-box)).
- **The box that runs the copies holds one tunnel per proxy**, shared by every
  copy through it, plus one container per earner (and one tunnel more per
  service routed through it at deploy). The tunnel joins the tailnet
  as that box's ephemeral node for the proxy; the earners share its network
  and never join it.
- **The path to the exit node is over the internet.** With
  [LAN isolation](isolation.md#lan-isolation-by-default) on, the tunnel reaches
  the exit node over its public endpoints or a DERP relay, never a LAN path. A
  relay carries the traffic further and slower; a direct connection between
  the two sites avoids it.

On a Linux machine, the exit node also needs IP forwarding turned on before
Tailscale lets it advertise itself; Tailscale's
[exit node guide](https://tailscale.com/kb/1103/exit-nodes) has the commands
per system. Then set it up with the steps in [Tailscale exit nodes](#tailscale-exit-nodes).
For each service you move, the simplest way is to remove it from the second
site's worker and deploy it on the worker that will run it, with the exit node
as its **Route** ([Route a service at deploy](#route-a-service-at-deploy)).
To keep it running there as well, add a proxied copy instead:

1. Deploy it on the worker that will run the copy, if it is not there yet: a
   copy runs with that worker's deployment of the service and is refused
   without one.
2. Remove it from the second site's worker, if one still runs there. That also
   removes any proxied copies of it on that worker, so note them first and add
   them again on another worker.
3. Add its copy through the exit node.

## WireGuard VPNs

A WireGuard proxy sends its copies through a VPN server. Most VPN providers
let you download a WireGuard file for one server: a `.conf` with an
`[Interface]` and a `[Peer]` section. Pick one server in your provider's app
or site, download its file, then paste it into **WireGuard file** or pick it
under **Or pick the .conf file**. Each proxy is one server. For a second exit,
add the file of a second server as a second proxy.

One file is one tunnel. The VPN server keeps one connection per file and
answers only the last one it heard, so two tunnels with the same file knock
each other off. A WireGuard proxy therefore carries the copies of one tunnel:
copies that share it on one box, or one copy that runs alone (a copy that
needs `NET_ADMIN`, `NET_RAW` or the tun device, or a routed service). For
another box or another copy that runs alone, download a second file from
your provider and add it as a second proxy. A second proxy with the same file
is refused. **Test** is refused while the proxy
has copies, because it would start a second tunnel; each copy's
row shows the exit it gets. When a copy is replaced (a restart with a new
file, a move), the new tunnel can overlap the old one for a few seconds,
and the copy may lose its connection briefly.

![The WireGuard proxy form after a save: the file is stored, and only the server, tunnel address, resolver, MTU and the start of the server's key show](images/screenshots/proxy-wireguard.png)

The file holds a private key, so it is stored like a password: encrypted, and
never shown again. The page shows only what tells two files apart: the
server's address and port, the tunnel address, the resolver, the MTU and the
first 8 characters of the server's public key. A new file replaces the stored
one. With no new file, an edit keeps it.

CashPilotClub reads the file itself and never runs `wg-quick`. It takes only
the keys it knows. It refuses a file that holds anything else, and names the
key for the keys in this table, or the line number for any other key or
section, so no text from the file is shown back:

| Key | What happens |
|---|---|
| `PrivateKey`, `PublicKey`, `PresharedKey` | Used. Each must be a WireGuard key (44 characters of base64). |
| `Address` | The first IPv4 address, as `/32`. IPv6 addresses are left out: the tunnel runs on IPv4. A file with no IPv4 address is refused. |
| `DNS` | The first IPv4 address in the list that is not loopback, link-local or multicast. Names and IPv6 resolvers are left out, and the others in the list are never tried. Lookups go to 1.1.1.1 through the VPN in three cases only: the file has no such address, the address is the VPN server's own, or it is on the box's own network. A resolver that is simply down is not replaced: lookups fail until it answers. |
| `MTU` | 1280 to 1500. 1420 when the file has none. |
| `ListenPort` | Ignored. |
| `Endpoint` | A host name or an IPv4 address, and a port. The worker looks the name up again before each start, so a server that moves needs no new file. An IPv6 endpoint is refused. |
| `AllowedIPs` | Must send all IPv4 traffic through the VPN (`0.0.0.0/0`, or `0.0.0.0/1` and `128.0.0.0/1`). A file that sends only part of it is refused, because the rest would leave by your own line. |
| `PersistentKeepalive` | 0 to 600 seconds. 25 when the file has none, says off or says 0. |
| `PreUp`, `PostUp`, `PreDown`, `PostDown` | Refused. These run commands on the worker. |
| `Table`, `FwMark`, `SaveConfig` | Refused. The tunnel sets these itself. |
| A second `[Peer]`, any other key or section | Refused. |

The tunnel is the same tunnel as for the other kinds
([How it works](#how-it-works)), with kernel WireGuard as its way out:

- **Only WireGuard's own packets leave.** WireGuard marks the packets it sends
  to the server, and the firewall lets out only those marked packets, only to
  the server's address and port. An earner cannot set that mark, because it has
  no `NET_ADMIN` in the tunnel. A copy that needs `NET_ADMIN` or `NET_RAW` runs
  behind a gate ([Copies that need NET_ADMIN or NET_RAW](#copies-that-need-net_admin-or-net_raw)).
- **The VPN's own network stays closed.** Private, link-local and tailnet
  addresses are dropped before they reach the VPN, and so is all IPv6. The one
  exception is the resolver from the file's `DNS` line: providers put it at a
  private address inside the tunnel, so port 53 there is let through, and
  nothing else at that address.
- **It fails closed.** With the server down, no traffic goes anywhere. The
  copies stay running and wait. When the tunnel stops, its WireGuard interface
  is deleted with it, and the watchdog deletes it as it trips. If the server
  has not answered for 3 minutes, the tunnel's ready file says so
  (`"stale":true`), and it goes again at the next answer.
- **UDP works.** WireGuard carries any IP traffic, so services that need UDP
  can run through it. Inbound ports do not: a VPN server forwards no port to
  you. Mysterium runs through it, as through a Tailscale exit node, after you
  tick that nobody can reach it there.

`scripts/vpn_leak_test.sh` proves this against a real Docker daemon and a
WireGuard server of its own, with a made-up internet. While the tunnel runs,
and with the server stopped, the earner reaches no LAN address, no gateway,
nothing on the VPN's own network and no name that points at a private
address, and a capture on the tunnel's real interface sees only WireGuard's
own packets to the server. The earner's own UDP to the server's port is
caught there too. A lookup of a random name never shows up as a plain DNS
packet on the box. With wg0 deleted, the hold loop stopped or killed, or the
firewall changed, the tunnel ends, wg0 goes and the earner reaches nothing.
The escape check, the capture and the DNS check, run against a tunnel opened
on purpose, see the leak.

The worker's host needs the `wireguard` kernel module. Linux has it built in
since 5.6, and most NAS systems ship it. Where it is missing, the start fails
with "this host cannot make a WireGuard interface". Load it with
`modprobe wireguard` on the host, or use a SOCKS5 or HTTP proxy instead.

Read your VPN provider's terms before you run earners through it. Some VPN
providers forbid reselling or sharing the connection, and some earners forbid
VPNs ([What runs through a proxy](#what-runs-through-a-proxy)).

## From the command line or an agent

Everything on the page goes through the UI's API, so a script or an agent such
as Claude Code can do the same with the admin key (`CASHPILOT_ADMIN_API_KEY` in
the UI's environment). The proxy's secrets go in once and never come back out.
The example needs bash or zsh (for `read -s`) and `jq`. The admin key and the
proxy key never appear on a command line, where other users of the machine
could read them in the process list.

```bash
( # a subshell, so the trap below removes the key file however it ends
UI=http://localhost:8080
WORKER=1  # the box's worker id, from GET /api/workers
AUTH=$(mktemp) || exit 1  # the admin key goes to curl from this file, not as an argument
trap 'rm -f "$AUTH"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
printf 'Authorization: Bearer %s\n' "$CASHPILOT_ADMIN_API_KEY" >"$AUTH"

# 1. Add the proxy (for SOCKS5: "kind": "socks5", "host", "port", "username", "password").
#    The key is read without echo and sent on stdin.
read -rs TS_AUTH_KEY
PROXY=$(printf '{"name": "Exit at home", "kind": "tailscale", "auth_key": "%s", "exit_node": "100.101.102.103"}' \
  "$TS_AUTH_KEY" | curl -sf -H @"$AUTH" -H 'Content-Type: application/json' -X POST "$UI/api/proxies" --data @- |
  jq -er .id) || { echo "the proxy was not added" >&2; exit 1; }

# 2. Test it from the box: the exit IP it gets.
curl -s -H @"$AUTH" -X POST "$UI/api/proxies/$PROXY/test?worker_id=$WORKER"

# 3. Run copies of services already deployed on that box. The first starts the
#    tunnel; the others join it.
for slug in earnfm packetstream proxyrack; do
  curl -s -H @"$AUTH" -H 'Content-Type: application/json' -X POST "$UI/api/proxies/$PROXY/copies" \
    -d "{\"worker_id\": $WORKER, \"slug\": \"$slug\"}"
done

# 4. See them, with the exit IP and the traffic per proxy.
curl -s -H @"$AUTH" "$UI/api/proxies"

# Stop, start or remove one copy.
curl -s -H @"$AUTH" -X POST "$UI/api/proxies/$PROXY/copies/$WORKER/earnfm/stop"
curl -s -H @"$AUTH" -X POST "$UI/api/proxies/$PROXY/copies/$WORKER/earnfm/start"
curl -s -H @"$AUTH" -X DELETE "$UI/api/proxies/$PROXY/copies/$WORKER/earnfm"
)
```

A WireGuard proxy takes the whole file as one JSON string. `jq --rawfile`
reads it from disk, so the private key is never on a command line. This
example stands alone, with its own key file:

```bash
( # a subshell, so the trap below removes the key file however it ends
UI=http://localhost:8080
AUTH=$(mktemp) || exit 1
trap 'rm -f "$AUTH"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
printf 'Authorization: Bearer %s\n' "$CASHPILOT_ADMIN_API_KEY" >"$AUTH"
jq -n --rawfile conf ./vpn-amsterdam.conf '{"name": "VPN Amsterdam", "kind": "wireguard", "wg_config": $conf}' |
  curl -sf -H @"$AUTH" -H 'Content-Type: application/json' -X POST "$UI/api/proxies" --data @- | jq -er .id
)
```

On the box itself, `docker ps -a --filter label=cashpilot.proxy=<id>` lists the tunnel
and every copy through that proxy; each copy's `docker inspect` shows
`"NetworkMode": "container:<the tunnel's id>"`.

