# The Secure VM on Linux

The Secure VM puts your earners inside a virtual machine on the same computer.
An earner that breaks out of its container then lands in the VM, not on your
host. The VM is fenced off your LAN, the host and your tailnet, so it reaches
the internet and nothing else.

It is one more layer, and it is off until you install it. There is one Secure
VM per computer, shared by every earner you put in it. Earners that reach each
other inside it do not matter. Reaching anything outside it does.

```
host
 └─ fence on the host (a network namespace the guest cannot change)
     └─ the Secure VM (QEMU/KVM, Debian 13)
         └─ the guest worker's own LAN fence
             └─ Docker, earners under gVisor (runsc)
                 └─ runc only for earners that need it (Mysterium)
```

The Secure VM is a CashPilotClub worker. The Fleet page shows it under its host as
"Secure VM on <host>". To put an earner in it, deploy that earner to the Secure
VM's worker. Both workers leave through the same public IP, so the egress
warning about shared IPs is still right.

## What you need

- An x86_64 Linux computer with KVM (`/dev/kvm`). Most home servers and
  desktops have it. Many VPS plans and some small boards do not. Without KVM
  the installer stops and says so. Use [gVisor](home-network-security.md#7-gvisor-optional)
  and the [LAN fence](isolation.md) there instead: neither needs a VM.
- systemd, or Unraid.
- Free memory for the guest and 512 MB for the host. The guest gets 2 GB by
  default.
- About 6 GB of free disk to start. The guest's disk grows as earners pull
  their images, up to 20 GB by default.
- A UI address the computer can reach over IPv4, the same one your workers use.

We tested it on Ubuntu 24.04, Debian 13, Fedora 45 and Rocky Linux 10 (both
with SELinux enforcing), Arch Linux and Unraid 7.4. The installer adds the
packages it needs (QEMU, `dosfstools`, `mtools`, `iptables`) through the
system's package manager.

## Install

The Fleet page shows one command for the host. It downloads `cashpilot-vm` from
the release your UI runs, checks it against a SHA-256, and runs it as root:

```bash
curl -fsSLo cashpilot-vm https://raw.githubusercontent.com/GeiserX/CashPilot/<release>/scripts/cashpilot-vm \
  && echo "<sha256>  cashpilot-vm" | sha256sum -c - \
  && sudo bash cashpilot-vm install --ui http://<ui-host>:8080 --host-worker <name> --ref <release>
```

With an `http://` UI address, the fleet key and then the worker's own key
cross the network unencrypted to the UI. The worker refuses a public `http://`
address and sends nothing to it. Use an `https://` address, or a private
network you trust.

It shows what it will do, asks once to continue, and asks for your fleet key
(the `CASHPILOT_API_KEY` your workers use). The key is never on the command
line, so it is not in your shell history. Then it:

1. Checks KVM, memory and disk, and stops with the numbers if one is short.
2. Downloads the Debian 13 cloud image, pinned by build, and checks its
   SHA-512 before the first boot.
3. Writes the fence and checks it.
4. Starts the guest. On its first boot the guest installs Docker, gVisor
   (pinned by release and SHA-512), the socket proxy and the CashPilotClub worker
   (its compose file pinned by SHA-256).
5. Waits for the worker to enrol with your UI.
6. Runs the self-test.

If the first boot fails or takes too long, the install stops the guest and
deletes its first-boot disk, which holds the fleet key. Run `remove`, then
`install` again.

The first-boot disk is under `/run`, which is empty after a restart. So if the
computer loses power during the install, that disk is gone. (`/run` is in
memory, but Linux can write parts of it to swap when memory runs short.) Then
run `remove` and `install` again, both with the script you downloaded, because
`cashpilot-vm` may not be installed yet:

```bash
sudo bash cashpilot-vm remove
```

If you set `CPVM_HOME` for the install, set the same value for `remove`:

```bash
sudo CPVM_HOME=<the same folder> bash cashpilot-vm remove
```

Options:

- `--ref TAG`: the release that the guest takes its compose file from. Give
  the same release as the script, because the script checks the file against
  its own SHA-256. The Fleet page's command already does.
- `--ram MB`: 1024 at least.
- `--cpus N` and `--disk GB`.
- `--port PORT`: the host port where the UI reaches the guest's worker. Without
  it, the first free port of 18081, 18091, 18181 and 28081. A port you give
  must be free, or the install stops.
- `--worker-url URL`: when the UI reaches this computer through NAT or a port
  forward.
- `--net 10.x.y`: when `10.213.0.0/29` is in use here.

## How the fence works

The guest's only network link is a tap device inside a network namespace of its
own, `cashpilot-vm`. A veth pair joins that namespace to the host. The fence
lives in the namespace.

A firewall reload on the host (`firewalld`, `ufw`, Docker starting) or an
`nft flush ruleset` acts on the host's own namespace, so it never touches the
fence. A reload can remove only what is on the host side: the NAT and the
forwarding rule for the veth. Without them the guest is offline. It is never on
the LAN.

The fence drops everything the guest sends to:

- private ranges: `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`
- `100.64.0.0/10`, carrier-grade NAT and every Tailscale address
- `169.254.0.0/16`, link-local and cloud metadata
- loopback, multicast and reserved ranges
- every address of the host itself, and any public subnet connected to it (a
  LAN numbered in public space, a VPS's neighbours)
- your home's own public IP. Most home routers loop a connection to their own
  public address back into the LAN (NAT loopback).

Two holes, both one TCP port:

- The guest can open a connection to the UI's address and port, because its
  worker must report.
- The UI can open a connection to the guest's worker through one port on the
  host (18081). That port opens on every IPv4 address of the host, not only on
  the one in `--worker-url`. On a host with a public address, the worker port
  is open there too, so close it in the provider's firewall if the UI does not
  need it. A caller still needs the worker's key. The guest sees those
  connections come from the namespace, never from the caller's own address.

The guest's replies on those connections pass as replies only. Every packet of
a connection that the guest opens itself goes through the drops. IPv6 is off in the namespace and in the guest. The
host also drops anything from the veth to the host itself, as a second layer.

Inside the guest the worker writes its own LAN fence for its earners, as on any
worker. Earners run under gVisor (`runsc` with network passthrough, see
[gVisor](home-network-security.md#7-gvisor-optional)). Docker's own default
runtime in the guest stays `runc`, because the worker's fence helper must
write rules into the guest's real kernel. Earners whose catalog entry needs
`runc` (Mysterium) get it, and Bitping gets the gVisor build with raw sockets.

## The guard

The guard runs at boot and every 60 seconds. It reads everything in the
namespace that decides where a packet can go: links, addresses, routing rules,
routes, sysctls and the whole ruleset. All of it must match what it recorded
when it wrote the fence, exactly.

- When it finds drift, it tries to take the guest's link down, writes the fence
  again, reads it back, and brings the link up only on an exact match. If the
  link does not go down, the guard tries to stop the guest.
- At boot the link starts down. The guard brings it up only after the fence
  reads back as written: the rules it wrote and no other rule in any table.
- Every start of the guest lowers the link first, also after a crash. The guest
  boots without a network, and the guard connects it seconds later, once a check
  passes. If the link does not go down, the guest stays off and the status
  says so.
- When the host's addresses or your public IP change, the guard cuts the link,
  writes the new fence and reconnects. This usually takes a second or two. The
  guest stays cut off for as long as the guard looks up your public IP, which
  takes up to 5 seconds for each address it asks.
- The guard looks up your public IP every 2 minutes. If every lookup fails, the
  guard does not connect the guest until one works. The address may have
  changed, and the fence cannot drop an address it does not know. At boot the guest still
  starts, cut off, and the guard connects it once a lookup works.
- If the host's forwarding, NAT or worker-port rules cannot be put back, the
  guard reports the fence as failed. The guest is then offline, but still
  behind its fence, and the next pass tries again.
- `verify --prove-red` holds the guard off while the fence is open. If that run
  dies, the next guard pass finds it gone and puts the fence back. The red run
  says the fence is back only when it reads back as written.

- Each pass must end within 75 seconds. If a pass hangs, dies or cannot start
  because an earlier one still hangs, the guest stays cut off until a pass
  succeeds. If the link cannot be taken down, the guard stops the guest. What
  the guard asks the guest after a good pass has its own limit and never cuts it.
- On a computer with systemd, the guard cuts the guest before the computer
  sleeps. After the computer wakes, it looks up your public IP again, checks the
  whole fence and only then reconnects the guest. If the guard cannot record the
  sleep (the `/run` folder is full or read-only), it stops the guest, and the
  guest stays off until you start it again: `cashpilot-vm start`. Unraid, and a suspend that
  does not go through systemd, get the check of the next pass instead.

It logs each change to the journal (`journalctl -t cashpilot-vm`), or to syslog
on Unraid.

## Verify

```bash
sudo cashpilot-vm verify
```

The self-test runs probes from inside the guest. It checks:

- every address of the host, the namespace's gateway, your router and up to
  four other LAN devices, your tailnet's DNS and the metadata address: each must
  be blocked
- the UI's address and port: must be reachable
- the internet by name: must work
- gVisor is registered in the guest. The guest's own LAN fence is checked too,
  but it appears only with the first earner.

For each target, the self-test also runs a control from outside the fence. A
blocked probe proves the fence only when its control reaches the target. Then
the line says `ok`. When the control gets no answer either, the line says
`skip`: the target was not there to reach, so the probe proves nothing. The
fence drops packets without an answer. So any answer to the guest (a
connection, a refusal or an error) fails the test, and so does a target with no
result. If no target at all answers its control, the test fails too, because
then none of the blocks proves anything. The self-test holds the guard's lock
while it runs, so no guard pass or red test changes the fence under it.

The Fleet page's self-test button runs the same checks, and the page shows the
result. The guard runs at most one self-test every 5 minutes. A request that
comes sooner waits, and the first guard pass after the gap runs it.

`--json` prints the result for scripts. `--prove-red` is for a throwaway test
host only. It opens the fence for one probe run, so you can see every target
turn red. Then it lets the guard put the fence back and runs again green. If
no forbidden target answers during the open run, the probes prove nothing, and
the check fails even when the green run passes. With `--json`, the open run's
lines go to stderr, so stdout holds only the JSON result.

## Stop and start

```bash
sudo cashpilot-vm stop
sudo cashpilot-vm start
```

A stop holds until you start the guest again. systemd keeps that record. `cashpilot-vm stop`, `systemctl stop cashpilot-vm.service`
and `systemctl disable --now` all leave the unit inactive. Nothing restarts an
inactive unit, and the guard never starts the guest. `cashpilot-vm stop` fails
when systemd cannot stop a unit it knows, because the unit can then still
restart the guest. Run it again.

On a server, `cashpilot-vm stop` and `systemctl stop` leave the unit enabled,
so a reboot ends the stop: the guest starts again at the next boot. To keep it stopped across a
reboot, run `sudo systemctl disable --now cashpilot-vm.service`. Run
`sudo systemctl enable --now cashpilot-vm.service` to undo that.
`cashpilot-vm start` or `systemctl start cashpilot-vm.service` starts a server
guest again.

When the config is missing, `cashpilot-vm stop` still lowers the guest's link
and, under systemd, stops the guest's unit.

The guard of a script older than this one marked each guest it halted. After
an upgrade, the first guard pass starts the unit of a guest that such a halt
stopped, also when you stopped it later with `systemctl stop`. If you stopped
the guest with `systemctl stop`, run `sudo cashpilot-vm stop` once after the
upgrade. It deletes the old marker, so the guard does not start the guest
again.

On x86_64 Linux, the Security page of CashPilot Club Desktop can show the command that
installs the VM. It then shows the state of the fence and its last proof, and it
can start, stop and remove the VM.

When the fence holds, the same page can put an earner in the VM. It offers only
PacketStream and ProxyRack: a service gets on that list only after a person read
its terms and found a clause that covers this use. The terms of both do not
mention virtual machines. Desktop says so before the start, with the clause and a
link to the terms. A service that left the list runs on in the VM until you take
it out, and until then Desktop does not start it on the computer as well.
The earner's login must be saved in Desktop. While the VM is installed, those
services run in the VM or nowhere: Desktop does not start them on the computer
itself. **Take it out of the VM** removes an earner from the VM. After you
remove the VM, Desktop can start them on the computer again.

The guest comes back by itself after a crash, and after the guard kills it.
The guard kills the guest only when it cannot take the guest's link down. It
does not kill a guest whose unit is already stopping. systemd sees the kill as
a failure and starts the guest again after 20 seconds
(`Restart=on-failure`). Each start first runs `cashpilot-vm run --check`.
That check lowers the guest's link. It fails until the guest's network namespace
is ready and the link reads down. The unit has no start limit, so systemd
retries every 20 seconds for as long as the check fails.

At boot, the guest's unit starts even when `cashpilot-vm-net.service` failed.
The check sets the namespace up itself and fails until that works. Then
the guest starts. A stop of `cashpilot-vm-net.service` cuts the guest's link. It does
not stop the guest.

On Unraid, which has no systemd, the script keeps the record in
`/run/cashpilot-vm/desired`. Only `cashpilot-vm start` and
`cashpilot-vm stop` write it, and so do the array's mount and unmount hooks,
which run them. A stop writes it before it reads the config, so a stop holds
even when the config is missing. The guard only reads the record. While it
says stopped, the guard keeps the guest's link down and stops any QEMU of the
guest. While it says started, the guard starts a guest that is not running,
on its first pass that finds the fence as it should be.

### A veth pair an older script left

An older script made the guest's veth pair without a mark. When its move of
the pair into the guest's namespace failed, the pair stays in the host's
namespace, and this script does not delete it, because nothing proves the
pair is the guest's. The guest's start then fails with the message
`cpvm-ns on this computer is not proven the guest's veth` or
`cpvm-host on this computer has no peer in the guest's namespace`.
A reboot deletes the pair. To fix it without a reboot, check the pair first:

```bash
ip -o -d link show dev cpvm-host
ip -o -d link show dev cpvm-ns
```

The pair is the guest's only when each line names a `veth`, the peer is the
other name (`cpvm-host@cpvm-ns`, or `cpvm-host@if<number>` when `cpvm-ns` is
gone), and no line shows an `alias`. Any other link with these names belongs
to another program: leave it, and stop that program instead. When the pair is
the guest's, delete it (one command deletes both ends) and start the guest:

```bash
sudo ip link del cpvm-host
sudo cashpilot-vm start
```

## Status and remove

```bash
sudo cashpilot-vm status
sudo cashpilot-vm remove
```

`remove` asks the UI to forget the Secure VM's worker and stops the guest. Then
it deletes the guest, its disk, the image, the namespace and its links, the
host's firewall rules, the guard, the units and the service user. Last, it
checks that none of them is left, and says what is left if something is. When
the guest is stopped or cut off, it cannot ask the UI, so `remove` says so, and
you delete the worker on the Fleet page. A UI
that cannot forget a worker on request (3.0.x and older) gets no request.
`remove` then says so, and you delete the worker on the Fleet page.
If a guard pass or a red test is still running after 60 seconds, `remove`
changes nothing: it does not stop the guest or delete anything. Run it again.
If `remove` cannot delete the guest's disk, it keeps a note of where the disk
is and says so. Run it again once the disk can be deleted. Until that `remove`
finishes, `install` refuses to start.

## Unraid

Unraid cannot run gVisor on the host (see
[gVisor](home-network-security.md#7-gvisor-optional)), so the Secure VM is how
its earners get one more layer. It uses the QEMU that Unraid already ships, and
needs no VM Manager and no plugin. Unraid has no systemd, so `install` adds one
line to `/boot/config/go`. At each boot that line puts back the script and an
event hook. The hook starts the guest when the array is mounted, and stops it
before the array unmounts. The guard runs from a cron file in
`/boot/config/plugins/dynamix`, which Unraid reads itself. The guest's disk
lives in the `domains` share. When that share is set to stay on a pool
("only" or "prefer"), the disk is written straight to the pool. Otherwise it
goes through `/mnt/user`, so the mover can move it and the guest still finds it.

## Go back to 4.0.6

Run these steps as root, in this order. The guest can be offline until the last
step is done.

1. Stop the guard and wait for a check that still runs. If you skip this, that
   check can write back what the next steps delete.

   ```bash
   sudo systemctl stop cashpilot-vm-netwatch.service cashpilot-vm-guard.timer
   sudo systemctl stop cashpilot-vm-guard.service
   ```

   A server has no `cashpilot-vm-netwatch.service`. The message that it is not
   loaded is fine, and the timer stops all the same.

   On Unraid, run this instead:

   ```bash
   rm -f /boot/config/plugins/dynamix/cashpilot-vm.cron
   update_cron
   while pgrep -f 'cashpilot-vm guard' >/dev/null; do sleep 1; done
   ```

2. Replace the script with the one of 4.0.6. On Unraid, replace
   `/boot/config/cashpilot-vm/cashpilot-vm` with it too, or the next boot brings
   the newer one back.

   ```bash
   curl -fsSLo cashpilot-vm https://raw.githubusercontent.com/GeiserX/CashPilot/v4.0.6/scripts/cashpilot-vm
   sudo install -m 755 cashpilot-vm /usr/local/sbin/cashpilot-vm
   ```

3. Delete the saved copy of the fence. The guard of 4.0.6 writes its own on its
   next check. The command reads the folder from the config, so it also works
   when you installed with your own `CPVM_HOME`.

   ```bash
   sudo bash -c '. /etc/cashpilot-vm/config && rm -fv "${CPVM_HOME:?}/fence.golden"'
   ```

   On Unraid, the config is in another folder:

   ```bash
   bash -c '. /boot/config/cashpilot-vm/config && rm -fv "${CPVM_HOME:?}/fence.golden"'
   ```

4. Only when the Secure VM was installed for CashPilotClub Desktop: take out the
   firewall chain that 4.0.6 does not know. A server and Unraid do not have it.

   ```bash
   sudo iptables -w 10 -t mangle -D FORWARD -j CPVM-FWD
   sudo iptables -w 10 -t mangle -F CPVM-FWD
   sudo iptables -w 10 -t mangle -X CPVM-FWD
   ```

   If you changed the iptables backend since the install, use `iptables-legacy`
   or `iptables-nft` in these three commands. These two show which one holds the
   chain:

   ```bash
   sudo iptables-legacy-save -t mangle | grep CPVM-FWD
   sudo iptables-nft-save -t mangle | grep CPVM-FWD
   ```

5. Not on Unraid: take out the unit that cuts the guest before sleep.

   ```bash
   sudo systemctl disable --now cashpilot-vm-sleep.service
   sudo rm -f /etc/systemd/system/cashpilot-vm-sleep.service
   sudo systemctl daemon-reload
   ```

6. Start the guard again. It now runs the older script, and it connects the guest
   once its check passes. When the Secure VM was installed for CashPilotClub
   Desktop, start the network watcher first:

   ```bash
   sudo systemctl start cashpilot-vm-netwatch.service
   ```

   Then, on Desktop and on a server:

   ```bash
   sudo systemctl start cashpilot-vm-guard.timer cashpilot-vm-guard.service
   ```

   On Unraid, this puts the guard's cron line back:

   ```bash
   bash /boot/config/cashpilot-vm/cashpilot-vm unraid-boot
   ```

## What it costs

| | Measured |
|---|---|
| Host memory | 1.9 to 2 GB just after the first boot, which fills the guest's page cache. 580 to 810 MB after a restart, with one earner running. Never more than the guest's 2 GB. |
| Disk | 1.6 GB after the first boot: 330 MB for the Debian image and 1.3 GB for Docker, gVisor and the worker. 1.7 GB with one earner. |
| First boot | About 2 minutes on a physical host, for the whole install. 3 to 4 minutes when the host is itself a VM. |
