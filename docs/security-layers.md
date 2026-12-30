# Security layers

Start on **Fleet**. Each worker's **Security layers** row shows Docker access
and network isolation. Check the runtime and fence status for each earner,
especially after an upgrade. [Security defaults](security-defaults.md)
lists what the worker enforces at deployment.

| Layer | Coverage | Setup and cost |
|---|---|---|
| [Socket proxy](#the-socket-proxy) | Filters Docker requests and restricts which containers the worker can manage | Included in the shipped Compose files |
| [LAN fence](#the-lan-fence) | Blocks connections from earners to the host, LAN, tailnet and cloud metadata | Automatic on new Docker installs. Check legacy workers in Fleet. Podman gets no fence. |
| [gVisor](#gvisor) | Handles system calls in a user-space kernel for each compatible earner | Optional. Network passthrough used about [six times the CPU per byte in tests](home-network-security.md#what-it-costs). |
| [Secure VM](#the-secure-vm) | Runs a worker in a separate guest kernel with a host firewall | Optional on x86_64 Linux with KVM. [Check memory and disk requirements](secure-vm.md#what-you-need). |

## Controls outside Fleet

- [Put the worker on a VLAN or guest network](home-network-security.md#1-give-it-its-own-network-segment)
  so the router also blocks access from the host. [Test the VLAN](home-network-security.md#test-the-vlan)
  independently of Docker.
- [Keep management private](home-network-security.md#3-keep-cashpilots-control-plane-private)
  and [separate credentials from the database](encryption-key.md).
- [Filter DNS](home-network-security.md#filter-dns) for visibility into lookups.
  [Choose a proxy and monthly cap](home-network-security.md#choose-an-exit-ip-and-traffic-cap)
  to control which address carries eligible traffic and how much it uses.
- [Set resource limits](home-network-security.md#limit-resource-use-and-disk-writes)
  to reserve capacity for the host.

## The socket proxy

The worker never holds the raw Docker socket in the shipped compose files. It
talks to a proxy that refuses privileged containers, binds of `/` and of the
socket, and access to containers without the worker's owner label
([security defaults](security-defaults.md)). The Fleet page shows **Socket
proxy: off** for a worker that holds the raw socket, as the TrueNAS and Cosmos
listings and an Unraid worker installed before the proxy template still do.

## The LAN fence

An earner on CashPilotClub's own network, `cashpilot-isolated`, sits behind
firewall rules that let it reach the internet and nothing else
([network isolation](isolation.md)). The fence covers only the earners on that
network. On an upgraded install, an earner that was stopped when you turned
isolation on stays on Docker's default bridge, and starting it does not move
it: it is fenced only once you redeploy it
([upgraded installs](isolation.md#turning-it-on-for-an-upgraded-install)).
Each earner shows **fenced** or **not fenced**, so check each one.

## gVisor

gVisor reduces direct access to the host kernel. Installation requires
root on the host. Fleet gives you a command to run there so the worker
keeps its existing permissions.

1. **Install.** Open the worker's **Security layers** row and copy the install
   command. It downloads the helper from this repository at your release's tag
   and checks its sha256 before it runs anything with `sudo`. The helper shows
   what it will change and asks before it does. It installs a pinned gVisor
   release, checked by sha512, in its own folder, and registers two runtimes in
   `/etc/docker/daemon.json` after a backup. Docker reloads its settings, so your
   running containers keep running. If the reload does not pick the runtimes
   up, the helper asks you again before it restarts Docker, and says that a
   restart stops every container on the host, CashPilotClub's and any others.
2. **Check.** Press **Check gVisor**. The worker starts a short probe under each
   gVisor runtime, on the earners' network. Green needs gVisor's own kernel and a
   working name lookup. Red says which one failed.
3. **Choose.** Set **Runtime for earners you deploy here from now on**, or press
   **Run under gVisor** on one earner. A running earner is redeployed at once, and
   the page asks first.
4. **Undo.** If a worker variable (`CASHPILOT_CONTAINER_RUNTIME` or
   `CASHPILOT_CONTAINER_RUNTIME_OVERRIDES`) pins gVisor, the page locks the
   choice, so start there: remove the variable from the worker's compose file
   and recreate the worker with that file named:
   `docker compose -f docker-compose.worker.yml up -d`,
   `docker compose -f docker-compose.fleet.yml up -d` on an existing 3.x fleet
   main server, or `docker compose up -d` on a 3.x Quick Start or 4.0 main
   server (on 4.0, uncomment the `8443` fleet TLS port if needed). Compose reads
   non-default files only when you name them. Then switch every
   earner back to Standard. If **Runtime for earners you deploy here from now
   on** says gVisor, set it to Standard too. Then run the remove command. It
   restores `daemon.json`, deletes gVisor and its backup, reloads Docker and
   checks that nothing is left. It refuses while any container, running or
   stopped, still uses a gVisor runtime. Switching a stopped earner saves the
   choice only, so redeploy or remove each stopped one first. After the
   remove, an earner still set to gVisor is not redeployed, and while the
   worker's default still says gVisor no new earner is deployed. The page says
   why, and nothing is stopped or removed.

A copy routed through one of your proxies runs under Standard: it shares the
proxy's network, and gVisor is not offered there yet. An earner you set to
gVisor is therefore not routed. Set it back to Standard first.

If an install stops halfway, for example because the connection dropped, run
the remove command before you install again. It puts `daemon.json` back from
the backup. The helper stops, and says why, whenever Docker does not answer or
`daemon.json` cannot be read, so it never guesses.

Some earners cannot run under gVisor. The Fleet page locks their choice and says
why:

- **Mysterium** needs `iptables-nft` and kernel WireGuard, which gVisor does not
  have.
- **GPU miners** need the GPU, which gVisor cannot pass in.
- **Bitping** needs raw sockets. It gets the gVisor runtime registered with
  `--net-raw`, so it can run under gVisor.

An environment variable on the worker wins over the page:
`CASHPILOT_CONTAINER_RUNTIME` sets the runtime of every bridge-networked earner,
and `CASHPILOT_CONTAINER_RUNTIME_OVERRIDES` sets it per earner. The page shows
the choice locked and names the variable.

gVisor cannot run on Unraid at all, and Docker Desktop already runs every
container in a VM. The helper refuses both and says why.

## The Secure VM

Deploy to the Secure VM's worker for a separate guest kernel. The host
firewall limits the guest to the UI and the internet. On a Linux host
with KVM, Fleet shows the commands to install, check and remove the VM.
It also shows the guest's fence status and last self-test. Request a new
test after network changes. See [The Secure VM on Linux](secure-vm.md).
